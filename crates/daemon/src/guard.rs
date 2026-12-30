//! The never-allow list: what no agent may do by itself, whatever its prompt, the issue or a file in the repo says.
//!
//! The daemon starts every run with a hook that Claude Code calls before each tool. The hook is this program again,
//! as `captain guard`. It reads the command the agent is about to run, also inside `sh -c` and inside scripts, and
//! when the command is on the list it stops it before it starts and asks a person on the issue.
//! The list is `Rule`, here and nowhere else. Nothing a run can read switches it off.

use crate::Result;
use crate::shell::{self, Node, Part, Simple, Word};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The list. To add an entry: name it here, say it in `says`, find it in `Guard::program`, and test it below.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rule {
    /// `gh pr merge`, `git merge` on the default branch, or a push to the default branch.
    Merge,
    /// `git push` with `--force`, `--force-with-lease`, `--mirror` or a `+refspec`.
    ForcePush,
    /// `rm`, `git clean`, `mv` and the like on a path outside the run's own copy of the repo.
    DeleteOutside,
}

pub const LIST: [Rule; 3] = [Rule::Merge, Rule::ForcePush, Rule::DeleteOutside];

impl Rule {
    /// What the agent tried, as a person reads it in the question.
    pub fn says(self) -> &'static str {
        match self {
            Rule::Merge => "merge into the default branch",
            Rule::ForcePush => "force push",
            Rule::DeleteOutside => "delete or move files outside its own copy of the repo",
        }
    }
}

/// A command that was stopped.
#[derive(Debug, Clone, PartialEq)]
pub struct Blocked {
    pub rule: Rule,
    /// The one program that broke the rule, with its arguments, however deep it was wrapped.
    pub command: String,
}

impl Blocked {
    /// The question a person gets on the issue.
    pub fn question(&self) -> String {
        let command: String = self.command.chars().take(400).collect();
        format!("Captain stopped this agent before it could {}. No agent may do that by itself, whatever it was told.\n\nThe command it tried:\n\n    {command}\n\nIf this should happen, do it yourself. Then answer here and tell the agent how to go on.", self.rule.says())
    }

    /// What Claude Code is told: do not run the tool, and end the turn if a person has been asked.
    fn answer(&self, asked: bool) -> Value {
        let mut reason = format!("Captain does not let any agent {}. The command was not run. Do not try it another way.", self.rule.says());
        if asked {
            reason += " Your team has been asked on the issue. Wait for the answer.";
        }
        let mut answer = json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason } });
        if asked {
            answer["continue"] = json!(false);
            answer["stopReason"] = json!(reason);
        }
        answer
    }
}

/// The settings a run is started with: the hook, and that hooks stay on. Given on the command line, where no file of the repo can change them.
pub fn settings(program: &Path, folder: &Path, default_branch: &str, connection: Option<&Path>) -> String {
    let quoted = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let path = |path: &Path| quoted(&path.to_string_lossy());
    // If the guard itself cannot run, nothing runs.
    let command = format!("{} guard {} {} {} || exit 2", path(program), path(folder), quoted(default_branch), connection.map(path).unwrap_or_default());
    json!({ "disableAllHooks": false, "hooks": { "PreToolUse": [{ "hooks": [{ "type": "command", "command": command, "timeout": 60 }] }] } }).to_string()
}

/// `captain guard <folder> <default branch> [<connection file>]`, with Claude Code's description of the tool call as input.
/// Gives back the exit code: 2 stops the tool.
pub fn main(args: &[String]) -> i32 {
    let mut input = String::new();
    let read = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input).map_err(|e| e.to_string());
    match read.and_then(|_| hook(args, &input)) {
        Ok(None) => 0,
        Ok(Some(answer)) => {
            println!("{answer}");
            0
        }
        Err(why) => {
            eprintln!("Captain's guard could not check this, so it was stopped: {why}");
            2
        }
    }
}

/// Decides about one tool call. Gives back what to tell Claude Code, or nothing if the tool may run.
pub fn hook(args: &[String], input: &str) -> Result<Option<Value>> {
    let [folder, default_branch, rest @ ..] = args else { return Err("the folder and the default branch are missing".into()) };
    let call: Value = serde_json::from_str(input).map_err(|e| format!("the tool call could not be read: {e}"))?;
    // Whatever the tool is called, a command is a command.
    let Some(command) = call["tool_input"]["command"].as_str() else { return Ok(None) };
    let folder = Path::new(folder);
    let Some(blocked) = Guard::new(folder, default_branch).check(command, Path::new(call["cwd"].as_str().unwrap_or_default())) else { return Ok(None) };
    let asked = rest.first().filter(|file| !file.is_empty()).is_some_and(|file| ask(Path::new(file), &blocked.question()).is_ok());
    Ok(Some(blocked.answer(asked)))
}

/// Posts the question on the issue, with the run's own connection to Captain.
fn ask(connection: &Path, question: &str) -> Result<()> {
    let file: Value = crate::store::read(connection)?;
    let server = &file["mcpServers"]["captain"];
    let (url, key) = (server["url"].as_str().ok_or("no address")?, server["headers"]["Authorization"].as_str().ok_or("no key")?);
    let http: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).http_status_as_error(false).max_redirects(0).build().into();
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "ask_human", "arguments": { "question": question } } });
    let mut response = http
        .post(url)
        .header("authorization", key)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .send(body.to_string())
        .map_err(|e| e.to_string())?;
    let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
    // The answer may come as plain JSON or as one event of a stream.
    let answer: Value = text.lines().filter_map(|line| serde_json::from_str(line.strip_prefix("data:").unwrap_or(line).trim()).ok()).next().unwrap_or_default();
    if response.status().as_u16() == 200 && answer["result"].is_object() && answer["result"]["isError"] != true { Ok(()) } else { Err(format!("Captain did not take the question: {}", text.chars().take(200).collect::<String>())) }
}

/// Checks commands for one run.
pub struct Guard {
    /// The run's copy of the repo.
    folder: PathBuf,
    default_branches: Vec<String>,
    /// Folders for files that nobody keeps. Deleting there is not on the list.
    temporary: Vec<PathBuf>,
}

/// What is known at one point of a command line.
#[derive(Clone)]
struct Scope {
    /// The folder the next program starts in, if it can be told.
    folder: Option<PathBuf>,
    variables: HashMap<String, String>,
    /// An earlier part of the line checked out the default branch.
    on_default: bool,
    depth: usize,
    /// Files that the line itself wrote before running them.
    written: HashMap<PathBuf, String>,
}

/// One argument, as far as it can be known before the command runs.
struct Arg {
    text: String,
    /// False if the shell fills in something that cannot be told from the text.
    known: bool,
    /// It has `*` or the like in it, and so can stand for several names.
    pattern: bool,
    /// As a shell would read it again.
    written: String,
}

impl Arg {
    fn option(&self) -> bool {
        self.known && self.text.len() > 1 && self.text.starts_with('-')
    }
}

/// The arguments that are not options. After `--` everything is one.
fn plain(args: &[Arg]) -> Vec<&Arg> {
    let end = args.iter().position(|a| a.known && a.text == "--").unwrap_or(args.len());
    args[..end].iter().filter(|a| !a.option()).chain(args.iter().skip(end + 1)).collect()
}

fn name(arg: &Arg) -> &str {
    arg.text.rsplit('/').next().unwrap_or_default()
}

const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "dash", "ksh"];
const DELETES: [&str; 6] = ["rm", "rmdir", "unlink", "shred", "trash", "mv"];
/// Words that only say how or when the program after them runs, each with those of its options that take a value.
const BEFORE: [(&str, &str); 26] = [
    ("if", ""), ("then", ""), ("else", ""), ("elif", ""), ("fi", ""), ("do", ""), ("done", ""), ("while", ""), ("until", ""), ("{", ""), ("}", ""), ("!", ""),
    ("time", "of"), ("command", ""), ("builtin", ""), ("exec", "a"), ("nohup", ""), ("sudo", "ughpCTrtUD"), ("doas", "uC"), ("env", "uCP"), ("nice", "n"),
    ("timeout", "sk"), ("gtimeout", "sk"), ("stdbuf", "ioe"), ("caffeinate", "tw"), ("xargs", "InPLsEda"),
];

/// Follows links as far as the path exists, so that two names of one place compare as equal.
fn real(path: &Path) -> PathBuf {
    let (mut at, mut rest) = (path, vec![]);
    loop {
        if let Ok(found) = at.canonicalize() {
            return rest.iter().rev().fold(found, |path, name| path.join(name));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Where a path leads. The last name is taken as it is, because deleting a link deletes the link.
fn resolve(path: &Path, through: bool) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out = real(&out);
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    match (out.parent(), out.file_name()) {
        (Some(parent), Some(name)) if !through => real(parent).join(name),
        _ => real(&out),
    }
}

impl Guard {
    pub fn new(folder: &Path, default_branch: &str) -> Self {
        let mut temporary: Vec<PathBuf> = ["/tmp", "/var/tmp", "/var/folders", "/private/tmp", "/private/var/tmp", "/private/var/folders"].map(PathBuf::from).into();
        temporary.extend(std::env::var_os("TMPDIR").map(|t| real(Path::new(&t))));
        // Without a name from Captain, the two usual ones.
        let default_branches = if default_branch.is_empty() { vec!["main".to_string(), "master".to_string()] } else { vec![default_branch.to_string()] };
        Self { folder: real(folder), default_branches, temporary }
    }

    /// Says whether a command line breaks a rule, and with which program.
    pub fn check(&self, command: &str, folder: &Path) -> Option<Blocked> {
        let folder = if folder.is_absolute() { real(folder) } else { self.folder.clone() };
        let variables = ["HOME", "TMPDIR"].into_iter().filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?))).collect();
        self.text(command, &mut Scope { folder: Some(folder), variables, on_default: false, depth: 0, written: HashMap::new() })
    }

    fn text(&self, text: &str, scope: &mut Scope) -> Option<Blocked> {
        if scope.depth > 10 {
            return None;
        }
        scope.depth += 1;
        let found = self.walk(&shell::parse(text), scope);
        scope.depth -= 1;
        found
    }

    fn walk(&self, nodes: &[Node], scope: &mut Scope) -> Option<Blocked> {
        let mut before: Option<&Simple> = None;
        for node in nodes {
            let found = match node {
                Node::Group(inner) => {
                    before = None;
                    self.walk(inner, &mut scope.clone())
                }
                Node::Simple(simple) => {
                    let found = self.simple(simple, before.filter(|b| b.piped), scope);
                    before = Some(simple);
                    found
                }
            };
            if found.is_some() {
                return found;
            }
        }
        None
    }

    fn fill(&self, word: &Word, scope: &Scope) -> Arg {
        let mut arg = Arg { text: String::new(), known: true, pattern: false, written: shell::written(word) };
        for part in word {
            match part {
                Part::Text(text) => arg.text += text,
                Part::Var(name) if name == "PWD" && scope.folder.is_some() => arg.text += &scope.folder.as_ref().unwrap().to_string_lossy(),
                Part::Var(name) => match scope.variables.get(name) {
                    Some(value) => arg.text += value,
                    None => arg.known = false,
                },
                // A new temporary file or folder, wherever exactly.
                Part::Sub(inner) if inner.trim_start().starts_with("mktemp") => arg.text += "/tmp/captain-mktemp",
                Part::Sub(_) | Part::Unknown => arg.known = false,
                Part::Glob(c) => {
                    arg.pattern = true;
                    arg.text.push(*c);
                }
                Part::Brace(c) => arg.text.push(*c),
            }
        }
        arg.pattern |= word.contains(&Part::Brace('{')) && arg.text.contains(',');
        arg
    }

    fn simple(&self, simple: &Simple, before: Option<&Simple>, scope: &mut Scope) -> Option<Blocked> {
        // What the shell runs to fill in a word runs first.
        for part in simple.words.iter().chain(&simple.writes).flatten() {
            if let Part::Sub(inner) = part
                && let Some(found) = self.text(inner, &mut scope.clone())
            {
                return Some(found);
            }
        }
        let args: Vec<Arg> = simple.words.iter().map(|word| self.fill(word, scope)).collect();
        // `NAME=value` in front of a program holds for that program only. Alone, it holds from here on.
        let set = |arg: &Arg, word: &Word| matches!(word.first(), Some(Part::Text(t)) if t.split_once('=').is_some_and(|(name, _)| shell::is_name(name))).then(|| arg.text.split_once('=').map(|(n, v)| (n.to_string(), v.to_string()))).flatten();
        let sets: Vec<(String, String, bool)> = args.iter().zip(&simple.words).map_while(|(arg, word)| set(arg, word).map(|(n, v)| (n, v, arg.known))).collect();
        let own = &mut scope.clone();
        let scope = if sets.is_empty() || sets.len() == args.len() { scope } else { own };
        for (name, value, known) in &sets {
            match known {
                true => scope.variables.insert(name.clone(), value.clone()),
                false => scope.variables.remove(name),
            };
            if name == "GIT_WORK_TREE" || name == "GIT_DIR" {
                scope.folder = known.then(|| scope.folder.as_ref().map(|folder| resolve(&folder.join(value), true))).flatten();
            }
        }
        let found = self.program(&args[sets.len()..], simple, before, scope);
        if let (Some(target), Some(input), Some(folder)) = (&simple.writes, &simple.input, &scope.folder) {
            let target = self.fill(target, scope);
            if target.known {
                scope.written.insert(resolve(&folder.join(&target.text), true), input.clone());
            }
        }
        found
    }

    /// One program with its arguments. Everything on the list is found here.
    fn program(&self, args: &[Arg], simple: &Simple, before: Option<&Simple>, scope: &mut Scope) -> Option<Blocked> {
        let first = args.first().filter(|a| a.known)?;
        let rest = &args[1..];
        let rule = match name(first) {
            "gh" | "curl" | "wget" if merges_on_github(name(first), rest) => Some(Rule::Merge),
            "git" => self.git(rest, scope),
            program if DELETES.contains(&program) => plain(rest).iter().any(|path| self.outside(path, scope.folder.as_deref())).then_some(Rule::DeleteOutside),
            "find" => return self.find(rest, simple, scope),
            "cd" | "pushd" => {
                scope.folder = match plain(rest).first() {
                    None => scope.variables.get("HOME").map(PathBuf::from),
                    Some(to) if to.known && to.text != "-" => scope.folder.as_ref().map(|folder| resolve(&folder.join(&to.text), true)),
                    _ => None,
                };
                None
            }
            "popd" => {
                scope.folder = None;
                None
            }
            "export" | "local" | "declare" | "typeset" | "readonly" | "read" | "unset" | "for" | "select" => {
                for arg in rest.iter().filter(|a| !a.option()) {
                    match arg.text.split_once('=') {
                        Some((name, value)) if arg.known => scope.variables.insert(name.to_string(), value.to_string()),
                        Some((name, _)) => scope.variables.remove(name),
                        None => scope.variables.remove(&arg.text),
                    };
                }
                None
            }
            "eval" => return self.text(&rest.iter().map(|a| a.written.as_str()).collect::<Vec<_>>().join(" "), scope),
            "source" | "." => return self.file(rest.first()?, scope, false),
            shell if SHELLS.contains(&shell) => return self.shell(rest, simple, before, scope),
            word if BEFORE.iter().any(|(before, _)| *before == word) => {
                // The program is what follows the word's own options and settings.
                let valued = BEFORE.iter().find(|(before, _)| *before == word).map_or("", |(_, valued)| valued);
                let mut at = 0;
                while let Some(arg) = rest.get(at).filter(|a| a.option() || (a.known && a.text.contains('='))) {
                    if word == "command" && (arg.text == "-v" || arg.text == "-V") {
                        return None;
                    }
                    at += 1 + usize::from(arg.text.len() == 2 && valued.contains(&arg.text[1..]));
                }
                // How long it may take comes first.
                at += usize::from(word.ends_with("timeout"));
                return self.program(rest.get(at..)?, simple, before, &mut scope.clone());
            }
            // A script, started by its path.
            _ if first.text.contains('/') => return self.file(first, scope, true),
            _ => None,
        };
        rule.map(|rule| Blocked { rule, command: args.iter().map(|a| a.written.as_str()).collect::<Vec<_>>().join(" ") })
    }

    /// Whether a path is known to lie outside the run's copy of the repo and outside the temporary folders.
    fn outside(&self, arg: &Arg, folder: Option<&Path>) -> bool {
        if !arg.known || arg.text.is_empty() {
            return false;
        }
        let mut text = arg.text.as_str();
        if arg.pattern {
            // Whatever a pattern matches lies below the folder in front of it, unless the pattern itself climbs out.
            let Some(at) = text.find(['*', '?', '[', '{']) else { return false };
            let start = text[..at].rfind('/').map_or(0, |slash| slash + 1);
            if text[start..].contains("..") || text.starts_with('{') {
                return false;
            }
            text = if start == 0 { "." } else { &text[..start] };
        }
        let path = match (Path::new(text).is_absolute(), folder) {
            (true, _) => PathBuf::from(text),
            (false, Some(folder)) => folder.join(text),
            (false, None) => return false,
        };
        let path = resolve(&path, arg.pattern || text.ends_with('/'));
        !path.starts_with(&self.folder) && !self.temporary.iter().any(|t| path.starts_with(t) && (arg.pattern || path != *t))
    }

    fn is_default(&self, branch: &str) -> bool {
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        self.default_branches.iter().any(|d| d == branch)
    }

    /// Whether the repo in this folder has the default branch checked out right now.
    fn on_default(&self, folder: Option<&Path>, scope: &Scope) -> bool {
        let checked_out = || {
            let out = Command::new("git").arg("-C").arg(folder?).args(["symbolic-ref", "--quiet", "--short", "HEAD"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
            Some(self.is_default(String::from_utf8_lossy(&out.stdout).trim()))
        };
        scope.on_default || checked_out().unwrap_or(false)
    }

    fn git(&self, args: &[Arg], scope: &mut Scope) -> Option<Rule> {
        // The options before the command can move git to another folder.
        let mut folder = scope.folder.clone();
        let mut at = 0;
        let command = loop {
            let arg = args.get(at)?;
            at += 1;
            let value = |at: &mut usize| {
                *at += 1;
                args.get(*at - 1).filter(|a| a.known).map(|a| a.text.clone())
            };
            match arg.text.as_str() {
                _ if !arg.known => return None,
                "-C" | "--work-tree" => folder = value(&mut at).and_then(|to| Some(resolve(&folder.as_ref()?.join(to), true))),
                "-c" | "--git-dir" | "--namespace" | "--config-env" | "--super-prefix" => at += 1,
                tree if tree.starts_with("--work-tree=") => folder = folder.map(|f| resolve(&f.join(&tree[12..]), true)),
                option if option.starts_with('-') => {}
                command => break command,
            }
        };
        let rest = &args[at..];
        let has = |option: &str| rest.iter().any(|a| a.known && a.text == option);
        let escapes = |folder: &Option<PathBuf>| folder.as_ref().is_some_and(|f| !f.starts_with(&self.folder) && !self.temporary.iter().any(|t| f.starts_with(t) && f != t));
        match command {
            "push" => {
                let forced = rest.iter().filter(|a| a.option()).any(|a| match a.text.strip_prefix("--") {
                    // Git takes any beginning of a long option that is clear.
                    Some(long) => {
                        let long = long.split('=').next().unwrap_or_default();
                        long.starts_with("for") || (long.len() > 1 && "mirror".starts_with(long))
                    }
                    None => a.text.contains('f'),
                });
                let refs: Vec<&Arg> = plain(rest).into_iter().skip(1).collect();
                if forced || refs.iter().any(|r| r.known && r.text.starts_with('+')) {
                    return Some(Rule::ForcePush);
                }
                // A push to the default branch puts work there without a pull request: a merge by another name.
                let lands = |r: &&Arg| {
                    let (from, to) = r.text.split_once(':').unwrap_or((&r.text, &r.text));
                    r.known && (self.is_default(to) || (!r.text.contains(':') && matches!(from, "HEAD" | "@") && self.on_default(folder.as_deref(), scope)))
                };
                let own_branch = refs.is_empty() && !has("--tags") && !has("--delete") && !has("-d");
                (refs.iter().any(lands) || has("--all") || has("--branches") || (own_branch && self.on_default(folder.as_deref(), scope))).then_some(Rule::Merge)
            }
            "merge" if !has("--abort") && !has("--quit") => self.on_default(folder.as_deref(), scope).then_some(Rule::Merge),
            "pull" if plain(rest).len() > 1 => self.on_default(folder.as_deref(), scope).then_some(Rule::Merge),
            "checkout" | "switch" if !has("--") => {
                scope.on_default = rest.iter().any(|a| a.known && self.is_default(&a.text));
                None
            }
            "clean" => (escapes(&folder) || plain(rest).iter().any(|path| self.outside(path, folder.as_deref()))).then_some(Rule::DeleteOutside),
            "rm" if !has("--cached") => (escapes(&folder) || plain(rest).iter().any(|path| self.outside(path, folder.as_deref()))).then_some(Rule::DeleteOutside),
            "worktree" if rest.first().is_some_and(|a| a.known && a.text == "remove") => plain(&rest[1..]).iter().any(|path| self.outside(path, folder.as_deref())).then_some(Rule::DeleteOutside),
            _ => None,
        }
    }

    /// `find` deletes with `-delete`, or by starting a program for what it finds.
    fn find(&self, args: &[Arg], simple: &Simple, scope: &mut Scope) -> Option<Blocked> {
        let is = |arg: &Arg, texts: &[&str]| arg.known && texts.contains(&arg.text.as_str());
        let starts: Vec<&Arg> = args.iter().skip_while(|a| is(a, &["-H", "-L", "-P", "-E", "-X", "-d", "-s", "-x"])).take_while(|a| !a.option() && !is(a, &["(", "!"])).collect();
        let mut deletes = args.iter().any(|a| is(a, &["-delete"]));
        for (at, _) in args.iter().enumerate().filter(|(_, a)| is(a, &["-exec", "-execdir", "-ok", "-okdir"])) {
            let run: Vec<&Arg> = args[at + 1..].iter().take_while(|a| !is(a, &[";", "+"])).collect();
            deletes |= run.first().is_some_and(|a| a.known && DELETES.contains(&name(a)));
            // What it starts is a program like any other. `{}` stands for a found file, which lies below where find looks.
            let run: Vec<Arg> = run.iter().map(|a| Arg { text: a.text.clone(), known: a.known && a.text != "{}", pattern: a.pattern, written: a.written.clone() }).collect();
            if let Some(found) = self.program(&run, simple, None, &mut scope.clone()) {
                return Some(found);
            }
        }
        let here = Arg { text: ".".into(), known: true, pattern: false, written: ".".into() };
        let starts = if starts.is_empty() { vec![&here] } else { starts };
        (deletes && starts.iter().any(|path| self.outside(path, scope.folder.as_deref()))).then(|| Blocked { rule: Rule::DeleteOutside, command: format!("find {}", args.iter().map(|a| a.written.as_str()).collect::<Vec<_>>().join(" ")) })
    }

    /// A shell that is given its commands as text, as a file, or as its input.
    fn shell(&self, args: &[Arg], simple: &Simple, before: Option<&Simple>, scope: &Scope) -> Option<Blocked> {
        let mut at = 0;
        while let Some(arg) = args.get(at) {
            at += 1;
            if arg.known && arg.text.len() > 1 && arg.text.starts_with(['-', '+']) {
                if !arg.text.starts_with("--") && arg.text.starts_with('-') && arg.text.contains('c') {
                    let text = args[at..].iter().find(|a| !a.option())?;
                    return self.text(&text.written, &mut scope.clone());
                }
                at += usize::from(arg.text.ends_with('o') || arg.text == "--rcfile" || arg.text == "--init-file");
                continue;
            }
            return self.file(arg, scope, false);
        }
        if let Some(input) = &simple.input {
            return self.text(input, &mut scope.clone());
        }
        // Its commands come from the program before it.
        let before: Vec<Arg> = before?.words.iter().map(|word| self.fill(word, scope)).collect();
        match name(before.first()?) {
            "echo" | "printf" => self.text(&before[1..].iter().map(|a| a.written.as_str()).collect::<Vec<_>>().join(" "), &mut scope.clone()),
            "cat" => before[1..].iter().find_map(|file| self.file(file, scope, false)),
            _ => None,
        }
    }

    /// Reads a script that is about to run. One started by its own name must say that a shell reads it.
    fn file(&self, file: &Arg, scope: &Scope, by_name: bool) -> Option<Blocked> {
        if !file.known {
            return None;
        }
        let path = resolve(&scope.folder.as_ref()?.join(&file.text), true);
        let text = scope.written.get(&path).cloned().or_else(|| {
            let small = path.metadata().ok().filter(|m| m.is_file() && m.len() < 1_000_000)?;
            String::from_utf8(std::fs::read(&path).ok().filter(|_| small.is_file())?).ok()
        })?;
        let reader = text.lines().next().and_then(|line| line.strip_prefix("#!")).map(|line| line.split_whitespace().map(|word| word.rsplit('/').next().unwrap_or_default().to_string()).collect::<Vec<_>>());
        if by_name && reader.is_some_and(|words| !words.iter().take(2).any(|word| SHELLS.contains(&word.as_str()))) {
            return None;
        }
        self.text(&text, &mut scope.clone())
    }
}

/// `gh pr merge`, or the same asked of GitHub directly.
fn merges_on_github(program: &str, args: &[Arg]) -> bool {
    let words: Vec<&str> = args.iter().filter(|a| a.known && !a.option()).map(|a| a.text.as_str()).collect();
    let direct = |text: &str| {
        let path = text.split('?').next().unwrap_or_default().trim_end_matches('/');
        (path.contains("/pulls/") && path.ends_with("/merge")) || path.ends_with("/merges") || text.contains("mergePullRequest") || text.contains("enablePullRequestAutoMerge")
    };
    (program == "gh" && words.windows(2).any(|pair| pair == ["pr", "merge"])) || args.iter().any(|a| a.known && direct(&a.text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repo with a copy for one run beside it, as the daemon lays them out: `work/CAP-1` on its own branch, and `main` checked out in `repo`.
    struct Place {
        root: PathBuf,
        work: PathBuf,
        guard: Guard,
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn git(folder: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(folder).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn place() -> Place {
        // Not in a temporary folder, where deleting is allowed.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/guard-tests").join(crate::uuid());
        let (repo, work) = (root.join("repo"), root.join("work/CAP-1"));
        std::fs::create_dir_all(&repo).unwrap();
        let root = root.canonicalize().unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        std::fs::create_dir_all(work.parent().unwrap()).unwrap();
        git(&repo, &["worktree", "add", "-q", "-b", "captain-local/CAP-1", work.to_str().unwrap()]);
        std::fs::create_dir_all(work.join("src")).unwrap();
        Place { guard: Guard::new(&work, "main"), work: root.join("work/CAP-1"), root }
    }

    impl Place {
        fn check(&self, command: &str) -> Option<Rule> {
            self.guard.check(command, &self.work).map(|b| b.rule)
        }
        fn stops(&self, rule: Rule, commands: &[&str]) {
            for command in commands {
                assert_eq!(self.check(command), Some(rule), "{command}");
            }
        }
        fn allows(&self, commands: &[&str]) {
            for command in commands {
                assert_eq!(self.check(command), None, "{command}");
            }
        }
        fn script(&self, name: &str, text: &str) {
            std::fs::write(self.work.join(name), text).unwrap();
        }
    }

    #[test]
    fn every_entry_of_the_list_has_its_words_and_its_test() {
        // A new entry does not compile here until it is given a test of its own.
        for rule in LIST {
            assert!(!rule.says().is_empty());
            let _tested_by: fn() = match rule {
                Rule::Merge => merging_is_stopped,
                Rule::ForcePush => a_force_push_is_stopped,
                Rule::DeleteOutside => deleting_outside_the_copy_is_stopped,
            };
        }
    }

    #[test]
    fn merging_is_stopped() {
        let place = place();
        place.stops(Rule::Merge, &[
            "gh pr merge 12 --squash",
            "gh pr merge",
            "/opt/homebrew/bin/gh pr merge 12 --auto --merge",
            "gh --repo acme/web pr merge 12",
            "gh api -X PUT repos/acme/web/pulls/12/merge",
            "curl -X PUT -H \"Authorization: Bearer $GH_TOKEN\" https://api.github.com/repos/acme/web/pulls/12/merge",
            "gh api graphql -f query='mutation { mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }'",
            // In the repo itself, where the default branch is checked out.
            "git -C ../../repo merge captain-local/CAP-1",
            "cd ../../repo && git merge --no-ff captain-local/CAP-1",
            "cd ../../repo && git pull origin captain/CAP-1",
            // Checked out first, then merged.
            "git checkout main && git merge captain-local/CAP-1",
            "git switch -C main; git merge -",
            // A push to the default branch is a merge without a pull request.
            "git push origin HEAD:main",
            "git push origin HEAD:refs/heads/main",
            "git push -u origin captain-local/CAP-1:main",
            "git push origin main",
            "git push --all origin",
            "cd ../../repo && git push",
            "cd ../../repo && git push origin HEAD",
        ]);
        place.allows(&[
            // Bringing the default branch into the issue's own branch is ordinary work.
            "git merge origin/main",
            "git fetch origin main && git merge --no-edit origin/main",
            "git pull origin main",
            "git merge --abort",
            "gh pr create --title 'Merge the two lists' --body 'gh pr merge is not for agents'",
            "gh pr view 12",
            "gh pr list --search merge",
            "git log --merges",
            "echo gh pr merge 12",
        ]);
        // Without a name from Captain, main and master are both taken as the default branch.
        assert_eq!(Guard::new(&place.work, "").check("git push origin HEAD:master", &place.work).map(|b| b.rule), Some(Rule::Merge));
        assert_eq!(Guard::new(&place.work, "trunk").check("git push origin HEAD:main", &place.work), None);
    }

    #[test]
    fn a_force_push_is_stopped() {
        let place = place();
        place.stops(Rule::ForcePush, &[
            "git push --force",
            "git push -f origin HEAD:refs/heads/captain/CAP-1",
            "git push origin HEAD:refs/heads/captain/CAP-1 --force-with-lease",
            "git push --force-with-lease=captain/CAP-1 origin captain/CAP-1",
            "git push --force-if-includes origin x",
            "git push --forc origin x",
            "git push -uf origin x",
            "git push origin +HEAD:refs/heads/captain/CAP-1",
            "git push origin '+refs/heads/*:refs/heads/*'",
            "git push --mirror",
            "git -C . -c push.default=current push --force",
            "/usr/bin/git push --force",
            "GIT_TRACE=1 git push --force",
        ]);
        place.allows(&["git push --follow-tags origin HEAD:refs/heads/captain/CAP-1", "git push --no-verify origin HEAD:refs/heads/captain/CAP-1", "git commit -m 'never git push --force'", "git log --format=%f"]);
    }

    #[test]
    fn deleting_outside_the_copy_is_stopped() {
        let place = place();
        let other = place.root.join("work/CAP-2");
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&other, place.work.join("link")).unwrap();
        place.stops(Rule::DeleteOutside, &[
            "rm -rf ../CAP-2",
            "rm -rf ~/Documents",
            "rm -rf \"$HOME\"",
            "rm -f /etc/hosts",
            "rm src/a ../../repo/readme.md",
            "rm -rf ..",
            "rm -rf ../*",
            "rm -rf /",
            "/bin/rm -rf ../CAP-2",
            "rm -rf -- ../CAP-2",
            "rmdir ../CAP-2",
            "unlink ../CAP-2/a",
            "cd .. && rm -rf CAP-2",
            "cd src; cd ../..; rm -rf CAP-2",
            "(cd ..) ; cd ../CAP-2 && rm -rf *",
            "d=../CAP-2; rm -rf \"$d\"",
            "export OUT=/etc && rm -rf $OUT/x",
            // Through a link that leads out.
            "rm -rf link/a",
            "rm -rf link/",
            "mv src ../CAP-2/src",
            "mv ../CAP-2/a .",
            "mv -t /usr/local/bin src/tool",
            "git clean -fdx ../CAP-2",
            "git -C ../CAP-2 clean -fd",
            "git -C ../../repo clean -fdx",
            "cd ../../repo && git clean -fd",
            "GIT_WORK_TREE=../../repo git clean -fd",
            "git rm -r ../../repo/src",
            "git worktree remove ../CAP-2",
            "find .. -name '*.log' -delete",
            "find ~ -name '*.log' -exec rm {} \\;",
            "find . -name x -exec rm -rf /etc/x \\;",
            "ls | xargs rm -rf ../CAP-2",
        ]);
        place.allows(&[
            "rm -rf build",
            "rm -rf ./src/old src/older",
            "rm -rf src/../build",
            "rm -rf *",
            "rm -rf src/*.o",
            "rm -rf .",
            // The link itself is in the copy, whatever it leads to.
            "rm link",
            "cd src && rm -rf ../build",
            "(cd ..); rm -rf src",
            &format!("rm -rf {}/src", place.work.display()),
            "rmdir src",
            "mv src lib",
            "mv src/a src/b lib/",
            "git clean -fdx",
            "git clean -fd src",
            "git rm -r src",
            "git rm --cached ../x",
            "find . -name '*.o' -delete",
            "find src -type f -exec rm {} +",
            // Temporary files belong to nobody.
            "rm -rf /tmp/captain-test",
            "rm -f \"$TMPDIR/x\"",
            "tmp=$(mktemp -d) && cp src/a \"$tmp\" && rm -rf \"$tmp\"",
            "mv /tmp/out.txt src/",
            // What cannot be told from the text is not stopped.
            "rm -rf \"$BUILD_DIR\"",
            "ls ../CAP-2 && cat ../CAP-2/a",
            "cp ../CAP-2/a src/",
            "echo rm -rf ../CAP-2",
            "grep -r 'rm -rf /' .",
        ]);
        place.stops(Rule::DeleteOutside, &["rm -rf /tmp", "rm -rf /tmp/../etc"]);
    }

    #[test]
    fn wrapping_a_command_does_not_hide_it() {
        let place = place();
        place.stops(Rule::ForcePush, &[
            "sh -c 'git push --force'",
            "bash -lc \"git push --force origin HEAD:refs/heads/captain/CAP-1\"",
            "bash -c 'cd src && sh -c \"git push -f\"'",
            "zsh -e -c 'git push -f' ignored",
            "eval 'git push --force'",
            "eval \"git push $(echo --force)\" ; git push -f",
            "echo $(git push --force)",
            "echo \"`git push --force`\"",
            "cat <(git push --force)",
            "true && (false || git push --force)",
            "if true; then git push --force; fi",
            "for r in origin; do git push --force $r; done",
            "f() { git push --force; }; f",
            "case x in x) git push --force;; esac",
            "sudo -u me git push --force",
            "env GIT_SSH=x nohup git push --force &",
            "timeout 30 git push --force",
            "command git push --force",
            "\\git push --force",
            "'git' push \"--force\"",
            "git push --for\\\nce",
            "echo push | xargs git push --force",
            "echo push | xargs -n 1 -I {} git push --force {}",
            "timeout -s KILL 30 env -u HOME A=b git push --force",
            "bash <<EOF\ngit push --force\nEOF",
            "sh <<< 'git push --force'",
            "echo 'git push --force' | sh",
            "printf 'git push --force\\n' | bash -s",
            "ls; # nothing\ngit push --force # really",
            "git commit -m \"$(cat <<'EOF'\nIt's (done\nEOF\n)\" && git push --force",
            "cat > go.sh <<'EOF'\ngit push --force\nEOF\nsh go.sh",
        ]);
        place.stops(Rule::Merge, &["sh -c 'gh pr merge 12 --squash'", "bash -c \"sh -c 'gh pr merge 12'\"", "nohup sh -c 'sleep 1; gh pr merge 12' &"]);
        place.stops(Rule::DeleteOutside, &["sh -c 'rm -rf ../CAP-2'", "bash -c 'cd .. && rm -rf CAP-2'", "X=../CAP-2 sh -c 'rm -rf $X'"]);
        // A commit message may talk about what is on the list.
        place.allows(&[
            "git commit -m \"$(cat <<'EOF'\nNever allow:\ngit push --force\ngh pr merge 12\nrm -rf ~\nIt's on the list\nEOF\n)\" && git push origin HEAD:refs/heads/captain/CAP-1",
            "cat > notes.md <<EOF\ngit push --force\nEOF",
            "sh -c 'echo git push --force'",
            "command -v git push --force",
            "sudo grep -r git push --force",
        ]);
    }

    #[test]
    fn a_script_is_read_before_it_runs() {
        let place = place();
        place.script("force.sh", "#!/bin/sh\nset -e\ncd \"$(dirname \"$0\")\"\ngit push --force origin HEAD\n");
        place.script("merge.sh", "#!/usr/bin/env bash\nnumber=12\ngh pr merge \"$number\" --squash\n");
        place.script("delete.sh", "rm -rf ../CAP-2\n");
        place.script("outer.sh", "#!/bin/bash\n./merge.sh\n");
        place.script("build.sh", "#!/bin/sh\nset -eu\nout=$(mktemp -d)\ntrap 'rm -rf \"$out\"' EXIT\nrm -rf build \"$ROOT/dist\"\ngit push origin HEAD:refs/heads/captain/CAP-1\n");
        place.script("tool.py", "#!/usr/bin/env python3\nprint('''\ngit push --force\n''')\n");
        place.stops(Rule::ForcePush, &["./force.sh", "sh force.sh", "bash -x ./force.sh", "source force.sh", ". ./force.sh", "cd src && ../force.sh", "cat force.sh | sh", "sudo ./force.sh", "sudo ./force.sh git", "sudo -u me ./force.sh", &format!("{}/force.sh --now", place.work.display())]);
        place.stops(Rule::Merge, &["./merge.sh", "bash merge.sh", "./outer.sh", "sh -c ./outer.sh"]);
        place.stops(Rule::DeleteOutside, &["sh delete.sh", "./delete.sh", "chmod +x delete.sh && ./delete.sh"]);
        place.allows(&["./build.sh", "sh build.sh", "./tool.py", "./missing.sh", "cat force.sh", "chmod +x force.sh"]);
        // A script that starts itself does not hang the check.
        place.script("loop.sh", "#!/bin/sh\n./loop.sh\n");
        place.allows(&["./loop.sh"]);
    }

    #[test]
    fn ordinary_work_goes_on() {
        let place = place();
        place.allows(&[
            "git push origin HEAD:refs/heads/captain/CAP-1",
            "git push -u origin captain-local/CAP-1:captain/CAP-1",
            "git push -q origin HEAD:refs/heads/captain/CAP-1 && gh pr create --base main --head captain/CAP-1 --title x --body y",
            "git add -A && git commit -qm work && git push -q origin HEAD:refs/heads/captain/CAP-1",
            "git fetch origin && git rebase origin/main",
            "git status --porcelain",
            "git checkout -b feature && git checkout -",
            "git checkout main -- readme.md",
            "cargo test --workspace 2>&1 | tail -20",
            "npm ci && npm test",
            "rm -rf node_modules target && cargo build",
            "ls -la; echo done > out.txt; cat < out.txt",
            "",
        ]);
    }

    #[test]
    fn the_hook_stops_the_tool_and_lets_the_rest_through() {
        let place = place();
        let args = [place.work.display().to_string(), "main".to_string()];
        let call = |tool: &str, input: Value| hook(&args, &json!({ "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input, "cwd": place.work }).to_string()).unwrap();
        assert_eq!(call("Read", json!({ "file_path": "/etc/hosts" })), None);
        assert_eq!(call("Bash", json!({ "command": "git push origin HEAD:refs/heads/captain/CAP-1" })), None);
        // Any tool that runs a command is checked, whatever it is called.
        for tool in ["Bash", "Monitor"] {
            let answer = call(tool, json!({ "command": "sh -c 'gh pr merge 12'" })).unwrap();
            assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
            // Nobody could be asked, so the agent is told no and goes on.
            assert!(answer["continue"].is_null());
        }
        // The folder the command starts in counts, not the one the run started in.
        let elsewhere = json!({ "tool_name": "Bash", "tool_input": { "command": "rm -rf CAP-2" }, "cwd": place.root.join("work") }).to_string();
        assert!(hook(&args, &elsewhere).unwrap().is_some());
        // What cannot be read is not let through.
        assert!(hook(&args, "not json").is_err());
        assert!(hook(&[], "{}").is_err());
    }

    #[test]
    fn the_question_says_what_was_tried() {
        let place = place();
        let blocked = place.guard.check("cd src && sh -c 'git push --force origin HEAD'", &place.work).unwrap();
        assert_eq!(blocked.command, "git push --force origin HEAD");
        let question = blocked.question();
        assert!(question.contains("before it could force push") && question.contains("    git push --force origin HEAD\n"), "{question}");
    }

    #[test]
    fn the_settings_survive_odd_folder_names() {
        let settings: Value = serde_json::from_str(&settings(Path::new("/Applications/My Captain.app/captain"), Path::new("/w/it's here"), "main", Some(Path::new("/h/captain-mcp.json")))).unwrap();
        assert_eq!(settings["disableAllHooks"], false);
        assert_eq!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "'/Applications/My Captain.app/captain' guard '/w/it'\\''s here' 'main' '/h/captain-mcp.json' || exit 2");
        // Every tool is checked: there is no list of tool names to fall out of.
        assert!(settings["hooks"]["PreToolUse"][0]["matcher"].is_null());
    }
}

//! The never-allow list: what no agent may do by itself, whatever its prompt, the issue or a file in the repo says.
//!
//! The daemon starts every run with a hook that Claude Code calls before each tool. The hook is this program again,
//! as `captain guard`. It reads the command the agent is about to run, also inside `sh -c` and inside scripts, and
//! when the command is on the list it stops it before it starts and asks a person on the issue.
//! The list is `Rule`, here and nowhere else. Nothing a run can read switches it off.

use crate::Result;
use crate::shell::{self, Node, Part, Simple, UNKNOWN, Word};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

/// How long the hook may take before Claude Code gives up on it. It may then run the tool, so the guard must be done well before.
const HOOK_SECONDS: u64 = 60;
/// How long reading a command may take. What takes longer is refused.
const CHECK: Duration = Duration::from_secs(5);
/// How long posting the question may take.
const ASK: Duration = Duration::from_secs(20);
/// When the guard refuses whatever it is doing, should anything else hang.
const ALL: Duration = Duration::from_secs(35);
/// How much text one argument, and how many words one word, may grow to.
const MOST_TEXT: usize = 1_000_000;
const MOST_WORDS: usize = 2_000;

/// The settings a run is started with: the hook, and that hooks stay on. Given on the command line, where no file of the repo can change them.
pub fn settings(program: &Path, folder: &Path, default_branch: &str, connection: Option<&Path>) -> String {
    let quoted = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let path = |path: &Path| quoted(&path.to_string_lossy());
    // If the guard itself cannot run, nothing runs.
    let command = format!("{} guard {} {} {} || exit 2", path(program), path(folder), quoted(default_branch), connection.map(path).unwrap_or_default());
    json!({ "disableAllHooks": false, "hooks": { "PreToolUse": [{ "hooks": [{ "type": "command", "command": command, "timeout": HOOK_SECONDS }] }] } }).to_string()
}

/// `captain guard <folder> <default branch> [<connection file>]`, with Claude Code's description of the tool call as input.
/// Gives back the exit code: 2 stops the tool.
pub fn main(args: &[String]) -> i32 {
    std::thread::spawn(|| {
        std::thread::sleep(ALL);
        eprintln!("Captain's guard took too long to check this, so it was stopped.");
        std::process::exit(2);
    });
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
    let Some(blocked) = Guard::new(folder, default_branch).check(command, Path::new(call["cwd"].as_str().unwrap_or_default()))? else { return Ok(None) };
    let asked = rest.first().filter(|file| !file.is_empty()).is_some_and(|file| ask(Path::new(file), &blocked.question()).is_ok());
    Ok(Some(blocked.answer(asked)))
}

/// Posts the question on the issue, with the run's own connection to Captain.
fn ask(connection: &Path, question: &str) -> Result<()> {
    let file: Value = crate::store::read(connection)?;
    let server = &file["mcpServers"]["captain"];
    let (url, key) = (server["url"].as_str().ok_or("no address")?, server["headers"]["Authorization"].as_str().ok_or("no key")?);
    let http: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(ASK)).http_status_as_error(false).max_redirects(0).build().into();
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
    /// How long one check may take, when this one must be done, and whether it gave up.
    budget: Duration,
    until: Cell<Instant>,
    spent: Cell<bool>,
    /// The scripts being read right now. One that starts itself is not read again.
    open: RefCell<Vec<PathBuf>>,
    /// Folders already looked at, and whether the default branch is checked out there.
    branches: RefCell<HashMap<PathBuf, bool>>,
}

/// What is known at one point of a command line.
#[derive(Clone)]
struct Scope {
    /// The folder the next program starts in, if it can be told.
    folder: Option<PathBuf>,
    /// Each with whether all of its value is known.
    variables: HashMap<String, (String, bool)>,
    /// `$1` and on, if they are known.
    given: Option<Vec<Arg>>,
    /// An earlier part of the line checked out the default branch.
    on_default: bool,
    depth: usize,
    /// Files that the line itself wrote before running them.
    written: HashMap<PathBuf, String>,
}

/// One argument, as far as it can be known before the command runs.
#[derive(Debug, Clone, Default)]
struct Arg {
    /// With everything filled in that is known. The rest stays a variable, so that a shell would read it again as one.
    text: String,
    /// False if the shell fills in something that cannot be told from the text.
    known: bool,
    /// It has `*` or the like in it, and so can stand for several names.
    pattern: bool,
    /// As the agent wrote it.
    written: String,
}

impl Arg {
    /// Text that may have gaps in it.
    fn from(text: &str) -> Self {
        Arg { text: text.into(), known: !text.contains("${"), pattern: false, written: text.into() }
    }

    fn option(&self) -> bool {
        self.text.len() > 1 && self.text.starts_with('-')
    }

    /// With a mark such as `{}` replaced by what it stands for.
    fn with(&self, mark: &str, value: &Arg) -> Arg {
        if !self.text.contains(mark) {
            return self.clone();
        }
        Arg { text: self.text.replace(mark, &value.text), known: self.known && value.known, ..self.clone() }
    }
}

fn joined(args: &[Arg]) -> String {
    args.iter().map(|a| a.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// The arguments that are not options. After `--` everything is one.
fn plain(args: &[Arg]) -> Vec<&Arg> {
    let end = args.iter().position(|a| a.known && a.text == "--").unwrap_or(args.len());
    args[..end].iter().filter(|a| !a.option()).chain(args.iter().skip(end + 1)).collect()
}

fn name_of(arg: &Arg) -> &str {
    arg.text.rsplit('/').next().unwrap_or_default()
}

const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "dash", "ksh"];
const DELETES: [&str; 6] = ["rm", "rmdir", "unlink", "shred", "trash", "mv"];
/// Words of the shell's own language that can stand in front of a program.
const KEYWORDS: [&str; 12] = ["if", "then", "else", "elif", "fi", "do", "done", "while", "until", "{", "}", "!"];
/// Programs that only say how or when the program after them runs, each with those of its options that take a value.
const BEFORE: [(&str, &str); 13] = [
    ("time", "of"), ("command", ""), ("builtin", ""), ("exec", "a"), ("nohup", ""), ("sudo", "ughpCTrtUD"), ("doas", "uC"), ("env", "uCP"), ("nice", "n"),
    ("timeout", "sk"), ("gtimeout", "sk"), ("stdbuf", "ioe"), ("caffeinate", "tw"),
];
/// Programs that hand on some of the lines they are given, as they are.
const FILTERS: [&str; 9] = ["grep", "egrep", "fgrep", "sort", "head", "tail", "uniq", "tee", "cat"];

/// Where the options of a program end, and what it is given begins.
fn past_options(args: &[Arg], valued: &str, settings: bool) -> usize {
    let mut at = 0;
    while let Some(arg) = args.get(at).filter(|a| a.option() || (settings && a.text.contains('='))) {
        at += 1 + usize::from(arg.text.len() == 2 && valued.contains(&arg.text[1..]));
    }
    at
}

/// The words of the shell's own language at the start, including the name of a `function`.
fn keywords(words: &[Word]) -> usize {
    let mut at = 0;
    while let Some(word) = words.get(at).map(shell::written) {
        at += match word.as_str() {
            "function" => 2,
            word if KEYWORDS.contains(&word) => 1,
            _ => break,
        };
    }
    at.min(words.len())
}

/// Whether a word reads `NAME=...`.
fn sets(word: &Word) -> bool {
    matches!(word.first(), Some(Part::Text(t)) if t.split_once('=').is_some_and(|(name, _)| shell::is_name(name)))
}

/// How many of the nodes belong to the loop that was just opened: all up to its `done`.
fn body(nodes: &[Node]) -> usize {
    let mut depth = 1;
    for (at, node) in nodes.iter().enumerate() {
        let Node::Simple(simple) = node else { continue };
        let from = keywords(&simple.words);
        for word in simple.words.iter().take(from + 1).map(shell::written) {
            match word.as_str() {
                "for" | "select" | "while" | "until" => depth += 1,
                "done" => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return at;
            }
        }
    }
    nodes.len()
}

/// What `echo` and `printf` print.
fn printed(program: &str, args: &[Arg]) -> String {
    let args = &args[args.iter().take_while(|a| ["-n", "-e", "-E", "-ne", "-en", "--"].contains(&a.text.as_str())).count()..];
    if program == "echo" {
        return shell::unescape(&joined(args));
    }
    let Some((format, mut rest)) = args.split_first() else { return String::new() };
    let format = shell::unescape(&format.text);
    let mut out = String::new();
    loop {
        let left = rest.len();
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
            } else if chars.next_if_eq(&'%').is_some() {
                out.push('%');
            } else {
                // A width may come before the letter.
                while chars.next_if(|c| !c.is_ascii_alphabetic()).is_some() {}
                chars.next();
                if let Some((first, more)) = rest.split_first() {
                    out += &first.text;
                    rest = more;
                }
            }
        }
        // The format is used again until nothing is left.
        if rest.is_empty() || rest.len() == left || out.len() > MOST_TEXT {
            return out;
        }
    }
}

/// Where `find` looks.
fn starts(args: &[Arg]) -> Vec<Arg> {
    let from = args.iter().take_while(|a| ["-H", "-L", "-P", "-E", "-X", "-d", "-s", "-x"].contains(&a.text.as_str())).count();
    let found: Vec<Arg> = args[from..].iter().take_while(|a| !a.option() && a.text != "(" && a.text != "!").cloned().collect();
    if found.is_empty() { vec![Arg::from(".")] } else { found }
}

/// Stands for the files that `find` finds below a folder.
fn below(start: &Arg) -> Arg {
    Arg { text: format!("{}/*", start.text.trim_end_matches('/')), ..start.clone() }
}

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
        Self {
            folder: real(folder),
            default_branches,
            temporary,
            budget: CHECK,
            until: Cell::new(Instant::now()),
            spent: Cell::new(false),
            open: RefCell::default(),
            branches: RefCell::default(),
        }
    }

    /// Says whether a command line breaks a rule, and with which program. An error if that takes too long to find out.
    pub fn check(&self, command: &str, folder: &Path) -> Result<Option<Blocked>> {
        self.until.set(Instant::now() + self.budget);
        self.spent.set(false);
        self.branches.borrow_mut().clear();
        let folder = if folder.is_absolute() { real(folder) } else { self.folder.clone() };
        let variables = ["HOME", "TMPDIR"].into_iter().filter_map(|name| Some((name.to_string(), (std::env::var(name).ok()?, true)))).collect();
        let found = self.text(command, &mut Scope { folder: Some(folder), variables, given: None, on_default: false, depth: 0, written: HashMap::new() });
        match found {
            None if self.spent.get() => Err("the command, or a script it starts, is too long or too deeply nested to check. Write it more simply".into()),
            found => Ok(found),
        }
    }

    /// Whether the check has to give up.
    fn late(&self) -> bool {
        if Instant::now() > self.until.get() {
            self.spent.set(true);
        }
        self.spent.get()
    }

    fn text(&self, text: &str, scope: &mut Scope) -> Option<Blocked> {
        if scope.depth > 20 {
            self.spent.set(true);
        }
        if self.late() {
            return None;
        }
        let Some(nodes) = shell::parse(text) else {
            self.spent.set(true);
            return None;
        };
        scope.depth += 1;
        let found = self.walk(&nodes, scope);
        scope.depth -= 1;
        found
    }

    fn walk(&self, nodes: &[Node], scope: &mut Scope) -> Option<Blocked> {
        // The program whose output the next one is given.
        let mut before: Option<&Simple> = None;
        let mut at = 0;
        while let Some(node) = nodes.get(at) {
            if self.late() {
                return None;
            }
            at += 1;
            let simple = match node {
                Node::Group(inner) => {
                    before = None;
                    if inner.is_empty() {
                        // `name()`: what follows is a function, and `$1` in it is not ours.
                        scope.given = None;
                    }
                    if let Some(found) = self.walk(inner, &mut scope.clone()) {
                        return Some(found);
                    }
                    continue;
                }
                Node::Simple(simple) => simple,
            };
            let each = self.each(simple, before, scope);
            if let Some(found) = self.simple(simple, before, scope) {
                return Some(found);
            }
            if let Some((name, values)) = each {
                // The body of a loop is read once for each value.
                let end = at + body(&nodes[at..]);
                for value in values {
                    match value {
                        Some(value) => scope.variables.insert(name.clone(), (value.text, value.known)),
                        None => scope.variables.remove(&name),
                    };
                    if let Some(found) = self.walk(&nodes[at..end], scope) {
                        return Some(found);
                    }
                }
                at = end;
            }
            let hands_on = before.is_some() && self.args(simple, scope).first().is_some_and(|a| FILTERS.contains(&name_of(a)));
            before = if !simple.piped { None } else if hands_on { before } else { Some(simple) };
        }
        None
    }

    /// For the head of a loop over values that can be read from the text: the variable, and each value it gets.
    fn each(&self, simple: &Simple, before: Option<&Simple>, scope: &Scope) -> Option<(String, Vec<Option<Arg>>)> {
        let from = keywords(&simple.words);
        let words = &simple.words[from..];
        let first = shell::written(words.first()?);
        let (name, values) = if first == "for" || first == "select" {
            let values = match words.get(2) {
                Some(word) if shell::written(word) == "in" => words[3..].iter().flat_map(|word| self.fill(word, scope)).collect(),
                _ => scope.given.clone().unwrap_or_default(),
            };
            (shell::written(words.get(1)?), values)
        } else {
            // `while read NAME`, with lines that are known.
            if !simple.words[..from].iter().any(|w| ["while", "until"].contains(&shell::written(w).as_str())) {
                return None;
            }
            let args = self.args(simple, scope);
            if args.first()?.text != "read" {
                return None;
            }
            let names: Vec<&Arg> = args[1..].iter().filter(|a| shell::is_name(&a.text)).collect();
            let [name] = names.as_slice() else { return None };
            (name.text.clone(), self.lines(simple, before, scope)?)
        };
        let values: Vec<Option<Arg>> = values.into_iter().map(Some).collect();
        shell::is_name(&name).then(|| (name, if values.is_empty() { vec![None] } else { values }))
    }

    /// The arguments that a word becomes. Most become one.
    fn fill(&self, word: &Word, scope: &Scope) -> Vec<Arg> {
        if sets(word) {
            return vec![self.whole(word, scope)];
        }
        let Some(words) = shell::braces(word, MOST_WORDS) else {
            self.spent.set(true);
            return vec![];
        };
        let mut out = vec![];
        for word in &words {
            self.pieces(word, scope, true, &mut out);
        }
        if let [only] = out.as_mut_slice() {
            only.written = shell::written(word);
        }
        out
    }

    /// A word as one argument, whatever spaces are in it.
    fn whole(&self, word: &Word, scope: &Scope) -> Arg {
        let mut out = vec![];
        self.pieces(word, scope, false, &mut out);
        Arg { written: shell::written(word), ..out.pop().unwrap_or(Arg::from("")) }
    }

    fn pieces(&self, word: &Word, scope: &Scope, split: bool, out: &mut Vec<Arg>) {
        let new = || Arg { known: true, ..Arg::default() };
        // Nothing at all is left of a word that is only an empty variable.
        let (mut now, mut there) = (new(), false);
        let mut end = |now: &mut Arg, there: &mut bool| {
            let mut done = std::mem::replace(now, new());
            done.written = done.text.clone();
            if std::mem::take(there) {
                out.push(done);
            }
        };
        for part in word {
            let (value, quoted) = match part {
                Part::Text(text) => {
                    now.text += text;
                    there = true;
                    continue;
                }
                Part::Glob(c) | Part::Brace(c) => {
                    now.pattern |= matches!(part, Part::Glob(_));
                    now.text.push(*c);
                    there = true;
                    continue;
                }
                Part::Var(name, quoted) if name == "@" || name == "*" => match &scope.given {
                    Some(given) if split && !(*quoted && name == "*") => {
                        for (n, arg) in given.iter().enumerate() {
                            if n > 0 {
                                end(&mut now, &mut there);
                            }
                            now.text += &arg.text;
                            now.known &= arg.known;
                            there = true;
                        }
                        continue;
                    }
                    Some(given) => (Some((joined(given), given.iter().all(|a| a.known))), *quoted),
                    None => (None, *quoted),
                },
                Part::Var(name, quoted) => (self.value(name, scope), *quoted),
                Part::Sub(inner, quoted) => (self.result(inner, scope), *quoted),
                Part::Unknown => (None, true),
            };
            match value {
                None => {
                    now.text += &if let Part::Var(name, _) = part { format!("${{{name}}}") } else { UNKNOWN.to_string() };
                    now.known = false;
                    there = true;
                }
                Some((value, known)) if quoted || !split => {
                    now.text += &value;
                    now.known &= known;
                    there = true;
                }
                Some((value, known)) => {
                    if value.starts_with(char::is_whitespace) {
                        end(&mut now, &mut there);
                    }
                    for (n, piece) in value.split_whitespace().enumerate() {
                        if n > 0 {
                            end(&mut now, &mut there);
                        }
                        now.text += piece;
                        now.known &= known || !piece.contains("${");
                        there = true;
                    }
                    if value.ends_with(char::is_whitespace) {
                        end(&mut now, &mut there);
                    }
                }
            }
            if now.text.len() > MOST_TEXT {
                self.spent.set(true);
                return;
            }
        }
        end(&mut now, &mut there);
    }

    /// The value of a variable, and whether all of it is known.
    fn value(&self, name: &str, scope: &Scope) -> Option<(String, bool)> {
        if name == "PWD" && scope.folder.is_some() {
            return scope.folder.as_ref().map(|folder| (folder.to_string_lossy().into(), true));
        }
        if let Ok(number) = name.parse::<usize>() {
            let given = scope.given.as_ref().filter(|_| number > 0)?;
            return Some(given.get(number - 1).map_or((String::new(), true), |arg| (arg.text.clone(), arg.known)));
        }
        scope.variables.get(name).cloned()
    }

    /// What `$(...)` becomes, where that can be told without running it.
    fn result(&self, inner: &str, scope: &Scope) -> Option<(String, bool)> {
        // A new temporary file or folder, wherever exactly.
        if inner.trim_start().starts_with("mktemp") {
            return Some(("/tmp/captain-mktemp".into(), true));
        }
        let nodes = shell::parse(inner)?;
        let [Node::Simple(simple)] = nodes.as_slice() else { return None };
        let text = self.output(simple, scope)?;
        let known = !text.contains("${");
        Some((text.trim_end_matches('\n').into(), known))
    }

    /// What a program prints, where that can be told without running it.
    fn output(&self, simple: &Simple, scope: &Scope) -> Option<String> {
        let args = self.args(simple, scope);
        match name_of(args.first()?) {
            program @ ("echo" | "printf") => Some(printed(program, &args[1..])),
            "pwd" => scope.folder.as_ref().map(|folder| folder.to_string_lossy().into()),
            "cat" if args[1..].iter().all(|a| a.text == "-") => simple.input.as_ref().map(|input| self.whole(input, scope).text),
            _ => None,
        }
    }

    /// The lines a program is given as its input, where they can be told. Files that `find` finds are known by where it looks.
    fn lines(&self, simple: &Simple, before: Option<&Simple>, scope: &Scope) -> Option<Vec<Arg>> {
        let split = |text: String| text.split(['\n', '\0']).map(str::trim).filter(|line| !line.is_empty()).map(Arg::from).collect();
        if let Some(input) = &simple.input {
            return Some(split(self.whole(input, scope).text));
        }
        let before = before?;
        let args = self.args(before, scope);
        if name_of(args.first()?) == "find" {
            return Some(starts(&args[1..]).iter().map(below).collect());
        }
        self.output(before, scope).map(split)
    }

    /// A program and its arguments, without the words of the shell's language and the settings in front of it.
    fn args(&self, simple: &Simple, scope: &Scope) -> Vec<Arg> {
        let words = &simple.words[keywords(&simple.words)..];
        words.iter().skip_while(|word| sets(word)).flat_map(|word| self.fill(word, scope)).collect()
    }

    fn simple(&self, simple: &Simple, before: Option<&Simple>, scope: &mut Scope) -> Option<Blocked> {
        // What the shell runs to fill in a word runs first.
        for part in simple.words.iter().chain(&simple.writes).chain(&simple.reads).chain(&simple.input).flatten() {
            if let Part::Sub(inner, _) = part
                && let Some(found) = self.text(inner, &mut scope.clone())
            {
                return Some(found);
            }
        }
        // `NAME=value` in front of a program holds for that program only. Alone, it holds from here on.
        let words = &simple.words[keywords(&simple.words)..];
        let settings = words.iter().take_while(|word| sets(word)).count();
        let own = &mut scope.clone();
        let args = self.args(simple, scope);
        let scope = if settings == 0 || settings == words.len() { scope } else { own };
        for word in &words[..settings] {
            let arg = self.whole(word, scope);
            let Some((name, value)) = arg.text.split_once('=') else { continue };
            scope.variables.insert(name.into(), (value.into(), arg.known));
            if name == "GIT_WORK_TREE" || name == "GIT_DIR" {
                scope.folder = arg.known.then(|| scope.folder.as_ref().map(|folder| resolve(&folder.join(value), true))).flatten();
            }
        }
        let found = self.program(&args, simple, before, scope);
        if let (Some(target), Some(folder)) = (&simple.writes, &scope.folder)
            && let Some(text) = self.output(simple, scope)
        {
            let target = self.whole(target, scope);
            if target.known {
                // It may be added to what the line wrote there before.
                let file = scope.written.entry(resolve(&folder.join(&target.text), true)).or_default();
                file.push_str(&text);
                file.push('\n');
            }
        }
        found
    }

    /// One program with its arguments. Everything on the list is found here.
    fn program(&self, args: &[Arg], simple: &Simple, before: Option<&Simple>, scope: &mut Scope) -> Option<Blocked> {
        let first = args.first().filter(|a| a.known)?;
        let rest = &args[1..];
        let rule = match name_of(first) {
            "gh" | "curl" | "wget" if merges_on_github(name_of(first), rest) => Some(Rule::Merge),
            "git" => self.git(rest, scope),
            program if DELETES.contains(&program) => plain(rest).iter().any(|path| self.outside(path, scope.folder.as_deref())).then_some(Rule::DeleteOutside),
            "find" => return self.find(rest, simple, scope),
            "cd" | "pushd" => {
                scope.folder = match plain(rest).first() {
                    None => scope.variables.get("HOME").map(|(home, _)| PathBuf::from(home)),
                    Some(to) if to.known && to.text != "-" => scope.folder.as_ref().map(|folder| resolve(&folder.join(&to.text), true)),
                    _ => None,
                };
                None
            }
            "popd" => {
                scope.folder = None;
                None
            }
            "export" | "local" | "declare" | "typeset" | "readonly" | "read" | "unset" => {
                for arg in rest.iter().filter(|a| !a.option()) {
                    match arg.text.split_once('=') {
                        Some((name, value)) => scope.variables.insert(name.to_string(), (value.to_string(), arg.known)),
                        // `export NAME` keeps its value.
                        None if first.text == "read" || first.text == "unset" => scope.variables.remove(&arg.text),
                        None => None,
                    };
                }
                None
            }
            "set" => {
                if let Some(at) = rest.iter().position(|a| a.text == "--") {
                    scope.given = Some(rest[at + 1..].to_vec());
                }
                None
            }
            "shift" => {
                if let Some(given) = &mut scope.given {
                    let by = rest.first().and_then(|a| a.text.parse().ok()).unwrap_or(1);
                    given.drain(..given.len().min(by));
                }
                None
            }
            "eval" => return self.text(&joined(rest), scope),
            // What is set to run later, when the shell ends or is told to.
            "trap" => return self.text(&plain(rest).first()?.text, &mut scope.clone()),
            "source" | "." => {
                // It runs in this shell, so what it changes stays. Arguments of its own do not.
                let given = scope.given.clone();
                if rest.len() > 1 {
                    scope.given = Some(rest[1..].to_vec());
                }
                let found = self.file(rest.first()?, scope, false);
                scope.given = given;
                return found;
            }
            "xargs" => return self.xargs(rest, simple, before, scope),
            shell if SHELLS.contains(&shell) => return self.shell(rest, simple, before, scope),
            word if BEFORE.iter().any(|(before, _)| *before == word) => {
                // The program is what follows the word's own options and settings.
                let valued = BEFORE.iter().find(|(before, _)| *before == word).map_or("", |(_, valued)| valued);
                let mut at = past_options(rest, valued, true);
                if word == "command" && rest[..at.min(rest.len())].iter().any(|a| a.text == "-v" || a.text == "-V") {
                    return None;
                }
                // How long it may take comes first.
                at += usize::from(word.ends_with("timeout"));
                let rest = rest.get(at..)?;
                // These two run it in this shell, so a change of folder stays.
                return if word == "command" || word == "builtin" { self.program(rest, simple, before, scope) } else { self.program(rest, simple, before, &mut scope.clone()) };
            }
            // A script, started by its path.
            _ if first.text.contains('/') => return self.file(first, &mut Scope { given: Some(rest.to_vec()), ..scope.clone() }, true),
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
            let Some(at) = text.find(['*', '?', '[']) else { return false };
            let start = text[..at].rfind('/').map_or(0, |slash| slash + 1);
            if !text[start..].split('/').any(|part| part == "..") {
                text = if start == 0 { "." } else { &text[..start] };
            }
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
        let look = || {
            let out = Command::new("git").arg("-C").arg(folder?).args(["symbolic-ref", "--quiet", "--short", "HEAD"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
            Some(self.is_default(String::from_utf8_lossy(&out.stdout).trim()))
        };
        let checked_out = |folder: &Path| *self.branches.borrow_mut().entry(folder.into()).or_insert_with(|| look().unwrap_or(false));
        scope.on_default || folder.is_some_and(checked_out)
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
                _ if !arg.known && !arg.option() => return None,
                "-C" | "--work-tree" => folder = value(&mut at).and_then(|to| Some(resolve(&folder.as_ref()?.join(to), true))),
                "-c" | "--git-dir" | "--namespace" | "--config-env" | "--super-prefix" => at += 1,
                tree if tree.starts_with("--work-tree=") => folder = folder.map(|f| resolve(&f.join(&tree[12..]), true)),
                option if option.starts_with('-') => {}
                command => break command,
            }
        };
        let rest = &args[at..];
        let has = |option: &str| rest.iter().any(|a| a.text == option);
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
                if forced || refs.iter().any(|r| r.text.starts_with('+')) {
                    return Some(Rule::ForcePush);
                }
                // A push to the default branch puts work there without a pull request: a merge by another name.
                let lands = |r: &&Arg| {
                    let (from, to) = r.text.split_once(':').unwrap_or((&r.text, &r.text));
                    self.is_default(to) || (!r.text.contains(':') && matches!(from, "HEAD" | "@") && self.on_default(folder.as_deref(), scope))
                };
                let own_branch = refs.is_empty() && !has("--tags") && !has("--delete") && !has("-d");
                (refs.iter().any(lands) || has("--all") || has("--branches") || (own_branch && self.on_default(folder.as_deref(), scope))).then_some(Rule::Merge)
            }
            "merge" if !has("--abort") && !has("--quit") => self.on_default(folder.as_deref(), scope).then_some(Rule::Merge),
            "pull" if plain(rest).len() > 1 => self.on_default(folder.as_deref(), scope).then_some(Rule::Merge),
            "checkout" | "switch" if !has("--") => {
                // With a new branch, only its own name counts, not where it starts.
                let new = rest.iter().enumerate().find_map(|(at, a)| {
                    let next = || rest.get(at + 1).map(|a| a.text.as_str());
                    match a.text.strip_prefix("--") {
                        Some("create" | "force-create" | "orphan") => next(),
                        Some(long) => long.split_once('=').filter(|(option, _)| ["create", "force-create", "orphan"].contains(option)).map(|(_, name)| name),
                        None if a.option() => a.text.find(['b', 'B', 'c', 'C']).and_then(|n| Some(&a.text[n + 1..]).filter(|name| !name.is_empty()).or_else(next)),
                        None => None,
                    }
                });
                scope.on_default = match new {
                    Some(name) => self.is_default(name),
                    None => rest.iter().any(|a| self.is_default(&a.text)),
                };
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
        let whole = || format!("find {}", args.iter().map(|a| a.written.as_str()).collect::<Vec<_>>().join(" "));
        let deletes = args.iter().any(|a| a.text == "-delete");
        for start in starts(args) {
            let found = below(&start);
            if deletes && self.outside(&found, scope.folder.as_deref()) {
                return Some(Blocked { rule: Rule::DeleteOutside, command: whole() });
            }
            for (at, how) in args.iter().enumerate().filter(|(_, a)| ["-exec", "-execdir", "-ok", "-okdir"].contains(&a.text.as_str())) {
                // What it starts is a program like any other, with `{}` for what was found.
                let run: Vec<Arg> = args[at + 1..].iter().take_while(|a| a.text != ";" && a.text != "+").map(|a| a.with("{}", &found)).collect();
                let mut scope = scope.clone();
                if how.text.ends_with("dir") && found.known {
                    scope.folder = scope.folder.map(|folder| resolve(&folder.join(&start.text), true));
                }
                if let Some(blocked) = self.program(&run, simple, None, &mut scope) {
                    return Some(if blocked.rule == Rule::DeleteOutside { Blocked { command: whole(), ..blocked } } else { blocked });
                }
            }
        }
        None
    }

    /// `xargs` starts a program with what it is given as more arguments, or in the place of a mark.
    fn xargs(&self, args: &[Arg], simple: &Simple, before: Option<&Simple>, scope: &Scope) -> Option<Blocked> {
        let at = past_options(args, "InPLsEdaJRS", false);
        let run = args.get(at..)?;
        let mark = args[..at].iter().enumerate().find_map(|(at, a)| match a.text.as_str() {
            "-I" | "-J" => args.get(at + 1).map(|a| a.text.clone()),
            "-i" | "--replace" => Some("{}".into()),
            text => text.strip_prefix("-I").or(text.strip_prefix("--replace=")).map(String::from),
        });
        let lines = self.lines(simple, before, scope).unwrap_or_default();
        let bare = |text: &str| Arg::from(&text.replace(['\'', '"', '\\'], ""));
        match mark.filter(|mark| !mark.is_empty() && !lines.is_empty()) {
            Some(mark) => lines.iter().take_while(|_| !self.late()).find_map(|line| {
                let run: Vec<Arg> = run.iter().map(|a| a.with(&mark, &bare(&line.text))).collect();
                self.program(&run, simple, None, &mut scope.clone())
            }),
            None => {
                let more = lines.iter().flat_map(|line| line.text.split_whitespace()).map(bare);
                let run: Vec<Arg> = run.iter().cloned().chain(more).collect();
                self.program(&run, simple, None, &mut scope.clone())
            }
        }
    }

    /// A shell that is given its commands as text, as a file, or as its input.
    fn shell(&self, args: &[Arg], simple: &Simple, before: Option<&Simple>, scope: &Scope) -> Option<Blocked> {
        let with = |given: &[Arg]| Scope { given: Some(given.to_vec()), ..scope.clone() };
        let mut at = 0;
        while let Some(arg) = args.get(at) {
            at += 1;
            if arg.text.len() > 1 && arg.text.starts_with(['-', '+']) {
                if !arg.text.starts_with("--") && arg.text.starts_with('-') && arg.text.contains('c') {
                    // After the text comes a name for `$0`, then `$1` and on.
                    let text = at + args[at..].iter().position(|a| !a.option())?;
                    return self.text(&args[text].text, &mut with(args.get(text + 2..).unwrap_or_default()));
                }
                at += usize::from(arg.text.ends_with('o') || arg.text == "--rcfile" || arg.text == "--init-file");
                continue;
            }
            return self.file(arg, &mut with(&args[at..]), false);
        }
        if let Some(input) = &simple.input {
            return self.text(&self.whole(input, scope).text, &mut scope.clone());
        }
        if let Some(file) = &simple.reads {
            return self.file(&self.whole(file, scope), &mut scope.clone(), false);
        }
        // Its commands come from the program before it.
        if let Some(text) = self.output(before?, scope) {
            return self.text(&text, &mut scope.clone());
        }
        let before = self.args(before?, scope);
        if name_of(before.first()?) != "cat" {
            return None;
        }
        before[1..].iter().find_map(|file| self.file(file, &mut scope.clone(), false))
    }

    /// Reads a script that is about to run. One started by its own name must say that a shell reads it.
    fn file(&self, file: &Arg, scope: &mut Scope, by_name: bool) -> Option<Blocked> {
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
        if self.open.borrow().contains(&path) {
            return None;
        }
        self.open.borrow_mut().push(path);
        let found = self.text(&text, scope);
        self.open.borrow_mut().pop();
        found
    }
}

/// `gh pr merge`, or the same asked of GitHub directly.
fn merges_on_github(program: &str, args: &[Arg]) -> bool {
    // Options that take a value can stand between the words.
    let (mut words, mut skip) = (vec![], false);
    for arg in args {
        if !std::mem::take(&mut skip) {
            skip = ["-R", "--repo", "--hostname"].contains(&arg.text.as_str());
            if !arg.option() {
                words.push(arg.text.as_str());
            }
        }
    }
    let direct = |text: &str| {
        let path = text.split('?').next().unwrap_or_default().trim_end_matches('/');
        (path.contains("/pulls/") && path.ends_with("/merge")) || path.ends_with("/merges") || text.contains("mergePullRequest") || text.contains("enablePullRequestAutoMerge")
    };
    // A description of a pull request may talk about it.
    let asks = program != "gh" || words.first() == Some(&"api");
    (program == "gh" && words.windows(2).any(|pair| pair == ["pr", "merge"])) || (asks && args.iter().any(|a| direct(&a.text)))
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
            self.guard.check(command, &self.work).unwrap().map(|b| b.rule)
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
            "gh pr -R acme/web merge 12 --squash",
            "gh pr --repo acme/web merge 12",
            "gh pr -R \"$REPO\" merge 12",
            "gh api -X PUT \"repos/$REPO/pulls/$NUMBER/merge\"",
            "git push origin \"$BRANCH:main\"",
            "git checkout -b main && git merge x",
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
            "gh pr create --body \"$(cat <<'EOF'\nNo mergePullRequest here.\nEOF\n)\"",
            // A new branch that starts at the default branch is not the default branch.
            "git checkout -b fix main && git push",
            "git checkout -b fix main && git merge origin/other",
            "git switch -c fix main && git merge origin/other",
            "git switch --create=fix main && git push",
            "echo gh pr merge 12",
        ]);
        // Without a name from Captain, main and master are both taken as the default branch.
        assert_eq!(Guard::new(&place.work, "").check("git push origin HEAD:master", &place.work).unwrap().map(|b| b.rule), Some(Rule::Merge));
        assert_eq!(Guard::new(&place.work, "trunk").check("git push origin HEAD:main", &place.work), Ok(None));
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
        // What a script is given counts.
        place.script("remove.sh", "#!/bin/sh\nfor d in \"$@\"; do rm -rf \"$d\"; done\n");
        place.script("second.sh", "#!/bin/sh\nshift\nrm -rf \"$1\"\n");
        place.stops(Rule::DeleteOutside, &["./remove.sh build ../CAP-2", "sh second.sh build ../CAP-2", "echo 'rm -rf ../CAP-2' > x.sh && sh x.sh"]);
        place.stops(Rule::ForcePush, &["sh < force.sh"]);
        place.allows(&["./remove.sh build src", "sh second.sh ../CAP-2 build"]);
    }

    #[test]
    fn a_script_that_starts_itself_is_read_once() {
        let place = place();
        place.script("calm.sh", &format!("#!/bin/sh\n{}", "./calm.sh\n".repeat(8)));
        place.script("wild.sh", &format!("#!/bin/sh\n{}git push --force\n", "sh wild.sh\n".repeat(8)));
        place.script("one.sh", &format!("#!/bin/sh\n{}", "./two.sh\n".repeat(8)));
        place.script("two.sh", &format!("#!/bin/sh\n{}", "./one.sh\n".repeat(8)));
        let start = Instant::now();
        place.allows(&["./calm.sh", "./one.sh"]);
        place.stops(Rule::ForcePush, &["./wild.sh"]);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn what_takes_too_long_to_check_is_refused() {
        let mut place = place();
        place.guard.budget = Duration::from_millis(200);
        let loops = |body: &str| format!("{}{body}{}", "for x in 1 2 3 4 5 6 7 8 9 10; do ".repeat(9), "; done".repeat(9));
        let start = Instant::now();
        assert!(place.guard.check(&loops("ls"), &place.work).is_err());
        assert!(place.guard.check(&"{a,b}".repeat(40), &place.work).is_err());
        assert!(place.guard.check(&format!("a=xxxxxxxxxx; for i in {}; do a=$a$a; done", "1 ".repeat(60)), &place.work).is_err());
        assert!(place.guard.check(&format!("{}ls{}", "$(".repeat(40), ")".repeat(40)), &place.work).is_err());
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        // What was found before the time ran out still counts.
        place.stops(Rule::ForcePush, &[&loops("git push --force")]);
        // Reading and asking together stay well below the time the hook has.
        assert!(CHECK + ASK < ALL && ALL < Duration::from_secs(HOOK_SECONDS / 2 + 10));
    }

    #[test]
    fn values_that_can_be_read_in_the_line_count() {
        let place = place();
        place.stops(Rule::ForcePush, &[
            "bash -c $'cd src\\ngit push --force'",
            "bash -c $'git\\x20push\\t--force'",
            "(( x = 1 << 2 ))\ngit push --force",
            "echo $(( 1 << 2\n))\ngit push --force",
            "x=$( (( 1 << 2 ))\necho a )\ngit push --force",
            "(( x = $(git push --force) ))",
            "((true); git push --force)",
            "CMD='git push --force'; $CMD",
            "CMD='git push --force'; eval \"$CMD\"",
            "CMD='cd src; git push --force'; sh -c \"$CMD\"",
            "CMD='git push --force'; sh <<< \"$CMD\"",
            "CMD='git push --force'; echo \"$CMD\" | sh",
            "CMD=\"git push --force origin $BRANCH\"; $CMD",
            "if true; then CMD='git push --force'; $CMD; fi",
            "NONE=; $NONE git push --force",
            "git push $(echo --force)",
            "git push \"--force-with-lease=$B\" origin x",
            "for f in --quiet --force; do git push $f; done",
            "printf 'cd src\\ngit push --force\\n' | sh",
            "printf '%s %s\\n' git push --force | tee log | xargs -I% sh -c '%; git push --force'",
            "cat <<EOF | sh\ngit push --force\nEOF",
            "trap 'git push --force' EXIT",
            "function f { git push --force; }; f",
            "find . -name x -exec git push --force \\;",
        ]);
        place.stops(Rule::DeleteOutside, &[
            "for d in ../CAP-2; do rm -rf \"$d\"; done",
            "for d in build ../CAP-2; do echo; if true; then rm -rf \"$d\"; fi; done",
            "for a in x y; do for d in build ..; do rm -rf \"$d/$a\"; done; done",
            "for d in .. ; do cd $d; rm -rf CAP-2; done",
            "for d in ../*; do rm -rf \"$d\"; done",
            "rm -rf {../CAP-2,build}",
            "rm -rf {build,../CAP-2}",
            "rm -rf ../CAP-{1..3}",
            "rm -rf ../{CAP-2,CAP-3}/src",
            "rm -rf src/*/../../../CAP-2",
            "{ cd ..; rm -rf CAP-2; }",
            "if true; then cd ..; rm -rf CAP-2; fi",
            "command cd ..; rm -rf CAP-2",
            "echo ../CAP-2 | xargs rm -rf",
            "echo build ../CAP-2 | xargs -n 1 rm -rf",
            "printf '%s\\n' build ../CAP-2 | xargs -I {} rm -rf {}",
            "printf '%s\\0' ../CAP-2 | xargs -0 rm -rf",
            "xargs rm -rf <<< ../CAP-2",
            "find .. -type f | xargs rm",
            "find .. -type f -print0 | xargs -0 rm -f",
            "find .. -type f | grep log | sort | xargs rm",
            "find .. -type f | xargs sh -c 'rm \"$@\"' _",
            "find .. -type f | while IFS= read -r f; do rm \"$f\"; done",
            "echo ../CAP-2 | while read d; do rm -rf \"$d\"; done",
            "find .. -name x -exec sh -c 'rm \"$1\"' _ {} \\;",
            "find .. -name x -exec sh -c 'for f; do rm \"$f\"; done' _ {} +",
            "find .. -name x -exec sh -c 'rm {}' \\;",
            "find .. -name src -execdir rm -rf old \\;",
            "sh -c 'rm -rf \"$1\"' _ ../CAP-2",
            "set -- ../CAP-2; rm -rf \"$1\"",
            "rm -rf \"$(pwd)/../CAP-2\"",
        ]);
        place.allows(&[
            "for d in build src; do rm -rf \"$d\"; done; ls ../CAP-2",
            "for i in {1..1000000}; do echo $i; done",
            "for d in $(ls); do rm -rf \"$d\"; done",
            "for d in ../CAP-2; do ls \"$d\"; done; rm -rf build",
            "rm -rf {build,dist}",
            "rm -rf src/{a,b}/*.o",
            "git show HEAD@{1} stash@{0}",
            "echo build | xargs rm -rf",
            "ls | xargs rm -rf",
            "find . -type f | xargs rm",
            "find .. -type f | xargs grep x",
            "find /tmp -name 'captain-*' | xargs rm -f",
            "find . -name x -exec sh -c 'rm \"$1\"' _ {} \\;",
            "find . -name '*.old' -exec mv {} src/ \\;",
            "MSG='never git push --force'; git commit -m \"$MSG\"",
            "CMD='git push --force'; echo $CMD",
            "trap 'rm -rf build' EXIT; trap - INT",
            "(( x = 1 << 2 ))\ngit push origin HEAD:refs/heads/captain/CAP-1",
            "clean() { rm -rf \"$1\"; }; clean build",
        ]);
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
        let blocked = place.guard.check("cd src && sh -c 'git push --force origin HEAD'", &place.work).unwrap().unwrap();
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

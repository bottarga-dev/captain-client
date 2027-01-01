//! Runs an agent program that has no output a program can read. It gets a terminal of its own, and Captain
//! reads the screen it draws there to tell whether it waits for input, works, or cannot go on.
//!
//! Claude Code reports each step as a line of JSON, and `claude.rs` reads those. Other agent programs only
//! draw a screen for a person. What such a screen means is described by the words in `store::Agent`.

use crate::claude::{Ended, Job, Stopper};
use crate::store::Agent;
use crate::Result;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::json;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const ROWS: u16 = 50;
const COLUMNS: u16 = 160;
const MAX_LOG: usize = 20_000_000;
/// How long a program may take to show that it waits for its first input.
const START: Duration = Duration::from_secs(90);
/// After the prompt is in, a program that never showed it was working gets this long before a still screen counts.
const SETTLE: Duration = Duration::from_secs(20);

/// What one look at the screen says.
#[derive(Debug, PartialEq)]
enum Seen {
    Waiting,
    Working,
    Limit,
    SignIn(String),
    Asks(String),
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether this row of the screen shows the words as the program's own. A program shows the prompt back, so
/// words that stand in the row beside the same neighbour as in the prompt are the prompt's, and an issue
/// that talks about limits or signing in is not taken for the program saying so. `prompt` is squeezed.
fn says(row: &str, words: &str, prompt: &str) -> bool {
    let row = squeezed(row);
    if words.is_empty() {
        return false;
    }
    row.match_indices(words).any(|(at, _)| {
        // The whole words around the match, and one neighbour on each side.
        let start = row[..at].rfind(' ').map_or(0, |i| i + 1);
        let end = row[at + words.len()..].find(' ').map_or(row.len(), |i| at + words.len() + i);
        let before = row[..start].trim_end().rsplit(' ').next().filter(|w| !w.is_empty());
        let after = row[end..].trim_start().split(' ').next().filter(|w| !w.is_empty());
        let with_before = before.map(|w| format!("{w} {}", &row[start..end]));
        let with_after = after.map(|w| format!("{} {w}", &row[start..end]));
        match (with_before, with_after) {
            (None, None) => !prompt.contains(words),
            (b, a) => !b.into_iter().chain(a).any(|piece| prompt.contains(&piece)),
        }
    })
}

fn look(agent: &Agent, screen: &str, prompt: &str, still: Duration) -> Seen {
    let prompt = squeezed(prompt);
    let find = |words: &[String]| screen.lines().find(|row| words.iter().any(|w| says(row, w, &prompt))).map(|row| row.trim().chars().take(200).collect::<String>());
    if find(&agent.limit).is_some() {
        return Seen::Limit;
    }
    if let Some(row) = find(&agent.sign_in) {
        return Seen::SignIn(row);
    }
    if let Some(row) = find(&agent.asks) {
        return Seen::Asks(row);
    }
    let quiet = Duration::from_secs(if agent.quiet == 0 { 5 } else { agent.quiet });
    let ready = agent.ready.iter().all(String::is_empty) || find(&agent.ready).is_some();
    if ready && find(&agent.busy).is_none() && still >= quiet { Seen::Waiting } else { Seen::Working }
}

/// Puts the prompt, the address of Captain's tools, the file that names them and the run's folders into one
/// argument. The prompt goes in last, so that such words in an issue stay as they are.
fn fill(text: &str, prompt: &str, url: &str, mcp_config: &str, folders: &[(&str, String)]) -> String {
    let mut text = text.replace("{url}", url).replace("{mcp_config}", mcp_config);
    for (name, folder) in folders {
        text = text.replace(name, folder);
    }
    text.replace("{prompt}", prompt)
}

/// What a terminal answers when a program asks where the cursor is or what kind of terminal it is. Programs
/// that draw a whole screen ask this at their start and wait for the answer.
fn answers(bytes: &[u8], cursor: (u16, u16)) -> Vec<u8> {
    let has = |what: &[u8]| bytes.windows(what.len()).any(|w| w == what);
    let mut out = Vec::new();
    if has(b"\x1b[6n") {
        out.extend(format!("\x1b[{};{}R", cursor.0 + 1, cursor.1 + 1).into_bytes());
    }
    if has(b"\x1b[c") || has(b"\x1b[0c") {
        out.extend(b"\x1b[?1;2c");
    }
    out
}

/// Runs one turn in a terminal and waits until the screen shows that it is over.
pub fn run(job: &Job, agent: &Agent, stopper: &Stopper, mut progress: impl FnMut(String)) -> Result<Ended> {
    let name = if agent.name.is_empty() { agent.program.as_str() } else { agent.name.as_str() };
    let url = format!("{}/mcp{}", job.url, if job.tools.is_empty() { String::new() } else { format!("?as={}", job.tools) });
    let connection = job.run_folder.join("captain-mcp.json");
    crate::store::write(&connection, &json!({ "mcpServers": { "captain": { "type": "http", "url": url, "headers": { "Authorization": format!("Bearer {}", job.credential) } } } }))?;
    let template = if job.resume && !agent.resume.is_empty() { &agent.resume } else { &agent.args };
    // A program that takes its prompt as an argument has it from the start. Any other gets it typed in.
    let typed = !template.iter().chain(agent.env.values()).any(|a| a.contains("{prompt}"));
    // A copy is a git worktree: git writes its commits outside it, in the folder of the repo it was made from,
    // and keeps the copy's own state in one more folder there. A program that fences itself in cannot commit
    // until it is told these, so they can be named in its arguments.
    let git = |what: &str| {
        let asked = std::process::Command::new("git").arg("-C").arg(job.folder).args(["rev-parse", "--path-format=absolute", what]).output();
        asked.ok().filter(|o| o.status.success()).map_or_else(|| job.folder.to_string_lossy().into_owned(), |o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let folders = [("{folder}", job.folder.to_string_lossy().into_owned()), ("{git_copy}", git("--absolute-git-dir")), ("{git}", git("--git-common-dir"))];
    let fill = |text: &String| fill(text, job.prompt, &url, &connection.to_string_lossy(), &folders);

    let pair = native_pty_system().openpty(PtySize { rows: ROWS, cols: COLUMNS, pixel_width: 0, pixel_height: 0 }).map_err(|e| format!("No terminal for {name}: {e}"))?;
    let mut command = CommandBuilder::new(&agent.program);
    command.args(template.iter().map(fill));
    command.cwd(job.folder);
    command.env("TERM", "xterm-256color");
    command.env("CAPTAIN_TOKEN", job.credential);
    command.env("CAPTAIN_MCP_URL", &url);
    for (key, value) in &agent.env {
        command.env(key, fill(value));
    }
    // After the program's own settings, so that a `PATH` set there does not put the real gh in front.
    if let Some(first) = job.first_on_path {
        command.env("PATH", crate::hooks::path(first, agent.env.get("PATH").map(|own| fill(own).into())));
    }
    // Set when Captain itself was started from inside Claude Code.
    command.env_remove("CLAUDECODE");
    let mut child = pair.slave.spawn_command(command).map_err(|e| format!("{name} did not start: {e}"))?;
    drop(pair.slave);
    // The program leads the session of its terminal, so its number is also its group's, as for Claude Code.
    let group = child.process_id().unwrap_or(0);
    let program_name = std::path::Path::new(&agent.program).file_name().map_or_else(|| agent.program.clone(), |n| n.to_string_lossy().into_owned());
    let _ = std::fs::write(job.run_folder.join("pid"), format!("{group} {program_name}"));

    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let (send, chunks) = std::sync::mpsc::sync_channel::<Vec<u8>>(100);
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buffer) {
            if n == 0 || send.send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut log = std::fs::File::options().create(true).append(true).open(job.run_folder.join("screen.log")).map_err(|e| e.to_string())?;
    let mut parser = vt100::Parser::new(std::num::NonZero::new(ROWS).expect("rows"), std::num::NonZero::new(COLUMNS).expect("columns"), 0);
    let (started, mut logged) = (Instant::now(), 0);
    let (mut changed, mut shown) = (Instant::now(), String::new());
    // When the prompt went in, and whether the program has been seen working since.
    let (mut told, mut worked) = ((!typed).then(Instant::now), false);
    let mut said = "";
    let ended = loop {
        match chunks.recv_timeout(Duration::from_millis(200)) {
            Ok(bytes) => {
                if logged < MAX_LOG {
                    logged += bytes.len();
                    let _ = log.write_all(&bytes);
                }
                parser.process(&bytes);
                let reply = answers(&bytes, parser.screen().cursor_position());
                if !reply.is_empty() {
                    let _ = writer.write_all(&reply).and_then(|_| writer.flush());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break None,
            Err(_) if child.try_wait().is_ok_and(|s| s.is_some()) => break None,
            Err(_) => {}
        }
        if stopper.asked() {
            break Some(Ended::Stopped);
        }
        if started.elapsed() > job.limit {
            break Some(Ended::TimedOut);
        }
        let screen = parser.screen().contents();
        if screen != shown {
            shown = screen;
            changed = Instant::now();
        }
        let seen = look(agent, &shown, job.prompt, changed.elapsed());
        let doing = match (&seen, told) {
            (Seen::Limit, _) => break Some(Ended::Limit { until: None }),
            (Seen::SignIn(row), _) => break Some(Ended::Account(format!("{name} says: {row}"))),
            (Seen::Asks(row), _) => break Some(Ended::Failed(format!("{name} asked for a permission that nobody could give: {row}"))),
            (Seen::Waiting, None) => {
                // Pasted as one piece, so that a line break in the prompt does not send it early.
                let _ = writer.write_all(format!("\x1b[200~{}\x1b[201~", job.prompt).as_bytes()).and_then(|_| writer.flush());
                std::thread::sleep(Duration::from_millis(300));
                let _ = writer.write_all(b"\r").and_then(|_| writer.flush());
                (told, changed) = (Some(Instant::now()), Instant::now());
                "Working"
            }
            (Seen::Working, None) if started.elapsed() > START => break Some(Ended::Failed(format!("{name} did not get ready for its task"))),
            (Seen::Working, None) => "Starting",
            (Seen::Working, Some(_)) => {
                worked = true;
                "Working"
            }
            // The screen is still and shows no work: the turn is over. Whether the issue is done is Captain's to say.
            (Seen::Waiting, Some(since)) if worked || since.elapsed() > SETTLE => break Some(Ended::Finished(String::new())),
            (Seen::Waiting, Some(_)) => "Working",
        };
        if doing != said {
            said = doing;
            // Never what is on the screen, which stays on this computer.
            progress(doing.into());
        }
    };
    // A turn that is over leaves the program waiting for more, so it is always told to go.
    let clean = end(child.as_mut(), group, ended.is_some());
    let _ = std::fs::remove_file(&connection);
    let _ = std::fs::remove_file(job.run_folder.join("pid"));
    Ok(match ended {
        Some(ended) => ended,
        None if clean && told.is_some() => Ended::Finished(String::new()),
        None => {
            let last = shown.lines().rev().map(str::trim).find(|row| !row.is_empty()).unwrap_or_default().chars().take(300).collect::<String>();
            Ended::Failed(if last.is_empty() { format!("{name} stopped without saying why") } else { format!("{name} stopped: {last}") })
        }
    })
}

/// Waits for the program and everything it started. Asks first and insists after ten seconds.
fn end(child: &mut (dyn portable_pty::Child + Send + Sync), group: u32, hurry: bool) -> bool {
    if hurry {
        signal(group, false, child);
    }
    let patience = Instant::now();
    let mut status = None;
    while status.is_none() && patience.elapsed() < Duration::from_secs(10) {
        status = child.try_wait().ok().flatten();
        std::thread::sleep(Duration::from_millis(50));
    }
    signal(group, true, child);
    status.or_else(|| child.wait().ok()).is_some_and(|s| s.success())
}

#[cfg(unix)]
fn signal(group: u32, force: bool, _: &mut (dyn portable_pty::Child + Send + Sync)) {
    if group > 1 {
        // SAFETY: a plain system call. It fails harmlessly when the group is already gone.
        unsafe { libc::kill(-(group as i32), if force { libc::SIGKILL } else { libc::SIGTERM }) };
    }
}

#[cfg(not(unix))]
fn signal(_: u32, _: bool, child: &mut (dyn portable_pty::Child + Send + Sync)) {
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> Agent {
        Agent { ready: vec!["Ask anything".into()], busy: vec!["esc to interrupt".into()], limit: vec!["usage limit".into()], sign_in: vec!["Sign in to continue".into()], asks: vec!["Allow command?".into()], ..Agent::default() }
    }

    #[test]
    fn a_screen_says_whether_the_program_waits_or_works() {
        let (a, long, short) = (agent(), Duration::from_secs(6), Duration::from_secs(1));
        assert_eq!(look(&a, "Welcome\n> Ask anything", "p", long), Seen::Waiting);
        // A screen that still moves is not waiting, and neither is one that shows work.
        assert_eq!(look(&a, "Welcome\n> Ask anything", "p", short), Seen::Working);
        assert_eq!(look(&a, "Thinking (esc to interrupt)\n> Ask anything", "p", long), Seen::Working);
        assert_eq!(look(&a, "Welcome", "p", long), Seen::Working);
        assert_eq!(look(&a, "You've hit your usage limit.", "p", short), Seen::Limit);
        assert_eq!(look(&a, "  Sign in to continue  ", "p", short), Seen::SignIn("Sign in to continue".into()));
        assert_eq!(look(&a, "Allow command? rm -rf x", "p", short), Seen::Asks("Allow command? rm -rf x".into()));
        // With no words for waiting, a still screen is enough. The wait can be set.
        let plain = Agent { quiet: 2, ..Agent::default() };
        assert_eq!(look(&plain, "anything", "p", Duration::from_secs(2)), Seen::Waiting);
        assert_eq!(look(&plain, "anything", "p", short), Seen::Working);
    }

    #[test]
    fn an_issue_that_talks_about_limits_is_not_the_program_saying_so() {
        let a = agent();
        let prompt = "Title: Show a banner\n\nWhen the usage limit is near, tell the person.\nSign in to continue should be a link.";
        // The program shows the prompt back, in a box of its own and wrapped to its width.
        let screen = "│ When the usage limit is near, tell the    │\n│ Sign in to continue should be a link. │\n> Ask anything";
        assert_eq!(look(&a, screen, prompt, Duration::from_secs(6)), Seen::Waiting);
        // The same words from the program itself still count.
        assert_eq!(look(&a, &format!("{screen}\nYou have reached your usage limit"), prompt, Duration::from_secs(6)), Seen::Limit);
    }

    #[test]
    fn a_program_gets_its_task_and_its_questions_answered() {
        let folders = [("{folder}", "/w".to_string()), ("{git_copy}", "/g/worktrees/w".to_string()), ("{git}", "/g".to_string())];
        assert_eq!(fill("--url={url} {mcp_config} {prompt}", "do it", "https://c/mcp", "/r/m.json", &folders), "--url=https://c/mcp /r/m.json do it");
        assert_eq!(fill("{folder} {git_copy} {git}/refs {prompt}", "keep {folder}", "", "", &folders), "/w /g/worktrees/w /g/refs keep {folder}");
        assert_eq!(answers(b"\x1b[?25l\x1b[6n", (4, 9)), b"\x1b[5;10R");
        assert_eq!(answers(b"\x1b[c", (0, 0)), b"\x1b[?1;2c");
        assert!(answers(b"plain words", (0, 0)).is_empty());
    }

    /// A small program that behaves like an agent with a screen: it waits, takes one task, works and waits again.
    #[cfg(unix)]
    fn stand_in(root: &std::path::Path, body: &str) -> Agent {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("agent.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Agent { name: "Stand-in".into(), program: path.to_string_lossy().into_owned(), ready: vec!["ready>".into()], busy: vec!["working".into()], limit: vec!["limit reached".into()], quiet: 1, ..Agent::default() }
    }

    #[cfg(unix)]
    fn turn(agent: &Agent, root: &std::path::Path, prompt: &str, resume: bool) -> (Ended, Vec<String>) {
        let job = Job { program: "", use_api_key: false, folder: root, run_folder: root, url: "http://captain.test", default_branch: "main", tools: "", credential: "captain_t_secret", conversation: "c1", resume, prompt, limit: Duration::from_secs(60), first_on_path: Some(&root.join("guard")), settings: None };
        let mut said = Vec::new();
        let ended = run(&job, agent, &Stopper::default(), |words| said.push(words)).unwrap();
        (ended, said)
    }

    #[cfg(unix)]
    #[test]
    fn a_program_in_a_terminal_is_given_its_task_and_seen_to_finish() {
        let root = std::env::temp_dir().join(format!("captain-screen-{}", crate::uuid()));
        std::fs::create_dir_all(&root).unwrap();
        // It reads its task from the terminal, and notes what it was given and what it could reach.
        let body = "printf 'ready> '\nread task\nprintf '%s|%s|%s|%s' \"$task\" \"$CAPTAIN_TOKEN\" \"$CAPTAIN_MCP_URL\" \"$1\" > got.txt\nprintf '\\nworking on it\\n'\nsleep 2\nprintf '\\033[2J\\033[Hall done\\nready> '\nread more\n";
        let mut agent = stand_in(&root, body);
        agent.args = vec!["--tools={url}".into()];
        let (ended, said) = turn(&agent, &root, "Fix the limit reached banner", false);
        assert_eq!(ended, Ended::Finished(String::new()));
        assert_eq!(said, ["Starting", "Working"]);
        let got = std::fs::read_to_string(root.join("got.txt")).unwrap();
        // Pasted text arrives between the terminal's paste marks, which a real program's input line strips.
        assert!(got.contains("Fix the limit reached banner") && got.ends_with("|captain_t_secret|http://captain.test/mcp|--tools=http://captain.test/mcp"), "{got}");
        // Nothing of the run is left behind but its screen.
        assert!(!root.join("pid").exists() && !root.join("captain-mcp.json").exists() && root.join("screen.log").is_file());

        // A program that takes its task as an argument is not typed to, and a later turn uses its own arguments.
        let body = "printf '%s' \"$*\" > got.txt\nprintf 'working\\n'\nsleep 2\nprintf '\\033[2J\\033[Hready> '\nread more\n";
        let mut agent = stand_in(&root, body);
        (agent.args, agent.resume) = (vec!["new".into(), "{prompt}".into()], vec!["resume".into(), "--last".into(), "{prompt}".into()]);
        assert_eq!(turn(&agent, &root, "carry on", true).0, Ended::Finished(String::new()));
        assert_eq!(std::fs::read_to_string(root.join("got.txt")).unwrap(), "resume --last carry on");

        // The stand-in for gh comes first on its PATH, also when the program is given a PATH of its own.
        let body = "printf '%s' \"$PATH\" > got.txt\nprintf 'ready> '\nread task\nprintf '\\nworking\\n'\nsleep 2\nprintf '\\033[2J\\033[Hready> '\nread more\n";
        let mut agent = stand_in(&root, body);
        let guard = root.join("guard");
        assert_eq!(turn(&agent, &root, "anything", false).0, Ended::Finished(String::new()));
        assert!(std::fs::read_to_string(root.join("got.txt")).unwrap().starts_with(&format!("{}:", guard.display())));
        agent.env.insert("PATH".into(), "/usr/bin:/bin".into());
        assert_eq!(turn(&agent, &root, "anything", false).0, Ended::Finished(String::new()));
        assert_eq!(std::fs::read_to_string(root.join("got.txt")).unwrap(), format!("{}:/usr/bin:/bin", guard.display()));

        // Its own words about a limit end the turn as a limit, and a program that dies says its last words.
        let agent = stand_in(&root, "printf 'ready> '\nread task\nprintf '\\nError: limit reached, try later\\n'\nsleep 30\n");
        assert_eq!(turn(&agent, &root, "anything", false).0, Ended::Limit { until: None });
        let agent = stand_in(&root, "printf 'ready> '\nread task\nprintf '\\ncannot reach the model\\n'\nexit 3\n");
        assert_eq!(turn(&agent, &root, "anything", false).0, Ended::Failed("Stand-in stopped: cannot reach the model".into()));
        let _ = std::fs::remove_dir_all(root);
    }
}

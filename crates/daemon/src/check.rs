//! Runs a repo's tests before an agent may hand its work in.
//!
//! Claude Code calls this program each time the agent calls finish_issue, and waits for the answer. Tests that pass
//! let the call through. Tests that fail stop it and give the agent the output, so the same agent fixes the cause.
//! After the allowed number of failed tries the issue goes back as failed, with the output, for a person to look at.

use crate::api::Client;
use crate::store::Home;
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The file in a repo that says how to test it: `{ "tests": { "command": "cargo test", "attempts": 3, "minutes": 15 } }`.
pub const FILE: &str = ".captain.json";
const ATTEMPTS: u32 = 3;
const MINUTES: u64 = 15;
/// How much of the output the agent and the issue get. Captain takes notes of up to 10,000 characters.
const KEEP: usize = 6000;

/// How one repo wants to be tested.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tests {
    pub command: String,
    /// Failed tries after which the agent is stopped.
    pub attempts: u32,
    pub minutes: u64,
}

/// What a copy of a repo says about its tests. Nothing, when the file or the command is missing.
pub fn plan(folder: &Path) -> Result<Option<Tests>> {
    let text = match std::fs::read_to_string(folder.join(FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{FILE} cannot be read: {e}")),
    };
    let all: Value = serde_json::from_str(&text).map_err(|e| format!("{FILE} is damaged: {e}"))?;
    let tests = &all["tests"];
    let command = tests["command"].as_str().unwrap_or_default().trim();
    Ok((!command.is_empty()).then(|| Tests {
        command: command.into(),
        attempts: tests["attempts"].as_u64().map_or(ATTEMPTS, |n| n.clamp(1, 10) as u32),
        minutes: tests["minutes"].as_u64().map_or(MINUTES, |n| n.clamp(1, 120)),
    }))
}

/// Where the failed tries of one issue are counted. It is a file, so a restart does not start the count again.
pub fn tally(home: &Home, team: &str, issue: &str) -> PathBuf {
    home.file("tests").join(format!("{team}-{issue}.json"))
}

/// Where the hand-in of a run says why it gave up, for the notification.
pub fn gave_up_file(run_folder: &Path) -> PathBuf {
    run_folder.join("gave-up")
}

/// The settings that make Claude Code ask this program before the agent's finish_issue goes through.
pub fn settings(session: &str, tests: Option<&Tests>) -> Result<Value> {
    let program = std::env::current_exe().map_err(|e| format!("Captain cannot find its own program: {e}"))?;
    let program = program.to_str().ok_or("Captain's own folder name is not plain text")?.replace('\'', "'\\''");
    // Claude Code stops waiting after this many seconds. The tests have their own, shorter limit.
    let timeout = tests.map_or(1, |t| t.minutes) * 60 + 120;
    Ok(json!({ "hooks": { "PreToolUse": [{ "matcher": "mcp__captain__finish_issue", "hooks": [{ "type": "command", "command": format!("'{program}' check {session}"), "timeout": timeout }] }] } }))
}

/// How one check went.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// The repo names no tests.
    Skipped,
    Passed { failed_before: u32 },
    /// The agent gets the output and tries again.
    Failed { tries: u32, output: String },
    /// That was the last allowed try.
    GaveUp { tries: u32, output: String },
    /// The run was stopped while its tests ran. That says nothing about the work, so it is not counted.
    Stopped,
}

/// Runs the tests once and counts a failure. The count lives in the tally file and ends when the tests pass.
pub fn judge(tests: Option<&Tests>, folder: &Path, tally: &Path, log: &Path) -> Verdict {
    let Some(tests) = tests else { return Verdict::Skipped };
    let failed_before: u32 = crate::store::read::<Value>(tally).ok().and_then(|t| t["failed"].as_u64()).unwrap_or(0) as u32;
    let parent = parent();
    let Some((passed, output)) = run(&tests.command, folder, Duration::from_secs(tests.minutes * 60), log, &|| abandoned(parent)) else { return Verdict::Stopped };
    if passed {
        let _ = std::fs::remove_file(tally);
        return Verdict::Passed { failed_before };
    }
    let tries = failed_before + 1;
    let _ = std::fs::create_dir_all(tally.parent().unwrap_or(tally));
    let _ = crate::store::write(tally, &json!({ "failed": tries }));
    let output = trim(&output, KEEP);
    if tries >= tests.attempts { Verdict::GaveUp { tries, output } } else { Verdict::Failed { tries, output } }
}

/// Set when this program is asked to end, which is how the daemon stops a run.
static ASKED_TO_END: AtomicBool = AtomicBool::new(false);

/// Notes a request to end instead of dying of it, so that the tests are stopped first.
fn listen() {
    #[cfg(unix)]
    {
        extern "C" fn asked(_: libc::c_int) {
            ASKED_TO_END.store(true, Ordering::Relaxed);
        }
        let asked: extern "C" fn(libc::c_int) = asked;
        for sign in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: the handler only sets a flag, which is allowed inside a signal handler.
            unsafe { libc::signal(sign, asked as libc::sighandler_t) };
        }
    }
}

/// The run this check belongs to is being stopped, or Claude Code, which started the check, is gone.
fn abandoned(since: u32) -> bool {
    ASKED_TO_END.load(Ordering::Relaxed) || parent() != since
}

/// The program that started this one. It changes when that program ends first.
fn parent() -> u32 {
    #[cfg(unix)]
    return std::os::unix::process::parent_id();
    #[cfg(not(unix))]
    0
}

/// Runs the command in the folder, as the person's own shell would. Gives back whether it passed, and what it printed.
/// Gives back nothing when `abandoned` says the run was stopped meanwhile; the tests are stopped with it.
fn run(command: &str, folder: &Path, limit: Duration, log: &Path, abandoned: &dyn Fn() -> bool) -> Option<(bool, String)> {
    let output = || String::from_utf8_lossy(&std::fs::read(log).unwrap_or_default()).into_owned();
    let both = File::create(log).and_then(|out| Ok((out.try_clone()?, out)));
    let Ok((out, err)) = both else { return Some((false, format!("The output of the tests cannot be kept in {}", log.display()))) };
    // A login shell, because the app is started from the Dock and has none of the folders a terminal searches.
    let mut shell = match std::env::var("SHELL") {
        Ok(shell) if cfg!(unix) && !shell.is_empty() => Command::new(shell),
        _ => Command::new(if cfg!(unix) { "sh" } else { "cmd" }),
    };
    shell.args(if !cfg!(unix) { ["/C"].as_slice() } else if std::env::var("SHELL").is_ok_and(|s| !s.is_empty()) { ["-l", "-c"].as_slice() } else { ["-c"].as_slice() });
    shell.arg(command).current_dir(folder).stdin(Stdio::null()).stdout(out).stderr(err);
    // Its own group, so that tests which run too long are stopped with everything they started. Stopping the run
    // does not reach that group, which is why this program watches for it.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut shell, 0);
    let mut child = match shell.spawn() {
        Ok(child) => child,
        Err(e) => return Some((false, format!("The tests did not start: {e}"))),
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if abandoned() => {
                stop(&mut child);
                return None;
            }
            Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(50)),
            _ => break None,
        }
    };
    stop(&mut child);
    Some(match status {
        Some(status) => (status.success(), output()),
        None => (false, format!("{}\nThe tests did not finish within {}.", output().trim_end(), minutes(limit))),
    })
}

fn minutes(limit: Duration) -> String {
    match limit.as_secs() {
        60 => "1 minute".into(),
        s if s % 60 == 0 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// Ends the command and whatever it left running.
fn stop(child: &mut std::process::Child) {
    // SAFETY: a plain system call. It fails harmlessly when the group is already gone.
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL)
    };
    let _ = child.kill();
    let _ = child.wait();
}

/// The start and, above all, the end of a long output: test programs sum up their failures last.
fn trim(text: &str, keep: usize) -> String {
    let text = text.trim();
    if text.len() <= keep {
        return text.into();
    }
    let (mut head, mut tail) = (keep / 4, text.len() - keep * 3 / 4);
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n[... the middle of the output is left out ...]\n{}", &text[..head], &text[tail..])
}

/// If this program was started by Claude Code to check a hand-in, does that and gives back how to exit.
pub fn as_hook() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [word, session] = args.as_slice() else { return None };
    if word != "check" {
        return None;
    }
    // Claude Code writes what the agent called. Nothing of it is needed, but it must be taken.
    std::thread::spawn(|| std::io::copy(&mut std::io::stdin(), &mut std::io::sink()));
    listen();
    Some(Home::open().and_then(|home| hook(&home, session)).unwrap_or_else(|why| {
        // Stopping the hand-in is the safe side: untested work must not reach review unseen.
        eprintln!("Captain could not run the tests before your hand-in: {why}. Do not call finish_issue again. Call ask_human, say this, and end your turn.");
        2
    }))
}

/// One check of one run. Exit code 2 stops the agent's finish_issue and gives it what was printed as an error.
fn hook(home: &Home, session: &str) -> Result<i32> {
    // A run this computer does not know is not ours to judge.
    let Some(run) = home.runs()?.into_iter().find(|r| r.session == session) else { return Ok(0) };
    let connection = home.config()?.teams.into_iter().find(|c| c.team() == run.team).ok_or("This computer is no longer connected to the team")?;
    let client = Client::new(connection);
    let say = |kind: &str, body: String| client.call("log_activity", json!({ "session": session, "type": kind, "body": body }), None);
    let run_folder = home.run_folder(session)?;
    let verdict = judge(run.tests.as_ref(), &run.folder, &tally(home, &run.team, &run.issue), &run_folder.join("tests.log"));
    let command = run.tests.as_ref().map(|t| t.command.as_str()).unwrap_or_default();
    let cap = run.tests.as_ref().map_or(ATTEMPTS, |t| t.attempts);
    Ok(match verdict {
        Verdict::Skipped => {
            let _ = say("action", format!("No tests were run before the hand-in: the repo names no test command in {FILE}."));
            0
        }
        Verdict::Passed { failed_before } => {
            let after = if failed_before == 0 { String::new() } else { format!(", after {failed_before} failed {}", if failed_before == 1 { "try" } else { "tries" }) };
            let _ = say("action", format!("The tests passed before the hand-in{after}: `{command}`"));
            0
        }
        // Nobody is left to read an answer. The hand-in stays refused.
        Verdict::Stopped => 2,
        Verdict::Failed { tries, output } => {
            let _ = say("error", format!("The tests failed before the hand-in, try {tries} of {cap}. The agent goes on to fix it."));
            eprintln!(
                "Captain ran the repo's tests before your hand-in and they failed. This was try {tries} of {cap}; after try {cap} the issue is taken from you.\n\
                 Find the cause and fix it. Do not remove, skip or weaken tests to get past this. Commit, push, then call finish_issue again.\n\n\
                 $ {command}\n{output}"
            );
            2
        }
        Verdict::GaveUp { tries, output } => {
            let why = format!("The tests still failed after {tries} {}", if tries == 1 { "try" } else { "tries" });
            let note = format!("{why}, so the agent was stopped. Pushed work is on the branch. The last output of `{command}`:\n\n{output}");
            // `gave_up` asks Captain to stop agents on this issue until a person has looked.
            let released = client.call("release_issue", json!({ "session": session, "note": note, "failed": true, "gave_up": true }), None);
            if released.is_ok() {
                let _ = std::fs::write(gave_up_file(&run_folder), &why);
            }
            // Refuses the call and ends the agent's turn.
            println!("{}", json!({ "continue": false, "stopReason": why, "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": format!("{why}. The issue was given back for a person to look at. Stop here.") } }));
            0
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty copy of a repo, with the files a check writes beside it.
    struct Copy(PathBuf);

    impl Copy {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("captain-check-{name}-{}", crate::uuid()));
            std::fs::create_dir_all(root.join("repo")).unwrap();
            Self(root)
        }
        fn judge(&self, tests: Option<&Tests>) -> Verdict {
            judge(tests, &self.0.join("repo"), &self.0.join("tally/t-CAP-1.json"), &self.0.join("tests.log"))
        }
        fn counted(&self) -> bool {
            self.0.join("tally/t-CAP-1.json").exists()
        }
    }

    impl Drop for Copy {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Passes once the agent has written `fixed` into the copy.
    fn tests() -> Tests {
        Tests { command: "if test -e fixed; then echo all good; else echo 'assertion failed: left == right'; exit 1; fi".into(), attempts: 3, minutes: 1 }
    }

    #[test]
    fn tests_that_pass_let_the_work_through() {
        let copy = Copy::new("pass");
        std::fs::write(copy.0.join("repo/fixed"), "").unwrap();
        assert_eq!(copy.judge(Some(&tests())), Verdict::Passed { failed_before: 0 });
        assert!(!copy.counted());
        // A repo that names no tests is not checked, and says so.
        assert_eq!(copy.judge(None), Verdict::Skipped);
    }

    #[test]
    fn a_failure_goes_back_to_the_agent_and_a_fix_is_handed_in() {
        let copy = Copy::new("fix");
        let Verdict::Failed { tries: 1, output } = copy.judge(Some(&tests())) else { panic!("the first try must fail") };
        assert!(output.contains("assertion failed: left == right"), "{output}");
        std::fs::write(copy.0.join("repo/fixed"), "").unwrap();
        assert_eq!(copy.judge(Some(&tests())), Verdict::Passed { failed_before: 1 });
        // The next failure on this issue is a first try again.
        assert!(!copy.counted());
    }

    #[test]
    fn after_the_last_try_the_agent_is_stopped_with_the_output() {
        let copy = Copy::new("cap");
        // Every call reads the count from the file, as a daemon does after a restart.
        assert!(matches!(copy.judge(Some(&tests())), Verdict::Failed { tries: 1, .. }));
        assert!(matches!(copy.judge(Some(&tests())), Verdict::Failed { tries: 2, .. }));
        let Verdict::GaveUp { tries: 3, output } = copy.judge(Some(&tests())) else { panic!("the third try must be the last") };
        assert!(output.contains("assertion failed: left == right"), "{output}");
        // The count stays, so another agent on the same issue does not get three more tries without a person.
        assert!(matches!(copy.judge(Some(&tests())), Verdict::GaveUp { tries: 4, .. }));
        // A project can allow fewer tries.
        let once = Copy::new("once");
        assert!(matches!(once.judge(Some(&Tests { attempts: 1, ..tests() })), Verdict::GaveUp { tries: 1, .. }));
    }

    #[test]
    fn tests_that_run_too_long_count_as_failed() {
        let copy = Copy::new("slow");
        let started = Instant::now();
        let (passed, output) = run("echo started; sleep 30", &copy.0.join("repo"), Duration::from_millis(1500), &copy.0.join("tests.log"), &|| false).unwrap();
        assert!(!passed && started.elapsed() < Duration::from_secs(20));
        assert!(output.contains("started") && output.contains("did not finish"), "{output}");
    }

    #[test]
    #[cfg(unix)]
    fn stopping_the_run_stops_its_tests_and_counts_nothing() {
        let copy = Copy::new("stopped");
        // The tests write their own number down and would then run for a long time.
        let started = Instant::now();
        let ran = run("echo $$ > pid; sleep 300", &copy.0.join("repo"), Duration::from_secs(60), &copy.0.join("tests.log"), &|| copy.0.join("repo/pid").exists());
        assert!(ran.is_none() && started.elapsed() < Duration::from_secs(20));
        let pid: i32 = std::fs::read_to_string(copy.0.join("repo/pid")).unwrap().trim().parse().unwrap();
        // SAFETY: a plain system call that only asks whether the process is still there.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "the tests are still running");
        assert!(!copy.counted());
    }

    #[test]
    fn the_repo_says_how_it_is_tested() {
        let copy = Copy::new("plan");
        let folder = copy.0.join("repo");
        assert_eq!(plan(&folder), Ok(None));
        std::fs::write(folder.join(FILE), r#"{ "tests": { "command": " cargo test " } }"#).unwrap();
        assert_eq!(plan(&folder), Ok(Some(Tests { command: "cargo test".into(), attempts: 3, minutes: 15 })));
        std::fs::write(folder.join(FILE), r#"{ "tests": { "command": "make check", "attempts": 5, "minutes": 9000 } }"#).unwrap();
        assert_eq!(plan(&folder), Ok(Some(Tests { command: "make check".into(), attempts: 5, minutes: 120 })));
        std::fs::write(folder.join(FILE), "{}").unwrap();
        assert_eq!(plan(&folder), Ok(None));
        std::fs::write(folder.join(FILE), "{ tests").unwrap();
        assert!(plan(&folder).is_err());
    }

    #[test]
    fn a_long_output_keeps_its_start_and_its_end() {
        let long = format!("first line\n{}\nlast line é", "x".repeat(20_000));
        let short = trim(&long, 1000);
        assert!(short.len() < 1100 && short.starts_with("first line") && short.ends_with("last line é") && short.contains("left out"));
        assert_eq!(trim(" short \n", 1000), "short");
    }
}

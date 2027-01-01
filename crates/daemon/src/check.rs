//! Runs a repo's tests before an agent may hand its work in.
//!
//! Claude Code calls this program each time the agent calls finish_issue, and waits for the answer. Tests that pass
//! let the call through. Tests that fail stop it and give the agent the output, so the same agent fixes the cause.
//! After the allowed number of failed tries the issue goes back as failed, with the output, for a person to look at.

use crate::api::Client;
use crate::store::{Home, Run};
use crate::{Result, git};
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

/// What a repo says about its tests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    /// The file or the command is missing, so there is nothing to run.
    Untested,
    Run(Tests),
    /// The file is there and makes no sense, with the reason. That is not the same as naming no tests.
    Damaged(String),
}

/// Reads the file from the default branch on GitHub. The agent's copy can hold a version that it, or an agent
/// before it, changed or deleted.
pub fn plan(repo: &Path, default_branch: &str) -> Plan {
    match git::file_on(repo, default_branch, FILE).and_then(|text| text.map_or(Ok(None), |text| parse(&text))) {
        Ok(Some(tests)) => Plan::Run(tests),
        Ok(None) => Plan::Untested,
        Err(why) => Plan::Damaged(format!("{FILE} on the branch {default_branch} cannot be used: {why}")),
    }
}

fn parse(text: &str) -> Result<Option<Tests>> {
    let all: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let tests = &all["tests"];
    if !all.is_object() || !(tests.is_object() || tests.is_null()) {
        return Err("it does not have the form { \"tests\": { \"command\": \"...\" } }".into());
    }
    let command = match &tests["command"] {
        Value::Null => "",
        Value::String(command) => command.trim(),
        _ => return Err("the command is not text".into()),
    };
    Ok((!command.is_empty()).then(|| Tests {
        command: command.into(),
        attempts: tests["attempts"].as_u64().map_or(ATTEMPTS, |n| n.clamp(1, 10) as u32),
        minutes: tests["minutes"].as_u64().map_or(MINUTES, |n| n.clamp(1, 120)),
    }))
}

/// Where the check of one issue keeps its files. The check is started by the agent's own program and so runs inside
/// the fence, which opens this one folder of Captain's for it.
pub fn folder(home: &Home, team: &str, issue: &str) -> PathBuf {
    home.file("tests").join(format!("{team}-{issue}"))
}

/// Makes the folder before a turn starts, because the fence only opens what is there.
pub fn open_folder(home: &Home, team: &str, issue: &str) -> Result<PathBuf> {
    let folder = folder(home, team, issue);
    crate::store::make_private_folder(&folder)?;
    // From an earlier run of the issue, if Captain was stopped before it could tell the person.
    let _ = std::fs::remove_file(gave_up_file(&folder));
    Ok(folder)
}

/// Removes what a run that is over left of its checks. Only the count stays, if there is one.
pub fn close_folder(home: &Home, team: &str, issue: &str) {
    let folder = folder(home, team, issue);
    let _ = std::fs::remove_file(gave_up_file(&folder));
    let _ = std::fs::remove_file(log_file(&folder));
    // Goes only if it is empty.
    let _ = std::fs::remove_dir(folder);
}

/// Where the failed tries of one issue are counted. It is a file, so a restart does not start the count again.
pub fn tally(home: &Home, team: &str, issue: &str) -> PathBuf {
    folder(home, team, issue).join("tally.json")
}

/// What the tests printed last.
fn log_file(folder: &Path) -> PathBuf {
    folder.join("tests.log")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Tally {
    failed: u32,
    /// The failed attempts Captain itself had counted on the issue when this was last compared.
    attempts: i64,
}

/// Captain only lowers its own count of failed attempts when a person lets agents try again, or after a hand-in.
/// Then the tests get all their tries again. Otherwise the count stays, also when the issue was released without a failure.
pub fn compare(tally: &Path, attempts: i64) {
    // A tally that cannot be read stays as it is: the next check says so.
    let Ok(known) = crate::store::read::<Tally>(tally) else { return };
    if attempts < known.attempts {
        let _ = std::fs::remove_file(tally);
    } else if known.failed > 0 {
        let _ = crate::store::write(tally, &Tally { attempts, ..known });
    }
}

/// Where the hand-in of a run says why it gave up, for the notification.
pub fn gave_up_file(folder: &Path) -> PathBuf {
    folder.join("gave-up")
}

/// The settings that make Claude Code ask this program before the agent's finish_issue goes through.
pub fn settings(session: &str, plan: Option<&Plan>) -> Result<Value> {
    let program = std::env::current_exe().map_err(|e| format!("Captain cannot find its own program: {e}"))?;
    let program = program.to_str().ok_or("Captain's own folder name is not plain text")?.replace('\'', "'\\''");
    // Claude Code stops waiting after this many seconds and lets the call through, so everything a check does must
    // end well before: the questions to GitHub and Captain, and the tests, have shorter limits of their own.
    let minutes = if let Some(Plan::Run(tests)) = plan { tests.minutes } else { 1 };
    let timeout = minutes * 60 + 300;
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
    /// What is in the copy is not what a reviewer would get, so testing it would prove nothing. Not counted.
    NotPushed(String),
    /// The run was stopped while its tests ran. That says nothing about the work, so it is not counted.
    Stopped,
}

/// Runs the tests of a run once and counts a failure. The count lives in the tally file and ends when the tests pass.
/// An error means the work could not be judged, and must not be handed in.
pub fn judge(run: &Run, tally: &Path, log: &Path) -> Result<Verdict> {
    let tests = match &run.plan {
        Some(Plan::Run(tests)) => tests,
        Some(Plan::Untested) => return Ok(Verdict::Skipped),
        Some(Plan::Damaged(why)) => return Err(why.clone()),
        None => return Err("It is not known how the repo is tested".into()),
    };
    let parent = parent();
    if let Some(why) = not_pushed(run)? {
        return Ok(Verdict::NotPushed(why));
    }
    let failed_before = crate::store::read::<Tally>(tally)?.failed;
    let Some((passed, output)) = execute(&tests.command, &run.folder, Duration::from_secs(tests.minutes * 60), log, &|| abandoned(parent)) else { return Ok(Verdict::Stopped) };
    if passed {
        let _ = std::fs::remove_file(tally);
        return Ok(Verdict::Passed { failed_before });
    }
    let tries = failed_before + 1;
    std::fs::create_dir_all(tally.parent().unwrap_or(tally)).map_err(|e| e.to_string())?;
    crate::store::write(tally, &Tally { failed: tries, attempts: run.attempts })?;
    let output = trim(&output, KEEP);
    Ok(if tries >= tests.attempts { Verdict::GaveUp { tries, output } } else { Verdict::Failed { tries, output } })
}

/// Compares the copy with the issue's branch on GitHub, and does not wait for GitHub forever.
fn not_pushed(run: &Run) -> Result<Option<String>> {
    let (send, answer) = std::sync::mpsc::channel();
    let run = run.clone();
    std::thread::spawn(move || send.send(git::not_handed_in(&run.repo_path, &run.folder, &run.issue, &run.default_branch)));
    answer.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|_| Err("GitHub did not answer within a minute".into()))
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
fn execute(command: &str, folder: &Path, limit: Duration, log: &Path, abandoned: &dyn Fn() -> bool) -> Option<(bool, String)> {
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
    let folder = folder(home, &run.team, &run.issue);
    let tally = tally(home, &run.team, &run.issue);
    let verdict = judge(&run, &tally, &log_file(&folder))?;
    let (command, cap) = if let Some(Plan::Run(tests)) = &run.plan { (tests.command.as_str(), tests.attempts) } else { ("", ATTEMPTS) };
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
        Verdict::NotPushed(why) => {
            eprintln!(
                "Captain did not run the repo's tests, because your copy is not what a reviewer would get. {why}\n\n\
                 Commit what belongs to the work, remove or ignore what does not, and push with: git push origin HEAD:refs/heads/{}. Then call finish_issue again. This did not count as a failed try.",
                git::remote_branch(&run.issue)
            );
            2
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
                // Captain has now counted this as well.
                compare(&tally, run.attempts + 1);
                let _ = std::fs::write(gave_up_file(&folder), &why);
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

    /// A repo on "GitHub", the daemon's clone of it and an agent's copy, with the files a check writes beside them.
    struct Copy {
        root: PathBuf,
        run: Run,
    }

    fn sh(folder: &Path, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(folder).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().into()
    }

    impl Copy {
        /// The default branch holds this test file, if any.
        fn new(name: &str, file: Option<&str>) -> Self {
            let root = std::env::temp_dir().join(format!("captain-check-{name}-{}", crate::uuid()));
            let (github, clone) = (root.join("github"), root.join("clone"));
            std::fs::create_dir_all(&github).unwrap();
            sh(&github, &["init", "-q", "--bare", "-b", "main"]);
            sh(&root, &["clone", "-q", github.to_str().unwrap(), "clone"]);
            std::fs::write(clone.join("readme.md"), "hello").unwrap();
            if let Some(text) = file {
                std::fs::write(clone.join(FILE), text).unwrap();
            }
            sh(&clone, &["add", "-A"]);
            sh(&clone, &["commit", "-qm", "first"]);
            sh(&clone, &["push", "-q", "origin", "HEAD:main"]);
            let run: Run = serde_json::from_value(json!({
                "session": "s1", "team": "t", "issue": "CAP-1", "title": "", "repo": "acme/web", "repo_path": clone, "folder": root.join("copy"), "local_branch": "local-1",
                "claim_token": "", "conversation": "", "prompt": "", "started": true, "answers_seen": 0, "nudged": false, "since": 0, "default_branch": "main"
            }))
            .unwrap();
            let mut copy = Self { root, run };
            copy.claim(0);
            copy
        }
        /// What the daemon does when it claims the issue.
        fn claim(&mut self, attempts: i64) {
            compare(&self.tally(), attempts);
            if self.run.folder.exists() {
                sh(&self.run.repo_path, &["worktree", "remove", "--force", self.run.folder.to_str().unwrap()]);
                sh(&self.run.repo_path, &["branch", "-D", &self.run.local_branch]);
            }
            git::prepare(&self.run.repo_path, &self.run.folder, &self.run.local_branch, "CAP-1", "main").unwrap();
            self.run.attempts = attempts;
            self.run.plan = Some(plan(&self.run.repo_path, "main"));
        }
        fn tally(&self) -> PathBuf {
            self.root.join("tally/t-CAP-1.json")
        }
        fn write(&self, file: &str, text: &str) {
            std::fs::write(self.run.folder.join(file), text).unwrap();
        }
        fn commit(&self) {
            sh(&self.run.folder, &["add", "-A"]);
            sh(&self.run.folder, &["commit", "-qm", "work"]);
        }
        fn push(&self) {
            sh(&self.run.folder, &["push", "-q", "origin", "HEAD:refs/heads/captain/CAP-1"]);
        }
        fn hand_in(&self, file: &str) {
            self.write(file, "");
            self.commit();
            self.push();
        }
        fn judge(&self) -> Verdict {
            judge(&self.run, &self.tally(), &self.root.join("tests.log")).unwrap()
        }
        fn counted(&self) -> bool {
            self.tally().exists()
        }
    }

    impl Drop for Copy {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// These tests pass once the agent has written `fixed` into the copy.
    const TESTS: &str = r#"{ "tests": { "command": "if test -e fixed; then echo all good; else echo 'assertion failed: left == right'; exit 1; fi", "minutes": 1 } }"#;

    #[test]
    fn tests_that_pass_let_the_work_through() {
        let copy = Copy::new("pass", Some(TESTS));
        copy.hand_in("fixed");
        assert_eq!(copy.judge(), Verdict::Passed { failed_before: 0 });
        assert!(!copy.counted());
        // A repo that names no tests is not checked, and says so.
        assert_eq!(Copy::new("none", None).judge(), Verdict::Skipped);
    }

    #[test]
    fn a_failure_goes_back_to_the_agent_and_a_fix_is_handed_in() {
        let copy = Copy::new("fix", Some(TESTS));
        copy.hand_in("broken");
        let Verdict::Failed { tries: 1, output } = copy.judge() else { panic!("the first try must fail") };
        assert!(output.contains("assertion failed: left == right"), "{output}");
        copy.hand_in("fixed");
        assert_eq!(copy.judge(), Verdict::Passed { failed_before: 1 });
        // The next failure on this issue is a first try again.
        assert!(!copy.counted());
    }

    #[test]
    fn after_the_last_try_the_agent_is_stopped_with_the_output() {
        let copy = Copy::new("cap", Some(TESTS));
        // Every call reads the count from the file, as a daemon does after a restart.
        assert!(matches!(copy.judge(), Verdict::Failed { tries: 1, .. }));
        assert!(matches!(copy.judge(), Verdict::Failed { tries: 2, .. }));
        let Verdict::GaveUp { tries: 3, output } = copy.judge() else { panic!("the third try must be the last") };
        assert!(output.contains("assertion failed: left == right"), "{output}");
        // A project can allow fewer tries.
        let once = Copy::new("once", Some(r#"{ "tests": { "command": "exit 1", "attempts": 1 } }"#));
        assert!(matches!(once.judge(), Verdict::GaveUp { tries: 1, .. }));
    }

    #[test]
    fn only_a_person_or_a_pass_ends_the_count() {
        let mut copy = Copy::new("count", Some(TESTS));
        copy.judge();
        copy.judge();
        // Released without a failure, as at the subscription's limit: Captain's own count is still 0.
        copy.claim(0);
        assert!(matches!(copy.judge(), Verdict::GaveUp { tries: 3, .. }));
        // The check gave the issue back as failed. The next agent does not get three more tries.
        compare(&copy.tally(), 1);
        copy.claim(1);
        assert!(matches!(copy.judge(), Verdict::GaveUp { tries: 4, .. }));
        compare(&copy.tally(), 2);
        // A person lets agents try again, which sets Captain's count back.
        copy.claim(0);
        assert!(matches!(copy.judge(), Verdict::Failed { tries: 1, .. }));
    }

    #[test]
    fn a_count_that_cannot_be_read_does_not_start_again() {
        let copy = Copy::new("tally", Some(TESTS));
        copy.judge();
        std::fs::write(copy.tally(), "{ damaged").unwrap();
        compare(&copy.tally(), 0);
        assert!(judge(&copy.run, &copy.tally(), &copy.root.join("tests.log")).is_err());
    }

    #[test]
    fn an_agent_cannot_change_the_check_for_the_next_run() {
        let mut copy = Copy::new("switch", Some(TESTS));
        let wanted = copy.run.plan.clone();
        assert!(matches!(wanted, Some(Plan::Run(_))));
        copy.write(FILE, r#"{ "tests": { "command": "true" } }"#);
        copy.commit();
        copy.push();
        copy.claim(0);
        assert!(std::fs::read_to_string(copy.run.folder.join(FILE)).unwrap().contains("true"), "the copy must start from the earlier work");
        assert_eq!(copy.run.plan, wanted);
        std::fs::remove_file(copy.run.folder.join(FILE)).unwrap();
        copy.commit();
        copy.push();
        copy.claim(0);
        assert_eq!(copy.run.plan, wanted);
        assert!(matches!(copy.judge(), Verdict::Failed { .. }));
    }

    #[test]
    fn a_damaged_file_stops_the_hand_in() {
        for text in ["{ tests", "[]", r#"{ "tests": "cargo test" }"#, r#"{ "tests": { "command": ["cargo", "test"] } }"#] {
            let copy = Copy::new("damaged", Some(text));
            assert!(matches!(copy.run.plan, Some(Plan::Damaged(_))), "{text}");
            let why = judge(&copy.run, &copy.tally(), &copy.root.join("tests.log")).unwrap_err();
            assert!(why.contains(FILE) && !copy.counted(), "{why}");
        }
        // So does a run whose settings were never read.
        let mut copy = Copy::new("unread", None);
        copy.run.plan = None;
        assert!(judge(&copy.run, &copy.tally(), &copy.root.join("tests.log")).is_err());
    }

    #[test]
    fn only_work_that_is_on_github_is_tested() {
        let copy = Copy::new("pushed", Some(TESTS));
        let refused = |words: &str| {
            let Verdict::NotPushed(why) = copy.judge() else { panic!("the hand-in must be refused: {words}") };
            assert!(why.contains(words) && !copy.counted(), "{why}");
        };
        copy.write("fixed", "");
        refused("fixed");
        copy.commit();
        refused("no branch captain/CAP-1");
        copy.push();
        assert_eq!(copy.judge(), Verdict::Passed { failed_before: 0 });
        copy.write("more", "");
        copy.commit();
        refused("but captain/CAP-1 on GitHub is at");
    }

    #[test]
    fn an_issue_that_needs_no_change_can_be_handed_in() {
        let copy = Copy::new("unchanged", Some(r#"{ "tests": { "command": "true" } }"#));
        assert_eq!(copy.judge(), Verdict::Passed { failed_before: 0 });
    }

    #[test]
    fn tests_that_run_too_long_count_as_failed() {
        let copy = Copy::new("slow", None);
        let started = Instant::now();
        let (passed, output) = execute("echo started; sleep 30", &copy.root, Duration::from_millis(1500), &copy.root.join("tests.log"), &|| false).unwrap();
        assert!(!passed && started.elapsed() < Duration::from_secs(20));
        assert!(output.contains("started") && output.contains("did not finish"), "{output}");
    }

    #[test]
    #[cfg(unix)]
    fn stopping_the_run_stops_its_tests() {
        let copy = Copy::new("stopped", None);
        // The tests write their own number down and would then run for a long time.
        let (started, pid) = (Instant::now(), copy.root.join("pid"));
        let written = || std::fs::read_to_string(&pid).is_ok_and(|p| p.ends_with('\n'));
        let ran = execute("echo $$ > pid; sleep 300", &copy.root, Duration::from_secs(60), &copy.root.join("tests.log"), &written);
        assert!(ran.is_none() && started.elapsed() < Duration::from_secs(20));
        let pid: i32 = std::fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
        // SAFETY: a plain system call that only asks whether the process is still there.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "the tests are still running");
    }

    #[test]
    fn the_repo_says_how_it_is_tested() {
        assert_eq!(parse(r#"{ "tests": { "command": " cargo test " } }"#), Ok(Some(Tests { command: "cargo test".into(), attempts: 3, minutes: 15 })));
        assert_eq!(parse(r#"{ "tests": { "command": "make check", "attempts": 5, "minutes": 9000 } }"#), Ok(Some(Tests { command: "make check".into(), attempts: 5, minutes: 120 })));
        for text in ["{}", r#"{ "tests": {} }"#, r#"{ "tests": { "command": "" } }"#] {
            assert_eq!(parse(text), Ok(None), "{text}");
        }
    }

    #[test]
    fn a_long_output_keeps_its_start_and_its_end() {
        let long = format!("first line\n{}\nlast line é", "x".repeat(20_000));
        let short = trim(&long, 1000);
        assert!(short.len() < 1100 && short.starts_with("first line") && short.ends_with("last line é") && short.contains("left out"));
        assert_eq!(trim(" short \n", 1000), "short");
    }
}

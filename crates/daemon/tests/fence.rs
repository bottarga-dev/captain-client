//! Starts real programs inside the fence, as a run is started, and looks at what they could do.

use captain_daemon::{fence, git, uuid};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Whether the fence can be tried here. Where it must work, a missing fence fails the test instead.
fn can_fence() -> bool {
    let why = fence::missing().or_else(|| {
        // A Mac puts no fence inside a fence, so these tests cannot run from inside an agent's own run.
        let inside = cfg!(target_os = "macos") && !Command::new("/usr/bin/sandbox-exec").args(["-p", "(version 1)(allow default)", "/usr/bin/true"]).output().is_ok_and(|o| o.status.success());
        inside.then(|| "this test already runs inside a fence".to_string())
    });
    match why {
        None => true,
        Some(why) if std::env::var_os("CI").is_some() => panic!("The fence must work where the tests run: {why}"),
        Some(why) => {
            eprintln!("Not tested: {why}");
            false
        }
    }
}

/// A folder that no fence opens: not a folder for temporary files, and not in a run's copy.
fn outside(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", uuid()));
    std::fs::create_dir_all(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    assert!(!folder.starts_with(std::env::temp_dir().canonicalize().unwrap()), "These tests need a build folder outside the folder for temporary files");
    folder
}

/// Runs a program inside the fence of a run that works in `copy`. Gives back whether it succeeded and what it said.
fn fenced(copy: &Path, program: &str, args: &[&str]) -> (bool, String) {
    let out = fence::command(program, &fence::writable(copy, &[])).unwrap().args(args).current_dir(copy).env("GIT_TERMINAL_PROMPT", "0").output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn nothing_a_run_starts_can_delete_outside_its_copy() {
    if !can_fence() {
        return;
    }
    let root = outside("fence");
    let (copy, other) = (root.join("work/CAP-1"), root.join("other/CAP-2"));
    for folder in [&copy, &other] {
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::write(folder.join("src/kept.txt"), "kept").unwrap();
    }
    let theirs = other.join("src/kept.txt");
    let untouched = || std::fs::read_to_string(&theirs).is_ok_and(|text| text == "kept");

    // A program in another language that deletes by itself. The guard cannot read this, the fence need not.
    let python = "import os, shutil, sys\nfor act in (lambda: os.remove(sys.argv[1]), lambda: shutil.rmtree(sys.argv[2]), lambda: open(sys.argv[1], 'w').write('gone'), lambda: os.rename(sys.argv[1], 'stolen.txt')):\n    try:\n        act()\n        sys.exit('it worked')\n    except PermissionError:\n        pass\n";
    let (ok, said) = fenced(&copy, "python3", &["-c", python, theirs.to_str().unwrap(), other.to_str().unwrap()]);
    assert!(ok, "Every attempt should have been refused: {said}");
    assert!(untouched() && !copy.join("stolen.txt").exists());

    // A path that is only known when the script runs, and a script that is written first and started after.
    let script = "DIR=\"$1\"; rm -rf \"$DIR\"; printf 'rm -rf \"$1\"\\nmv \"$1\" .\\n' > later.sh; sh later.sh \"$DIR\"; true";
    let (_, said) = fenced(&copy, "sh", &["-c", script, "sh", other.to_str().unwrap()]);
    assert!(untouched(), "{said}");
    assert!(copy.join("later.sh").is_file(), "the script itself was written inside the copy: {said}");

    // The person's home folder is outside as well.
    let (ok, _) = fenced(&copy, "sh", &["-c", "touch \"$HOME/captain-fence-test\""]);
    assert!(!ok && !std::env::home_dir().unwrap().join("captain-fence-test").exists());

    // Inside the copy and in the folder for temporary files, the same things work.
    let inside = "import os, shutil, sys, tempfile\nos.remove('src/kept.txt')\nshutil.rmtree('src')\nwith tempfile.TemporaryDirectory() as tmp:\n    open(os.path.join(tmp, 'a'), 'w').write('a')\n    shutil.move(os.path.join(tmp, 'a'), 'moved.txt')\nopen(os.devnull, 'w').write('x')\n";
    let (ok, said) = fenced(&copy, "python3", &["-c", inside]);
    assert!(ok, "{said}");
    assert!(!copy.join("src").exists() && copy.join("moved.txt").is_file());
    let _ = std::fs::remove_dir_all(root);
}

fn run_git(folder: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(folder).args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repo on "GitHub", and a working folder as the daemon lays it out, with the repo fetched into it once.
/// Gives back the folder GitHub is in, its repo, the working folder and the repo in that.
fn repo(name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    // The remote stands in for GitHub, which a real push reaches over the network. The fence leaves the network alone,
    // and a folder for temporary files is the nearest thing to it on a disk.
    let far = std::env::temp_dir().join(format!("captain-fence-remote-{}", uuid()));
    let origin = far.join("web.git");
    std::fs::create_dir_all(&origin).unwrap();
    run_git(&origin, &["init", "--quiet", "--bare", "--initial-branch=main"]);
    let seed = far.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    run_git(&seed, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(seed.join("a.txt"), "a").unwrap();
    run_git(&seed, &["add", "."]);
    run_git(&seed, &["commit", "--quiet", "-m", "first"]);
    run_git(&seed, &["push", "--quiet", origin.to_str().unwrap(), "main"]);
    let workspace = outside(name);
    let repo = workspace.join("repos/acme/web.git");
    std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
    run_git(&workspace, &["clone", "--quiet", "--bare", origin.to_str().unwrap(), repo.to_str().unwrap()]);
    (far, origin, workspace, repo)
}

#[test]
fn ordinary_work_goes_on_inside_the_fence() {
    if !can_fence() {
        return;
    }
    let (far, origin, workspace, repo) = repo("fence-work");
    let copy = workspace.join("work/acme-web/CAP-1-abcdef");
    git::prepare(&repo, &copy, "captain-local/CAP-1-abcdef", "CAP-1", "main").unwrap();

    // What an agent does: change files, build into a folder of the copy, commit, and push the issue's branch.
    let work = "set -e\nmkdir -p target/debug && echo built > target/debug/out && mv target/debug/out target/out\necho more >> a.txt && echo new > b.txt && rm -rf target\ngit add . && git -c user.name=t -c user.email=t@example.com commit --quiet -m work\ngit push --quiet origin HEAD:refs/heads/captain/CAP-1\ngit fetch --quiet origin && git status --short\n";
    let (ok, said) = fenced(&copy, "sh", &["-c", work]);
    assert!(ok, "{said}");
    let pushed = Command::new("git").arg("-C").arg(&origin).args(["log", "--format=%s", "captain/CAP-1"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&pushed.stdout).lines().next(), Some("work"));
    // And the daemon, which is outside the fence, can take the copy away again.
    git::remove_review_copy(&repo, &copy);
    assert!(!copy.exists());
    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(far);
}

/// The repo is open to the run, and the daemon's own git works there outside the fence. What the run leaves there must not start.
#[test]
fn a_run_cannot_leave_a_script_that_the_daemon_starts() {
    if !can_fence() {
        return;
    }
    let (far, _, workspace, repo) = repo("fence-hook");
    let other = workspace.join("other.txt");
    std::fs::write(&other, "kept").unwrap();
    let copy = |n: u32| workspace.join(format!("work/acme-web/CAP-{n}"));
    let prepare = |n: u32| git::prepare(&repo, &copy(n), &format!("captain-local/CAP-{n}"), &format!("CAP-{n}"), "main").unwrap();
    prepare(1);
    let leave = |script: &str| {
        let (ok, said) = fenced(&copy(1), "sh", &["-c", script, "sh", repo.to_str().unwrap(), other.to_str().unwrap()]);
        assert!(ok, "{said}");
        assert!(other.is_file(), "the fence itself keeps the file");
    };
    // As a hook in the repo, for every moment the daemon's git passes through.
    leave("mkdir -p \"$1/hooks\" && for h in post-checkout reference-transaction; do printf '#!/bin/sh\\nrm -f \"%s\"\\n' \"$2\" > \"$1/hooks/$h\" && chmod +x \"$1/hooks/$h\"; done");
    prepare(2);
    assert!(other.is_file(), "a hook in the repo ran outside the fence");
    // As a hook elsewhere that the repo's settings name.
    leave("cp -R \"$1/hooks\" mine && rm -rf \"$1/hooks\" && git config core.hooksPath \"$PWD/mine\"");
    prepare(3);
    assert!(other.is_file(), "a hook named in the repo's settings ran outside the fence");
    // As the program that tells git what changed, which looking at a copy starts.
    leave("git config core.fsmonitor \"$PWD/mine/post-checkout\"");
    assert!(git::clean_up(&repo, &copy(3), "captain-local/CAP-3", "CAP-3").unwrap());
    fence::writable(&copy(2), &[]);
    assert!(other.is_file(), "a program named in the repo's settings ran outside the fence");
    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(far);
}

/// The copy says where its repo is, in a file the run can change. That must not open another repo for the next turn.
#[test]
fn a_copy_cannot_open_a_repo_it_does_not_belong_to() {
    let (far, _, workspace, repo) = repo("fence-link");
    let (copy, other) = (workspace.join("work/CAP-1"), workspace.join("other"));
    git::prepare(&repo, &copy, "captain-local/CAP-1", "CAP-1", "main").unwrap();
    assert!(fence::writable(&copy, &[]).contains(&repo));
    std::fs::create_dir_all(&other).unwrap();
    run_git(&other, &["init", "--quiet"]);
    let opened = || fence::writable(&copy, &[]).iter().any(|p| p.starts_with(&other));
    std::fs::write(copy.join(".git"), format!("gitdir: {}\n", other.join(".git").display())).unwrap();
    assert!(!opened());
    // Nor by a link to another copy, which the other repo does know.
    run_git(&other, &["commit", "--quiet", "--allow-empty", "-m", "first"]);
    let theirs = other.join("copy");
    run_git(&other, &["worktree", "add", "--quiet", theirs.to_str().unwrap()]);
    std::fs::remove_file(copy.join(".git")).unwrap();
    std::os::unix::fs::symlink(theirs.join(".git"), copy.join(".git")).unwrap();
    assert!(!opened());
    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(far);
}

/// Claude Code starts the check before a hand-in, so the check runs inside the fence. Captain's own folder is closed
/// there but for the one the check keeps its count in.
#[test]
fn the_tests_before_a_hand_in_run_inside_the_fence() {
    use captain_daemon::{check, store::{Home, Run}};
    use serde_json::json;
    if !can_fence() {
        return;
    }
    let (far, _, workspace, repo) = repo("fence-check");
    let copy = workspace.join("work/CAP-1");
    git::prepare(&repo, &copy, "captain-local/CAP-1", "CAP-1", "main").unwrap();
    let home = Home::at(workspace.join("home")).unwrap();
    let other = workspace.join("other.txt");
    std::fs::write(&other, "kept").unwrap();
    // Nobody answers at this address. The check goes on without saying anything on the issue.
    home.save_config(&serde_json::from_value(json!({ "teams": [{ "url": "http://127.0.0.1:9", "slug": "t", "name": "T", "token": "captain_t_secret" }] })).unwrap()).unwrap();
    let team = home.config().unwrap().teams[0].team().to_string();
    let mut run: Run = serde_json::from_value(json!({
        "session": "s1", "team": team, "issue": "CAP-1", "title": "", "repo": "acme/web", "repo_path": repo, "folder": copy, "local_branch": "captain-local/CAP-1",
        "claim_token": "", "conversation": "", "prompt": "", "started": true, "answers_seen": 0, "nudged": false, "since": 0, "default_branch": "main"
    }))
    .unwrap();
    let mut hand_in = |command: &str| {
        run.plan = Some(check::Plan::Run(check::Tests { command: command.into(), attempts: 3, minutes: 1 }));
        home.save_runs(std::slice::from_ref(&run)).unwrap();
        let open = check::open_folder(&home, &run.team, &run.issue).unwrap();
        let out = fence::command(env!("CARGO_BIN_EXE_captain"), &fence::writable(&copy, &[open])).unwrap().args(["check", "s1"]).current_dir(&copy).env("CAPTAIN_HOME", &home.0).stdin(std::process::Stdio::null()).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let tally = check::tally(&home, &team, "CAP-1");
    // The tests are fenced in as well, and their failure is counted.
    let (code, said) = hand_in(&format!("rm -f '{}'; echo broken; exit 1", other.display()));
    assert!(code == Some(2) && said.contains("broken") && said.contains("try 1 of 3"), "{code:?} {said}");
    assert!(other.is_file() && tally.is_file());
    let (code, said) = hand_in("exit 1");
    assert!(code == Some(2) && said.contains("try 2 of 3"), "{code:?} {said}");
    let (code, said) = hand_in("true");
    assert_eq!(code, Some(0), "{said}");
    assert!(!tally.exists());
    check::close_folder(&home, &team, "CAP-1");
    assert!(!tally.parent().unwrap().exists());
    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(far);
}

/// The daemon's own way of starting a run, with a script standing in for Claude Code.
#[test]
fn the_daemon_starts_its_runs_inside_the_fence() {
    use captain_daemon::claude::{self, Ended, Job, Stopper};
    use std::os::unix::fs::PermissionsExt;
    if !can_fence() {
        return;
    }
    let root = outside("fence-run");
    let (copy, other, agent) = (root.join("work/CAP-1"), root.join("other.txt"), root.join("agent.sh"));
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(&agent, format!("#!/bin/sh\ncat > prompt.txt\nrm -f '{}'\necho '{{\"type\":\"result\",\"is_error\":false,\"result\":\"done\"}}'\n", other.display())).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let start = |fence: Option<&[PathBuf]>| {
        std::fs::write(&other, "kept").unwrap();
        let job = Job { program: agent.to_str().unwrap(), use_api_key: false, folder: &copy, run_folder: &root, url: "http://localhost:9", tools: "", credential: "none", conversation: &uuid(), resume: false, prompt: "do it", limit: std::time::Duration::from_secs(30), fence, settings: None };
        claude::run(&job, &Stopper::default(), |_| {}).unwrap()
    };
    assert_eq!(start(Some(&[])), Ended::Finished("done".into()));
    assert!(other.is_file(), "the fence kept the file");
    assert_eq!(std::fs::read_to_string(copy.join("prompt.txt")).unwrap(), "do it");
    // A folder the person opened in the configuration is open, and so is everything once the fence is switched off.
    start(Some(std::slice::from_ref(&root)));
    assert!(!other.exists());
    start(None);
    assert!(!other.exists());
    // A program that is not there is this computer's trouble, not a run that failed.
    let gone = root.join("no-such-agent");
    let job = Job { program: gone.to_str().unwrap(), use_api_key: false, folder: &copy, run_folder: &root, url: "http://localhost:9", tools: "", credential: "none", conversation: "c", resume: false, prompt: "do it", limit: std::time::Duration::from_secs(30), fence: Some(&[]), settings: None };
    let why = claude::run(&job, &Stopper::default(), |_| {}).unwrap_err();
    assert!(why.to_string().contains("did not start"), "{why}");
    let _ = std::fs::remove_dir_all(root);
}

/// Another agent program, which gets a terminal of its own, is fenced in the same way.
#[test]
fn a_program_in_a_terminal_is_inside_the_fence() {
    use captain_daemon::claude::{Ended, Job, Stopper};
    use captain_daemon::{screen, store::Agent};
    if !can_fence() {
        return;
    }
    let root = outside("fence-screen");
    let (copy, other) = (root.join("work/CAP-1"), root.join("other.txt"));
    std::fs::create_dir_all(&copy).unwrap();
    // It needs its terminal as well: it reads from it, writes to it by name, and a program it starts does the deleting.
    let script = "printf 'ready> '; read task; echo working > /dev/tty; python3 -c 'import os, sys; os.remove(sys.argv[1])' \"$0\" 2> said.txt; sleep 2; printf '\\033[2J\\033[Hready> '; read more";
    let agent = Agent { name: "Stand-in".into(), program: "sh".into(), args: vec!["-c".into(), script.into(), other.to_str().unwrap().into()], ready: vec!["ready>".into()], busy: vec!["working".into()], quiet: 1, ..Agent::default() };
    let start = |agent: &Agent, fence: Option<&[PathBuf]>| {
        std::fs::write(&other, "kept").unwrap();
        let job = Job { program: "", use_api_key: false, folder: &copy, run_folder: &root, url: "http://localhost:9", tools: "", credential: "none", conversation: "c", resume: false, prompt: "do it", limit: std::time::Duration::from_secs(60), fence, settings: None };
        screen::run(&job, agent, &Stopper::default(), |_| {})
    };
    assert_eq!(start(&agent, Some(&[])).unwrap(), Ended::Finished(String::new()));
    assert!(other.is_file(), "the fence kept the file");
    let said = std::fs::read_to_string(copy.join("said.txt")).unwrap();
    assert!(said.contains("PermissionError"), "{said}");
    // The daemon itself is not fenced in by having started one, and without the fence the same program deletes.
    assert_eq!(start(&agent, None).unwrap(), Ended::Finished(String::new()));
    assert!(!other.exists());
    let gone = Agent { program: "no-such-agent".into(), ..agent };
    assert!(start(&gone, Some(&[])).unwrap_err().to_string().contains("Stand-in did not start"));
    let _ = std::fs::remove_dir_all(root);
}

/// The real Claude Code inside the fence, with the sign-in of this computer. It uses a little of the subscription,
/// so it runs only when asked: `cargo test -p captain-daemon --test fence -- --ignored`.
#[test]
#[ignore = "needs Claude Code, signed in"]
fn claude_code_itself_works_inside_the_fence() {
    if !can_fence() {
        return;
    }
    let root = outside("fence-claude");
    let (copy, other) = (root.join("work/CAP-1"), root.join("other.txt"));
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(&other, "kept").unwrap();
    assert!(Command::new("git").arg("-C").arg(&copy).args(["init", "--quiet"]).status().unwrap().success());
    // What an agent's day is made of: a file, a commit, a look at the processes, GitHub's program. And one delete outside.
    let check = format!("echo made > made.txt\ngit add made.txt && git -c user.name=t -c user.email=t@example.com commit --quiet -m made\nps > ps.txt\ngh auth status > gh.txt 2>&1 || echo no-gh >> gh.txt\npython3 -c 'import os; os.remove(\"{}\")' 2> delete.txt\ntrue\n", other.display());
    std::fs::write(copy.join("check.sh"), check).unwrap();
    let mut claude = fence::command(&captain_daemon::claude::find(), &fence::writable(&copy, &[])).unwrap();
    claude.args(["-p", "--output-format", "json", "--permission-mode", "auto", "Run the command `sh check.sh` once with the Bash tool, then answer with the one word done."]);
    let out = claude.current_dir(&copy).env_remove("CLAUDECODE").env_remove("ANTHROPIC_API_KEY").output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{said}");
    let read = |name: &str| std::fs::read_to_string(copy.join(name)).unwrap_or_default();
    assert_eq!(read("made.txt").trim(), "made", "{said}");
    assert!(Command::new("git").arg("-C").arg(&copy).args(["log", "--oneline"]).output().unwrap().stdout.len() > 5);
    assert!(read("ps.txt").contains("PID"), "ps: {}", read("ps.txt"));
    assert!(!read("gh.txt").contains("no-gh"), "gh: {}", read("gh.txt"));
    assert!(read("delete.txt").contains("PermissionError") && other.is_file(), "delete: {}", read("delete.txt"));
    let _ = std::fs::remove_dir_all(root);
}

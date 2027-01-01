//! Real pushes from a real copy, started by a Python program the way an agent's script would start them,
//! and the stand-in for `gh` in front of a pretend `gh`.
#![cfg(unix)]

use captain_daemon::claude::{self, Ended, Job, Stopper};
use captain_daemon::{git, hooks, uuid};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("captain {name} {}", uuid()));
    std::fs::create_dir_all(&root).unwrap();
    root.canonicalize().unwrap()
}

fn run(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(folder).args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn program(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A Python program that pushes, as a file written first and run afterwards.
fn python_pushes(copy: &Path, args: &[&str]) -> Output {
    let script = copy.parent().unwrap().join(format!("push-{}.py", uuid()));
    std::fs::write(&script, "import subprocess, sys\nsys.exit(subprocess.run(['git', 'push', *sys.argv[1:]]).returncode)\n").unwrap();
    Command::new("python3").arg(&script).args(args).current_dir(copy).output().expect("python3 is needed for this test")
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_python_program_cannot_force_push_or_push_to_the_default_branch() {
    let root = root("pushes");
    let (origin, repo, copy) = (root.join("origin.git"), root.join("repos/acme/web.git"), root.join("work/GAL-1-abcdef"));
    std::fs::create_dir_all(&origin).unwrap();
    run(&origin, &["init", "--quiet", "--bare", "--initial-branch=main"]);
    let seed = root.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    run(&seed, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(seed.join("a.txt"), "a").unwrap();
    run(&seed, &["add", "."]);
    run(&seed, &["commit", "--quiet", "-m", "first"]);
    run(&seed, &["push", "--quiet", origin.to_str().unwrap(), "main"]);
    std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
    run(&root, &["clone", "--quiet", "--bare", origin.to_str().unwrap(), repo.to_str().unwrap()]);

    // The copy is made the way the daemon makes it.
    let tools = hooks::install(&root.join("home with a space")).unwrap();
    git::prepare(&repo, &copy, "captain-local/GAL-1-abcdef", "GAL-1", "main", Some(&tools.hooks)).unwrap();
    let on_github = |branch: &str| run(&origin, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]);
    let commit = |text: &str| {
        std::fs::write(copy.join("work.txt"), text).unwrap();
        run(&copy, &["add", "."]);
        run(&copy, &["commit", "--quiet", "-m", text]);
        run(&copy, &["rev-parse", "HEAD"])
    };
    let mine = "HEAD:refs/heads/captain/GAL-1";

    // The push an agent is told to make goes through, the first time and when it adds commits.
    let first = commit("one");
    assert!(python_pushes(&copy, &["--quiet", "origin", mine]).status.success());
    let second = commit("two");
    let out = python_pushes(&copy, &["--quiet", "origin", mine]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(on_github("captain/GAL-1"), second);

    // A push to the default branch is refused, by name and with force.
    let main = on_github("main");
    for args in [&["origin", "HEAD:main"][..], &["origin", "HEAD:refs/heads/main"], &["--force", "origin", "HEAD:main"], &["origin", mine, "HEAD:main"]] {
        let out = python_pushes(&copy, args);
        assert!(!out.status.success() && said(&out).contains("Captain refused this push") && said(&out).contains("default branch"), "{args:?}: {}", said(&out));
        assert_eq!(on_github("main"), main, "{args:?}");
    }

    // A force push that drops a commit is refused in each of its spellings, and so is deleting the branch.
    run(&copy, &["reset", "--quiet", "--hard", &first]);
    let rewritten = commit("another two");
    let (plus, lease) = (format!("+{mine}"), format!("--force-with-lease=refs/heads/captain/GAL-1:{second}"));
    for args in [&["--force", "origin", mine][..], &["-f", "origin", mine], &[&lease, "origin", mine], &["origin", &plus], &["--delete", "origin", "captain/GAL-1"], &["origin", ":captain/GAL-1"]] {
        let out = python_pushes(&copy, args);
        assert!(!out.status.success() && said(&out).contains("Captain refused this push"), "{args:?}: {}", said(&out));
        assert_eq!(on_github("captain/GAL-1"), second, "{args:?}");
    }
    // The same from a program that sets git's own switch for skipping hooks on commits, which does not reach a push.
    let out = Command::new("python3").args(["-c", "import subprocess, sys\nsys.exit(subprocess.call('git push -f origin HEAD:refs/heads/captain/GAL-1', shell=True))"]).current_dir(&copy).output().unwrap();
    assert!(!out.status.success() && said(&out).contains("force push"), "{}", said(&out));
    assert_ne!(on_github("captain/GAL-1"), rewritten);

    // The way out that the hook names works: merge, and push without force.
    run(&copy, &["merge", "--quiet", "-m", "merge", &second, "-X", "ours"]);
    let out = python_pushes(&copy, &["--quiet", "origin", mine]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(on_github("captain/GAL-1"), run(&copy, &["rev-parse", "HEAD"]));

    // The repo's own hooks still run, after Captain's check and with what git gave them.
    let theirs = root.join("their hooks");
    program(&theirs.join("pre-commit"), &format!("#!/bin/sh\necho committed >> '{}'\n", root.join("seen.txt").display()));
    program(&theirs.join("pre-push"), &format!("#!/bin/sh\necho \"$1\" >> '{0}'\ncat >> '{0}'\n", root.join("seen.txt").display()));
    run(&repo, &["config", "core.hooksPath", theirs.to_str().unwrap()]);
    let third = commit("three");
    assert!(python_pushes(&copy, &["--quiet", "origin", mine]).status.success());
    let seen = std::fs::read_to_string(root.join("seen.txt")).unwrap();
    assert!(seen.starts_with("committed\norigin\n") && seen.contains(&format!("HEAD {third} refs/heads/captain/GAL-1 ")), "{seen}");
    assert!(!python_pushes(&copy, &["origin", "HEAD:main"]).status.success());
    assert_eq!(std::fs::read_to_string(root.join("seen.txt")).unwrap(), seen, "a refused push must not reach the repo's own hook");

    // Another copy of the same repo, such as the person's own, keeps its hooks and may push where it likes.
    let other = root.join("their own copy");
    run(&repo, &["worktree", "add", "--quiet", "-b", "own", other.to_str().unwrap(), "refs/heads/main"]);
    assert_eq!(run(&other, &["config", "--get", "core.hooksPath"]), theirs.to_str().unwrap());
    // A reviewer's copy has the hook as well.
    let review = root.join("work/review-1");
    git::review_copy(&repo, &review, "captain/GAL-1", &third, "main", Some(&tools.hooks)).unwrap();
    let out = python_pushes(&review, &["origin", "HEAD:main"]);
    assert!(!out.status.success() && said(&out).contains("Captain refused this push"), "{}", said(&out));
    assert_eq!(on_github("main"), main);
    git::remove_review_copy(&repo, &review);

    // A copy that was deleted and made again for a run that goes on has the hook again, with or without the name of the
    // default branch, which Captain does not know for a repo that is no longer linked.
    for default_branch in [None, Some("main")] {
        std::fs::remove_dir_all(&copy).unwrap();
        git::restore(&repo, &copy, "captain-local/GAL-1-abcdef", "GAL-1", default_branch, Some(&tools.hooks)).unwrap();
        let before = on_github("captain/GAL-1");
        let out = python_pushes(&copy, &["--force", "origin", &format!("{first}:refs/heads/captain/GAL-1")]);
        assert!(!out.status.success() && said(&out).contains("force push"), "{default_branch:?}: {}", said(&out));
        assert_eq!(on_github("captain/GAL-1"), before);
    }
    let out = python_pushes(&copy, &["origin", "HEAD:main"]);
    assert!(!out.status.success() && said(&out).contains("default branch"), "{}", said(&out));
    assert_eq!(on_github("main"), main);

    // A finished copy is still removed, with its settings.
    run(&repo, &["fetch", "--quiet", "origin", "+refs/heads/captain/GAL-1:refs/remotes/origin/captain/GAL-1"]);
    assert!(git::clean_up(&repo, &copy, "captain-local/GAL-1-abcdef", "GAL-1").unwrap());
    assert!(!copy.exists());
    assert_eq!(run(&repo, &["rev-parse", "--is-bare-repository"]), "true");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_stand_in_for_gh_refuses_merges_and_passes_the_rest_on() {
    let root = root("gh");
    let tools = hooks::install(&root.join("home")).unwrap();
    let asked = root.join("asked.txt");
    program(&root.join("real/gh"), &format!("#!/bin/sh\necho \"$@\" >> '{}'\n", asked.display()));
    std::fs::write(root.join("merge.graphql"), "mutation { mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }").unwrap();
    std::fs::write(root.join("query.graphql"), "query { viewer { login } }").unwrap();
    // As a run gets it: the stand-in first, the real one somewhere behind.
    let path = std::env::join_paths([tools.bin.clone(), root.join("real"), "/usr/bin".into(), "/bin".into()]).unwrap();
    let gh = |args: &[&str]| Command::new("gh").args(args).env("PATH", &path).current_dir(&root).output().unwrap();

    for refused in [
        &["pr", "merge", "12", "--squash"][..],
        &["pr", "merge"],
        &["pr", "-R", "acme/web", "merge", "12", "--auto"],
        &["api", "-X", "PUT", "repos/acme/web/pulls/12/merge"],
        &["api", "--method=put", "/repos/acme/web/pulls/12/merge", "-f", "merge_method=squash"],
        &["api", "repos/acme/web/pulls/12/merge", "-f", "merge_method=squash"],
        &["api", "repos/acme/web/merges", "-f", "base=main", "-f", "head=captain/GAL-1"],
        &["api", "graphql", "-f", "query=mutation { mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }"],
        &["api", "graphql", "-F", "query=@merge.graphql"],
        &["api", "graphql", "--input", "merge.graphql"],
        &["api", "graphql", "-f", "query=mutation { enablePullRequestAutoMerge(input: {pullRequestId: \"x\"}) { clientMutationId } }"],
        &["api", "-XDELETE", "repos/acme/web/git/refs/heads/main"],
        &["api", "-X", "PATCH", "repos/acme/web/git/refs/heads/main", "-f", "sha=abc", "-F", "force=true"],
    ] {
        let out = gh(refused);
        assert!(!out.status.success() && said(&out).contains("Captain refused this"), "{refused:?}: {}", said(&out));
    }
    assert!(!asked.exists(), "a refused call reached gh: {:?}", std::fs::read_to_string(&asked));

    let passed: &[&[&str]] = &[
        &["pr", "create", "--title", "merge the two lists", "--body", "pr merge"],
        &["pr", "view", "12", "--json", "mergeable"],
        &["api", "repos/acme/web/pulls/12/merge"],
        &["api", "repos/acme/web/pulls/12", "-X", "PATCH", "-f", "title=About /pulls/12/merge"],
        &["api", "graphql", "-F", "query=@query.graphql"],
        &["api", "-X", "PATCH", "repos/acme/web/git/refs/heads/captain/GAL-1", "-f", "sha=abc"],
        &["auth", "git-credential", "get"],
        &["release", "create", "v1.0.0", "--draft"],
    ];
    for args in passed {
        let out = gh(args);
        assert!(out.status.success(), "{args:?}: {}", said(&out));
    }
    assert_eq!(std::fs::read_to_string(&asked).unwrap().lines().collect::<Vec<_>>(), passed.iter().map(|args| args.join(" ")).collect::<Vec<_>>());

    // Without a real gh the stand-in says so, and does not call itself for ever.
    // GitHub's own computers have a gh among the system's programs, so this PATH holds only the one program the stand-in needs.
    let dirname = ["/usr/bin/dirname", "/bin/dirname"].into_iter().find(|p| Path::new(p).exists()).unwrap();
    std::os::unix::fs::symlink(dirname, root.join("home/dirname")).unwrap();
    let alone = std::env::join_paths([tools.bin.clone(), root.join("home")]).unwrap();
    let out = Command::new(tools.bin.join("gh")).args(["pr", "list"]).env("PATH", &alone).output().unwrap();
    assert_eq!(out.status.code(), Some(127), "{}", said(&out));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_run_finds_the_stand_in_before_the_real_gh() {
    let root = root("run");
    let tools = hooks::install(&root.join("home")).unwrap();
    // Stands in for Claude Code: it says which gh its commands would start, and tries to merge.
    let agent = root.join("agent");
    program(&agent, "#!/bin/sh\ncat > /dev/null\ncommand -v gh > which.txt\ngh pr merge 7 2> refused.txt\necho $? >> refused.txt\necho '{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\"}'\n");
    let folder = root.join("copy");
    std::fs::create_dir_all(&folder).unwrap();
    let job = Job {
        program: agent.to_str().unwrap(),
        use_api_key: false,
        folder: &folder,
        run_folder: &root,
        url: "http://localhost:1",
        default_branch: "main",
        tools: "",
        credential: "captain_x_y",
        conversation: &uuid(),
        resume: false,
        prompt: "hello",
        limit: Duration::from_secs(30),
        first_on_path: Some(&tools.bin),
        settings: None,
    };
    assert_eq!(claude::run(&job, &Stopper::default(), |_| {}).unwrap(), Ended::Finished("ok".into()));
    assert_eq!(std::fs::read_to_string(folder.join("which.txt")).unwrap().trim(), tools.bin.join("gh").to_str().unwrap());
    let refused = std::fs::read_to_string(folder.join("refused.txt")).unwrap();
    assert!(refused.contains("Captain refused this: it merges a pull request") && refused.trim().ends_with('1'), "{refused}");
    let _ = std::fs::remove_dir_all(root);
}

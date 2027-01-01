//! Gives each run its own copy of the repo, beside the person's own files and without touching them.

use crate::Result;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    git_with(folder, args, "")
}

/// Runs git with text to read, for lists that can be too long for a command line.
fn git_with(folder: &Path, args: &[&str], input: &str) -> Result<String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(folder)
        // Give up on a line that carries nothing, instead of waiting for ever.
        .args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=30"])
        .args(args)
        // Fail instead of waiting for a password nobody can type.
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if input.is_empty() { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git did not start: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // git reads the whole list before it answers. If it stops early, its own message says why.
        let _ = stdin.write_all(input.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| format!("git did not finish: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!("git {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// `owner/name` from any of the usual forms of a GitHub address.
pub fn github_name(remote: &str) -> Option<String> {
    let rest = remote.trim().trim_end_matches('/').trim_end_matches(".git");
    let (_, path) = rest.rsplit_once("github.com")?;
    let path = path.trim_start_matches([':', '/']);
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(owner), Some(name), None) => Some(format!("{owner}/{name}")),
        _ => None,
    }
}

/// The top folder of the repo at this path, and its GitHub name if `origin` is on GitHub.
pub fn inspect(path: &Path) -> Result<(PathBuf, Option<String>)> {
    let top = git(path, &["rev-parse", "--show-toplevel"])?;
    let name = git(path, &["remote", "get-url", "origin"]).ok().and_then(|r| github_name(&r));
    Ok((PathBuf::from(top), name))
}

/// The branch on GitHub for an issue. Every run of the issue continues the same one.
pub fn remote_branch(issue: &str) -> String {
    format!("captain/{issue}")
}

/// Makes a fresh copy that starts from earlier work on the issue if there is any, else from the default branch.
/// Says whether there was earlier work.
pub fn prepare(repo: &Path, folder: &Path, local_branch: &str, issue: &str, default_branch: &str) -> Result<bool> {
    let earlier = remote_branch(issue);
    let fetch = |branch: &str| git(repo, &["fetch", "--quiet", "origin", &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}")]);
    let found = !git(repo, &["ls-remote", "--heads", "origin", &format!("refs/heads/{earlier}")])?.is_empty();
    let start = if found { earlier.as_str() } else { default_branch };
    fetch(start)?;
    if found {
        fetch(default_branch)?;
    }
    std::fs::create_dir_all(folder.parent().unwrap_or(folder)).map_err(|e| e.to_string())?;
    let folder = folder.to_str().ok_or("The folder name is not plain text")?;
    git(repo, &["worktree", "add", "--quiet", "--no-track", "-b", local_branch, folder, &format!("refs/remotes/origin/{start}")])?;
    Ok(found)
}

/// Makes the copy of a run again after it was removed, at the same place, so that its conversation can go on there.
/// It starts from the run's own branch if the repo still has it, which keeps commits that were never pushed.
/// Says what it started from.
pub fn restore(repo: &Path, folder: &Path, local_branch: &str, issue: &str, default_branch: Option<&str>) -> Result<&'static str> {
    let _ = git(repo, &["worktree", "prune"]);
    if git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{local_branch}")]).is_err() {
        let earlier = prepare(repo, folder, local_branch, issue, default_branch.ok_or("Its repo is no longer linked to the team")?)?;
        return Ok(if earlier { "the work you pushed" } else { "the default branch, because nothing was pushed" });
    }
    std::fs::create_dir_all(folder.parent().unwrap_or(folder)).map_err(|e| e.to_string())?;
    git(repo, &["worktree", "add", "--quiet", folder.to_str().ok_or("The folder name is not plain text")?, local_branch])?;
    Ok("your last commit")
}

/// Gets the newest version of one branch from GitHub.
pub fn fetch_branch(repo: &Path, branch: &str) -> Result<()> {
    git(repo, &["fetch", "--quiet", "origin", &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}")]).map(|_| ())
}

/// A file at the top of the repo as it is on a branch on GitHub, as last fetched. Nothing, when the branch has no such file.
pub fn file_on(repo: &Path, branch: &str, file: &str) -> Result<Option<String>> {
    let at = format!("refs/remotes/origin/{branch}");
    if git(repo, &["ls-tree", "--full-tree", "--name-only", &at, "--", file])?.is_empty() {
        return Ok(None);
    }
    git(repo, &["show", &format!("{at}:{file}")]).map(Some)
}

/// Why the files in a copy are not what is on the issue's branch on GitHub. Nothing, when they are the same.
/// An issue that needed no change has no branch, and then the copy must hold nothing but the default branch.
pub fn not_handed_in(repo: &Path, folder: &Path, issue: &str, default_branch: &str) -> Result<Option<String>> {
    let changed = git(folder, &["status", "--porcelain"])?;
    if !changed.is_empty() {
        let files: Vec<&str> = changed.lines().take(20).collect();
        return Ok(Some(format!("These files are not committed:\n{}", files.join("\n"))));
    }
    let branch = remote_branch(issue);
    let head = git(folder, &["rev-parse", "HEAD"])?;
    // GitHub is asked, because a repo that Captain fetched itself does not note what a push sent.
    let there = git(repo, &["ls-remote", "origin", &format!("refs/heads/{branch}")])?;
    Ok(match there.split_whitespace().next() {
        Some(pushed) if pushed == head => None,
        Some(pushed) => Some(format!("Your last commit is {head}, but {branch} on GitHub is at {pushed}.")),
        None if git(folder, &["merge-base", "--is-ancestor", "HEAD", &format!("refs/remotes/origin/{default_branch}")]).is_ok() => None,
        None => Some(format!("Your commits are not on GitHub: there is no branch {branch}.")),
    })
}

/// A copy of the repo at one commit of a pull request, for a reviewer to read. Nothing is committed in it.
pub fn review_copy(repo: &Path, folder: &Path, branch: &str, head: &str) -> Result<()> {
    // Both come from Captain and end up in a command, so they must look like what they are.
    if head.len() < 7 || !head.chars().all(|c| c.is_ascii_hexdigit()) || branch.starts_with('-') || branch.contains([' ', ':', '\\']) {
        return Err("The pull request's branch or commit has an unusual name".into());
    }
    git(repo, &["fetch", "--quiet", "origin", &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}")])?;
    std::fs::create_dir_all(folder.parent().unwrap_or(folder)).map_err(|e| e.to_string())?;
    git(repo, &["worktree", "add", "--quiet", "--detach", folder.to_str().ok_or("The folder name is not plain text")?, head]).map(|_| ())
}

/// Removes a reviewer's copy. It holds no work of anyone's, so whatever a review left in it goes too.
pub fn remove_review_copy(repo: &Path, folder: &Path) {
    let _ = git(repo, &["worktree", "remove", "--force", folder.to_str().unwrap_or_default()]);
    let _ = git(repo, &["worktree", "prune"]);
}

/// The repo a copy belongs to, as git names it: the folder of a repo without files, or the `.git` folder of an ordinary one.
pub fn home(folder: &Path) -> Result<PathBuf> {
    let found = git(folder, &["rev-parse", "--git-common-dir"])?;
    folder.join(found).canonicalize().map_err(|e| e.to_string())
}

/// Asks GitHub what it has now, so that nothing is decided from what this computer remembers.
/// With a default branch, that local branch is moved to GitHub's, and whatever else was in it is lost. So it is only
/// given for a repo the daemon fetched itself, never for one a person added.
/// Gives back the last commit of every pull request: GitHub keeps those after their branch is deleted.
pub fn refresh(repo: &Path, default_branch: Option<&str>) -> Result<HashSet<String>> {
    git(repo, &["fetch", "--quiet", "--prune", "origin", "+refs/heads/*:refs/remotes/origin/*"])?;
    if let Some(branch) = default_branch
        && git(repo, &["rev-parse", "--is-bare-repository"]).is_ok_and(|bare| bare == "true")
    {
        // git refuses this while a copy has the branch checked out, which is right.
        let _ = git(repo, &["fetch", "--quiet", "origin", &format!("+refs/heads/{branch}:refs/heads/{branch}")]);
    }
    let pulls = git(repo, &["ls-remote", "origin", "refs/pull/*/head"])?;
    Ok(pulls.lines().filter_map(|line| line.split_whitespace().next()).map(str::to_string).collect())
}

/// How many commits up to this one GitHub did not have when `refresh` last asked, in any branch or pull request.
/// A pull request counts with all its commits, because GitHub keeps them after the branch is deleted.
fn not_on_github(repo: &Path, commit: &str, pulls: &HashSet<String>) -> Result<usize> {
    let number = |found: String| found.parse::<usize>().map_err(|e| e.to_string());
    let missing = number(git(repo, &["rev-list", "--count", commit, "--not", "--remotes=origin"])?)?;
    if missing == 0 || pulls.is_empty() || pulls.contains(commit) {
        return Ok(if pulls.contains(commit) { 0 } else { missing });
    }
    let list = |before: &str| pulls.iter().map(|tip| format!("{before}{tip}\n")).collect::<String>();
    let count = || git_with(repo, &["rev-list", "--count", commit, "--not", "--remotes=origin", "--not", "--stdin"], &list("^"));
    // git refuses a commit it does not know. Then the pull requests are fetched, without giving them a name in the
    // repo: it may be a person's own, and they would see every one of them in it.
    number(count().or_else(|_| {
        git_with(repo, &["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--stdin", "origin"], &list(""))?;
        count()
    })?)
}

fn count(n: usize, one: &str, more: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {more}") }
}

/// Why a copy cannot go although GitHub was not asked: it has files that are not committed.
pub fn uncommitted(folder: &Path) -> Result<Option<String>> {
    let changed = git(folder, &["status", "--porcelain"])?.lines().count();
    Ok((changed > 0).then(|| format!("{} not committed", count(changed, "file is", "files are"))))
}

/// Removes the copy, but only if everything in it is on GitHub as `refresh` just found it. Otherwise says why it stays.
/// The copy's branch stays, marked as pushed, until `remove_branch` is asked.
pub fn clean_up(folder: &Path, pulls: &HashSet<String>) -> Result<Option<String>> {
    if let Some(why) = uncommitted(folder)? {
        return Ok(Some(why));
    }
    let repo = home(folder)?;
    let head = git(folder, &["rev-parse", "HEAD"])?;
    match not_on_github(&repo, &head, pulls) {
        Ok(0) => {}
        Ok(ahead) => return Ok(Some(format!("{} not pushed to GitHub", count(ahead, "commit was", "commits were")))),
        Err(why) => return Ok(Some(format!("GitHub could not be asked whether it has this work. {why}"))),
    }
    let branch = git(folder, &["branch", "--show-current"]).unwrap_or_default();
    // Without --force, git itself refuses if something is left after all.
    git(&repo, &["worktree", "remove", folder.to_str().ok_or("The folder name is not plain text")?])?;
    let _ = git(&repo, &["worktree", "prune"]);
    if !branch.is_empty() {
        // GitHub may delete its branch after a merge. This remembers that the commit was there.
        let _ = git(&repo, &["config", &format!("branch.{branch}.{PUSHED}"), &head]);
    }
    Ok(None)
}

const PUSHED: &str = "captainpushed";
const LOCAL: &str = "captain-local/";

/// The local branches of runs whose copy is gone, as `captain-local/<issue>-<run>`.
pub fn branches_without_copy(repo: &Path) -> Vec<String> {
    let _ = git(repo, &["worktree", "prune"]);
    let listed = git(repo, &["for-each-ref", "--format=%(refname:short) %(worktreepath)", &format!("refs/heads/{LOCAL}")]).unwrap_or_default();
    listed.lines().filter_map(|line| line.trim().split_once(' ').map_or(Some(line.trim()), |_| None)).filter(|b| !b.is_empty()).map(str::to_string).collect()
}

/// Removes the local branch of a run, but only if its last commit reached GitHub. Says whether it was removed.
pub fn remove_branch(repo: &Path, branch: &str, pulls: &HashSet<String>) -> bool {
    if !branch.starts_with(LOCAL) {
        return false;
    }
    let Ok(tip) = git(repo, &["rev-parse", &format!("refs/heads/{branch}")]) else { return false };
    let marked = git(repo, &["config", "--get", &format!("branch.{branch}.{PUSHED}")]).is_ok_and(|pushed| pushed == tip);
    // git refuses a branch that a copy still uses, and forgets the mark with the branch.
    (marked || not_on_github(repo, &tip, pulls) == Ok(0)) && git(repo, &["branch", "--quiet", "-D", branch]).is_ok()
}

/// The issue a copy or a local branch was made for, from its name: `GAL-12-abc123` is `GAL-12`.
pub fn issue_of(name: &str) -> Option<&str> {
    let (issue, run) = name.strip_prefix(LOCAL).unwrap_or(name).rsplit_once('-')?;
    let (key, number) = issue.split_once('-')?;
    (!key.is_empty() && key.chars().all(|c| c.is_ascii_uppercase()) && number.parse::<u32>().is_ok() && !run.is_empty()).then_some(issue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_names() {
        for remote in ["git@github.com:acme/web.git", "https://github.com/acme/web", "ssh://git@github.com/acme/web.git/", "https://x@github.com/acme/web.git"] {
            assert_eq!(github_name(remote).as_deref(), Some("acme/web"), "{remote}");
        }
        assert_eq!(github_name("https://gitlab.com/acme/web"), None);
        assert_eq!(github_name("/srv/web.git"), None);
    }

    #[test]
    fn names_give_the_issue() {
        assert_eq!(issue_of("GAL-12-abc123"), Some("GAL-12"));
        assert_eq!(issue_of("captain-local/CAP-2-d42f38"), Some("CAP-2"));
        for other in ["review-abc123def456", "GAL-12", "notes", "gal-1-abc123"] {
            assert_eq!(issue_of(other), None, "{other}");
        }
    }

    fn run(folder: &Path, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(folder).args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// What an agent does in its copy: change a file, commit, and push if asked.
    fn work(copy: &Path, issue: &str, push: bool) {
        std::fs::write(copy.join("work.txt"), crate::uuid()).unwrap();
        run(copy, &["add", "-A"]);
        run(copy, &["commit", "--quiet", "-m", "work"]);
        if push {
            run(copy, &["push", "--quiet", "origin", &format!("HEAD:refs/heads/{}", remote_branch(issue))]);
        }
    }

    #[test]
    fn a_copy_goes_only_when_github_has_its_work() {
        let root = std::env::temp_dir().join(format!("captain-git-{}", crate::uuid()));
        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "--quiet", "--bare", "--initial-branch=main"]);
        let seed = root.join("seed");
        run(&root, &["clone", "--quiet", origin.to_str().unwrap(), "seed"]);
        std::fs::write(seed.join("a.txt"), "a").unwrap();
        run(&seed, &["add", "."]);
        run(&seed, &["commit", "--quiet", "-m", "first"]);
        run(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
        // As the daemon fetches a repo: without files, and without git's usual note of where branches come from.
        let repo = root.join("repos/web.git");
        run(&root, &["clone", "--quiet", "--bare", origin.to_str().unwrap(), repo.to_str().unwrap()]);
        let copy = |name: &str| {
            let folder = root.join("work folder").join(name);
            assert!(!prepare(&repo, &folder, &format!("captain-local/{name}"), issue_of(name).unwrap(), "main").unwrap());
            folder
        };
        let branches = || run(&repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads/captain-local/"]);

        // Pushed as an agent pushes. Only asking GitHub shows that it arrived.
        let pushed = copy("GAL-1-aaaaaa");
        work(&pushed, "GAL-1", true);
        assert_eq!(run(&repo, &["for-each-ref", "refs/remotes/origin/captain/"]), "");
        let pulls = refresh(&repo, Some("main")).unwrap();
        assert_eq!(clean_up(&pushed, &pulls).unwrap(), None);
        assert!(!pushed.exists());
        // The branch waits until the issue is done, and then goes too.
        assert_eq!(branches_without_copy(&repo), ["captain-local/GAL-1-aaaaaa"]);

        let unpushed = copy("GAL-2-bbbbbb");
        work(&unpushed, "GAL-2", true);
        work(&unpushed, "GAL-2", false);
        work(&unpushed, "GAL-2", false);
        let pulls = refresh(&repo, Some("main")).unwrap();
        assert_eq!(clean_up(&unpushed, &pulls).unwrap().as_deref(), Some("2 commits were not pushed to GitHub"));
        std::fs::write(unpushed.join("new.txt"), "x").unwrap();
        assert_eq!(clean_up(&unpushed, &pulls).unwrap().as_deref(), Some("1 file is not committed"));
        assert!(unpushed.join("new.txt").is_file());
        // A branch that a copy uses, or whose commit GitHub lacks, is never removed.
        assert_eq!(branches_without_copy(&repo), ["captain-local/GAL-1-aaaaaa"]);
        assert!(!remove_branch(&repo, "captain-local/GAL-2-bbbbbb", &pulls));
        assert!(!remove_branch(&repo, "main", &pulls));

        // The pull request is merged as one new commit and GitHub deletes its branch. Its default branch moves on.
        std::fs::write(seed.join("a.txt"), "merged").unwrap();
        run(&seed, &["commit", "--quiet", "-am", "GAL-1 (#1)"]);
        run(&seed, &["push", "--quiet", "origin", "HEAD:main", ":captain/GAL-1"]);
        let pulls = refresh(&repo, Some("main")).unwrap();
        assert_eq!(run(&repo, &["rev-parse", "main"]), run(&origin, &["rev-parse", "main"]));
        assert_eq!(run(&repo, &["for-each-ref", "refs/remotes/origin/captain/GAL-1"]), "");
        assert!(remove_branch(&repo, "captain-local/GAL-1-aaaaaa", &pulls));
        assert_eq!(branches(), "captain-local/GAL-2-bbbbbb");
        assert!(!run(&repo, &["config", "--list"]).contains("GAL-1"));

        // A copy that was kept by mistake, after its branch was deleted on GitHub: the pull request still has its commit.
        let old = copy("GAL-3-cccccc");
        work(&old, "GAL-3", true);
        run(&origin, &["update-ref", "refs/pull/7/head", "refs/heads/captain/GAL-3"]);
        run(&origin, &["update-ref", "-d", "refs/heads/captain/GAL-3"]);
        let pulls = refresh(&repo, Some("main")).unwrap();
        assert_eq!(clean_up(&old, &pulls).unwrap(), None);
        assert!(remove_branch(&repo, "captain-local/GAL-3-cccccc", &pulls));

        // Two runs on one issue, the second from another computer. The pull request is merged and its branch deleted, so
        // the first run's commit is in no branch and is not the last of the pull request. GitHub still has it.
        let first = copy("GAL-4-dddddd");
        work(&first, "GAL-4", true);
        run(&seed, &["fetch", "--quiet", "origin", "captain/GAL-4"]);
        run(&seed, &["checkout", "--quiet", "--detach", "FETCH_HEAD"]);
        work(&seed, "GAL-4", true);
        run(&origin, &["update-ref", "refs/pull/8/head", "refs/heads/captain/GAL-4"]);
        run(&origin, &["update-ref", "-d", "refs/heads/captain/GAL-4"]);
        let pulls = refresh(&repo, Some("main")).unwrap();
        let refs = run(&repo, &["for-each-ref"]);
        // Commits that reached no pull request are still counted, and only those.
        assert_eq!(clean_up(&unpushed, &pulls).unwrap().as_deref(), Some("1 file is not committed"));
        assert_eq!(not_on_github(&repo, "captain-local/GAL-2-bbbbbb", &pulls), Ok(2));
        assert_eq!(not_on_github(&repo, "captain-local/GAL-4-dddddd", &pulls), Ok(0));
        assert_eq!(run(&repo, &["for-each-ref"]), refs, "the pull requests get no name in the repo");
        assert_eq!(clean_up(&first, &pulls).unwrap(), None);
        // The branch goes by the same check, also without the mark that the copy left.
        run(&repo, &["config", "--unset", "branch.captain-local/GAL-4-dddddd.captainpushed"]);
        assert!(remove_branch(&repo, "captain-local/GAL-4-dddddd", &pulls));

        // Once the rest is committed and pushed, the kept copy goes as well.
        work(&unpushed, "GAL-2", true);
        let pulls = refresh(&repo, Some("main")).unwrap();
        assert_eq!(clean_up(&unpushed, &pulls).unwrap(), None);
        assert!(remove_branch(&repo, "captain-local/GAL-2-bbbbbb", &pulls));
        assert_eq!(branches(), "");
        assert_eq!(run(&repo, &["worktree", "list"]).lines().count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }
}

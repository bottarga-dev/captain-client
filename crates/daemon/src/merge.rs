//! Merges a pull request that the reviewer approved, with GitHub's own program.
//! Only the commit that was reviewed can be merged: GitHub refuses if the pull request has moved on.
//! The repo's own rules always hold, because the option that overrides them is never used.

use std::process::{Command, Stdio};

pub struct Outcome {
    pub ok: bool,
    /// The fault is this computer's or GitHub's, not the change's, so trying again can work.
    pub again: bool,
    pub note: String,
    /// The commit the merge made on the target branch. A squash makes a new one, so it is not the reviewed commit.
    pub sha: Option<String>,
    /// The branch it was merged into.
    pub target: Option<String>,
}

/// Where `gh` is. An app started from the Dock does not get the folders a terminal searches.
pub fn find() -> String {
    let on_path = std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("gh").is_file()));
    match ["/opt/homebrew/bin/gh", "/usr/local/bin/gh"].into_iter().find(|p| std::path::Path::new(p).is_file()) {
        Some(found) if !on_path => found.into(),
        _ => "gh".into(),
    }
}

pub fn merge(program: &str, repo: &str, number: i64, head: &str) -> Outcome {
    let out = Command::new(program)
        .args(["pr", "merge", &number.to_string(), "--repo", repo, "--squash", "--match-head-commit", head])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .output();
    match out {
        Err(e) => Outcome { ok: false, again: true, note: format!("GitHub's program gh did not start on the reviewer's computer: {e}"), sha: None, target: None },
        Ok(out) if out.status.success() => {
            let (sha, target) = made(program, repo, number);
            Outcome { ok: true, again: false, note: String::new(), sha, target }
        }
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stderr).trim().chars().take(400).collect::<String>();
            Outcome { ok: false, again: !about_the_change(&said), note: said, sha: None, target: None }
        }
    }
}

/// The commit a merge made and the branch it went into, as GitHub tells them. `gh pr merge` itself prints neither.
/// The merge stands without them: whatever is missing comes later, when GitHub tells Captain itself.
fn made(program: &str, repo: &str, number: i64) -> (Option<String>, Option<String>) {
    let mut found = (None, None);
    for wait in [0, 1500] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        let out = Command::new(program)
            .args(["pr", "view", &number.to_string(), "--repo", repo, "--json", "mergeCommit,baseRefName"])
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(Stdio::null())
            .output();
        if let Ok(out) = out
            && out.status.success()
        {
            found = read_made(&String::from_utf8_lossy(&out.stdout));
        }
        if found.0.is_some() {
            break;
        }
    }
    found
}

fn read_made(said: &str) -> (Option<String>, Option<String>) {
    let said: serde_json::Value = serde_json::from_str(said).unwrap_or_default();
    let sha = said["mergeCommit"]["oid"].as_str().filter(|sha| crate::git::is_sha(sha));
    let target = said["baseRefName"].as_str().filter(|name| !name.is_empty() && name.len() <= 200);
    (sha.map(str::to_string), target.map(str::to_string))
}

/// Whether GitHub refused because of the change itself, so that an agent has to work on it again.
fn about_the_change(said: &str) -> bool {
    let said = said.to_lowercase();
    ["conflict", "not mergeable", "cannot be cleanly created", "head commit", "head branch was modified", "head sha"].iter().any(|sign| said.contains(sign))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_trouble_with_the_change_sends_it_back() {
        assert!(super::about_the_change("X Pull request acme/web#3 is not mergeable: the merge commit cannot be cleanly created."));
        assert!(super::about_the_change("GraphQL: Head branch was modified. Review and try the merge again."));
        assert!(!super::about_the_change("To get started with GitHub CLI, please run: gh auth login"));
        assert!(!super::about_the_change("GraphQL: Squash merges are not allowed on this repository."));
        assert!(super::merge("/nowhere/gh", "acme/web", 3, "abc").again);
    }

    #[test]
    fn the_merge_commit_is_read_from_what_github_says() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let said = format!(r#"{{"baseRefName":"main","mergeCommit":{{"oid":"{sha}"}}}}"#);
        assert_eq!(super::read_made(&said), (Some(sha.to_string()), Some("main".to_string())));
        // A merge that GitHub has not made yet, such as one waiting in a queue, has no commit to tell.
        assert_eq!(super::read_made(r#"{"baseRefName":"main","mergeCommit":null}"#), (None, Some("main".to_string())));
        assert_eq!(super::read_made(r#"{"mergeCommit":{"oid":"not a commit"}}"#), (None, None));
        assert_eq!(super::read_made("gh: not signed in"), (None, None));
    }
}

//! Publishes a release on GitHub with GitHub's own program, one step in one repo at a time.
//! Captain asks for a draft in every repo first and for publishing only when all have one.
//! A release that is already public is never changed.

use std::io::Write;
use std::process::{Command, Stdio};

fn gh(program: &str, args: &[&str], input: &str) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("GitHub's program gh did not start on the reviewer's computer: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().chars().take(400).collect())
    }
}

/// Whether the repo has a release for this tag, and if so whether it is still a draft.
fn draft(program: &str, repo: &str, tag: &str) -> Option<bool> {
    gh(program, &["release", "view", tag, "--repo", repo, "--json", "isDraft", "--jq", ".isDraft"], "").ok().map(|said| said == "true")
}

/// `draft` makes a draft release with the notes; `publish` makes that draft public.
/// Asking twice is safe: a step that was already done is not done again.
pub fn step(program: &str, step: &str, repo: &str, tag: &str, target: &str, notes: &str) -> Result<(), String> {
    if !tag.starts_with('v') || repo.is_empty() {
        return Err("Captain asked for a release without a version or a repo".into());
    }
    let before = draft(program, repo, tag);
    match (step, before) {
        ("draft", Some(true)) | ("publish", Some(false)) => Ok(()),
        ("draft", Some(false)) => Err(format!("{repo} already has a published release {tag}. Captain never changes a published release, so choose a new version")),
        ("draft", None) => {
            let mut args = vec!["release", "create", tag, "--repo", repo, "--draft", "--title", tag, "--notes-file", "-"];
            if !target.is_empty() {
                args.extend(["--target", target]);
            }
            gh(program, &args, notes).map(|_| ())
        }
        ("publish", _) => gh(program, &["release", "edit", tag, "--repo", repo, "--draft=false"], "").map(|_| ()),
        _ => Err(format!("This version of the Captain app does not know the step {step}")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_release_needs_a_version_and_a_working_gh() {
        assert!(super::step("/nowhere/gh", "draft", "acme/web", "1.0.0", "main", "x").unwrap_err().contains("without a version"));
        assert!(super::step("/nowhere/gh", "draft", "acme/web", "v1.0.0", "main", "x").unwrap_err().contains("did not start"));
    }
}

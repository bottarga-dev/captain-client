//! Asks GitHub whether a repo's default branch is protected: no force pushes, and changes only through a pull request.
//! The hook and the stand-in for `gh` stop accidents on this computer. Only a rule on GitHub holds for every program
//! on every computer, so a repo without one is named to the person.

use serde_json::Value;
use std::process::{Command, Stdio};

/// What GitHub says about one branch.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// Force pushes are forbidden and a pull request is needed.
    Protected,
    /// What the branch still lets through.
    Open { force_pushes: bool, direct_pushes: bool },
    /// GitHub did not say, with the reason. Nothing is claimed about the branch then.
    Unknown(String),
}

/// One answer of `gh api`: what it printed, or what it complained about.
type Answer = Result<String, String>;

/// Asks with GitHub's program and this computer's sign-in. A rule can be a ruleset, which everybody who can read
/// the repo may see, or the older branch protection, whose details GitHub shows to admins only.
pub fn ask(gh: &str, repo: &str, branch: &str) -> Found {
    if !crate::repos::plain(repo) || branch.is_empty() || branch.starts_with('-') || branch.contains(['?', '#', ' ', '\\']) || branch.contains("..") {
        return Found::Unknown(format!("{repo} or its branch {branch} has an unusual name"));
    }
    let get = |path: &str| -> Answer {
        let out = Command::new(gh).args(["api", path]).env("GH_PROMPT_DISABLED", "1").stdin(Stdio::null()).output().map_err(|e| format!("GitHub's program gh did not start: {e}"))?;
        if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect()) }
    };
    let rulesets = get(&format!("repos/{repo}/rules/branches/{branch}?per_page=100"));
    // The older protection is asked about only when the rulesets do not settle it.
    if read(rulesets.clone(), Ok("{}".into()), Ok("{}".into())) == Found::Protected {
        return Found::Protected;
    }
    read(rulesets, get(&format!("repos/{repo}/branches/{branch}/protection")), get(&format!("repos/{repo}/branches/{branch}")))
}

/// Works out the answer from what GitHub said about the rulesets, the older protection and the branch itself.
fn read(rulesets: Answer, protection: Answer, branch: Answer) -> Found {
    let json = |text: &str| serde_json::from_str::<Value>(text).ok();
    let rules = match rulesets.as_deref().map(json) {
        Ok(Some(Value::Array(rules))) => rules,
        Ok(_) => return Found::Unknown("GitHub's answer about the branch rules could not be read".into()),
        Err(why) => return Found::Unknown(why.to_string()),
    };
    let has = |kind: &str| rules.iter().any(|rule| rule["type"] == kind);
    let (mut no_force, mut pull_request) = (has("non_fast_forward"), has("pull_request"));
    if no_force && pull_request {
        return Found::Protected;
    }
    match protection.as_deref().map(json) {
        Ok(Some(old)) => {
            no_force |= old["allow_force_pushes"]["enabled"] == false;
            pull_request |= old["required_pull_request_reviews"].is_object();
        }
        Ok(None) => return Found::Unknown("GitHub's answer about the branch protection could not be read".into()),
        Err(why) if why.contains("Branch not protected") => {}
        // Not an admin of the repo. The branch itself still says whether it has the older protection, but not what it holds.
        Err(_) => match branch.as_deref().map(json) {
            Ok(Some(branch)) if branch["protected"] == false => {}
            Ok(Some(branch)) if branch["protected"] == true => return Found::Unknown("The branch is protected, but only an admin of the repo can read how".into()),
            Ok(_) => return Found::Unknown("GitHub's answer about the branch could not be read".into()),
            Err(why) => return Found::Unknown(why.to_string()),
        },
    }
    if no_force && pull_request { Found::Protected } else { Found::Open { force_pushes: !no_force, direct_pushes: !pull_request } }
}

/// One line for the person: which repo, what its branch lets through, and where to change it.
pub fn warning(repo: &str, branch: &str, found: &Found) -> Option<String> {
    let Found::Open { force_pushes, direct_pushes } = found else { return None };
    let lets = match (force_pushes, direct_pushes) {
        (true, true) => "is not protected on GitHub: anyone who can push can force push to it and change it without a pull request",
        (true, false) => "allows force pushes on GitHub",
        _ => "can be changed without a pull request on GitHub",
    };
    Some(format!("{repo}: the branch {branch} {lets}. Captain stops its own agents on this computer, but only a rule on GitHub stops every program. Add one under Settings, Rules in the repo"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Answer {
        Ok(text.into())
    }
    fn no(text: &str) -> Answer {
        Err(text.into())
    }

    #[test]
    fn a_branch_without_rules_is_open_and_one_with_both_is_protected() {
        let none = || no("gh: Branch not protected (HTTP 404)");
        let unasked = || ok(r#"{"protected":false}"#);
        // As GitHub answers for a repo with nothing set.
        assert_eq!(read(ok("[]"), none(), unasked()), Found::Open { force_pushes: true, direct_pushes: true });
        // A ruleset with both rules.
        let both = r#"[{"type":"deletion"},{"type":"non_fast_forward"},{"type":"pull_request","parameters":{"required_approving_review_count":0}}]"#;
        assert_eq!(read(ok(both), ok("{}"), unasked()), Found::Protected);
        // Half in a ruleset, the other half in the older protection.
        let old = r#"{"allow_force_pushes":{"enabled":false},"required_pull_request_reviews":{"required_approving_review_count":1}}"#;
        assert_eq!(read(ok(r#"[{"type":"non_fast_forward"}]"#), none(), unasked()), Found::Open { force_pushes: false, direct_pushes: true });
        assert_eq!(read(ok("[]"), ok(old), unasked()), Found::Protected);
        assert_eq!(read(ok(r#"[{"type":"pull_request"}]"#), ok(r#"{"allow_force_pushes":{"enabled":true}}"#), unasked()), Found::Open { force_pushes: true, direct_pushes: false });
    }

    #[test]
    fn nothing_is_claimed_when_github_does_not_say() {
        let unknown = |found| matches!(found, Found::Unknown(_));
        assert!(unknown(read(no("To get started with GitHub CLI, please run: gh auth login"), no(""), no(""))));
        assert!(unknown(read(ok("<html>"), no(""), no(""))));
        // Someone who is not an admin cannot read the older protection. The branch says that there is one.
        let hidden = || no("gh: Not Found (HTTP 404)");
        assert!(unknown(read(ok("[]"), hidden(), ok(r#"{"protected":true}"#))));
        assert_eq!(read(ok("[]"), hidden(), ok(r#"{"protected":false}"#)), Found::Open { force_pushes: true, direct_pushes: true });
        assert!(unknown(read(ok("[]"), hidden(), no("timeout"))));
        assert!(unknown(ask("/nowhere/gh", "acme/web", "main")));
        assert!(unknown(ask("gh", "acme/web", "--help")));
    }

    /// Against GitHub itself, with this computer's sign-in: `CAPTAIN_TEST_BRANCH=owner/name:branch cargo test -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn github_answers_about_a_real_branch() {
        let named = std::env::var("CAPTAIN_TEST_BRANCH").expect("set CAPTAIN_TEST_BRANCH to owner/name:branch");
        let (repo, branch) = named.split_once(':').unwrap();
        let found = ask(&crate::merge::find(), repo, branch);
        println!("{repo} {branch}: {found:?}\n{:?}", warning(repo, branch, &found));
    }

    #[test]
    fn the_warning_names_the_repo_and_what_is_missing() {
        let said = warning("acme/web", "main", &Found::Open { force_pushes: true, direct_pushes: true }).unwrap();
        assert!(said.starts_with("acme/web: the branch main is not protected on GitHub") && said.len() < 400, "{said}");
        assert!(warning("acme/web", "main", &Found::Open { force_pushes: false, direct_pushes: true }).unwrap().contains("without a pull request"));
        assert!(warning("acme/web", "main", &Found::Open { force_pushes: true, direct_pushes: false }).unwrap().contains("allows force pushes"));
        assert_eq!(warning("acme/web", "main", &Found::Protected), None);
        assert_eq!(warning("acme/web", "main", &Found::Unknown("x".into())), None);
    }
}

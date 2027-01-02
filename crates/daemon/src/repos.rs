//! Fetches the team's repos into the working folder, so nobody needs a checkout beforehand.
//! A repo is kept there once, without files of its own; every run gets a copy made from it.

use crate::Result;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How this computer reaches a repo on GitHub. Found by asking, in this order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Way {
    /// git's own sign-in for https, such as the keychain.
    Https,
    /// https with the sign-in of GitHub's program `gh`.
    Gh,
    /// An SSH key.
    Ssh,
}

/// `owner/name`, and nothing that git could read as an option or a path.
pub fn plain(name: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.len() <= 100 && !p.starts_with(['-', '.']) && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    name.split_once('/').is_some_and(|(owner, repo)| part(owner) && part(repo))
}

fn address(name: &str, way: Way) -> String {
    // Tests keep their repos in a folder and name it here.
    match (std::env::var("CAPTAIN_GIT_BASE"), way) {
        (Ok(base), _) => format!("{base}/{name}.git"),
        (_, Way::Ssh) => format!("git@github.com:{name}.git"),
        _ => format!("https://github.com/{name}.git"),
    }
}

fn git(folder: Option<&Path>, way: Way, gh: &str, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    if let Some(folder) = folder {
        command.arg("-C").arg(folder);
    }
    if way == Way::Gh {
        // The empty value first drops other helpers, so the answer is gh's alone.
        command.args(["-c", "credential.https://github.com.helper=", "-c", &format!("credential.https://github.com.helper=!{gh} auth git-credential")]);
    }
    let out = command
        // Give up on a line that carries nothing, instead of waiting for ever.
        .args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=30"])
        .args(args)
        // Fail instead of asking for a password or a passphrase that nobody can type.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ConnectTimeout=15")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git did not start: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).lines().rfind(|l| !l.trim().is_empty()).unwrap_or("git failed").trim().to_string())
    }
}

/// Finds a way to read the repo, without fetching it. The error is for a person: what was refused and what to do.
pub fn reach(name: &str, gh: &str) -> Result<Way> {
    if !plain(name) {
        return Err(format!("{name} is not a repo name Captain can fetch"));
    }
    let mut said = String::new();
    for way in [Way::Https, Way::Gh, Way::Ssh] {
        match git(None, way, gh, &["ls-remote", "--quiet", &address(name, way), "HEAD"]) {
            Ok(_) => return Ok(way),
            Err(why) if way == Way::Https => said = why,
            Err(_) => {}
        }
    }
    Err(format!("GitHub refused this computer the repo {name}. Sign in here with `gh auth login` using an account that can read and push to it, or add an SSH key. git said: {said}"))
}

/// Where the repo is kept in the working folder.
pub fn place(workspace: &Path, name: &str) -> PathBuf {
    workspace.join("repos").join(format!("{name}.git"))
}

/// The repo in the working folder, fetched now if it is not there yet.
pub fn ensure(workspace: &Path, name: &str, way: Way, gh: &str) -> Result<PathBuf> {
    if !plain(name) {
        return Err(format!("{name} is not a repo name Captain can fetch"));
    }
    let place = place(workspace, name);
    if git(Some(&place), way, gh, &["rev-parse", "--is-bare-repository"]).is_ok_and(|bare| bare == "true") {
        return Ok(place);
    }
    let parent = place.parent().unwrap_or(workspace);
    std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    // Fetched under another name first, so a fetch that was cut off is never taken for the repo.
    let partial = parent.join(format!(".fetching-{}", crate::uuid()));
    let text = |p: &Path| p.to_str().map(str::to_string).ok_or("The working folder's name is not plain text".to_string());
    let done = git(None, way, gh, &["clone", "--quiet", "--bare", &address(name, way), &text(&partial)?]).and_then(|_| {
        if way == Way::Gh {
            // Agents push from their copies with plain git, which reads this.
            git(Some(&partial), Way::Https, gh, &["config", "credential.https://github.com.helper", &format!("!{gh} auth git-credential")])?;
        }
        let _ = std::fs::remove_dir_all(&place);
        std::fs::rename(&partial, &place).map_err(|e| e.to_string())
    });
    if let Err(why) = done {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(format!("Could not fetch {name} into {}: {why}", workspace.display()));
    }
    Ok(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_names_reach_git() {
        for good in ["acme/web", "bottarga-dev/captain-client", "a/b.c_d"] {
            assert!(plain(good), "{good}");
        }
        for bad in ["acme", "acme/web/x", "-o/web", "acme/--upload-pack=x", "acme/../web", "acme/we b", "/web", "acme/"] {
            assert!(!plain(bad), "{bad}");
        }
    }

    #[test]
    fn a_repo_is_fetched_once_and_a_refusal_says_what_to_do() {
        let run = |folder: &Path, args: &[&str]| assert!(Command::new("git").arg("-C").arg(folder).args(args).output().unwrap().status.success(), "{args:?}");
        let root = std::env::temp_dir().join(format!("captain-repos-{}", crate::uuid()));
        let origin = root.join("remote/acme/web.git");
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "--quiet", "--bare", "--initial-branch=main"]);
        let seed = root.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        run(&seed, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(seed.join("a.txt"), "a").unwrap();
        run(&seed, &["add", "."]);
        run(&seed, &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "--quiet", "-m", "first"]);
        run(&seed, &["push", "--quiet", origin.to_str().unwrap(), "main"]);
        // One test sets this, so nothing else in the process reads a half-set value.
        unsafe { std::env::set_var("CAPTAIN_GIT_BASE", format!("file://{}", root.join("remote").display())) };

        let way = reach("acme/web", "gh").unwrap();
        let workspace = root.join("work folder");
        let place = ensure(&workspace, "acme/web", way, "gh").unwrap();
        assert_eq!(place, workspace.join("repos/acme/web.git"));
        assert_eq!(ensure(&workspace, "acme/web", way, "gh").unwrap(), place);
        // A copy for a run can be made from it, as for a repo the person chose.
        assert!(!crate::git::prepare(&place, &workspace.join("work/acme-web/GAL-1-abcdef"), "captain-local/GAL-1-abcdef", "GAL-1", "main", None).unwrap());
        assert!(workspace.join("work/acme-web/GAL-1-abcdef/a.txt").is_file());
        // Work that was pushed from the copy is on GitHub, so the copy goes. Work that was only committed stays.
        let copy = workspace.join("work/acme-web/GAL-1-abcdef");
        let commit = |text: &str| {
            std::fs::write(copy.join("a.txt"), text).unwrap();
            run(&copy, &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "--quiet", "-am", text]);
        };
        // Work that was not even committed stays too, although the commit under it is on GitHub.
        std::fs::write(copy.join("a.txt"), "not committed").unwrap();
        assert!(!crate::git::clean_up(&place, &copy, "captain-local/GAL-1-abcdef", "GAL-1").unwrap());
        commit("b");
        run(&copy, &["push", "--quiet", "origin", "HEAD:refs/heads/captain/GAL-1"]);
        commit("c");
        assert!(!crate::git::clean_up(&place, &copy, "captain-local/GAL-1-abcdef", "GAL-1").unwrap());
        run(&copy, &["push", "--quiet", "origin", "HEAD:refs/heads/captain/GAL-1"]);
        assert!(crate::git::clean_up(&place, &copy, "captain-local/GAL-1-abcdef", "GAL-1").unwrap());
        assert!(!copy.exists());

        let refused = reach("acme/secret", "gh").unwrap_err();
        assert!(refused.contains("acme/secret") && refused.contains("gh auth login"), "{refused}");
        assert!(ensure(&workspace, "acme/secret", Way::Https, "gh").is_err());
        assert!(!workspace.join("repos/acme/secret.git").exists());
        let _ = std::fs::remove_dir_all(root);
    }
}

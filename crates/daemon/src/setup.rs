//! Connecting this computer to a team and choosing its repos. The command line and the menu bar app share this.

use crate::api::{Client, check_address};
use crate::store::{Connection, Home, Repo};
use crate::{Result, git};
use serde_json::json;
use std::path::Path;

/// Checks the token with Captain, then remembers the team. Gives back the team and the name of this machine.
pub fn connect(home: &Home, address: &str, token: &str) -> Result<(Connection, String)> {
    let mut connection = Connection { url: check_address(address)?, token: token.trim().into(), name: String::new(), slug: String::new(), machine: String::new() };
    let team = Client::new(connection.clone()).call("get_team", json!({}), None).map_err(|e| e.to_string())?;
    if team["you"]["role"] != "agent" {
        return Err("That is not a token from the Machines page".into());
    }
    let text = |v: &serde_json::Value, or: &str| v.as_str().unwrap_or(or).to_string();
    connection.name = text(&team["team"]["name"], "Team");
    connection.slug = text(&team["team"]["slug"], "");
    connection.machine = text(&team["you"]["name"], "This computer");
    let mut config = home.config()?;
    config.teams.retain(|t| t.team() != connection.team());
    config.teams.push(connection.clone());
    home.save_config(&config)?;
    let machine = connection.machine.clone();
    Ok((connection, machine))
}

/// Forgets a team and gives its issues back. Stop the engine first. Files that were not pushed stay on this computer.
pub fn disconnect(home: &Home, team: &str) -> Result<()> {
    let mut config = home.config()?;
    let Some(connection) = config.teams.iter().find(|t| t.team() == team).cloned() else { return Ok(()) };
    let client = Client::new(connection);
    let (gone, kept): (Vec<_>, Vec<_>) = home.runs()?.into_iter().partition(|r| r.team == team);
    for run in gone {
        let input = json!({ "session": run.session, "note": "The computer was disconnected from the team. Pushed work is on the branch", "failed": false });
        let _ = client.call("release_issue", input, None);
    }
    home.save_runs(&kept)?;
    config.teams.retain(|t| t.team() != team);
    home.save_config(&config)
}

/// Takes this computer off a team: its machine leaves the team's Machines page, its issues go back, and the team
/// is forgotten here. Stop the engine first. A machine that someone removed on the website already is only forgotten.
pub fn leave(home: &Home, team: &str) -> Result<()> {
    let Some(connection) = home.config()?.teams.iter().find(|t| t.team() == team).cloned() else { return Ok(()) };
    match Client::new(connection).call("leave_team", json!({}), None) {
        Ok(_) | Err(crate::api::Fault::Removed) => disconnect(home, team),
        Err(why) => Err(why.to_string()),
    }
}

/// Chooses the one folder agents work in. Repos are fetched into it, and runs get their copies there.
/// Work already under way stays where it is.
pub fn set_folder(home: &Home, folder: &Path) -> Result<std::path::PathBuf> {
    std::fs::create_dir_all(folder).map_err(|e| format!("Cannot create {}: {e}", folder.display()))?;
    let folder = folder.canonicalize().map_err(|e| format!("Cannot use {}: {e}", folder.display()))?;
    // Found now, and not when the first agent starts.
    let probe = folder.join(format!(".captain-{}", crate::uuid()));
    std::fs::write(&probe, "").map_err(|e| format!("Captain cannot write in {}: {e}", folder.display()))?;
    let _ = std::fs::remove_file(probe);
    let mut config = home.config()?;
    config.folder = Some(folder.clone());
    home.save_config(&config)?;
    Ok(folder)
}

/// Sets how many issues this computer works on at once. 0 means as many as the team allows it.
pub fn set_sessions(home: &Home, sessions: usize) -> Result<()> {
    let mut config = home.config()?;
    config.sessions = sessions;
    home.save_config(&config)
}

/// Sets how many sessions go to the other agent program: none leaves every issue with Claude Code, and the
/// program's description stays in the config for later. Codex is described here if no program is yet.
/// Runs under way keep the program they started with.
pub fn set_agent_sessions(home: &Home, sessions: usize) -> Result<()> {
    let mut config = home.config()?;
    if sessions > 0 && !config.agent.as_ref().is_some_and(|a| !a.program.is_empty()) {
        config.agent = Some(crate::store::Agent::codex());
    }
    config.agent_sessions = Some(sessions);
    home.save_config(&config)
}

/// The person's own git checkouts that agents could reach from the working folder: the checkout the folder itself
/// is in, then the checkouts directly inside it, by name. Captain's own `repos` and `work` folders are not looked at.
/// Agents work anywhere inside the folder, so the window warns about these. Nothing is read but folder names.
pub fn checkouts(folder: &Path) -> Vec<String> {
    let name = |path: &Path| path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut found: Vec<String> = folder.ancestors().find(|at| at.join(".git").exists()).map(name).into_iter().collect();
    let mut inside: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !["repos", "work"].iter().any(|ours| entry.file_name() == *ours))
        .map(|entry| entry.path())
        .filter(|path| path.join(".git").exists())
        .map(|path| name(&path))
        .collect();
    inside.sort();
    found.extend(inside);
    found
}

/// Uses a repo the person already has on this computer, in place of fetching it into the working folder. Gives back the repo as it was stored.
pub fn add_repo(home: &Home, folder: &Path, name: Option<&str>) -> Result<Repo> {
    let (path, found) = git::inspect(folder).map_err(|_| format!("{} is not a git repo", folder.display()))?;
    let name = name.map(str::to_string).or(found).ok_or("Its origin is not on GitHub, so Captain cannot tell which repo it is")?;
    let mut config = home.config()?;
    config.repos.retain(|r| !r.name.eq_ignore_ascii_case(&name));
    let repo = Repo { name, path };
    config.repos.push(repo.clone());
    home.save_config(&config)?;
    Ok(repo)
}

/// Says whether the repo was there.
pub fn remove_repo(home: &Home, name: &str) -> Result<bool> {
    let mut config = home.config()?;
    let before = config.repos.len();
    config.repos.retain(|r| !r.name.eq_ignore_ascii_case(name));
    home.save_config(&config)?;
    Ok(config.repos.len() < before)
}

/// Where Captain lives. `CAPTAIN_SITE` names another address, for development.
pub fn site() -> String {
    std::env::var("CAPTAIN_SITE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "https://captain.bottarga.dev".into())
}

/// What this computer is called, as its owner named it.
pub fn computer_name() -> String {
    let ask = |program: &str, args: &[&str]| {
        let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
        let name: String = String::from_utf8_lossy(&out.stdout).trim().chars().filter(|c| !c.is_control()).take(50).collect();
        (out.status.success() && !name.is_empty()).then_some(name)
    };
    ask("scutil", &["--get", "ComputerName"]).or_else(|| ask("hostname", &[])).map(|n| n.trim_end_matches(".local").to_string()).unwrap_or_else(|| "This computer".into())
}

/// A sign-in under way. The person confirms `code` on the website, from this computer's browser (`page`) or from
/// any other device (`anywhere`). Only this computer holds `verifier`.
#[derive(Debug, Clone)]
pub struct SignIn {
    pub site: String,
    pub verifier: String,
    pub page: String,
    pub anywhere: String,
    pub code: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn web() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(20))).http_status_as_error(false).max_redirects(0).build().into()
}

fn post(url: String, body: serde_json::Value) -> Result<(u16, serde_json::Value)> {
    let mut response = web().post(url).header("content-type", "application/json").send(body.to_string()).map_err(|e| format!("Captain did not answer: {e}"))?;
    let text = response.body_mut().read_to_string().unwrap_or_default();
    Ok((response.status().as_u16(), serde_json::from_str(&text).unwrap_or_default()))
}

fn said(status: u16, answer: &serde_json::Value) -> String {
    answer["error"]["message"].as_str().map_or_else(|| format!("Captain answered {status}"), str::to_string)
}

/// Starts a sign-in: Captain gets this computer's name and the hash of a secret, and gives a short code for a person to confirm.
pub fn sign_in(site: &str) -> Result<SignIn> {
    use sha2::Digest;
    let site = check_address(site)?;
    let verifier = hex(&crate::random_bytes()) + &hex(&crate::random_bytes());
    let challenge = hex(&sha2::Sha256::digest(verifier.as_bytes()));
    let (status, answer) = post(format!("{site}/api/machine/link/start"), json!({ "challenge": challenge, "name": computer_name() }))?;
    let code = answer["code"].as_str().filter(|c| status == 200 && c.len() == 9 && c.bytes().all(|b| b.is_ascii_uppercase() || b == b'-')).ok_or_else(|| said(status, &answer))?.to_string();
    Ok(SignIn { page: format!("{site}/link/{code}"), anywhere: format!("{site}/link"), site, verifier, code })
}

/// Asks once whether the person has approved. `None` means not yet. On approval the team is remembered, as after a pasted token.
pub fn finish_sign_in(home: &Home, sign_in: &SignIn) -> Result<Option<(Connection, String)>> {
    let (status, answer) = post(format!("{}/api/machine/link", sign_in.site), json!({ "verifier": sign_in.verifier }))?;
    match (status, answer["token"].as_str()) {
        (200, Some(token)) => connect(home, &sign_in.site, token).map(Some),
        (200, None) | (429, _) => Ok(None),
        _ => Err(said(status, &answer)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_sets_the_sessions_and_how_many_go_to_another_program() {
        let home = Home::at(std::env::temp_dir().join(format!("captain-sessions-{}", crate::uuid()))).unwrap();
        // Nothing chosen: as many as the team allows, all with Claude Code.
        let config = home.config().unwrap();
        assert_eq!((config.at_once(3), config.other()), (3, None));
        // The person's number never goes over the team's.
        set_sessions(&home, 2).unwrap();
        assert_eq!((home.config().unwrap().at_once(3), home.config().unwrap().at_once(1)), (2, 1));
        // The first session for another program describes Codex, since none was described.
        set_agent_sessions(&home, 1).unwrap();
        let config = home.config().unwrap();
        assert_eq!((config.other().map(|a| a.name.as_str()), config.agent_sessions), (Some("Codex"), Some(1)));
        // None for it leaves every issue with Claude Code, and keeps the description for later.
        set_agent_sessions(&home, 0).unwrap();
        let config = home.config().unwrap();
        assert!(config.other().is_none() && config.agent.is_some());
        // A program the person described themselves is kept as it is.
        let mut config = home.config().unwrap();
        config.agent = Some(crate::store::Agent { name: "Mine".into(), program: "mine".into(), ..Default::default() });
        home.save_config(&config).unwrap();
        set_agent_sessions(&home, 2).unwrap();
        assert_eq!(home.config().unwrap().other().map(|a| a.name.as_str()), Some("Mine"));
        let _ = std::fs::remove_dir_all(home.file("config.json").parent().unwrap());
    }

    #[test]
    fn a_folder_names_the_checkouts_agents_could_reach() {
        let root = std::env::temp_dir().join(format!("captain-checkouts-{}", crate::uuid()));
        let make = |path: &str| std::fs::create_dir_all(root.join(path)).unwrap();
        // A folder of its own, with what Captain put there, has nothing to warn about. Neither has one that is not there yet.
        make("own/repos/acme/web.git");
        make("own/work/acme-web/GAL-1-abcdef/.git");
        make("own/notes");
        assert!(checkouts(&root.join("own")).is_empty());
        assert!(checkouts(&root.join("own/not there yet")).is_empty());
        // A folder of the person's projects names them, in order. A worktree's `.git` is a file.
        make("code/web/.git");
        make("code/api");
        std::fs::write(root.join("code/api/.git"), "gitdir: elsewhere").unwrap();
        make("code/photos");
        assert_eq!(checkouts(&root.join("code")), ["api", "web"]);
        // A folder inside a checkout names that checkout first.
        make("code/web/agents/tool/.git");
        assert_eq!(checkouts(&root.join("code/web/agents")), ["web", "tool"]);
        assert_eq!(checkouts(&root.join("code/web")), ["web"]);
        let _ = std::fs::remove_dir_all(root);
    }
}

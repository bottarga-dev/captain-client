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

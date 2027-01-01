//! What the daemon keeps on disk: which teams and repos it serves, and the runs it has open.

use crate::Result;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub teams: Vec<Connection>,
    /// The one folder agents work in. Repos are fetched into it and every run gets its copy there. Empty means `Captain` in the home folder.
    pub folder: Option<PathBuf>,
    /// Repos the person already has on this computer and wants used instead of a fetched one. Normally empty.
    pub repos: Vec<Repo>,
    /// The program to start. Empty means `claude`.
    pub claude: Option<String>,
    /// Runs use your subscription. Set this to use the API key in your environment instead.
    pub use_api_key: bool,
    /// GitHub's program, which merges approved pull requests. Empty means `gh`.
    #[serde(default)]
    pub gh: Option<String>,
    /// Another agent program that works on issues in place of Claude Code. It runs in a terminal of its own,
    /// and Captain reads its screen. Normally empty.
    #[serde(default)]
    pub agent: Option<Agent>,
}

/// An agent program with no output a program can read. Captain starts it in a terminal and tells from the
/// words on its screen whether it waits for input, works, or cannot go on.
///
/// In `args`, `resume` and `env`, `{prompt}` stands for what the agent is told, `{url}` for the address of
/// Captain's tools (MCP over HTTP) and `{mcp_config}` for a file that names them the way Claude Code reads it.
/// The credential for those tools is never put in an argument, where other programs could read it: the agent
/// gets it in the environment as `CAPTAIN_TOKEN`, to send as a bearer token.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agent {
    /// What the program is called, as the team sees it on this computer's row.
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    /// The arguments for a later turn of the same issue, if the program can go on with its last conversation in
    /// the folder it is started in. Empty means every turn starts anew and is told the whole issue again.
    pub resume: Vec<String>,
    pub env: std::collections::BTreeMap<String, String>,
    /// Words on the screen when the program waits for input. With none, a still screen is enough.
    pub ready: Vec<String>,
    /// Words on the screen while it works. It is never taken as waiting while one of these shows.
    pub busy: Vec<String>,
    /// Words that mean the subscription's limit is reached.
    pub limit: Vec<String>,
    /// Words that mean its owner has to sign in or fix the account.
    pub sign_in: Vec<String>,
    /// Words that mean it asks for a permission that nobody is there to give.
    pub asks: Vec<String>,
    /// How many seconds the screen must stay as it is before the program counts as waiting. Zero means five.
    pub quiet: u64,
}

impl Config {
    /// The working folder: the one the person chose, or `Captain` in their home folder.
    pub fn workspace(&self) -> PathBuf {
        self.folder.clone().or_else(|| std::env::home_dir().map(|home| home.join("Captain"))).unwrap_or_else(|| PathBuf::from("Captain"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connection {
    pub url: String,
    pub token: String,
    pub name: String,
    /// The team's place on the website, for links.
    #[serde(default)]
    pub slug: String,
    /// What this computer is called in the team.
    #[serde(default)]
    pub machine: String,
}

impl Connection {
    /// The part of the token that names the team. Safe to store and compare.
    pub fn team(&self) -> &str {
        self.token.split('_').nth(1).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repo {
    /// `owner/name` on GitHub.
    pub name: String,
    pub path: PathBuf,
}

/// One claimed issue. It outlives the process that works on it, so work continues after a restart or an answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub session: String,
    pub team: String,
    pub issue: String,
    pub title: String,
    pub repo: String,
    pub repo_path: PathBuf,
    pub folder: PathBuf,
    pub local_branch: String,
    pub claim_token: String,
    pub conversation: String,
    /// The first prompt, needed again only if the conversation never started.
    pub prompt: String,
    pub started: bool,
    pub answers_seen: usize,
    /// When the project's note for every agent was last changed, as far as this run has read it.
    #[serde(default)]
    pub note_seen: i64,
    pub nudged: bool,
    /// It asked a person something and no process runs for it. Its worker is free until the answer comes.
    #[serde(default)]
    pub asking: bool,
    pub since: i64,
    /// The commit the copy was made from.
    #[serde(default)]
    pub base: String,
    /// Which of this computer's workers has the run, counted from 1.
    #[serde(default)]
    pub worker: usize,
    /// Captain's trail has the worker and the working copy of this run.
    #[serde(default)]
    pub told: bool,
    /// The commit the issue's branch stood at on GitHub when this computer last looked.
    #[serde(default)]
    pub pushed: String,
    /// Pushes that Captain's trail does not have yet, oldest first.
    #[serde(default)]
    pub unsent: Vec<String>,
    /// Turns of the conversation that ended by themselves.
    #[serde(default)]
    pub turns: u32,
    /// An agent is in the middle of a turn. Still set at the start means Captain died without stopping it.
    #[serde(default)]
    pub running: bool,
    /// The last turn was cut short, by a stop or by a crash, so the agent must be told when it goes on.
    #[serde(default)]
    pub interrupted: bool,
    /// How often in a row Captain died in the middle of a turn of this run.
    #[serde(default)]
    pub crashes: u32,
}

#[derive(Debug, Clone)]
pub struct Home(pub PathBuf);

impl Home {
    pub fn open() -> Result<Self> {
        let folder = match std::env::var_os("CAPTAIN_HOME") {
            Some(folder) => PathBuf::from(folder),
            None => std::env::home_dir().ok_or("This computer has no home folder")?.join(".captain"),
        };
        Self::at(folder)
    }
    pub fn at(folder: PathBuf) -> Result<Self> {
        make_private_folder(&folder)?;
        Ok(Self(folder))
    }
    pub fn config(&self) -> Result<Config> {
        read(&self.0.join("config.json"))
    }
    pub fn save_config(&self, config: &Config) -> Result<()> {
        write(&self.0.join("config.json"), config)
    }
    pub fn runs(&self) -> Result<Vec<Run>> {
        read(&self.0.join("runs.json"))
    }
    pub fn save_runs(&self, runs: &[Run]) -> Result<()> {
        write(&self.0.join("runs.json"), &runs)
    }
    /// Holds the log and the connection file of one run.
    pub fn run_folder(&self, session: &str) -> Result<PathBuf> {
        let folder = self.0.join("runs").join(session);
        make_private_folder(&folder)?;
        Ok(folder)
    }
    /// The folder of a run as Captain's trail may name it, with `~` for the home folder.
    /// None for the usual place, which Captain works out itself, and for a place the trail does not take.
    pub fn trail_folder(&self, session: &str) -> Option<String> {
        trail_folder(&self.0, std::env::home_dir().as_deref(), session)
    }
    /// Only one daemon may work from this folder. The lock ends with the process, also after a crash.
    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    pub fn lock(&self) -> Result<File> {
        let file = File::create(self.0.join("lock")).map_err(|e| e.to_string())?;
        file.try_lock().map_err(|_| "Captain is already running on this computer".to_string())?;
        Ok(file)
    }
}

fn trail_folder(captain: &Path, home: Option<&Path>, session: &str) -> Option<String> {
    let inside = captain.join("runs").join(session);
    let named = format!("~/{}", inside.strip_prefix(home?).ok()?.to_str()?);
    (named.starts_with("~/.captain/runs/") && !named.contains("..") && named != format!("~/.captain/runs/{session}")).then_some(named)
}

fn make_private_folder(folder: &Path) -> Result<()> {
    fs::create_dir_all(folder).map_err(|e| format!("Cannot create {}: {e}", folder.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{} is damaged: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("Cannot read {}: {e}", path.display())),
    }
}

/// Writes a file that only this person can read, in one step, so that a crash never leaves half of it.
pub fn write<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let draft = path.with_extension("draft");
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&draft)
        .and_then(|mut f| f.write_all(&text).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&draft, path))
        .map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trail_is_told_only_a_folder_it_takes() {
        let home = Path::new("/Users/ada");
        let named = |captain: &str| trail_folder(Path::new(captain), Some(home), "s1");
        // The usual place is left out: Captain names it from the run.
        assert_eq!(named("/Users/ada/.captain"), None);
        assert_eq!(named("/Users/ada/.captain/runs/second"), Some("~/.captain/runs/second/runs/s1".into()));
        // Anywhere else would be refused, and the home folder's real name is never sent.
        assert_eq!(named("/Users/ada/elsewhere"), None);
        assert_eq!(named("/tmp/captain"), None);
    }
}

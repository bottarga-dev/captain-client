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
    /// The most issues this computer works on at once. 0 means as many as the team allows it. The team's
    /// number, from the website's Machines page, stays the upper limit.
    #[serde(default)]
    pub sessions: usize,
    /// How many of those sessions go to the other agent program; the rest stay with Claude Code. Empty means all of them.
    #[serde(default)]
    pub agent_sessions: Option<usize>,
    /// Servers this person reaches over SSH and runs Captain on. Each is a machine of its own in the team.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<Host>,
    /// Set on a server that was set up over SSH from another computer: the address its owner reaches it at.
    /// The team then sees this machine as an SSH host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
}

/// A server that was set up from this computer, over SSH.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Host {
    /// What `ssh` is given: `user@server`, or a name from the person's SSH settings.
    pub address: String,
    /// The team it joined, and what it is called there.
    #[serde(default)]
    pub team: String,
    #[serde(default)]
    pub machine: String,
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

impl Agent {
    /// The settings that ran an issue to the end with Codex 0.180.0. The README says why each one is there.
    pub fn codex() -> Agent {
        let words = |list: &[&str]| list.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        Agent {
            name: "Codex".into(),
            program: "codex".into(),
            args: words(&[
                "--sandbox", "workspace-write", "--ask-for-approval", "never",
                "--add-dir", "{git_copy}", "--add-dir", "{git}/objects", "--add-dir", "{git}/refs", "--add-dir", "{git}/logs",
                "-c", "sandbox_workspace_write.network_access=true",
                "-c", "projects={\"{folder}\"={trust_level=\"trusted\"}}",
                "-c", "mcp_servers.captain.url=\"{url}\"",
                "-c", "mcp_servers.captain.bearer_token_env_var=\"CAPTAIN_TOKEN\"",
                "-c", "mcp_servers.captain.default_tools_approval_mode=\"approve\"",
                "{prompt}",
            ]),
            ready: words(&["Ask Codex"]),
            busy: words(&["esc to interrupt"]),
            limit: words(&["usage limit"]),
            sign_in: words(&["Sign in"]),
            asks: words(&["Allow command", "trust these files"]),
            quiet: 5,
            ..Agent::default()
        }
    }
}

impl Config {
    /// The other agent program, if one is set and any session may go to it.
    pub fn other(&self) -> Option<&Agent> {
        self.agent.as_ref().filter(|a| !a.program.is_empty() && self.agent_sessions != Some(0))
    }

    /// How many issues this computer works on at once, when the team allows it `allowed`.
    pub fn at_once(&self, allowed: usize) -> usize {
        if self.sessions == 0 { allowed } else { allowed.min(self.sessions) }
    }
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
    /// Which program works on it: "claude", or "other" for the agent program in the config. A run keeps its
    /// program for all its turns. Empty in runs from before this was chosen per run, which go by the config.
    #[serde(default)]
    pub tool: String,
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
    /// It asked a person something, and no later turn has started. Its worker is free until the answer comes.
    #[serde(default)]
    pub asking: bool,
    pub since: i64,
    /// The branch the work goes into. Its version of the test settings counts, not the agent's.
    #[serde(default)]
    pub default_branch: String,
    /// How the repo is tested before the work is handed in. Nothing means that was not read yet.
    #[serde(default)]
    pub plan: Option<crate::check::Plan>,
    /// How many failed attempts Captain had counted on the issue when this run claimed it.
    #[serde(default)]
    pub attempts: i64,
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
    /// Only one daemon may work from this folder. The lock ends with the process, also after a crash.
    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    /// Whether a Captain works from this folder right now: `captain run`, or the app.
    pub fn running(&self) -> bool {
        self.lock().is_err()
    }
    pub fn lock(&self) -> Result<File> {
        let file = File::create(self.0.join("lock")).map_err(|e| e.to_string())?;
        file.try_lock().map_err(|_| "Captain is already running on this computer".to_string())?;
        Ok(file)
    }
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

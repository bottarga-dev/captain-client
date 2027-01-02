//! Servers a person reaches over SSH and runs Captain on, from their own computer. Such a server is a machine
//! of the team like any other: it has its own connection, its own Claude Code and its own GitHub sign-in, and it
//! works on when this computer is off. This file only sets it up, starts it, stops it and asks how it is,
//! with the `ssh` program and the person's own keys. Nothing here ever asks for a password.

use crate::store::{Home, Host};
use crate::Result;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where the server's program is built from when it cannot be copied.
const SOURCE: &str = "https://github.com/bottarga-dev/captain-client";

/// Folders that a command over SSH often misses, because no login shell reads the person's settings for it.
const PATHS: &str = r#"PATH="$HOME/.captain/bin:$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"; export PATH; "#;

/// What `captain version` prints. A server whose program prints something else gets this one.
pub fn version() -> String {
    format!("captain {}", env!("CARGO_PKG_VERSION"))
}

/// The `ssh` program. `CAPTAIN_SSH` names another one, for tests.
#[derive(Debug, Clone)]
pub struct Ssh {
    pub program: String,
}

/// What a command on the server came to.
struct Said {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Ssh {
    pub fn find() -> Ssh {
        Ssh { program: std::env::var("CAPTAIN_SSH").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "ssh".into()) }
    }

    /// The script runs in `sh` on the server, whatever shell the person uses there.
    fn command(&self, address: &str, script: &str) -> Command {
        let mut command = Command::new(&self.program);
        // BatchMode: a key that needs a password, or a server not seen before, fails with words instead of waiting for someone to type.
        command.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "--", address]);
        command.arg(format!("sh -c {}", quote(&format!("{PATHS}{script}"))));
        command
    }

    fn ask(&self, address: &str, script: &str, input: Option<&Path>) -> Result<Said> {
        let mut command = self.command(address, script);
        match input {
            Some(file) => command.stdin(std::fs::File::open(file).map_err(|e| format!("Cannot read {}: {e}", file.display()))?),
            None => command.stdin(Stdio::null()),
        };
        let out = command.output().map_err(|e| format!("Cannot start {}: {e}", self.program))?;
        Ok(Said { code: out.status.code(), out: String::from_utf8_lossy(&out.stdout).into_owned(), err: String::from_utf8_lossy(&out.stderr).into_owned() })
    }

    /// Runs a script on the server and gives back what it printed. A script that fails gives its last words.
    fn run(&self, address: &str, script: &str, input: Option<&Path>) -> Result<String> {
        let said = self.ask(address, script, input)?;
        match said.code {
            Some(0) => Ok(said.out),
            code => Err(failure(address, code, &said.err, &said.out)),
        }
    }

    /// Runs a script on the server and hands over each line as it is printed.
    fn follow(&self, address: &str, script: &str, mut line: impl FnMut(&str)) -> Result<()> {
        let mut child = self.command(address, script).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Cannot start {}: {e}", self.program))?;
        let errors = child.stderr.take().map(|mut err| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = std::io::Read::read_to_string(&mut err, &mut text);
                text
            })
        });
        let mut last = String::new();
        for text in BufReader::new(child.stdout.take().ok_or("ssh gave no output")?).lines().map_while(|l| l.ok()) {
            line(&text);
            last = text;
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        let err = errors.and_then(|e| e.join().ok()).unwrap_or_default();
        if status.success() { Ok(()) } else { Err(failure(address, status.code(), &err, &last)) }
    }
}

/// Why a command on the server failed, for the person. `ssh` itself ends with 255 when it cannot get there.
fn failure(address: &str, code: Option<i32>, err: &str, out: &str) -> String {
    let words = err.lines().chain(out.lines()).map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it gave no reason").chars().take(300).collect::<String>();
    if code == Some(255) {
        format!("Cannot reach {address} over SSH: {words}. Check that `ssh {address}` works in a terminal without asking for a password")
    } else {
        words
    }
}

/// In single quotes for a shell, so that nothing in it is read as a command.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// An address as `ssh` takes it: `user@server`, a server's name, or a name from the person's SSH settings.
/// It is handed to `ssh` and shown to the team, so it holds nothing but letters, digits and `. _ - @ :`.
pub fn check_address(address: &str) -> Result<String> {
    let address = address.trim();
    let fine = !address.is_empty()
        && address.len() <= 100
        && address.starts_with(|c: char| c.is_ascii_alphanumeric())
        && address.chars().all(|c| c.is_ascii_alphanumeric() || ".-_@:".contains(c))
        && address.matches('@').count() <= 1;
    if fine { Ok(address.to_string()) } else { Err(format!("\"{address}\" is not an SSH address. Use user@server, or a name from your SSH settings")) }
}

/// What a server has of the things Captain needs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    /// The kind of computer, as `uname -sm` says it: `Linux x86_64`, `Darwin arm64`.
    pub system: String,
    pub git: bool,
    pub claude: bool,
    pub cargo: bool,
    /// The `captain` program is there, in this version.
    pub captain: bool,
}

pub fn probe(ssh: &Ssh, address: &str) -> Result<Found> {
    let script = r#"uname -sm; for p in git claude cargo; do command -v $p >/dev/null 2>&1 && echo "have $p"; done; v=$(captain version 2>/dev/null | head -n 1); case "$v" in "captain "*) echo "have $v";; esac; true"#;
    let out = ssh.run(address, script, None)?;
    let has = |what: &str| out.lines().any(|l| l.trim() == format!("have {what}"));
    Ok(Found { system: out.lines().next().unwrap_or_default().trim().to_string(), git: has("git"), claude: has("claude"), cargo: has("cargo"), captain: has(&version()) })
}

/// The kind of this computer, said the same way.
fn this_system() -> String {
    Command::new("uname").arg("-sm").stdin(Stdio::null()).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// The `captain` program this process runs as, if it is that program. The Mac app is not.
pub fn own_program() -> Option<PathBuf> {
    std::env::current_exe().ok().filter(|p| p.file_name().is_some_and(|n| n == "captain"))
}

/// Puts the `captain` program on the server, in `~/.captain/bin`. A server of the same kind as this computer gets a
/// copy of this program. Any other builds it from the source with Rust, which takes a few minutes. Says which it did.
pub fn install(ssh: &Ssh, address: &str, found: &Found, own: Option<&Path>) -> Result<&'static str> {
    if let Some(own) = own.filter(|_| !found.system.is_empty() && found.system == this_system()) {
        let script = "mkdir -p \"$HOME/.captain/bin\" && chmod 700 \"$HOME/.captain\" && cat > \"$HOME/.captain/bin/captain.new\" && chmod 755 \"$HOME/.captain/bin/captain.new\" && mv \"$HOME/.captain/bin/captain.new\" \"$HOME/.captain/bin/captain\"";
        ssh.run(address, script, Some(own))?;
        return Ok("copied");
    }
    if !found.cargo {
        return Err(format!("{address} is a {} computer, so the captain program has to be built there, and Rust is not installed on it. Install Rust there (https://rustup.rs) and add the host again", if found.system.is_empty() { "different" } else { &found.system }));
    }
    let script = format!("cargo install --quiet --locked --force --git {SOURCE} captain-daemon --root \"$HOME/.captain\" 2>&1");
    ssh.run(address, &script, None).map_err(|why| format!("The captain program could not be built on {address}: {why}"))?;
    Ok("built")
}

/// A step of adding a host, for whoever shows it.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Checking,
    Installing,
    /// The server waits for a person to confirm this code on the website, signed in.
    Code { code: String, page: String, anywhere: String },
    Connected { team: String, machine: String },
    Starting,
    /// It runs, and something the person should know is not as it should be.
    Warning(String),
}

/// Connects the server to a team: it shows a code, and a person confirms it on the website from any device.
/// A server that is connected already says so at once. Gives back the team and what the server is called in it.
pub fn connect(ssh: &Ssh, address: &str, mut say: impl FnMut(Step)) -> Result<(String, String)> {
    // A site named for development goes to the server with the command.
    let site = std::env::var("CAPTAIN_SITE").ok().filter(|s| !s.trim().is_empty()).map(|s| format!("CAPTAIN_SITE={} ", quote(s.trim()))).unwrap_or_default();
    let script = format!("{site}CAPTAIN_NO_BROWSER=1 captain connect --ssh-host {}", quote(address));
    let (mut code, mut page, mut connected) = (String::new(), String::new(), None);
    ssh.follow(address, &script, |line| {
        let Some((key, value)) = line.split_once(": ") else { return };
        match key {
            "code" => code = value.to_string(),
            "page" => page = value.to_string(),
            "anywhere" => say(Step::Code { code: code.clone(), page: page.clone(), anywhere: value.to_string() }),
            "connected" => connected = value.split_once('\t').map(|(team, machine)| (team.to_string(), machine.to_string())),
            _ => {}
        }
    })?;
    connected.ok_or_else(|| format!("{address} did not say which team it joined"))
}

/// Starts Captain on the server, and has the server start it again by itself after a restart. It goes on after
/// this computer hangs up. A server that runs now and cannot start by itself later comes back with a warning.
pub fn start(ssh: &Ssh, address: &str) -> Result<Option<String>> {
    ssh.run(address, "captain start", None)?;
    let again = ssh.run(address, "captain autostart on", None).and_then(|said| did(&said, crate::STARTS_AGAIN));
    Ok(again.err().map(|why| format!("Captain runs on {address}, but will not start again by itself when the server restarts: {why}")))
}

/// Whether the server's program said it did what it was asked. One from before the command prints its help.
fn did(said: &str, words: &str) -> Result<()> {
    if said.trim_start().starts_with(words) { Ok(()) } else { Err("the captain program there is an older one. Put this one there with: captain host update <address>".into()) }
}

/// Stops Captain on the server, which then stays stopped after a restart too. Its agents' conversations are
/// kept, and the next start continues them.
pub fn stop(ssh: &Ssh, address: &str) -> Result<()> {
    ssh.run(address, "captain autostart off >/dev/null 2>&1; captain stop", None).map(|_| ())
}

/// Whether Captain runs on the server, and what it says it is doing.
pub fn status(ssh: &Ssh, address: &str) -> Result<(bool, String)> {
    let out = ssh.run(address, "captain status", None)?;
    Ok((!out.trim_start().starts_with(crate::NOT_RUNNING), out.trim().to_string()))
}

/// Sets a server up from nothing and starts it: checks what it has, puts the `captain` program there, connects it
/// to a team with a code, starts it, and remembers it on this computer. Adding a host again is safe: what is
/// already done is kept, and `renew` puts this version of the program there whatever it has.
pub fn add(home: &Home, ssh: &Ssh, address: &str, own: Option<&Path>, renew: bool, mut say: impl FnMut(Step)) -> Result<Host> {
    let address = check_address(address)?;
    say(Step::Checking);
    let found = probe(ssh, &address)?;
    if !found.git {
        return Err(format!("git is not installed on {address}. Agents need it, and a GitHub sign-in there that can fetch and push your team's repos"));
    }
    if !found.claude {
        return Err(format!("Claude Code was not found on {address}. Install it there and sign in with `claude`: agents on the host use that subscription"));
    }
    if renew || !found.captain {
        say(Step::Installing);
        // A running Captain keeps the program it started with, so it is stopped and started again below.
        let _ = stop(ssh, &address);
        install(ssh, &address, &found, own)?;
    }
    let (team, machine) = connect(ssh, &address, &mut say)?;
    say(Step::Connected { team: team.clone(), machine: machine.clone() });
    say(Step::Starting);
    if let Some(warning) = start(ssh, &address)? {
        say(Step::Warning(warning));
    }
    let host = Host { address: address.clone(), team, machine };
    let mut config = home.config()?;
    config.hosts.retain(|h| h.address != address);
    config.hosts.push(host.clone());
    home.save_config(&config)?;
    Ok(host)
}

/// What removing a host came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Removed {
    /// The host was never added here.
    Unknown,
    /// Stopped, off the team's Machines page, and forgotten here.
    Gone,
    /// Forgotten here, and still on the team's Machines page, for this reason.
    Kept(String),
}

/// Stops Captain on the server, has the server take its machine off the team, and forgets the server here.
/// A host that cannot be reached, or that will not stop, is forgotten all the same, and its machine stays on the
/// team's Machines page until someone removes it there.
pub fn remove(home: &Home, ssh: &Ssh, address: &str) -> Result<Removed> {
    let mut config = home.config()?;
    let Some(host) = config.hosts.iter().find(|h| h.address == address).cloned() else { return Ok(Removed::Unknown) };
    // Only once it is stopped: a Captain that runs would go on with a team it no longer has.
    let left = stop(ssh, address).and_then(|_| ssh.run(address, &format!("captain leave {}", quote(&host.team)), None)).and_then(|said| did(&said, crate::LEFT));
    config.hosts.retain(|h| h.address != address);
    home.save_config(&config)?;
    Ok(match left {
        Ok(()) => Removed::Gone,
        Err(why) => Removed::Kept(why),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_only_what_ssh_takes_as_a_place() {
        for fine in ["ada@build.example.com", "build", "mac-mini-1", "ada@10.0.0.7", "ada@fe80::1", " ada@build "] {
            assert_eq!(check_address(fine).unwrap(), fine.trim());
        }
        // An option for ssh, a command, a second place, or nothing at all.
        for bad in ["-oProxyCommand=x", "ada@build; rm -rf x", "ada@build x", "a@b@c", "", "$(x)", "ada@build'", &"x".repeat(101)] {
            assert!(check_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_script_reaches_the_server_as_one_quoted_word() {
        assert_eq!(quote("it's"), r"'it'\''s'");
        let command = Ssh { program: "ssh".into() }.command("ada@build", "captain connect --ssh-host 'ada@build'");
        let args: Vec<String> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        // The options come first and end with --, so that an address is never read as an option.
        assert_eq!(args[..8], ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "--", "ada@build"]);
        assert!(args[8].starts_with("sh -c 'PATH=") && args[8].ends_with(r"captain connect --ssh-host '\''ada@build'\'''"));
        assert_eq!(args.len(), 9);
    }

    #[test]
    fn a_failure_says_whether_the_server_was_reached() {
        assert!(failure("ada@build", Some(255), "ada@build: Permission denied (publickey).\n", "").starts_with("Cannot reach ada@build over SSH: ada@build: Permission denied (publickey)."));
        assert_eq!(failure("ada@build", Some(1), "", "Connect this computer to a team first\n"), "Connect this computer to a team first");
    }
}

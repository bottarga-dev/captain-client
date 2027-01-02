//! Starting Captain again by itself after the computer restarts. A server that was set up over SSH has nobody
//! who would run `captain start` after a restart, so the server does it: a Mac with a login item of the
//! person's own account, Linux with a systemd service of the person's own, or with cron where that is not there.
//! Nothing here needs an administrator.

use crate::Result;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What the login item and the service are called.
const LABEL: &str = "dev.bottarga.captain";
/// Marks the line in the person's crontab that is Captain's.
const MARK: &str = "# captain autostart";

/// What is started, and with what around it. A start by the system knows nothing of the person's shell, so the
/// folders programs are found in are written down as they are now.
pub struct Start {
    /// The `captain` program.
    pub program: PathBuf,
    /// Where `git`, Claude Code and the like are found.
    pub path: String,
    /// Captain's own folder, when it is not the usual one.
    pub captain_home: Option<String>,
    /// The person's home folder.
    pub home: PathBuf,
}

impl Start {
    /// This program as it runs now.
    pub fn here() -> Result<Start> {
        Ok(Start {
            program: std::env::current_exe().map_err(|e| e.to_string())?,
            path: std::env::var("PATH").unwrap_or_default(),
            captain_home: std::env::var("CAPTAIN_HOME").ok().filter(|h| !h.is_empty()),
            home: std::env::var_os("HOME").map(PathBuf::from).ok_or("This computer does not say where your home folder is")?,
        })
    }
    fn login_item(&self) -> PathBuf {
        self.home.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
    }
    fn service(&self) -> PathBuf {
        self.home.join(".config/systemd/user/captain.service")
    }
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The login item of a Mac: it runs `captain start` once when the person's account logs in, and lets what that
/// started go on.
fn plist(start: &Start) -> String {
    let home = start.captain_home.as_ref().map(|h| format!("<key>CAPTAIN_HOME</key><string>{}</string>", xml(h))).unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{}</string><string>start</string></array>
  <key>EnvironmentVariables</key><dict><key>PATH</key><string>{}</string>{home}</dict>
  <key>RunAtLoad</key><true/>
  <key>AbandonProcessGroup</key><true/>
</dict>
</plist>
"#,
        xml(&start.program.to_string_lossy()),
        xml(&start.path)
    )
}

/// In double quotes for a systemd file, where `%` and `$` mean something.
fn unit_word(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%").replace('$', "$$"))
}

/// The service of a Linux computer with systemd. `captain start` leaves Captain running and ends, which systemd
/// calls forking. A start that fails, as when the network is not up yet, is tried again.
fn unit(start: &Start) -> String {
    let home = start.captain_home.as_ref().map(|h| format!("Environment={}\n", unit_word(&format!("CAPTAIN_HOME={h}")))).unwrap_or_default();
    format!(
        "[Unit]\nDescription=Captain runs agents for your team\nAfter=network-online.target\n\n[Service]\nType=forking\nEnvironment={}\n{home}ExecStart={} start\nRestart=on-failure\nRestartSec=30\n\n[Install]\nWantedBy=default.target\n",
        unit_word(&format!("PATH={}", start.path)),
        unit_word(&start.program.to_string_lossy())
    )
}

/// In single quotes for the shell that cron starts. Cron itself reads `%` as the end of the command.
fn cron_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''")).replace('%', r"\%")
}

/// The person's crontab without Captain's line, and with it when there is something to start.
fn crontab(before: &str, start: Option<&Start>) -> String {
    let mut lines: Vec<String> = before.lines().filter(|l| !l.trim_end().ends_with(MARK)).map(str::to_string).collect();
    if let Some(start) = start {
        let home = start.captain_home.as_ref().map(|h| format!("CAPTAIN_HOME={} ", cron_word(h))).unwrap_or_default();
        lines.push(format!("@reboot PATH={} {home}{} start >/dev/null 2>&1 {MARK}", cron_word(&start.path), cron_word(&start.program.to_string_lossy())));
    }
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Runs a program and gives what it printed, or its last words when it failed.
fn ask(program: &str, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        // Their words are read, so they are asked for in English.
        .env("LC_ALL", "C")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program} is not there: {e}"))?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = std::io::Write::write_all(&mut stdin, text.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    Err(format!("{program} {}: {}", args.join(" "), said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it failed")))
}

fn write(file: &Path, text: &str) -> Result<()> {
    let folder = file.parent().ok_or("No folder")?;
    std::fs::create_dir_all(folder).map_err(|e| format!("Cannot create {}: {e}", folder.display()))?;
    std::fs::write(file, text).map_err(|e| format!("Cannot write {}: {e}", file.display()))
}

/// The person's crontab as it is. Someone with none yet has an empty one. Any other failure is told, because
/// what cannot be read must not be written over.
fn crontab_now() -> Result<String> {
    match ask("crontab", &["-l"], None) {
        Err(why) if why.to_lowercase().contains("no crontab") => Ok(String::new()),
        other => other,
    }
}

/// With systemd: the service is the person's own, and lingering lets it start with the computer, before anyone logs in.
fn with_systemd(start: &Start) -> Result<()> {
    ask("systemctl", &["--user", "show-environment"], None)?;
    write(&start.service(), &unit(start))?;
    let done = ask("systemctl", &["--user", "daemon-reload"], None).and_then(|_| ask("systemctl", &["--user", "enable", "captain.service"], None)).and_then(|_| ask("loginctl", &["enable-linger"], None));
    if done.is_err() {
        without_systemd(start);
    }
    done.map(|_| ())
}

fn without_systemd(start: &Start) {
    if start.service().exists() {
        let _ = ask("systemctl", &["--user", "disable", "captain.service"], None);
        let _ = std::fs::remove_file(start.service());
        let _ = ask("systemctl", &["--user", "daemon-reload"], None);
    }
}

fn with_cron(start: &Start) -> Result<()> {
    ask("crontab", &["-"], Some(&crontab(&crontab_now()?, Some(start)))).map(|_| ())
}

fn without_cron() {
    let Ok(before) = crontab_now() else { return };
    let after = crontab(&before, None);
    if after != before {
        let _ = ask("crontab", &["-"], Some(&after));
    }
}

/// Makes this computer start Captain again after a restart. Gives back when that is, in words that end a sentence.
pub fn on(start: &Start) -> Result<&'static str> {
    if cfg!(target_os = "macos") {
        // Read at the next login. Nothing is loaded now: Captain runs already.
        write(&start.login_item(), &plist(start))?;
        return Ok("when your account on it logs in after a restart. On a Mac nobody sits at, turn on automatic login");
    }
    match with_systemd(start) {
        Ok(()) => {
            without_cron();
            Ok("when it restarts")
        }
        Err(first) => with_cron(start).map(|_| "when it restarts").map_err(|second| format!("neither systemd nor cron would take it ({first}; {second})")),
    }
}

/// Takes back what `on` did. A computer that never had it is left as it is.
pub fn off(start: &Start) -> Result<()> {
    if cfg!(target_os = "macos") {
        return match std::fs::remove_file(start.login_item()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Cannot remove {}: {e}", start.login_item().display())),
            _ => Ok(()),
        };
    }
    without_systemd(start);
    without_cron();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(home: Option<&str>) -> Start {
        Start { program: "/home/ada/.captain/bin/captain".into(), path: "/home/ada/.local/bin:/usr/bin".into(), captain_home: home.map(str::to_string), home: "/home/ada".into() }
    }

    #[test]
    fn a_mac_starts_captain_at_login_and_lets_it_go_on() {
        let text = plist(&Start { program: "/Users/a&b/.captain/bin/captain".into(), ..start(None) });
        assert!(text.contains("<array><string>/Users/a&amp;b/.captain/bin/captain</string><string>start</string></array>"));
        assert!(text.contains("<key>PATH</key><string>/home/ada/.local/bin:/usr/bin</string></dict>"));
        assert!(text.contains("<key>RunAtLoad</key><true/>") && text.contains("<key>AbandonProcessGroup</key><true/>"));
        assert!(plist(&start(Some("/srv/captain"))).contains("<key>CAPTAIN_HOME</key><string>/srv/captain</string></dict>"));
    }

    #[test]
    fn a_systemd_service_runs_captain_start_with_the_folders_of_now() {
        let text = unit(&Start { path: "/opt/100%/bin:$HOME/bin".into(), ..start(Some("/srv/my captain")) });
        assert!(text.contains("\nType=forking\n") && text.contains("\nWantedBy=default.target\n"));
        assert!(text.contains("\nEnvironment=\"PATH=/opt/100%%/bin:$$HOME/bin\"\nEnvironment=\"CAPTAIN_HOME=/srv/my captain\"\n"));
        assert!(text.contains("\nExecStart=\"/home/ada/.captain/bin/captain\" start\n"));
    }

    #[test]
    fn the_crontab_keeps_what_the_person_wrote_and_holds_one_line_of_ours() {
        let theirs = "MAILTO=ada\n0 3 * * * backup\n";
        let once = crontab(theirs, Some(&start(None)));
        assert_eq!(once, format!("{theirs}@reboot PATH='/home/ada/.local/bin:/usr/bin' '/home/ada/.captain/bin/captain' start >/dev/null 2>&1 {MARK}\n"));
        // Again changes nothing, and off gives back exactly what was there.
        assert_eq!(crontab(&once, Some(&start(None))), once);
        assert_eq!(crontab(&once, None), theirs);
        assert_eq!(crontab("", None), "");
        // A percent sign would end the command for cron, and a quote would end the word for the shell.
        let odd = crontab("", Some(&Start { program: "/home/o'brien/50%/captain".into(), ..start(Some("/srv/c")) }));
        assert!(odd.contains(r" CAPTAIN_HOME='/srv/c' '/home/o'\''brien/50\%/captain' start "), "{odd}");
    }
}

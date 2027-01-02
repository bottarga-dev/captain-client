//! `captain` on the command line.

use captain_daemon::engine::{self, Event, Notice, Status, Watcher};
use captain_daemon::store::Home;
use captain_daemon::hosts::{self, Removed, Ssh, Step};
use captain_daemon::{Result, autostart, now, setup, summary, usage};
use std::io::{IsTerminal, Read};
use std::path::Path;

const HELP: &str = "captain runs your agents on this computer.

  captain connect                  Connect to a team: shows a code to confirm on the website, from any device
  captain connect <address>        The same by hand. Paste the token from the Machines page
  captain folder <folder>          Choose the folder agents work in. Without it they use Captain in your home folder
  captain repo add <folder>        Optional: use a repo you already have here, in place of fetching it
  captain repo remove <owner/name>
  captain run                      Start working. Ctrl+C stops, and the next start continues
  captain status                   Show what is running
  captain start                    Start working in the background, and go on after you log out
  captain stop                     Stop what captain start started. The next start continues
  captain autostart on             Start captain again by itself after this computer restarts
  captain autostart off            Leave it stopped after a restart
  captain leave <team>             Take this computer off a team, and off its Machines page

A server you reach over SSH can run agents too, as a machine of its own in your team:

  captain host add <user@server>   Put captain on the server, connect it to a team and start it
  captain host list                The servers you added, and whether each one runs
  captain host start <address>     Start captain on the server
  captain host stop <address>      Stop it. Its work continues at the next start
  captain host status <address>    Show what runs there
  captain host update <address>    Put this version of captain on the server and start it again
  captain host remove <address>    Stop it, take it off the team and forget it here
";

fn main() {
    // Claude Code starts this program to check an agent's hand-in.
    if let Some(code) = captain_daemon::check::as_hook() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["connect"] => sign_in(),
        ["connect", "--ssh-host", address] => sign_in_as_host(address),
        ["connect", address] => connect(address),
        ["version"] => {
            println!("{}", hosts::version());
            Ok(())
        }
        ["start"] => start(),
        ["stop"] => stop(),
        ["autostart", "on"] => autostart::Start::here().and_then(|start| autostart::on(&start)).map(|when| println!("{} {when}.", captain_daemon::STARTS_AGAIN)),
        ["autostart", "off"] => autostart::Start::here().and_then(|start| autostart::off(&start)).map(|_| println!("Captain stays stopped after this computer restarts.")),
        ["leave", team] => leave(team),
        ["host", "add", address] => add_host(address, false),
        ["host", "update", address] => add_host(address, true),
        ["host", "list"] => list_hosts(),
        ["host", "start", address] => hosts::check_address(address).and_then(|a| hosts::start(&Ssh::find(), &a)).map(|warning| println!("{}", warning.unwrap_or_else(|| format!("Captain is running on {address}, and starts again by itself when the server restarts.")))),
        ["host", "stop", address] => hosts::check_address(address).and_then(|a| hosts::stop(&Ssh::find(), &a)).map(|_| println!("Captain is stopped on {address}, and stays stopped when the server restarts. The next start continues its work.")),
        ["host", "status", address] => hosts::check_address(address).and_then(|a| hosts::status(&Ssh::find(), &a)).map(|(_, words)| println!("{words}")),
        ["host", "remove", address] => remove_host(address),
        ["folder", folder] => Home::open().and_then(|home| setup::set_folder(&home, Path::new(folder))).map(|folder| println!("Agents now work in {}. Repos are fetched into it when an issue needs them.", folder.display())),
        ["repo", "add", folder] => add_repo(folder, None),
        ["repo", "add", folder, "--name", name] => add_repo(folder, Some(name)),
        ["repo", "remove", name] => remove_repo(name),
        ["run"] => run(),
        ["status"] => status(),
        _ => {
            print!("{HELP}");
            Ok(())
        }
    };
    if let Err(why) = done {
        eprintln!("{why}");
        std::process::exit(1);
    }
}

fn sign_in() -> Result<()> {
    let home = Home::open()?;
    let started = setup::sign_in(&setup::site())?;
    println!("To connect this computer, open this page on any device and sign in with GitHub:\n\n  {}\n\nand enter the code {}\n\nWaiting for you to approve there. The code lasts ten minutes.", started.anywhere, started.code);
    // On a computer with a screen the page opens by itself, with the code filled in. On a server nothing happens.
    // Only for a person at a terminal. A script or a test gets the address in words and no browser tab.
    open_page(&started.page);
    for _ in 0..300 {
        std::thread::sleep(std::time::Duration::from_secs(2));
        if let Some((connection, machine)) = setup::finish_sign_in(&home, &started)? {
            println!("Connected to {} as {machine}.", connection.name);
            println!("Agents work in {}, and fetch the team's repos into it themselves. Start them with: captain run", home.config()?.workspace().display());
            return Ok(());
        }
    }
    Err("Nobody approved in ten minutes. Run captain connect again".into())
}

/// Opens a page for a person at a terminal. A script or a test gets the address in words and no browser tab.
fn open_page(page: &str) {
    if std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::env::var_os("CAPTAIN_NO_BROWSER").is_none() {
        let _ = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" }).arg(page).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    }
}

/// What a server runs when its owner adds it from their own computer, over SSH. It notes the address it is
/// reached at, so that the team sees an SSH host, and prints lines that the other computer reads.
fn sign_in_as_host(address: &str) -> Result<()> {
    let home = Home::open()?;
    let mut config = home.config()?;
    config.ssh_host = Some(hosts::check_address(address)?);
    home.save_config(&config)?;
    let site = captain_daemon::api::check_address(&setup::site())?;
    // Connected before, and the team still knows this machine: nothing to confirm.
    if let Some(known) = config.teams.iter().find(|t| t.url == site)
        && let Ok((connection, machine)) = setup::connect(&home, &known.url, &known.token)
    {
        println!("connected: {}\t{machine}", connection.name);
        return Ok(());
    }
    let started = setup::sign_in(&site)?;
    println!("code: {}\npage: {}\nanywhere: {}", started.code, started.page, started.anywhere);
    for _ in 0..300 {
        std::thread::sleep(std::time::Duration::from_secs(2));
        if let Some((connection, machine)) = setup::finish_sign_in(&home, &started)? {
            println!("connected: {}\t{machine}", connection.name);
            return Ok(());
        }
    }
    Err("Nobody approved in ten minutes. Add the host again".into())
}

fn add_host(address: &str, renew: bool) -> Result<()> {
    let home = Home::open()?;
    let host = hosts::add(&home, &Ssh::find(), address, hosts::own_program().as_deref(), renew, |step| match step {
        Step::Checking => println!("Looking at {address} over SSH."),
        Step::Installing => println!("Putting the captain program on it. If it has to be built there, this takes a few minutes."),
        Step::Code { code, page, anywhere } => {
            println!("To connect it to your team, open this page on any device and sign in with GitHub:\n\n  {anywhere}\n\nand enter the code {code}\n\nWaiting for you to approve there. The code lasts ten minutes.");
            open_page(&page);
        }
        Step::Connected { team, machine } => println!("Connected to {team} as {machine}."),
        Step::Starting => println!("Starting captain there."),
        Step::Warning(warning) => println!("{warning}"),
    })?;
    println!("{} now runs agents for {}, and goes on when this computer is off and after the server restarts. It uses the Claude Code and GitHub sign-ins on that server.\nSee it with: captain host status {}", host.address, host.team, host.address);
    Ok(())
}

fn list_hosts() -> Result<()> {
    let known = Home::open()?.config()?.hosts;
    if known.is_empty() {
        println!("No SSH host yet. Add one with: captain host add user@server");
    }
    let ssh = Ssh::find();
    for host in known {
        let state = match hosts::status(&ssh, &host.address) {
            Ok((true, _)) => "running".to_string(),
            Ok((false, _)) => "stopped".to_string(),
            Err(why) => why,
        };
        println!("{}  {} in {}  {state}", host.address, host.machine, host.team);
    }
    Ok(())
}

fn remove_host(address: &str) -> Result<()> {
    match hosts::remove(&Home::open()?, &Ssh::find(), address)? {
        Removed::Gone => println!("Stopped captain on {address}, took it off the team and forgot it here."),
        Removed::Kept(why) => println!("Forgot {address} here. It is still on the team's Machines page, so remove it there: {why}"),
        Removed::Unknown => return Err(format!("{address} was not added")),
    }
    Ok(())
}

/// Takes this computer off a team, by the team's name.
fn leave(name: &str) -> Result<()> {
    let home = Home::open()?;
    let Some(team) = home.config()?.teams.iter().find(|t| t.name == name).map(|t| t.team().to_string()) else {
        return Err(format!("This computer is not connected to a team called {name}"));
    };
    if home.running() {
        return Err("Captain runs here. Stop it first".into());
    }
    setup::leave(&home, &team)?;
    // A server with no team left is no SSH host of one, and has nothing to start after a restart.
    let mut config = home.config()?;
    if config.teams.is_empty() {
        config.ssh_host = None;
        home.save_config(&config)?;
        let _ = autostart::Start::here().and_then(|start| autostart::off(&start));
    }
    println!("{} {name}. Its machine is off the team's Machines page.", captain_daemon::LEFT);
    Ok(())
}

/// The file that names the process of a `captain run` on this computer, while it runs.
fn pid_file(home: &Home) -> std::path::PathBuf {
    home.file("run.pid")
}

/// The `captain run` that works from this folder, if one does.
fn running(home: &Home) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(pid_file(home)).ok()?.trim().parse().ok()?;
    // The lock ends with its process, so a number left behind by a crash is not taken for a running Captain.
    home.running().then_some(pid)
}

/// Starts `captain run` as a process of its own, which goes on after the terminal or the SSH session that started it ends.
fn start() -> Result<()> {
    let home = Home::open()?;
    if home.config()?.teams.is_empty() {
        return Err("Connect this computer to a team first, with: captain connect".into());
    }
    if home.running() {
        println!("Captain already runs here.");
        return Ok(());
    }
    let log = home.file("run.log");
    let out = std::fs::File::options().create(true).append(true).open(&log).map_err(|e| format!("Cannot write {}: {e}", log.display()))?;
    let mut command = std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    command.arg("run").stdin(std::process::Stdio::null()).stdout(out.try_clone().map_err(|e| e.to_string())?).stderr(out);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A session of its own, so that hanging up does not stop it.
        unsafe { command.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) }) };
    }
    let mut child = command.spawn().map_err(|e| format!("Cannot start captain: {e}"))?;
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if std::fs::read_to_string(pid_file(&home)).is_ok_and(|pid| pid.trim() == child.id().to_string()) {
            println!("Captain is running. What it says goes to {}", log.display());
            return Ok(());
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
    }
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    Err(format!("Captain did not start: {}", said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it gave no reason")))
}

/// Stops the `captain run` on this computer and waits until it has put its agents away.
fn stop() -> Result<()> {
    let home = Home::open()?;
    let Some(pid) = running(&home) else {
        if home.running() {
            return Err("Captain runs here in the app, or in a terminal of its own. Quit it there".into());
        }
        println!("Captain was not running here.");
        return Ok(());
    };
    #[cfg(unix)]
    {
        // The same as Ctrl+C: the agents are stopped and their conversations kept.
        if unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } != 0 {
            return Err(format!("Cannot stop captain: {}", std::io::Error::last_os_error()));
        }
        for _ in 0..400 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !home.running() {
                println!("Captain is stopped. The next start continues its work.");
                return Ok(());
            }
        }
        Err("Captain is still stopping its agents. Ask again in a moment".into())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Err("Stop captain in the terminal it runs in".into())
    }
}

fn connect(address: &str) -> Result<()> {
    // Read from the input and never as an argument, because other programs can see arguments.
    let mut token = String::new();
    if std::io::stdin().is_terminal() {
        println!("Paste the token from the Machines page and press Enter:");
        std::io::stdin().read_line(&mut token).map_err(|e| e.to_string())?;
    } else {
        std::io::stdin().take(1000).read_to_string(&mut token).map_err(|e| e.to_string())?;
    }
    let home = Home::open()?;
    let (connection, machine) = setup::connect(&home, address, &token)?;
    println!("Connected to {} as {machine}.", connection.name);
    println!("Agents work in {}, and fetch the team's repos into it themselves. To choose another folder: captain folder <folder>", home.config()?.workspace().display());
    Ok(())
}

fn add_repo(folder: &str, name: Option<&str>) -> Result<()> {
    let repo = setup::add_repo(&Home::open()?, Path::new(folder), name).map_err(|why| format!("{why}. If it is on GitHub under another address, add --name owner/repo"))?;
    println!("Agents can now work on {}. Your own files in {} stay as they are.", repo.name, repo.path.display());
    Ok(())
}

fn remove_repo(name: &str) -> Result<()> {
    if setup::remove_repo(&Home::open()?, name)? { Ok(()) } else { Err(format!("{name} was not added")) }
}

struct Terminal(Vec<String>);

impl Watcher for Terminal {
    fn status(&mut self, status: &Status) {
        let lines = describe(status);
        if lines != self.0 {
            println!("{}\n", lines.join("\n"));
            self.0 = lines;
        }
    }
    fn notice(&mut self, notice: Notice) {
        let (_, title, body) = summary::words(&notice, now());
        println!("{title}. {body}");
    }
}

fn describe(status: &Status) -> Vec<String> {
    let mut lines = vec![format!("{} of {} workers busy", status.running.len(), status.workers)];
    lines.extend(status.teams.iter().map(|t| {
        let state = if !t.online { "not connected" } else if t.working { "connected" } else { "switched off on the website" };
        format!("  {} ({state}){}", t.name, t.problem.as_ref().map_or(String::new(), |p| format!(": {p}")))
    }));
    lines.extend(status.running.iter().map(|r| format!("  {} {}", r.issue, r.title)));
    lines.extend(status.waiting.iter().map(|r| format!("  {} {} ({})", r.issue, r.title, if r.asking { "waits for an answer" } else { "waits for a free worker" })));
    if status.usage.week > 0 {
        lines.push(format!("Claude used {} tokens in the last five hours, {} this week", usage::short(status.usage.five_hours), usage::short(status.usage.week)));
    }
    lines.extend(status.problem.iter().cloned());
    lines.extend(status.unprotected.iter().cloned());
    if !status.kept.is_empty() {
        lines.push(format!("Copies with work that is not on GitHub, yours to check and delete:\n  {}", status.kept.join("\n  ")));
    }
    lines
}

fn run() -> Result<()> {
    let home = Home::open()?;
    let handle = engine::start(Home(home.0.clone()), Box::new(Terminal(vec![])))?;
    // For captain stop, and gone again when this ends.
    let _ = std::fs::write(pid_file(&home), std::process::id().to_string());
    let events = handle.events.clone();
    ctrlc::set_handler(move || {
        println!("Stopping the agents. The next start continues their work.");
        let _ = events.send(Event::Quit);
    })
    .map_err(|e| e.to_string())?;
    handle.wait();
    let _ = std::fs::remove_file(pid_file(&home));
    Ok(())
}

fn status() -> Result<()> {
    let home = Home::open()?;
    let path = home.0.join("status.json");
    let status: Option<Status> = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    match status {
        // What a stopped Captain last wrote is not what runs now.
        Some(status) if now() - status.at < 90_000 && home.running() => println!("{}", describe(&status).join("\n")),
        _ => println!("{}. Start it with: captain run", captain_daemon::NOT_RUNNING),
    }
    Ok(())
}

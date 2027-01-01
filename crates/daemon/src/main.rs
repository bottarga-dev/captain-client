//! `captain` on the command line.

use captain_daemon::engine::{self, Event, Notice, Status, Watcher};
use captain_daemon::store::Home;
use captain_daemon::{Result, now, setup, summary, usage};
use std::io::{IsTerminal, Read};
use std::path::Path;

const HELP: &str = "captain runs your agents on this computer.

  captain connect                  Connect to a team: shows a code to confirm on the website, from any device
  captain connect <address>        The same by hand. Paste the token from the Machines page
  captain folder <folder>          Choose the folder agents work in. Without it they use Captain in your home folder
  captain hold <percent>           Start no new work once this share of the Claude subscription's limit is used. 85 unless you choose
  captain repo add <folder>        Optional: use a repo you already have here, in place of fetching it
  captain repo remove <owner/name>
  captain run                      Start working. Ctrl+C stops, and the next start continues
  captain status                   Show what is running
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
        ["connect", address] => connect(address),
        ["folder", folder] => Home::open().and_then(|home| setup::set_folder(&home, Path::new(folder))).map(|folder| println!("Agents now work in {}. Repos are fetched into it when an issue needs them.", folder.display())),
        ["hold", percent] => percent.trim_end_matches('%').parse().map_err(|_| "Give a number, such as: captain hold 85".to_string()).and_then(|percent| setup::set_hold_at(&Home::open()?, percent)).map(|percent| println!("New work now waits once {percent}% of the subscription's limit is used. Running agents go on.")),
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
    if std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::env::var_os("CAPTAIN_NO_BROWSER").is_none() {
        let _ = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" }).arg(&started.page).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    }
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
    if let Some(hold) = &status.holding {
        lines.push(format!("{}. {}. New work starts in {}", engine::HOLDING, summary::used(hold), summary::minutes(hold.until, now())));
    }
    if !status.kept.is_empty() {
        lines.push(format!("Copies with work that is not on GitHub, yours to check and delete:\n  {}", status.kept.join("\n  ")));
    }
    lines
}

fn run() -> Result<()> {
    let handle = engine::start(Home::open()?, Box::new(Terminal(vec![])))?;
    let events = handle.events.clone();
    ctrlc::set_handler(move || {
        println!("Stopping the agents. The next start continues their work.");
        let _ = events.send(Event::Quit);
    })
    .map_err(|e| e.to_string())?;
    handle.wait();
    Ok(())
}

fn status() -> Result<()> {
    let path = Home::open()?.0.join("status.json");
    let status: Option<Status> = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    match status {
        Some(status) if now() - status.at < 90_000 => println!("{}", describe(&status).join("\n")),
        _ => println!("Captain is not running on this computer. Start it with: captain run"),
    }
    Ok(())
}

//! Captain on a Mac: an app with a window and a Dock icon, an icon in the menu bar that shows what the agents on this computer do, and notifications.
//! The work itself is `captain_daemon::engine`, the same as `captain run`. This file only shows it.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod notify;
mod tray;

use captain_daemon::engine::{self, Event, Handle, Notice, Status, Watcher};
use captain_daemon::store::{self, Home};
use captain_daemon::summary::{self, Kind};
use captain_daemon::now;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// What the person chose in this app. Kept beside the daemon's own files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Choices {
    /// Kinds of notification that are switched off.
    #[serde(default)]
    pub quiet: HashSet<Kind>,
    /// The Captain website that was used last, offered again when connecting.
    #[serde(default)]
    pub address: Option<String>,
}

pub struct Captain {
    pub home: Home,
    pub engine: Mutex<Option<Handle>>,
    pub status: Mutex<Status>,
    pub choices: Mutex<Choices>,
    /// Why the engine could not start, if it could not.
    pub trouble: Mutex<Option<String>>,
    /// A sign-in that waits for the person to approve in the browser.
    pub sign_in: Mutex<Option<captain_daemon::setup::SignIn>>,
    /// Why the last sign-in did not finish.
    pub sign_in_error: Mutex<Option<String>>,
    /// A dialog of ours is open.
    pub busy: AtomicBool,
    /// The servers reached over SSH, as far as the window has asked about them.
    pub hosts: Mutex<Hosts>,
}

/// What the window shows about SSH hosts beyond their names, which are in the daemon's settings.
#[derive(Debug, Clone, Default)]
pub struct Hosts {
    /// A host that is being set up: its address, what is happening, and the code to confirm on the website once there is one.
    pub adding: Option<(String, String, Option<String>)>,
    /// Why the last thing asked of a host did not work.
    pub error: Option<String>,
    /// Whether Captain runs on each host, by address: "running", "stopped", or why it could not be asked.
    pub states: std::collections::HashMap<String, String>,
}

impl Captain {
    pub fn choices_file(&self) -> std::path::PathBuf {
        self.home.file("app.json")
    }

    /// Starts the engine if a team is connected and it does not run yet.
    pub fn wake(&self, app: &AppHandle) {
        let mut engine = self.engine.lock().unwrap();
        if engine.is_some() || self.home.config().map(|c| c.teams.is_empty()).unwrap_or(true) {
            return;
        }
        match engine::start(Home(self.home.0.clone()), Box::new(Watch(app.clone()))) {
            Ok(handle) => {
                *engine = Some(handle);
                *self.trouble.lock().unwrap() = None;
            }
            Err(why) => *self.trouble.lock().unwrap() = Some(why),
        }
    }

    /// Stops the agents. Their conversations are kept and go on at the next start.
    pub fn stop(&self) {
        let handle = self.engine.lock().unwrap().take();
        if let Some(handle) = handle {
            handle.quit();
        }
        *self.status.lock().unwrap() = Status::default();
    }

    pub fn tell(&self, event: Event) {
        if let Some(handle) = self.engine.lock().unwrap().as_ref() {
            let _ = handle.events.send(event);
        }
    }
}

/// Carries what the engine reports to the icon, the window and the notifications.
struct Watch(AppHandle);

impl Watcher for Watch {
    fn status(&mut self, status: &Status) {
        let captain = self.0.state::<Captain>();
        *captain.status.lock().unwrap() = status.clone();
        let _ = self.0.emit("status", status);
        // A number on the Dock icon for what waits for the person, which shows even where notifications are off.
        if let Some(window) = self.0.get_webview_window("main") {
            let asking = status.needs.max(status.waiting.iter().filter(|r| r.asking).count()) as i64;
            let _ = window.set_badge_count((asking > 0).then_some(asking));
        }
        tray::refresh(&self.0);
    }

    fn notice(&mut self, notice: Notice) {
        let (kind, title, body) = summary::words(&notice, now());
        if !self.0.state::<Captain>().choices.lock().unwrap().quiet.contains(&kind) {
            notify::send(&title, &body);
        }
    }
}

/// Given by the login item, so that starting the Mac does not put a window on the screen.
const QUIET: &str = "--quiet";

pub fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else { return };
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    let _ = app.emit("shown", ());
}

fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else { return };
    // A window behind others comes to the front. Only the one in front is put away.
    if window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false) {
        let _ = window.hide();
    } else {
        show(app);
    }
}

pub fn quit(app: &AppHandle) {
    app.state::<Captain>().stop();
    app.exit(0);
}

fn main() {
    // Claude Code starts this program to check an agent's hand-in. That is no reason to open the app.
    if let Some(code) = captain_daemon::check::as_hook() {
        std::process::exit(code);
    }
    let home = Home::open().expect("Captain needs a folder of its own in your home folder");
    let choices: Choices = store::read(&home.file("app.json")).unwrap_or_default();
    let captain = Captain {
        home,
        engine: Mutex::new(None),
        status: Mutex::new(Status::default()),
        choices: Mutex::new(choices),
        trouble: Mutex::new(None),
        sign_in: Mutex::new(None),
        sign_in_error: Mutex::new(None),
        busy: AtomicBool::new(false),
        hosts: Mutex::new(Hosts::default()),
    };

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec![QUIET])))
        .manage(captain)
        .invoke_handler(tauri::generate_handler![
            commands::look,
            commands::sign_in,
            commands::cancel_sign_in,
            commands::connect,
            commands::disconnect,
            commands::choose_folder,
            commands::remove_repo,
            commands::set_sessions,
            commands::add_host,
            commands::host,
            commands::check_hosts,
            commands::pause,
            commands::retry,
            commands::notify,
            commands::test_notification,
            commands::notification_settings,
            commands::at_login,
            commands::open,
            commands::hide,
            commands::quit,
        ])
        .setup(|app| {
            // A Mac app like any other: an icon in the Dock and the app switcher, and a window. The menu bar icon
            // stays for a look at the agents. Started at login, Captain keeps its window closed.
            let quiet = std::env::args().any(|a| a == QUIET);
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Captain")
                .inner_size(412.0, 620.0)
                .resizable(false)
                .center()
                .visible(!quiet)
                .build()?;
            let handle = app.handle().clone();
            window.on_window_event(move |event| {
                // Closing the window puts it away. The agents go on, and the Dock or the menu bar icon brings it back.
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.hide();
                    }
                }
            });

            // The Mac asks the person once whether Captain may show notifications.
            notify::start();
            tray::build(app.handle(), toggle)?;
            let handle = app.handle().clone();
            let captain = handle.state::<Captain>();
            captain.wake(&handle);
            tray::refresh(&handle);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Captain could not start");

    app.run(|app, event| {
        // Closing the window must not end the app, and ending the app must stop the agents first.
        match event {
            RunEvent::ExitRequested { api, code, .. } => {
                if code.is_none() {
                    api.prevent_exit();
                } else {
                    app.state::<Captain>().stop();
                }
            }
            // A click on the Dock icon, or opening the app again while it runs.
            #[cfg(target_os = "macos")]
            RunEvent::Reopen { .. } => show(app),
            _ => {}
        }
    });
}

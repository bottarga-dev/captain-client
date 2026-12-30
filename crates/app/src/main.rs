//! Captain in the menu bar: an icon that shows what the agents on this computer do, a small window under it, and notifications.
//! The work itself is `captain_daemon::engine`, the same as `captain run`. This file only shows it.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod tray;

use captain_daemon::engine::{self, Event, Handle, Notice, Status, Watcher};
use captain_daemon::store::{self, Home};
use captain_daemon::summary::{self, Kind};
use captain_daemon::now;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_notification::NotificationExt;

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
    /// A dialog of ours is open, so losing focus must not close the window.
    pub busy: AtomicBool,
    /// When the window was last hidden. A click on the icon first takes the focus away and then arrives.
    pub hidden: AtomicI64,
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
        tray::refresh(&self.0);
    }

    fn notice(&mut self, notice: Notice) {
        let (kind, title, body) = summary::words(&notice, now());
        if !self.0.state::<Captain>().choices.lock().unwrap().quiet.contains(&kind) {
            let _ = self.0.notification().builder().title(title).body(body).show();
        }
    }
}

pub fn show(app: &AppHandle) {
    use tauri_plugin_positioner::{Position, WindowExt};
    let Some(window) = app.get_webview_window("main") else { return };
    let _ = window.move_window_constrained(Position::TrayBottomCenter);
    let _ = window.show();
    let _ = window.set_focus();
    let _ = app.emit("shown", ());
}

fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else { return };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
    } else if now() - app.state::<Captain>().hidden.load(Ordering::Relaxed) > 250 {
        show(app);
    }
}

pub fn quit(app: &AppHandle) {
    app.state::<Captain>().stop();
    app.exit(0);
}

fn main() {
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
        hidden: AtomicI64::new(0),
    };

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .manage(captain)
        .invoke_handler(tauri::generate_handler![
            commands::look,
            commands::sign_in,
            commands::cancel_sign_in,
            commands::connect,
            commands::disconnect,
            commands::choose_folder,
            commands::remove_repo,
            commands::pause,
            commands::retry,
            commands::notify,
            commands::at_login,
            commands::open,
            commands::hide,
            commands::quit,
        ])
        .setup(|app| {
            // No Dock icon and no place in the app switcher: Captain lives in the menu bar.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Captain")
                .inner_size(412.0, 620.0)
                .resizable(false)
                .decorations(false)
                .transparent(true)
                .always_on_top(true)
                .skip_taskbar(true)
                .visible_on_all_workspaces(true)
                .visible(false)
                .build()?;
            let handle = app.handle().clone();
            window.on_window_event(move |event| {
                if let WindowEvent::Focused(false) = event {
                    let captain = handle.state::<Captain>();
                    if !captain.busy.load(Ordering::Relaxed) {
                        captain.hidden.store(now(), Ordering::Relaxed);
                        if let Some(window) = handle.get_webview_window("main") {
                            let _ = window.hide();
                        }
                    }
                }
            });

            tray::build(app.handle(), toggle)?;
            let handle = app.handle().clone();
            let captain = handle.state::<Captain>();
            captain.wake(&handle);
            tray::refresh(&handle);
            // Nothing to see until a team is connected, so the first start opens the window by itself.
            if captain.engine.lock().unwrap().is_none() {
                let later = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    let shown = later.clone();
                    let _ = later.run_on_main_thread(move || show(&shown));
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Captain could not start");

    app.run(|app, event| {
        // Closing the window must not end the app, and ending the app must stop the agents first.
        if let RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() {
                api.prevent_exit();
            } else {
                app.state::<Captain>().stop();
            }
        }
    });
}

//! The icon in the menu bar.

use crate::Captain;
use captain_daemon::now;
use captain_daemon::summary::{self, Mood};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

const ID: &str = "captain";

macro_rules! picture {
    ($name:literal) => {
        (include_bytes!(concat!("../icons/tray/", $name, "-on-light-bar.png")).as_slice(), include_bytes!(concat!("../icons/tray/", $name, "-on-dark-bar.png")).as_slice())
    };
}

/// The picture for a light bar and the one for a dark bar.
fn pictures(mood: Mood) -> (&'static [u8], &'static [u8]) {
    match mood {
        Mood::Working => picture!("working"),
        Mood::Ready => picture!("ready"),
        Mood::Needs => picture!("needs"),
        Mood::Paused => picture!("paused"),
        Mood::Limit => picture!("limit"),
        Mood::Offline => picture!("offline"),
    }
}

pub fn build(app: &AppHandle, on_click: fn(&AppHandle)) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Captain", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Captain", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    TrayIconBuilder::with_id(ID)
        .icon_templated(Image::from_bytes(pictures(Mood::Ready).0)?)
        .tooltip("Captain")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => crate::show(app),
            "quit" => crate::quit(app),
            _ => {}
        })
        .on_tray_icon_event(move |tray, event| {
            tauri_plugin_positioner::on_tray_event(tray.app_handle(), &event);
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                on_click(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// Shows the right picture for what happens now. Safe to call from any thread.
pub fn refresh(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(tray) = handle.tray_by_id(ID) else { return };
        let captain = handle.state::<Captain>();
        let (mood, mut words) = summary::mood(&captain.status.lock().unwrap(), now());
        if let Some(trouble) = captain.trouble.lock().unwrap().clone() {
            words = trouble;
        }
        // The lit lamp is the point of these two, and a template picture has no colour, so they are drawn in full
        // and chosen by how dark the bar is. The others are templates, which the Mac colours to suit the bar.
        let lit = matches!(mood, Mood::Working | Mood::Needs);
        let (light, dark) = pictures(mood);
        let bytes = if lit && dark_bar(&tray, &handle) { dark } else { light };
        if let Ok(image) = Image::from_bytes(bytes) {
            let _ = if lit { tray.set_icon(Some(image)) } else { tray.set_icon_templated(Some(image)) };
        }
        let _ = tray.set_tooltip(Some(format!("Captain: {words}")));
    });
}

/// The bar takes its colour from the desktop picture, not from the light or dark setting, so ask the icon's own button.
#[cfg(target_os = "macos")]
fn dark_bar(tray: &TrayIcon, app: &AppHandle) -> bool {
    use objc2_app_kit::NSAppearanceCustomization as _;
    let asked = tray.with_inner_tray_icon(|inner| {
        let mtm = objc2::MainThreadMarker::new()?;
        let button = inner.ns_status_item()?.button(mtm)?;
        Some(button.effectiveAppearance().name().to_string().contains("Dark"))
    });
    asked.ok().flatten().unwrap_or_else(|| dark_setting(app))
}

#[cfg(not(target_os = "macos"))]
fn dark_bar(_: &TrayIcon, app: &AppHandle) -> bool {
    dark_setting(app)
}

fn dark_setting(app: &AppHandle) -> bool {
    app.get_webview_window("main").and_then(|w| w.theme().ok()).is_some_and(|t| t == tauri::Theme::Dark)
}

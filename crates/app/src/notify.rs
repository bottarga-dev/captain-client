//! Notifications through the Mac's own notification centre. The Mac asks the person once whether Captain may show
//! them; until they allow it nothing appears, so the app shows what the Mac decided and how to change it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI8, Ordering};

/// What the Mac last said: -1 not asked yet, 0 the person has not decided, 1 refused, 2 allowed.
static ALLOWED: AtomicI8 = AtomicI8::new(-1);
/// Why the last notification could not be shown.
static FAILED: Mutex<Option<String>> = Mutex::new(None);

/// "allowed", "refused", "undecided", or "unknown" before the Mac has answered.
pub fn state() -> &'static str {
    match ALLOWED.load(Ordering::Relaxed) {
        2 => "allowed",
        1 => "refused",
        0 => "undecided",
        _ => "unknown",
    }
}

pub fn failure() -> Option<String> {
    FAILED.lock().unwrap().clone()
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{ALLOWED, FAILED};
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{ClassType, define_class, msg_send};
    use objc2_foundation::{NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions, UNNotificationRequest,
        UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    use std::ptr::NonNull;
    use std::sync::atomic::Ordering;

    define_class!(
        // Without this the Mac shows nothing while Captain's own window is in front.
        #[unsafe(super(NSObject))]
        #[name = "CaptainNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(&self, _center: &UNUserNotificationCenter, _notification: &UNNotification, show: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
                show.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List | UNNotificationPresentationOptions::Sound,));
            }
        }
    );

    fn words(error: *mut NSError) -> Option<String> {
        // The Mac hands over a valid error or nothing.
        unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string())
    }

    /// Asks the Mac what the person decided. The answer arrives a moment later and is kept for `state`.
    pub fn refresh() {
        let seen = RcBlock::new(|settings: NonNull<UNNotificationSettings>| {
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            ALLOWED.store(if status == UNAuthorizationStatus::NotDetermined { 0 } else if status == UNAuthorizationStatus::Denied { 1 } else { 2 }, Ordering::Relaxed);
        });
        UNUserNotificationCenter::currentNotificationCenter().getNotificationSettingsWithCompletionHandler(&seen);
    }

    /// Once at the start: the Mac shows its own question the first time, and never again.
    pub fn start() {
        let centre = UNUserNotificationCenter::currentNotificationCenter();
        let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::class(), new] };
        centre.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The centre does not keep its delegate alive, and it is needed for as long as the app runs.
        std::mem::forget(delegate);
        let answered = RcBlock::new(|allowed: Bool, error: *mut NSError| {
            if let Some(why) = words(error) {
                *FAILED.lock().unwrap() = Some(why);
            }
            ALLOWED.store(if allowed.as_bool() { 2 } else { 1 }, Ordering::Relaxed);
            refresh();
        });
        centre.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound | UNAuthorizationOptions::Badge, &answered);
    }

    pub fn send(title: &str, body: &str) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&captain_daemon::uuid()), &content, None);
        let done = RcBlock::new(|error: *mut NSError| {
            let why = words(error);
            if let Some(why) = &why {
                eprintln!("Captain could not show a notification: {why}");
            }
            *FAILED.lock().unwrap() = why;
        });
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, Some(&done));
        refresh();
    }
}

#[cfg(target_os = "macos")]
pub use mac::{refresh, send, start};

#[cfg(not(target_os = "macos"))]
pub fn refresh() {}
#[cfg(not(target_os = "macos"))]
pub fn start() {}
#[cfg(not(target_os = "macos"))]
pub fn send(_title: &str, _body: &str) {}

//! Runs agents on a person's own computer. It asks Captain for issues, starts Claude Code on each
//! one in its own copy of the repo, and tells Captain how it went.

pub mod api;
pub mod autostart;
pub mod check;
pub mod claude;
pub mod engine;
pub mod git;
pub mod hooks;
pub mod hosts;
pub mod merge;
pub mod release;
pub mod repos;
pub mod rules;
pub mod screen;
pub mod setup;
pub mod summary;
pub mod usage;
pub mod store;

use std::time::{SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, String>;

/// How `captain status` starts when nothing runs. A computer that asks a server over SSH tells by it.
pub const NOT_RUNNING: &str = "Captain is not running on this computer";

/// How `captain autostart on` and `captain leave` start when they did it. A computer that asks a server over SSH
/// tells by them: a program from before these commands prints its help and says all is well.
pub const STARTS_AGAIN: &str = "Captain starts again by itself";
pub const LEFT: &str = "This computer left";

/// Milliseconds since 1970.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn random_bytes() -> [u8; 16] {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("this computer gives no random numbers");
    bytes
}

/// A version 4 UUID, the form Claude Code wants for a conversation.
pub fn uuid() -> String {
    let mut b = random_bytes();
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

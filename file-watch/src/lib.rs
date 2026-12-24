//! inotify's interface on every platform Spira runs on.

#[cfg(target_os = "linux")]
pub use inotify::*;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
mod masks;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(target_os = "macos")]
pub use masks::*;

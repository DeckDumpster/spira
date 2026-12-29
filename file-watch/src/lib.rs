//! inotify's interface on every platform Spira runs on.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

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

/// The setting that limits how many watches one user can hold open on Linux.
pub const INSTANCES_SYSCTL: &str = "fs.inotify.max_user_instances";

/// Why a watch could not be opened or read. On Linux, os error 24 also names [`INSTANCES_SYSCTL`].
pub fn explain(e: &std::io::Error) -> String {
    const EMFILE: i32 = 24;
    if cfg!(target_os = "linux") && e.raw_os_error() == Some(EMFILE) {
        format!("{e}; the limit is {INSTANCES_SYSCTL}")
    } else {
        e.to_string()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test_id(t4vu47v)]
    #[test]
    fn only_os_error_24_names_the_instance_limit() {
        let said = |errno| explain(&std::io::Error::from_raw_os_error(errno));
        assert!(said(24).contains("os error 24") && said(24).contains(INSTANCES_SYSCTL));
        assert!(!said(28).contains(INSTANCES_SYSCTL));
    }
}

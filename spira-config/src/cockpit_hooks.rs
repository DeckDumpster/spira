//! How the cockpit's tmux server and its changes are known without the process table: the
//! socket's identity, and the tmux hooks that stamp a change. `layout ensure` installs the hooks,
//! and the reconciler holds no answer about a server that lacks one.

use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Each hook with the `set-hook` flag naming its scope.
pub const HOOKS: [(&str, &str); 8] = [
    ("session-closed", "-g"),
    ("session-renamed", "-g"),
    ("window-unlinked", "-g"),
    ("after-set-option", "-g"),
    ("pane-exited", "-g"),
    ("pane-died", "-g"),
    ("client-detached", "-g"),
    ("window-layout-changed", "-gw"),
];

/// The one tmux invocation listing both scopes.
pub const SHOW: [&str; 5] = ["show-hooks", "-g", ";", "show-hooks", "-gw"];

/// The file whose modification time moves on every such change.
pub fn stamp(run: &Path) -> PathBuf {
    run.join("cockpit.moved")
}

pub fn command(run: &Path) -> String {
    format!("run-shell -b \"touch {}\"", stamp(run).display())
}

/// The hooks `listing` (what `SHOW` prints) does not set to `command`. An unset hook is listed
/// by its bare name, a set one as `name[index] command` with tmux's own quoting.
pub fn missing(listing: &str, run: &Path) -> Vec<(&'static str, &'static str)> {
    let unquoted = |s: &str| s.replace('"', "");
    let want = unquoted(&command(run));
    HOOKS
        .into_iter()
        .filter(|(name, _)| {
            !listing.lines().any(|line| {
                line.split_once(' ').is_some_and(|(slot, set)| {
                    slot.strip_prefix(name)
                        .is_some_and(|index| index.starts_with('['))
                        && unquoted(set) == want
                })
            })
        })
        .collect()
}

/// The directory of the default tmux socket for this user.
pub fn socket_dir() -> PathBuf {
    let tmp = std::env::var_os("TMUX_TMPDIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| PathBuf::from(system_paths::TMP), PathBuf::from);
    tmp.join(format!("tmux-{}", unsafe { libc::getuid() }))
}

/// The inode and change time of the default tmux socket in `dir`; `None` when it is absent, is
/// not a socket, or refuses a connect, which is how a dead server's leftover file is told from a
/// live one. A new server binds a new inode, and tmux changes the socket's mode as sessions go
/// from attached to unattached and back.
pub fn socket_identity(dir: &Path) -> Option<String> {
    let socket = dir.join("default");
    let meta = std::fs::metadata(&socket)
        .ok()
        .filter(|m| m.file_type().is_socket())?;
    accepts(&socket).then_some(())?;
    Some(format!(
        "{}:{}.{}",
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec()
    ))
}

/// Whether a server answers a connect at `socket`: refused means none. The connect never waits,
/// and a full accept queue (a busy server) counts as answering.
fn accepts(socket: &Path) -> bool {
    let bytes = socket.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= addr.sun_path.len() {
        return false;
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    addr.sun_path
        .iter_mut()
        .zip(bytes)
        .for_each(|(d, s)| *d = *s as libc::c_char);
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return false;
    }
    let _close = unsafe { OwnedFd::from_raw_fd(fd) };
    let rc = unsafe {
        libc::connect(
            fd,
            std::ptr::addr_of!(addr).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN)
}

/// [`socket_identity`] of this user's default tmux socket.
pub fn server_identity() -> Option<String> {
    socket_identity(&socket_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tm7wrrl)]
    #[test]
    fn the_hooks_that_catch_a_pane_ending_and_a_client_leaving_are_listed_until_set() {
        let run = Path::new("run");
        let names: Vec<&str> = missing("", run).into_iter().map(|(n, _)| n).collect();
        for hook in ["pane-exited", "pane-died", "client-detached"] {
            assert!(names.contains(&hook), "{hook}");
        }
        let all: String = HOOKS
            .iter()
            .map(|(h, _)| format!("{h}[0] {}\n", command(run)))
            .collect();
        assert!(missing(&all, run).is_empty());
    }
}

//! The socket's mode and the kernel's word on who connected are decided here and nowhere else
//! in the server.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;

use ports::Peer;

pub(crate) fn bind_socket(socket_path: &str) -> io::Result<UnixListener> {
    if std::path::Path::new(socket_path).exists() {
        let _ = crate::disk::fs().remove(std::path::Path::new(socket_path));
    }
    let listener = UnixListener::bind(socket_path)?;
    // Group-readable/writable only: the operator's group (spira) can reach the socket, the
    // credential this process holds is never written to it, only used to answer requests.
    if let Ok(meta) = std::fs::metadata(socket_path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o660);
        let _ = std::fs::set_permissions(socket_path, perms);
    }
    Ok(listener)
}

#[repr(C)]
struct Ucred {
    pid: i32,
    uid: u32,
    gid: u32,
}

extern "C" {
    fn getsockopt(fd: i32, level: i32, name: i32, val: *mut Ucred, len: *mut u32) -> i32;
}

/// The process and user at the other end of `stream`, as the kernel reports them.
pub(crate) fn peer_of(stream: &impl AsRawFd) -> Peer {
    const SOL_SOCKET: i32 = 1;
    const SO_PEERCRED: i32 = 17;
    let mut cred = Ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<Ucred>() as u32;
    let known = unsafe {
        getsockopt(
            stream.as_raw_fd(),
            SOL_SOCKET,
            SO_PEERCRED,
            &mut cred,
            &mut len,
        )
    } == 0;
    Peer {
        pid: known.then_some(cred.pid),
        uid: known.then_some(cred.uid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixStream;

    #[test_id(thesp7i)]
    #[test]
    fn the_bound_socket_is_group_only_and_names_the_peer_that_connected() {
        let dir = testkit::TempDir::new("lc-net-bind");
        let path = dir.join("net.sock");
        let listener = bind_socket(path.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o660);
        let _client = UnixStream::connect(&path).unwrap();
        let (server, _) = listener.accept().unwrap();
        let me = std::fs::metadata(system_paths::PROC_SELF).unwrap();
        assert_eq!(
            peer_of(&server),
            Peer {
                pid: Some(std::process::id() as i32),
                uid: Some(me.uid())
            }
        );
    }
}

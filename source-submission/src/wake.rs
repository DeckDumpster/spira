//! What wakes a program that is not listening: writes to the files it needs, the kernel's reports
//! that a TCP socket was destroyed or an address added, and the expiry of the `TIME_WAIT` sockets
//! that hold its port, which the kernel reports to nobody and so is a deadline.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use file_watch::{EventMask, Inotify, WatchMask};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::net::TcpListener;

/// One thing the kernel said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// A TCP socket that was on this local address is gone.
    Destroyed(SocketAddr),
    Added(IpAddr),
    /// Reports were dropped: any of them may have been the awaited one.
    Lost,
}

/// Whether a socket on `held` can keep `addr` from being bound: same port, on the same address
/// or with a wildcard on either side (a `[::]` listener holds the IPv4 port too).
fn overlaps(held: SocketAddr, addr: SocketAddr) -> bool {
    held.port() == addr.port()
        && (held.ip().is_unspecified()
            || addr.ip().is_unspecified()
            || held.ip().to_canonical() == addr.ip().to_canonical())
}

/// Whether `report` says a socket that could have held `addr` is gone.
pub fn frees(report: &Report, addr: SocketAddr) -> bool {
    match report {
        Report::Destroyed(gone) => overlaps(*gone, addr),
        Report::Lost => true,
        Report::Added(_) => false,
    }
}

pub fn brings(report: &Report, addr: IpAddr) -> bool {
    match report {
        Report::Added(added) => *added == addr,
        Report::Lost => true,
        Report::Destroyed(_) => false,
    }
}

/// A socket the kernel lists on a local address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holder {
    pub at: SocketAddr,
    pub held: Held,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Listening {
        v6only: bool,
    },
    /// In `TIME_WAIT` or `FIN_WAIT2`, with what is left on its timer.
    Expiring(Duration),
}

/// A `TIME_WAIT` timer is armed for a minute, and the kernel's timer wheel may run one that long
/// an eighth late, listing it with nothing left until it does.
pub const LAPSE_SLACK: Duration = Duration::from_secs(8);

/// Whether `holder`, on this port, certainly refuses a bind of `addr`. Stricter than
/// [`overlaps`]: a wrong wake costs one bind, a listener wrongly believed costs the deadline.
fn blocks(holder: &Holder, addr: SocketAddr) -> bool {
    let covers = |wildcard: IpAddr, v6only: bool, other: IpAddr| {
        wildcard.is_unspecified()
            && match wildcard {
                IpAddr::V4(_) => other.is_ipv4(),
                IpAddr::V6(_) => !v6only || other.is_ipv6(),
            }
    };
    let (held, ip) = (holder.at.ip().to_canonical(), addr.ip().to_canonical());
    let v6only = matches!(holder.held, Held::Listening { v6only: true });
    holder.at.port() == addr.port()
        && (held == ip || covers(held, v6only, ip) || covers(ip, false, held))
}

/// How long until the expiring sockets on `addr` are gone. `None` when there are none, or when a
/// listener holds it too: its destruction is reported, and a deadline beside it would come round
/// for as long as it closed connections.
pub fn lapses(holders: &[Holder], addr: SocketAddr) -> Option<Duration> {
    let mut longest = None;
    for holder in holders.iter().filter(|h| blocks(h, addr)) {
        match holder.held {
            Held::Listening { .. } => return None,
            Held::Expiring(left) => longest = longest.max(Some(left)),
        }
    }
    longest.map(|left| left + LAPSE_SLACK)
}

pub type Pending<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A subscription to the kernel's reports. A `next` dropped before it resolves loses nothing.
pub trait Reports: Send {
    fn next(&mut self) -> Pending<'_, Result<Report, String>>;
}

/// The host's network, as far as the listener meets it.
pub trait Host: Send + Sync {
    fn destroyed_sockets(&self) -> Result<Box<dyn Reports>, String>;
    fn added_addresses(&self) -> Result<Box<dyn Reports>, String>;
    /// The listening and expiring TCP sockets. Does not block.
    fn holders(&self) -> Result<Vec<Holder>, String>;
    fn bind(&self, addr: SocketAddr) -> Pending<'_, io::Result<TcpListener>>;
}

pub struct Kernel;

#[cfg(target_os = "linux")]
mod netlink;
#[cfg(target_os = "linux")]
use netlink::*;
#[cfg(not(target_os = "linux"))]
mod route;

/// The entries whose change can change what `path` reads: the file in its directory, each
/// symlink on the way and what it points at, and the first component that is not there yet.
fn entries(path: &Path, hops: u8, out: &mut BTreeSet<(PathBuf, OsString)>) {
    let mut at = PathBuf::new();
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let Some(name) = at.file_name().map(ToOwned::to_owned) else {
            continue;
        };
        let dir = match at.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        match std::fs::symlink_metadata(&at) {
            Err(_) => {
                out.insert((dir, name));
                return;
            }
            Ok(meta) if meta.is_symlink() => {
                out.insert((dir.clone(), name));
                if let (Ok(to), Some(left)) = (std::fs::read_link(&at), hops.checked_sub(1)) {
                    let mut target = dir.join(to);
                    target.extend(parts);
                    entries(&target, left, out);
                }
                return;
            }
            Ok(_) if parts.peek().is_none() => {
                out.insert((dir, name));
            }
            Ok(_) => {}
        }
    }
}

/// The inotify watch on the files a program that is not listening needs. It serves one wait:
/// what it was armed for may have moved by then, so the next look arms a new one.
pub struct Files {
    fd: AsyncFd<Inotify>,
    /// Per watch descriptor, the directory and the names in it that matter.
    watched: BTreeMap<i32, (PathBuf, BTreeSet<OsString>)>,
}

impl Files {
    pub fn new() -> Result<Files, String> {
        let inotify = Inotify::init().map_err(|e| e.to_string())?;
        Ok(Files {
            // SAFETY: `inotify` owns its descriptor for the life of the AsyncFd.
            fd: unsafe { AsyncFd::register_with_interest(inotify, Interest::READABLE) }
                .map_err(|e| e.to_string())?,
            watched: BTreeMap::new(),
        })
    }

    /// Watches `file`, which need not exist yet.
    pub fn add(&mut self, file: &Path) -> Result<(), String> {
        let mut armed = BTreeSet::new();
        loop {
            let mut wanted = BTreeSet::new();
            entries(file, 8, &mut wanted);
            // Looked at again once watched: what appeared in between would never be heard.
            if wanted.is_subset(&armed) {
                return Ok(());
            }
            for (dir, name) in wanted {
                let wd = self
                    .fd
                    .get_ref()
                    .watches()
                    .add(
                        &dir,
                        WatchMask::CLOSE_WRITE
                            | WatchMask::MOVED_TO
                            | WatchMask::CREATE
                            | WatchMask::DELETE_SELF
                            | WatchMask::MOVE_SELF
                            | WatchMask::ONLYDIR,
                    )
                    .map_err(|e| format!("{}: {e}", dir.display()))?
                    .get_watch_descriptor_id();
                let (_, names) = self
                    .watched
                    .entry(wd)
                    .or_insert_with(|| (dir.clone(), BTreeSet::new()));
                names.insert(name.clone());
                armed.insert((dir, name));
            }
        }
    }

    /// Whether what is queued may have changed one of the files.
    fn drain(&mut self) -> Result<bool, String> {
        let mut buf = [0u8; 16 * 1024];
        let mut changed = false;
        loop {
            let events = match self.fd.get_mut().read_events(&mut buf) {
                Ok(events) => events,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(changed),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.to_string()),
            };
            for event in events {
                if event.mask.intersects(
                    EventMask::Q_OVERFLOW | EventMask::DELETE_SELF | EventMask::MOVE_SELF,
                ) {
                    changed = true;
                }
                let wd = event.wd.get_watch_descriptor_id();
                let (Some(name), Some((dir, names))) = (event.name, self.watched.get(&wd)) else {
                    continue;
                };
                // A new regular file is heard when it is closed; a link or directory never is.
                let unwritten = event.mask.contains(EventMask::CREATE)
                    && !event.mask.contains(EventMask::ISDIR)
                    && std::fs::symlink_metadata(dir.join(name))
                        .is_ok_and(|m| m.is_file() && m.nlink() == 1);
                changed |= names.contains(name) && !unwritten;
            }
        }
    }

    /// Resolves when one of the files may read differently. A call dropped before it resolves
    /// loses nothing.
    pub async fn changed(&mut self) -> Result<(), String> {
        loop {
            self.fd
                .readable_mut()
                .await
                .map_err(|e| e.to_string())?
                .clear_ready();
            if self.drain()? {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destroyed(at: &str) -> Report {
        Report::Destroyed(at.parse().unwrap())
    }

    #[test_id(t2ogkm2)]
    #[test]
    fn a_socket_frees_a_port_only_on_that_port_and_an_address_that_overlaps() {
        let ours: SocketAddr = "127.0.0.1:2525".parse().unwrap();
        for holder in ["127.0.0.1:2525", "0.0.0.0:2525", "[::]:2525"] {
            assert!(frees(&destroyed(holder), ours), "{holder}");
        }
        assert!(frees(&destroyed("[::ffff:127.0.0.1]:2525"), ours));
        for other in ["127.0.0.1:2526", "127.0.0.2:2525", "[::1]:2525"] {
            assert!(!frees(&destroyed(other), ours), "{other}");
        }
        assert!(frees(
            &destroyed("127.0.0.2:2525"),
            "0.0.0.0:2525".parse().unwrap()
        ));
        assert!(frees(&Report::Lost, ours));
    }

    #[test_id(t2sf2qs)]
    #[test]
    fn a_port_lapses_with_the_last_of_its_expiring_sockets_unless_a_listener_holds_it() {
        let ours: SocketAddr = "127.0.0.1:2525".parse().unwrap();
        let holder = |at: &str, held| Holder {
            at: at.parse().unwrap(),
            held,
        };
        let expiring = |at, secs| holder(at, Held::Expiring(Duration::from_secs(secs)));
        let mut holders = vec![
            expiring("127.0.0.1:2525", 10),
            expiring("[::ffff:127.0.0.1]:2525", 40),
            expiring("127.0.0.1:2526", 50),
            holder("127.0.0.1:2526", Held::Listening { v6only: false }),
        ];
        assert_eq!(
            lapses(&holders, ours),
            Some(Duration::from_secs(40) + LAPSE_SLACK)
        );
        assert_eq!(lapses(&holders[2..], ours), None);
        let listening = |at, v6only| holder(at, Held::Listening { v6only });
        let beside = |listener: Holder, addr: &'static str| {
            let waiting = expiring(addr, 10);
            lapses(&[listener, waiting], addr.parse().unwrap()).is_some()
        };
        for (listener, v6only, addr) in [
            ("127.0.0.1:2525", false, "127.0.0.1:2525"),
            ("0.0.0.0:2525", false, "127.0.0.1:2525"),
            ("[::]:2525", false, "127.0.0.1:2525"),
            ("[::]:2525", true, "[::1]:2525"),
            ("127.0.0.1:2525", false, "0.0.0.0:2525"),
            ("0.0.0.0:2525", false, "[::]:2525"),
        ] {
            assert!(
                !beside(listening(listener, v6only), addr),
                "{listener} {addr}"
            );
        }
        for (listener, v6only, addr) in [
            ("[::1]:2525", false, "0.0.0.0:2525"),
            ("0.0.0.0:2525", false, "[::1]:2525"),
            ("[::]:2525", true, "127.0.0.1:2525"),
            ("[::]:2525", true, "0.0.0.0:2525"),
        ] {
            assert!(
                beside(listening(listener, v6only), addr),
                "{listener} {addr}"
            );
        }
        holders.push(listening("0.0.0.0:2525", false));
        assert_eq!(lapses(&holders, ours), None);
    }

    /// The parser against the kernel's own bytes: a dump answers in the form an addition is
    /// reported in.
    #[test_id(tgfdfu3)]
    #[tokio::test]
    async fn the_kernels_address_messages_are_read() {
        let mut netlink = Netlink::open(libc::NETLINK_ROUTE, &RTNL_IFADDR, parse_added).unwrap();
        let mut request = [0u8; 24];
        request[..4].copy_from_slice(&24u32.to_ne_bytes());
        request[4..6].copy_from_slice(&libc::RTM_GETADDR.to_ne_bytes());
        let flags = (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16;
        request[6..8].copy_from_slice(&flags.to_ne_bytes());
        // SAFETY: the buffer is readable for the length given.
        let sent = unsafe {
            libc::send(
                netlink.fd.as_raw_fd(),
                request.as_ptr().cast(),
                request.len(),
                0,
            )
        };
        assert_eq!(sent, 24);
        let loopback = Report::Added("127.0.0.1".parse().unwrap());
        while netlink.next().await.unwrap() != loopback {}
    }
}

//! What wakes a program that is not listening: writes to the files it needs, and the kernel's
//! reports that a TCP socket was destroyed or an address added. Nothing here is on a timer.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use inotify::{EventMask, Inotify, WatchMask};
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

/// Whether `report` says a socket that could have held `addr` is gone: same port, on the same
/// address or a wildcard of either family (a `[::]` listener holds the IPv4 port too).
pub fn frees(report: &Report, addr: SocketAddr) -> bool {
    match report {
        Report::Destroyed(gone) => {
            gone.port() == addr.port()
                && (gone.ip().is_unspecified()
                    || gone.ip().to_canonical() == addr.ip().to_canonical())
        }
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

pub type Pending<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A subscription to the kernel's reports. A `next` dropped before it resolves loses nothing.
pub trait Reports: Send {
    fn next(&mut self) -> Pending<'_, Result<Report, String>>;
}

/// The host's network, as far as the listener meets it.
pub trait Host: Send + Sync {
    fn destroyed_sockets(&self) -> Result<Box<dyn Reports>, String>;
    fn added_addresses(&self) -> Result<Box<dyn Reports>, String>;
    fn bind(&self, addr: SocketAddr) -> Pending<'_, io::Result<TcpListener>>;
}

pub struct Kernel;

const SOCK_DIAG_TCP_DESTROY: [u32; 2] = [1, 3]; // SKNLGRP_INET_TCP_DESTROY, SKNLGRP_INET6_TCP_DESTROY
const RTNL_IFADDR: [u32; 2] = [libc::RTNLGRP_IPV4_IFADDR, libc::RTNLGRP_IPV6_IFADDR];

impl Host for Kernel {
    fn destroyed_sockets(&self) -> Result<Box<dyn Reports>, String> {
        Netlink::open(
            libc::NETLINK_SOCK_DIAG,
            &SOCK_DIAG_TCP_DESTROY,
            parse_destroyed,
        )
        .map(|n| Box::new(n) as Box<dyn Reports>)
    }

    fn added_addresses(&self) -> Result<Box<dyn Reports>, String> {
        Netlink::open(libc::NETLINK_ROUTE, &RTNL_IFADDR, parse_added)
            .map(|n| Box::new(n) as Box<dyn Reports>)
    }

    fn bind(&self, addr: SocketAddr) -> Pending<'_, io::Result<TcpListener>> {
        Box::pin(TcpListener::bind(addr))
    }
}

/// The body of each message of `kind` in one datagram.
fn messages(mut data: &[u8], kind: u16) -> Vec<&[u8]> {
    const HEADER: usize = 16;
    let mut out = vec![];
    while data.len() >= HEADER {
        let len = u32::from_ne_bytes([data[0], data[1], data[2], data[3]]) as usize;
        if len < HEADER || len > data.len() {
            break;
        }
        if u16::from_ne_bytes([data[4], data[5]]) == kind {
            out.push(&data[HEADER..len]);
        }
        data = &data[((len + 3) & !3).min(data.len())..];
    }
    out
}

fn ip_of(family: u8, bytes: &[u8]) -> Option<IpAddr> {
    match i32::from(family) {
        libc::AF_INET => <[u8; 4]>::try_from(bytes.get(..4)?)
            .ok()
            .map(|b| IpAddr::V4(Ipv4Addr::from(b))),
        libc::AF_INET6 => <[u8; 16]>::try_from(bytes.get(..16)?)
            .ok()
            .map(|b| IpAddr::V6(Ipv6Addr::from(b))),
        _ => None,
    }
}

/// `inet_diag_msg`: family, state, timer, retrans, then the source and destination ports and the
/// source address.
fn parse_destroyed(data: &[u8]) -> Vec<Report> {
    const SOCK_DIAG_BY_FAMILY: u16 = 20;
    messages(data, SOCK_DIAG_BY_FAMILY)
        .into_iter()
        .filter_map(|m| {
            let port = u16::from_be_bytes([*m.get(4)?, *m.get(5)?]);
            let ip = ip_of(*m.first()?, m.get(8..)?)?;
            Some(Report::Destroyed(SocketAddr::new(ip, port)))
        })
        .collect()
}

/// `ifaddrmsg` and its attributes. `IFA_LOCAL` is the address on this host; `IFA_ADDRESS` is the
/// peer's on a point-to-point link, and the only one given for IPv6.
fn parse_added(data: &[u8]) -> Vec<Report> {
    messages(data, libc::RTM_NEWADDR)
        .into_iter()
        .filter_map(|m| {
            let family = *m.first()?;
            let mut attrs = m.get(8..)?;
            let (mut address, mut local) = (None, None);
            while attrs.len() >= 4 {
                let len = u16::from_ne_bytes([attrs[0], attrs[1]]) as usize;
                if len < 4 || len > attrs.len() {
                    break;
                }
                match u16::from_ne_bytes([attrs[2], attrs[3]]) {
                    libc::IFA_ADDRESS => address = ip_of(family, &attrs[4..len]),
                    libc::IFA_LOCAL => local = ip_of(family, &attrs[4..len]),
                    _ => {}
                }
                attrs = &attrs[((len + 3) & !3).min(attrs.len())..];
            }
            local.or(address).map(Report::Added)
        })
        .collect()
}

/// A netlink socket joined to multicast groups, on the runtime's reactor.
struct Netlink {
    fd: AsyncFd<OwnedFd>,
    parse: fn(&[u8]) -> Vec<Report>,
    queued: VecDeque<Report>,
}

fn check(returned: libc::c_int) -> Result<libc::c_int, String> {
    if returned < 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(returned)
}

impl Netlink {
    fn open(
        protocol: libc::c_int,
        groups: &[u32],
        parse: fn(&[u8]) -> Vec<Report>,
    ) -> Result<Netlink, String> {
        // SAFETY: socket() returns a new descriptor that nothing else owns, or -1.
        let raw = check(unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                protocol,
            )
        })?;
        // SAFETY: `raw` is open and owned only here.
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: an all-zero sockaddr_nl is valid; port id 0 asks the kernel to assign one.
        let mut own: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        own.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        // Unbound, the socket keeps the kernel's own port id and multicasts skip it.
        // SAFETY: the address is a sockaddr_nl of the length given.
        check(unsafe {
            libc::bind(
                socket.as_raw_fd(),
                (&own as *const libc::sockaddr_nl).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        })?;
        for group in groups {
            // SAFETY: the option value is one u32 and its length says so.
            check(unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_NETLINK,
                    libc::NETLINK_ADD_MEMBERSHIP,
                    (group as *const u32).cast(),
                    std::mem::size_of::<u32>() as libc::socklen_t,
                )
            })?;
        }
        Ok(Netlink {
            fd: AsyncFd::with_interest(socket, Interest::READABLE).map_err(|e| e.to_string())?,
            parse,
            queued: VecDeque::new(),
        })
    }

    async fn read(&mut self) -> Result<Report, String> {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            if let Some(report) = self.queued.pop_front() {
                return Ok(report);
            }
            let mut ready = self.fd.readable().await.map_err(|e| e.to_string())?;
            let got = ready.try_io(|fd| {
                // SAFETY: `buf` is writable for the length given.
                let n =
                    unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
                usize::try_from(n).map_err(|_| io::Error::last_os_error())
            });
            match got {
                Ok(Ok(n)) => self.queued.extend((self.parse)(&buf[..n])),
                Ok(Err(e)) if e.raw_os_error() == Some(libc::ENOBUFS) => return Ok(Report::Lost),
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_would_block) => {}
            }
        }
    }
}

impl Reports for Netlink {
    fn next(&mut self) -> Pending<'_, Result<Report, String>> {
        Box::pin(self.read())
    }
}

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

/// The inotify watch on the files a program that is not listening needs.
pub struct Files {
    fd: AsyncFd<Inotify>,
    files: Vec<PathBuf>,
    /// Per watch descriptor, the names in its directory that matter.
    watched: BTreeMap<i32, BTreeSet<OsString>>,
    dirs: BTreeMap<i32, PathBuf>,
}

impl Files {
    pub fn new() -> Result<Files, String> {
        let inotify = Inotify::init().map_err(|e| e.to_string())?;
        Ok(Files {
            fd: AsyncFd::with_interest(inotify, Interest::READABLE).map_err(|e| e.to_string())?,
            files: vec![],
            watched: BTreeMap::new(),
            dirs: BTreeMap::new(),
        })
    }

    /// Watches `file`, which need not exist yet.
    pub fn add(&mut self, file: &Path) -> Result<(), String> {
        self.arm(file)?;
        self.files.push(file.to_path_buf());
        Ok(())
    }

    fn arm(&mut self, file: &Path) -> Result<(), String> {
        let mut wanted = BTreeSet::new();
        entries(file, 8, &mut wanted);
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
            self.watched.entry(wd).or_default().insert(name);
            self.dirs.insert(wd, dir);
        }
        Ok(())
    }

    /// Whether what is queued changed one of the files.
    fn drain(&mut self) -> Result<bool, String> {
        let mut buf = [0u8; 16 * 1024];
        let (mut written, mut moved) = (false, false);
        loop {
            let events = match self.fd.get_mut().read_events(&mut buf) {
                Ok(events) => events,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.to_string()),
            };
            for event in events {
                if event.mask.contains(EventMask::Q_OVERFLOW) {
                    written = true;
                }
                if event
                    .mask
                    .intersects(EventMask::DELETE_SELF | EventMask::MOVE_SELF)
                {
                    moved = true;
                }
                let wd = event.wd.get_watch_descriptor_id();
                let Some(name) = event
                    .name
                    .filter(|n| self.watched.get(&wd).is_some_and(|w| w.contains(*n)))
                else {
                    continue;
                };
                // A new regular file is heard when it is closed; a link or directory never is.
                if event.mask.contains(EventMask::CREATE)
                    && !event.mask.contains(EventMask::ISDIR)
                    && self.dirs.get(&wd).is_some_and(|dir| {
                        std::fs::symlink_metadata(dir.join(name))
                            .is_ok_and(|m| m.is_file() && m.nlink() == 1)
                    })
                {
                    continue;
                }
                moved = true;
                written |= !event.mask.contains(EventMask::ISDIR);
            }
        }
        if moved {
            for file in self.files.clone() {
                self.arm(&file)?;
                // A directory or link moved into place brings its file with it.
                written |= file.is_file();
            }
        }
        Ok(written)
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
        assert!(frees(&Report::Lost, ours));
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

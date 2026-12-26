//! The kernel's reports over netlink.

use super::*;
use std::collections::VecDeque;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::fd::FromRawFd;

pub(super) const SOCK_DIAG_TCP_DESTROY: [u32; 2] = [1, 3]; // SKNLGRP_INET_TCP_DESTROY, SKNLGRP_INET6_TCP_DESTROY
pub(super) const RTNL_IFADDR: [u32; 2] = [libc::RTNLGRP_IPV4_IFADDR, libc::RTNLGRP_IPV6_IFADDR];

impl Host for Kernel {
    fn destroyed_sockets(&self, _: SocketAddr) -> Result<Box<dyn Reports>, String> {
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

    fn holders(&self) -> Result<Vec<Holder>, String> {
        dump_holders()
    }

    fn bind(&self, addr: SocketAddr) -> Pending<'_, io::Result<TcpListener>> {
        Box::pin(TcpListener::bind(addr))
    }
}

pub(super) const SOCK_DIAG_BY_FAMILY: u16 = 20;

/// The body of each message of `kind` in one datagram.
pub(super) fn messages(mut data: &[u8], kind: u16) -> Vec<&[u8]> {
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

pub(super) fn ip_of(family: u8, bytes: &[u8]) -> Option<IpAddr> {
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

/// The type and value of each netlink attribute in `data`.
pub(super) fn attributes(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u16::from_ne_bytes(data.get(..2)?.try_into().ok()?) as usize;
        let kind = u16::from_ne_bytes(data.get(2..4)?.try_into().ok()?);
        let value = data.get(4..len)?;
        data = &data[((len + 3) & !3).min(data.len())..];
        Some((kind, value))
    })
}

/// `inet_diag_msg`: family, state, timer, retrans, then the source and destination ports and the
/// source address.
pub(super) fn parse_destroyed(data: &[u8]) -> Vec<Report> {
    messages(data, SOCK_DIAG_BY_FAMILY)
        .into_iter()
        .filter_map(|m| {
            let port = u16::from_be_bytes([*m.get(4)?, *m.get(5)?]);
            let ip = ip_of(*m.first()?, m.get(8..)?)?;
            Some(Report::Destroyed(SocketAddr::new(ip, port)))
        })
        .collect()
}

/// `inet_diag_msg` as a dump answers it: the state and running timer beside the source, and what
/// is left on the timer, in milliseconds, after the addresses; attributes follow the message.
pub(super) fn parse_holders(data: &[u8]) -> Vec<Holder> {
    const LISTEN: u8 = 10;
    const TIME_WAIT_TIMER: u8 = 3;
    const SKV6ONLY: u16 = 11;
    messages(data, SOCK_DIAG_BY_FAMILY)
        .into_iter()
        .filter_map(|m| {
            let port = u16::from_be_bytes([*m.get(4)?, *m.get(5)?]);
            let at = SocketAddr::new(ip_of(*m.first()?, m.get(8..)?)?, port);
            let left = u32::from_ne_bytes(m.get(52..56)?.try_into().ok()?);
            let held = match (*m.get(1)?, *m.get(2)?) {
                (LISTEN, _) => Held::Listening {
                    v6only: m
                        .get(72..)
                        .is_some_and(|a| attributes(a).any(|a| a == (SKV6ONLY, &[1][..]))),
                },
                (_, TIME_WAIT_TIMER) => Held::Expiring(Duration::from_millis(left.into())),
                _ => return None,
            };
            Some(Holder { at, held })
        })
        .collect()
}

/// An `inet_diag_req_v2` dump of each family. The kernel queues a dump's answer before the call
/// that asks for it returns, so nothing here waits.
pub(super) fn dump_holders() -> Result<Vec<Holder>, String> {
    const STATES: u32 = 1 << 5 | 1 << 6 | 1 << 10; // FIN_WAIT2, TIME_WAIT, LISTEN
    let socket = netlink_socket(libc::NETLINK_SOCK_DIAG)?;
    let mut buf = vec![0u8; 32 * 1024];
    let mut out = vec![];
    for family in [libc::AF_INET, libc::AF_INET6] {
        let mut request = [0u8; 72];
        request[..4].copy_from_slice(&72u32.to_ne_bytes());
        request[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
        let flags = (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16;
        request[6..8].copy_from_slice(&flags.to_ne_bytes());
        request[16] = family as u8;
        request[17] = libc::IPPROTO_TCP as u8;
        request[20..24].copy_from_slice(&STATES.to_ne_bytes());
        // SAFETY: the buffer is readable for the length given.
        let sent = unsafe {
            libc::send(
                socket.as_raw_fd(),
                request.as_ptr().cast(),
                request.len(),
                0,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        loop {
            let data = receive(socket.as_raw_fd(), &mut buf).map_err(|e| e.to_string())?;
            if let Some(error) = messages(data, libc::NLMSG_ERROR as u16).first() {
                let code = error.get(..4).and_then(|b| b.try_into().ok());
                let code = code.map_or(0, i32::from_ne_bytes);
                return Err(io::Error::from_raw_os_error(-code).to_string());
            }
            out.extend(parse_holders(data));
            if !messages(data, libc::NLMSG_DONE as u16).is_empty() {
                break;
            }
        }
    }
    Ok(out)
}

pub(super) fn receive(fd: libc::c_int, buf: &mut [u8]) -> io::Result<&[u8]> {
    // SAFETY: `buf` is writable for the length given.
    let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
    let n = usize::try_from(n).map_err(|_| io::Error::last_os_error())?;
    Ok(&buf[..n])
}

/// `ifaddrmsg` and its attributes. `IFA_LOCAL` is the address on this host; `IFA_ADDRESS` is the
/// peer's on a point-to-point link, and the only one given for IPv6.
pub(super) fn parse_added(data: &[u8]) -> Vec<Report> {
    messages(data, libc::RTM_NEWADDR)
        .into_iter()
        .filter_map(|m| {
            let family = *m.first()?;
            let (mut address, mut local) = (None, None);
            for (kind, value) in attributes(m.get(8..)?) {
                match kind {
                    libc::IFA_ADDRESS => address = ip_of(family, value),
                    libc::IFA_LOCAL => local = ip_of(family, value),
                    _ => {}
                }
            }
            local.or(address).map(Report::Added)
        })
        .collect()
}

/// A netlink socket joined to multicast groups, on the runtime's reactor.
pub(super) struct Netlink {
    fd: AsyncFd<OwnedFd>,
    parse: fn(&[u8]) -> Vec<Report>,
    queued: VecDeque<Report>,
}

pub(super) fn check(returned: libc::c_int) -> Result<libc::c_int, String> {
    if returned < 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(returned)
}

/// A netlink socket that does not block.
pub(super) fn netlink_socket(protocol: libc::c_int) -> Result<OwnedFd, String> {
    // SAFETY: socket() returns a new descriptor that nothing else owns, or -1.
    let raw = check(unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            protocol,
        )
    })?;
    // SAFETY: `raw` is open and owned only here.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

impl Netlink {
    pub(super) fn open(
        protocol: libc::c_int,
        groups: &[u32],
        parse: fn(&[u8]) -> Vec<Report>,
    ) -> Result<Netlink, String> {
        let socket = netlink_socket(protocol)?;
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
            // SAFETY: `socket` owns its descriptor for the life of the AsyncFd.
            fd: unsafe { AsyncFd::register_with_interest(socket, Interest::READABLE) }
                .map_err(|e| e.to_string())?,
            parse,
            queued: VecDeque::new(),
        })
    }

    pub(super) async fn read(&mut self) -> Result<Report, String> {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            if let Some(report) = self.queued.pop_front() {
                return Ok(report);
            }
            let mut ready = self.fd.readable().await.map_err(|e| e.to_string())?;
            let got = ready.try_io(|fd| receive(fd.as_raw_fd(), &mut buf).map(<[u8]>::len));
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

#[cfg(test)]
mod tests {
    use super::*;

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

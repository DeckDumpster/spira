//! The kernel's reports where there is no netlink: a routing socket says that an address changed,
//! and nothing says that a socket closed, so the address is tried on a timer until it is free.

use super::*;

const LOOK_AGAIN: Duration = Duration::from_secs(2);

impl Host for Kernel {
    fn destroyed_sockets(&self, addr: SocketAddr) -> Result<Box<dyn Reports>, String> {
        Ok(Box::new(Tried { addr }))
    }

    fn added_addresses(&self) -> Result<Box<dyn Reports>, String> {
        let socket = spira_provider_sdk::host::address_changes().map_err(|e| e.to_string())?;
        // SAFETY: `socket` owns its descriptor for the life of the AsyncFd.
        let fd = unsafe { AsyncFd::register_with_interest(socket, Interest::READABLE) }
            .map_err(|e| e.to_string())?;
        Ok(Box::new(Route { fd }))
    }

    fn holders(&self) -> Result<Vec<Holder>, String> {
        Ok(vec![])
    }

    fn bind(&self, addr: SocketAddr) -> Pending<'_, io::Result<TcpListener>> {
        Box::pin(TcpListener::bind(addr))
    }
}

struct Tried {
    addr: SocketAddr,
}

/// Binds and does not listen, so that nobody reaches a socket that is about to close.
fn try_address(addr: SocketAddr) -> io::Result<()> {
    let socket = match addr {
        SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4(),
        SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6(),
    }?;
    socket.set_reuseaddr(true)?;
    socket.bind(addr)
}

impl Reports for Tried {
    fn next(&mut self) -> Pending<'_, Result<Report, String>> {
        Box::pin(async {
            loop {
                tokio::time::sleep(LOOK_AGAIN).await;
                match try_address(self.addr) {
                    Err(e) if e.kind() == io::ErrorKind::AddrInUse => {}
                    // Any other refusal is the listener's to meet and say.
                    _ => return Ok(Report::Destroyed(self.addr)),
                }
            }
        })
    }
}

struct Route {
    fd: AsyncFd<OwnedFd>,
}

impl Reports for Route {
    fn next(&mut self) -> Pending<'_, Result<Report, String>> {
        Box::pin(async {
            let mut buf = [0u8; 4096];
            loop {
                let mut ready = self.fd.readable().await.map_err(|e| e.to_string())?;
                let got = ready.try_io(|fd| {
                    // SAFETY: `buf` is writable for the length given.
                    let n = unsafe {
                        libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0)
                    };
                    usize::try_from(n).map_err(|_| io::Error::last_os_error())
                });
                match got {
                    Ok(Ok(_)) => return Ok(Report::Lost),
                    Ok(Err(e)) if e.raw_os_error() == Some(libc::ENOBUFS) => {
                        return Ok(Report::Lost)
                    }
                    Ok(Err(e)) => return Err(e.to_string()),
                    Err(_would_block) => {}
                }
            }
        })
    }
}

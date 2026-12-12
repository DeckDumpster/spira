//! The response read every plain-HTTP reader of a store shares.

use std::io::{Error, ErrorKind, Read};
use std::net::TcpStream;
use std::time::Instant;

const MAX_BODY: usize = 256 << 20;

/// Reads to the end of `s`. `end` bounds the whole read, not each chunk of it, and a response
/// over the cap is `InvalidData`.
pub(crate) fn read_response(s: &mut TcpStream, end: Instant) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 64 << 10];
    loop {
        let left = end
            .checked_duration_since(Instant::now()) // clock-safe: the socket's own deadline
            .filter(|d| !d.is_zero())
            .ok_or_else(|| Error::new(ErrorKind::TimedOut, "deadline passed"))?;
        s.set_read_timeout(Some(left))?;
        match s.read(&mut chunk) {
            Ok(0) => return Ok(raw),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        if raw.len() > MAX_BODY {
            let over = format!("response over {MAX_BODY} bytes");
            return Err(Error::new(ErrorKind::InvalidData, over));
        }
    }
}

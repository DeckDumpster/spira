//! The drill's stand-in receiver, run as `stand-in <port>`: each post is one line on stderr,
//! `<path> <body>`. Not a module of `gate`: build.rs links it statically, std only, so that it runs
//! in whatever image holds the store.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};

fn main() {
    let port = std::env::args()
        .nth(1)
        .and_then(|p| p.parse::<u16>().ok())
        .expect("usage: stand-in <port>");
    // std's backlog holds every post that arrives while this is not scheduled; busybox `nc`
    // holds one, and Grafana does not send a refused or reset post again.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("stand-in: bind");
    let at = listener.local_addr().expect("stand-in: address");
    eprintln!("listening {}", at.port());
    for connection in listener.incoming() {
        match connection {
            Ok(c) => {
                std::thread::spawn(move || {
                    if let Err(e) = take(c) {
                        eprintln!("stand-in: could not take a post: {e}");
                    }
                });
            }
            Err(e) => eprintln!("stand-in: accept: {e}"),
        }
    }
}

fn take(connection: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(&connection);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let path = request
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| std::io::Error::other("unreadable request line"))?;
    let mut len = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                len = value.trim().parse().map_err(std::io::Error::other)?;
            }
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    body.retain(|b| *b != b'\n');
    let mut line = format!("{path} ").into_bytes();
    line.append(&mut body);
    line.push(b'\n');
    // Locked for the whole line: posts that arrive together must not interleave.
    std::io::stderr().lock().write_all(&line)?;
    (&connection)
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

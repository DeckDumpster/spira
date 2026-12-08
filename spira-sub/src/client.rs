//! The command side of the control socket.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use spira_pub::link::{sleep_until_readable, LISTEN_PAUSE};
use spira_pub::{SocketWatch, CONNECT_DEADLINE};

use crate::protocol::{Delivery, Reply, Request, SUPERSEDED};
use crate::render;

/// The most a command waits for its reply: past the longest the client waits for the broker.
const REPLY_DEADLINE: Duration = Duration::from_secs(5);

fn open(socket: &Path, request: &Request) -> std::io::Result<(Reply, BufReader<UnixStream>)> {
    open_within(socket, request, REPLY_DEADLINE)
}

fn open_within(
    socket: &Path,
    request: &Request,
    deadline: Duration,
) -> std::io::Result<(Reply, BufReader<UnixStream>)> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(deadline))?;
    stream.set_write_timeout(Some(deadline))?;
    writeln!(stream, "{}", serde_json::to_string(request)?)?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok((serde_json::from_str(&line)?, reader))
}

/// One command and its reply.
pub fn call(socket: &Path, request: &Request) -> Result<Reply, String> {
    call_within(socket, request, REPLY_DEADLINE)
}

/// [`call`] for a caller with a deadline of its own: the most each write and read waits.
pub fn call_within(socket: &Path, request: &Request, deadline: Duration) -> Result<Reply, String> {
    open_within(socket, request, deadline)
        .map(|(reply, _)| reply)
        .map_err(|e| {
            format!(
                "no answer on {}: {e}; is `spira-sub run` up?",
                socket.display()
            )
        })
}

/// A `receive` stream: deliveries, each of them to be acked once it has reached whom it is for.
pub struct Receiving {
    stream: BufReader<UnixStream>,
    superseded: bool,
}

/// Attaches to a `run` that is up as the reader that acks. An earlier such reader is cut off.
pub fn receive(socket: &Path) -> Result<Receiving, String> {
    receive_for(socket, None)
}

/// [`receive`] for the session the deliveries are for: it is not sent again what that one acked.
pub fn receive_for(socket: &Path, session: Option<&str>) -> Result<Receiving, String> {
    match open(
        socket,
        &Request::Receive {
            session: session.map(str::to_string),
        },
    ) {
        Ok((Reply::Done { .. }, stream)) => Receiving::over(stream),
        Ok((other, _)) => Err(format!("receive was refused: {other:?}")),
        Err(e) => Err(format!(
            "no answer on {}: {e}; is `spira-sub run` up?",
            socket.display()
        )),
    }
}

/// Sends acks on a [`Receiving`] stream from a thread other than the one that reads it.
pub struct Acker(UnixStream);

impl Acker {
    /// Says the delivery `seq` has arrived; only this spends it.
    pub fn ack(&mut self, seq: u64) -> std::io::Result<()> {
        send_ack(&mut self.0, seq)
    }
}

fn send_ack(to: &mut UnixStream, seq: u64) -> std::io::Result<()> {
    let line = serde_json::to_string(&Request::Ack { seq })? + "\n";
    to.write_all(line.as_bytes())
}

impl Receiving {
    fn over(stream: BufReader<UnixStream>) -> Result<Receiving, String> {
        stream
            .get_ref()
            .set_read_timeout(None)
            .map_err(|e| e.to_string())?;
        stream
            .get_ref()
            .set_write_timeout(Some(REPLY_DEADLINE))
            .map_err(|e| e.to_string())?;
        Ok(Receiving {
            stream,
            superseded: false,
        })
    }

    /// The next delivery, waited for; `None` once the stream has no more.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<Delivery> {
        let mut line = String::new();
        if !read_whole_line(&mut self.stream, &mut line) {
            return None;
        }
        self.superseded |= line.trim_end() == SUPERSEDED;
        serde_json::from_str(&line).ok()
    }

    /// Says the delivery `seq` has arrived; only this spends it.
    pub fn ack(&mut self, seq: u64) -> std::io::Result<()> {
        send_ack(self.stream.get_mut(), seq)
    }

    pub fn acker(&self) -> std::io::Result<Acker> {
        self.stream.get_ref().try_clone().map(Acker)
    }
}

/// Appends one whole line to `into`; false once the stream has no more.
fn read_whole_line(from: &mut impl BufRead, into: &mut String) -> bool {
    matches!(from.read_line(into), Ok(n) if n > 0 && into.ends_with('\n'))
}

/// Attaches a streaming reader, waiting on the socket's directory for a `run` that is not there
/// yet or restarts.
struct Attacher<'a> {
    socket: &'a Path,
    watch: SocketWatch,
    announced: bool,
    waiting: bool,
}

impl<'a> Attacher<'a> {
    fn new(socket: &'a Path) -> Result<Attacher<'a>, String> {
        // It may be asked before any `run` has made the directory it waits in.
        if let Some(dir) = socket.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        Ok(Attacher {
            socket,
            watch: SocketWatch::new(socket),
            announced: false,
            waiting: false,
        })
    }

    /// The stream past `run`'s reply to `request`, however long that takes. `request` is asked
    /// at each try, so what it says is as of the moment it is sent.
    fn attach(
        &mut self,
        request: impl Fn() -> Request,
        note: &mut impl FnMut(&str),
    ) -> Result<BufReader<UnixStream>, String> {
        loop {
            self.watch.arm()?;
            self.watch.drain();
            let started = Instant::now();
            let (sent, attached) = loop {
                let sent = request();
                match open(self.socket, &sent) {
                    // The socket file appears a moment before it accepts.
                    Err(e)
                        if self.announced
                            && e.kind() == std::io::ErrorKind::ConnectionRefused
                            && started.elapsed() < CONNECT_DEADLINE =>
                    {
                        std::thread::sleep(LISTEN_PAUSE)
                    }
                    other => break (sent, other),
                }
            };
            match attached {
                Ok((Reply::Done { .. }, reader)) => return Ok(reader),
                Ok((other, _)) => return Err(format!("{} was refused: {other:?}", sent.name())),
                Err(e) => {
                    if !self.waiting {
                        note(&format!(
                            "no `spira-sub run` on {} ({e}); waiting for it",
                            self.socket.display()
                        ));
                        self.waiting = true;
                    }
                    loop {
                        sleep_until_readable([self.watch.fd(), None], None);
                        if self.watch.drain() {
                            break;
                        }
                    }
                    self.announced = true;
                }
            }
        }
    }

    /// An attached stream ended: the next wait for a `run` has already been said.
    fn lost(&mut self, note: &mut impl FnMut(&str)) {
        note("the client went away; waiting for it");
        self.waiting = true;
        self.announced = false;
    }
}

/// Copies deliveries to `out` until killed, each in one write. A `run` that is not there yet,
/// or restarts, is waited for on its socket's directory. Returns once `out` is closed.
pub fn follow(
    socket: &Path,
    out: &mut impl Write,
    note: &mut impl FnMut(&str),
) -> Result<(), String> {
    let mut attacher = Attacher::new(socket)?;
    loop {
        let mut reader = attacher.attach(|| Request::Follow, note)?;
        note("following");
        reader
            .get_ref()
            .set_read_timeout(None)
            .map_err(|e| e.to_string())?;
        let mut delivery = String::new();
        loop {
            delivery.clear();
            if !read_whole_line(&mut reader, &mut delivery) {
                break;
            }
            let following = render::batch_size(&delivery).unwrap_or(0);
            if !(0..following).all(|_| read_whole_line(&mut reader, &mut delivery)) {
                break;
            }
            if out
                .write_all(delivery.as_bytes())
                .and_then(|()| out.flush())
                .is_err()
            {
                return Ok(());
            }
        }
        attacher.lost(note);
    }
}

/// Attaches as the session's channel, waiting for `run` as [`follow`] does, and hands each
/// stream to `serve`; after one ends, attaches again. Returns once a newer acking reader has
/// taken its place, or on a refusal.
pub fn serve_channel(
    socket: &Path,
    session: impl Fn() -> Option<String>,
    note: &mut impl FnMut(&str),
    serve: &mut impl FnMut(&mut Receiving),
) -> Result<(), String> {
    let mut attacher = Attacher::new(socket)?;
    loop {
        let reader = attacher.attach(|| Request::Channel { session: session() }, note)?;
        note("attached");
        let mut receiving = Receiving::over(reader)?;
        serve(&mut receiving);
        if receiving.superseded {
            note("a newer acking reader took this one's place; not attaching again");
            return Ok(());
        }
        attacher.lost(note);
    }
}

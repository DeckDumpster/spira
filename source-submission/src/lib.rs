//! `source-submission`: the SMTP submission listener as a program the scheduler hosts. It serves
//! the socket it was started with (its standard input): the scheduler sends one message per line
//! and the program answers each with one line; the program also writes events the scheduler did
//! not ask for (`submission.accepted`, `submission.refused`) and hears whether each was journaled.
//! It exits when the scheduler closes its end.
//!
//! The program listens only once told to (`listen`), so an instance the release check starts
//! never takes the address. A program that is told to and cannot listen waits for a cause
//! ([`wake`]): a write to the files it needs, the kernel's report that what stopped its bind may
//! have gone, or the expiry of the sockets that hold its port. Nothing is retried on an interval.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod link;
pub mod smtp;
pub mod wake;

use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtime::programs::{Journaled, Request, Response};
use serde::Serialize;
use spira_submission::IO_TIMEOUT;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Instant};

use crate::link::Link;
use crate::smtp::{say, Delivery, Serving};
use crate::wake::{Files, Host, Reports};

pub const NAME: &str = "source-submission";
/// The fact the scheduler sends after each start: take the address, if configured.
pub const LISTEN: &str = "listen";
/// The source a reload names.
pub use deciders::submission_provision::SUBMISSION_SOURCE as SOURCE;
/// The effect `submission-provision` asks for: read the config anew and listen on what it says.
pub use deciders::submission_provision::UNIT_RESTART as RELOAD;

/// The config and the mail environment one round of listening serves, read anew.
pub struct Round {
    pub config: Result<Option<spira_submission::Config>, String>,
    pub delivery: Option<Delivery>,
}

/// Reads a [`Round`]: blocking, so on the pool.
pub type Reader = Arc<dyn Fn() -> Round + Send + Sync>;

/// The round the program's own environment gives: its config resolved anew, and the mail
/// environment a certificate and key that are files deliver into.
pub fn read_round() -> Round {
    let config = spira_submission::Config::from_spira_fresh();
    let usable = matches!(&config, Ok(Some(c)) if c.cert.is_file() && c.key.is_file());
    let delivery = usable
        .then(|| {
            mail::env::Env::load()
                .inspect_err(|e| eprintln!("source-submission: mail: {e}"))
                .ok()
        })
        .flatten()
        .map(|e| Delivery::of(&e));
    Round { config, delivery }
}

/// What the program meets outside its socket.
pub struct Ports {
    pub read: Reader,
    /// The files the config resolves from, or why they cannot be named.
    pub config_files: Result<Vec<PathBuf>, String>,
    pub host: Arc<dyn Host>,
}

#[derive(Clone, Copy)]
pub struct Timing {
    pub io: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { io: IO_TIMEOUT }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Listening(String),
    Dormant(String),
}

/// What the listener is doing.
enum State {
    /// Not yet asked to listen.
    Idle,
    Dormant,
    Serving(Serving),
    /// The address could not be bound.
    Deaf {
        last: String,
    },
}

/// The kernel report a failed bind waits for.
enum Awaited {
    Freed(SocketAddr),
    Added(IpAddr),
}

impl Awaited {
    fn met_by(&self, report: &wake::Report) -> bool {
        match self {
            Awaited::Freed(addr) => wake::frees(report, *addr),
            Awaited::Added(ip) => wake::brings(report, *ip),
        }
    }
}

/// The subscriptions that wake a listener that is not listening.
#[derive(Default)]
struct Waits {
    files: Option<Files>,
    kernel: Option<(Box<dyn Reports>, Awaited)>,
    /// When the sockets that hold the port will have expired.
    lapse: Option<Instant>,
}

impl Waits {
    /// Resolves on a cause to listen again, or with why a subscription broke, which is then
    /// dropped. A wait dropped before it resolves loses nothing.
    async fn woken(&mut self) -> Result<(), String> {
        let files = async {
            match &mut self.files {
                Some(files) => files.changed().await,
                None => std::future::pending().await,
            }
        };
        let kernel = async {
            match &mut self.kernel {
                Some((reports, awaited)) => loop {
                    let report = reports.next().await?;
                    if awaited.met_by(&report) {
                        break Ok::<(), String>(());
                    }
                },
                None => std::future::pending().await,
            }
        };
        let lapse = async {
            match self.lapse {
                Some(at) => sleep_until(at).await, // clock-safe: the kernel's own expiry, which it reports to nobody
                None => std::future::pending().await,
            }
        };
        let (broke_files, why) = tokio::select! {
            () = lapse => return Ok(()),
            woke = files => match woke {
                Ok(()) => return Ok(()),
                Err(e) => (true, format!("cannot watch the files: {e}")),
            },
            woke = kernel => match woke {
                Ok(()) => return Ok(()),
                Err(e) => (false, format!("cannot watch the kernel's reports: {e}")),
            },
        };
        if broke_files {
            self.files = None;
        } else {
            self.kernel = None;
        }
        Err(why)
    }
}

/// What one look found: a config to listen on, or why there is none, with the watch on the files
/// it came from.
struct Look {
    found: Result<(spira_submission::Config, Option<Delivery>), String>,
    files: Option<Files>,
    unwatched: Vec<String>,
}

/// Blocking, so on the pool. Each file is watched before it is looked at.
fn look(
    read: &Reader,
    config_files: &Result<Vec<PathBuf>, String>,
    mut files: Option<Files>,
    mut unwatched: Vec<String>,
) -> Look {
    match config_files {
        Ok(paths) => watch(&mut files, paths, &mut unwatched),
        Err(e) => unwatched.push(format!("cannot watch the config files: {e}")),
    }
    let round = read();
    let found = match round.config {
        Err(why) => Err(why),
        Ok(None) => Err("the submission settings are empty".into()),
        Ok(Some(c)) => {
            watch(&mut files, [&c.cert, &c.key], &mut unwatched);
            if c.cert.is_file() && c.key.is_file() {
                Ok((c, round.delivery))
            } else {
                Err("the certificate or key is not a file".into())
            }
        }
    };
    Look {
        found,
        files,
        unwatched,
    }
}

/// Adds `paths` to the watch, noting each one that cannot be watched.
fn watch<'a>(
    files: &mut Option<Files>,
    paths: impl IntoIterator<Item = &'a PathBuf>,
    unwatched: &mut Vec<String>,
) {
    let Some(files) = files else { return };
    for path in paths {
        if let Err(e) = files.add(path) {
            unwatched.push(format!("cannot watch {}: {e}", path.display()));
        }
    }
}

fn with_unwatched(why: String, unwatched: &[String]) -> String {
    std::iter::once(why)
        .chain(unwatched.iter().cloned())
        .collect::<Vec<_>>()
        .join("; ")
}

struct Listener {
    ports: Ports,
    link: Arc<Link>,
    timing: Timing,
    state: State,
    waits: Waits,
}

impl Listener {
    /// Ends the listener there is, reads the config anew and listens on what it says. The answer
    /// is where it listens, or why it does not; a bind that fails is the answer's error.
    ///
    /// Each subscription is made before the thing it covers is looked at, so that no change
    /// between the look and the wait is lost.
    async fn listen(&mut self) -> Result<String, String> {
        let mut last = None;
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Serving(serving) => serving.release().await,
            State::Deaf { last: why } => last = Some(why),
            State::Idle | State::Dormant => {}
        }
        self.waits = Waits::default();
        let mut unwatched = vec![];
        let files = Files::new()
            .map_err(|e| unwatched.push(format!("cannot watch the files: {e}")))
            .ok();
        let (read, config_files) = (self.ports.read.clone(), self.ports.config_files.clone());
        let Look {
            found,
            files,
            mut unwatched,
        } = tokio::task::spawn_blocking(move || look(&read, &config_files, files, unwatched))
            .await
            .map_err(|e| e.to_string())?;
        let (cfg, delivery) = match found {
            Ok(found) => found,
            Err(why) => {
                self.waits.files = files;
                return self.dormant(with_unwatched(why, &unwatched)).await;
            }
        };
        let addr = cfg.socket();
        let freed = self.ports.host.destroyed_sockets(addr);
        let added = self.ports.host.added_addresses();
        // After the subscription and before the bind: whatever takes the port later is reported.
        let holders = self.ports.host.holders();
        match self.ports.host.bind(addr).await {
            Ok(tcp) => {
                let serving = smtp::accept_on(
                    tcp,
                    cfg,
                    delivery,
                    self.link.clone(),
                    self.timing.io,
                    self.timing.io + Duration::from_secs(1),
                );
                let said = Said::Listening(serving.addr.to_string());
                self.state = State::Serving(serving);
                let said = json(&said)?;
                say(said.clone()).await;
                Ok(said)
            }
            Err(e) => {
                let kernel = match e.kind() {
                    ErrorKind::AddrInUse => {
                        Some((freed, Awaited::Freed(addr), "destroyed sockets"))
                    }
                    ErrorKind::AddrNotAvailable => {
                        Some((added, Awaited::Added(addr.ip()), "added addresses"))
                    }
                    _ => None,
                };
                let kernel = kernel.and_then(|(reports, awaited, what)| {
                    reports
                        .map_err(|e| unwatched.push(format!("cannot watch {what}: {e}")))
                        .ok()
                        .map(|reports| (reports, awaited))
                });
                let lapse = match (e.kind(), holders) {
                    (ErrorKind::AddrInUse, Ok(holders)) => {
                        wake::lapses(&holders, addr).map(|left| Instant::now() + left)
                    }
                    (ErrorKind::AddrInUse, Err(e)) => {
                        unwatched.push(format!("cannot list the sockets on the address: {e}"));
                        None
                    }
                    _ => None,
                };
                self.waits = Waits {
                    files,
                    kernel,
                    lapse,
                };
                let why = with_unwatched(format!("bind {addr}: {e}"), &unwatched);
                let again = last.as_ref() != Some(&why);
                self.state = State::Deaf { last: why.clone() };
                if again {
                    say(format!("{why}; trying again")).await;
                }
                Err(why)
            }
        }
    }

    async fn dormant(&mut self, why: String) -> Result<String, String> {
        say(format!("dormant: {why}")).await;
        self.state = State::Dormant;
        json(&Said::Dormant(why))
    }
}

fn json(v: &impl Serialize) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

async fn answer(listener: &mut Listener, request: &Request) -> Result<String, String> {
    match request.fact.as_str() {
        LISTEN => listener.listen().await,
        RELOAD if request.input.trim() == SOURCE => listener.listen().await,
        RELOAD => Err(format!(
            "{NAME} reloads source {SOURCE:?}, not {:?}",
            request.input.trim()
        )),
        other => Err(format!("{NAME} publishes no fact {other:?}")),
    }
}

/// What the scheduler says on the socket, read on a task of its own so that a reload in progress
/// never holds up the word that an event was journaled: each message is handed on, each
/// `Journaled` is told to the sessions at once.
async fn read_lines(
    from: tokio::net::unix::OwnedReadHalf,
    link: Arc<Link>,
    requests: mpsc::UnboundedSender<Request>,
) -> std::io::Result<()> {
    let mut lines = BufReader::new(from).lines();
    while let Some(line) = lines.next_line().await? {
        if let Ok(request) = serde_json::from_str::<Request>(&line) {
            if requests.send(request).is_err() {
                break;
            }
        } else if let Ok(j) = serde_json::from_str::<Journaled>(&line) {
            link.journaled(j);
        } else {
            link.reply(&Response {
                id: 0,
                ok: None,
                err: Some(format!("{NAME}: unreadable message")),
                made: None,
            })
            .await;
        }
    }
    Ok(())
}

/// Serves `socket` until the scheduler closes it.
pub async fn serve(socket: UnixStream, ports: Ports, timing: Timing) -> std::io::Result<()> {
    let (from, to) = socket.into_split();
    let link = Arc::new(Link::new(to, timing.io));
    let (requests, mut inbound) = mpsc::unbounded_channel();
    let reader = tokio::spawn(read_lines(from, link.clone(), requests));
    let mut listener = Listener {
        ports,
        link: link.clone(),
        timing,
        state: State::Idle,
        waits: Waits::default(),
    };
    loop {
        tokio::select! {
                    got = inbound.recv() => match got {
                        None => return reader.await.unwrap_or(Ok(())),
                        Some(request) => {
                            let response = match answer(&mut listener, &request).await {
                                Ok(ok) => Response { id: request.id, ok: Some(ok), err: None, made: None,
        },
                                Err(err) => Response { id: request.id, ok: None, err: Some(err), made: None,
        },
                            };
                            link.reply(&response).await;
                        }
                    },
                    woke = listener.waits.woken() => match woke {
                        // Each outcome is said where it is decided.
                        Ok(()) => {
                            let _ = listener.listen().await;
                        }
                        Err(why) => say(why).await,
                    },
                }
    }
}

#[cfg(test)]
mod tests;

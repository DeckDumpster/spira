//! `source-submission`: the SMTP submission listener as a program the scheduler hosts. It serves
//! the socket it was started with (its standard input): the scheduler sends one message per line
//! and the program answers each with one line; the program also writes events the scheduler did
//! not ask for (`submission.accepted`, `submission.refused`) and hears whether each was journaled.
//! It exits when the scheduler closes its end.
//!
//! The program listens only once told to (`listen`), so an instance the release check starts
//! never takes the address. A bind that fails is tried again on a capped backoff; an unconfigured
//! program reads its config anew every [`DORMANT_RECHECK`].

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod link;
pub mod smtp;

use std::sync::Arc;
use std::time::Duration;

use runtime::programs::{Journaled, Request, Response};
use serde::Serialize;
use spira_submission::IO_TIMEOUT;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::link::Link;
use crate::smtp::{say, Delivery, Serving};

pub use task_kernel::submission::DORMANT_RECHECK;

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

/// The wait before a bind that failed is tried again, doubling to [`BIND_CAP`].
const BIND_FIRST: Duration = Duration::from_secs(1);
const BIND_CAP: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub struct Timing {
    pub dormant_recheck: Duration,
    pub bind_first: Duration,
    pub bind_cap: Duration,
    pub io: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            dormant_recheck: DORMANT_RECHECK,
            bind_first: BIND_FIRST,
            bind_cap: BIND_CAP,
            io: IO_TIMEOUT,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Listening(String),
    Dormant(String),
}

/// What the listener is doing, and when it next looks again.
enum State {
    /// Not yet asked to listen.
    Idle,
    Dormant,
    Serving(Serving),
    /// The address could not be bound: tried again after `wait`, doubling.
    Deaf {
        wait: Duration,
        last: String,
    },
}

struct Listener {
    read: Reader,
    link: Arc<Link>,
    timing: Timing,
    state: State,
    next: Option<Instant>,
}

impl Listener {
    /// Ends the listener there is, reads the config anew and listens on what it says. The answer
    /// is where it listens, or why it does not; a bind that fails is the answer's error.
    async fn listen(&mut self) -> Result<String, String> {
        let mut deaf = None;
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Serving(serving) => serving.release().await,
            State::Deaf { wait, last } => deaf = Some((wait, last)),
            State::Idle | State::Dormant => {}
        }
        let read = self.read.clone();
        let round = tokio::task::spawn_blocking(move || read())
            .await
            .map_err(|e| e.to_string())?;
        let cfg = match round.config {
            Err(why) => return self.dormant(why).await,
            Ok(None) => {
                return self
                    .dormant("the submission settings are empty".into())
                    .await
            }
            Ok(Some(c)) if !(c.cert.is_file() && c.key.is_file()) => {
                return self
                    .dormant("the certificate or key is not a file".into())
                    .await
            }
            Ok(Some(c)) => c,
        };
        match smtp::listen(
            cfg,
            round.delivery,
            self.link.clone(),
            self.timing.io,
            self.timing.io + Duration::from_secs(1),
        )
        .await
        {
            Ok(serving) => {
                let said = Said::Listening(serving.addr.to_string());
                self.state = State::Serving(serving);
                self.next = None;
                let said = json(&said)?;
                say(said.clone()).await;
                Ok(said)
            }
            Err(why) => {
                let wait = deaf.as_ref().map_or(self.timing.bind_first, |(wait, _)| {
                    (*wait * 2).min(self.timing.bind_cap)
                });
                let again = !deaf.is_some_and(|(_, last)| last == why);
                self.next = Some(Instant::now() + wait);
                self.state = State::Deaf {
                    wait,
                    last: why.clone(),
                };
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
        self.next = Some(Instant::now() + self.timing.dormant_recheck);
        json(&Said::Dormant(why))
    }

    /// The look the timer asks for: the config again, or the bind again.
    async fn recheck(&mut self) {
        self.next = None;
        // Each outcome is said where it is decided.
        let _ = self.listen().await;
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
            })
            .await;
        }
    }
    Ok(())
}

/// Serves `socket` until the scheduler closes it.
pub async fn serve(socket: UnixStream, read: Reader, timing: Timing) -> std::io::Result<()> {
    let (from, to) = socket.into_split();
    let link = Arc::new(Link::new(to, timing.io));
    let (requests, mut inbound) = mpsc::unbounded_channel();
    let reader = tokio::spawn(read_lines(from, link.clone(), requests));
    let mut listener = Listener {
        read,
        link: link.clone(),
        timing,
        state: State::Idle,
        next: None,
    };
    loop {
        let due = async {
            match listener.next {
                Some(at) => tokio::time::sleep_until(at).await, // waits-on: the next look at the config or the address; cap DORMANT_RECHECK
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            got = inbound.recv() => match got {
                None => return reader.await.unwrap_or(Ok(())),
                Some(request) => {
                    let response = match answer(&mut listener, &request).await {
                        Ok(ok) => Response { id: request.id, ok: Some(ok), err: None },
                        Err(err) => Response { id: request.id, ok: None, err: Some(err) },
                    };
                    link.reply(&response).await;
                }
            },
            () = due => listener.recheck().await,
        }
    }
}

#[cfg(test)]
mod tests;

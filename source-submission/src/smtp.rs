//! The SMTP submission listener and its sessions, tasks of the program's own runtime:
//! `tokio-rustls` over `TcpStream`, every read, write and handshake step bounded by `IO_TIMEOUT`,
//! the protocol the pure `spira_submission::smtp::Session`. What blocks (the certificate, the
//! password file, delivery, log lines) runs on the blocking pool. An accepted message is
//! delivered, then published as `submission.accepted` and the client hears `250` only once the
//! scheduler has journaled it, `451` otherwise; every refusal is published as `submission.refused`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use spira_submission::smtp::{Envelope, Session, Step};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

use task_kernel::submission::{submit_id, Accepted, Refused, STREAM};

use crate::link::Link;

/// How long a failing accept backs off.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(200);

/// Where an accepted message is delivered: the `mail` crate's own environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub run_dir: PathBuf,
    pub home: PathBuf,
    pub mail_root: PathBuf,
    pub mute: bool,
}

impl Delivery {
    pub fn of(env: &mail::env::Env) -> Self {
        Delivery {
            run_dir: env.run_dir.clone(),
            home: env.home.clone(),
            mail_root: env.mail_root.clone(),
            mute: env.mute,
        }
    }

    /// In-process delivery; a message whose id is already in a mailbox is not delivered twice (a
    /// client retrying after a `451` whose delivery had landed).
    fn deliver(&self, message: &[u8]) -> Result<(), String> {
        let raw = String::from_utf8_lossy(message);
        let mid = mail::message::header_ci_before_blank(&raw, "message-id");
        if mail::sendmail::find_message_by_id(&self.mail_root, &mid).is_some() {
            return Ok(());
        }
        mail::sendmail::deliver(
            &self.run_dir,
            &self.home,
            &self.mail_root,
            self.mute,
            &raw,
            None,
        )
        .map(|_| ())
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0) // clock-safe: stamps a wire event's id, not a decision
}

/// Runs `f` on the blocking pool.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

/// Says one line in this program's log, which is the scheduler's.
pub async fn say(what: String) {
    let _ = blocking(move || eprintln!("source-submission: {what}")).await;
}

/// What the sessions answer through: the scheduler, by the program's link to it.
pub struct EventSink {
    pub link: Arc<Link>,
    pub delivery: Option<Delivery>,
    /// How long the client waits for its event to be journaled before it hears `451`.
    pub reply_within: Duration,
}

impl EventSink {
    /// Delivers `message`, then publishes its event and waits for it to be journaled.
    pub async fn accept(&self, env: &Envelope<'_>, message: Vec<u8>) -> Result<(), String> {
        let delivery = self
            .delivery
            .clone()
            .ok_or("no mail environment configured")?;
        blocking(move || delivery.deliver(&message))
            .await
            .ok_or("delivery did not finish")??;
        let a = Accepted {
            peer: env.peer.into(),
            user: env.user.into(),
            from: env.from.into(),
            to: env.to.to_vec(),
            message_id: env.message_id.into(),
            in_reply_to: Some(env.in_reply_to.to_string()).filter(|s| !s.is_empty()),
        };
        self.link
            .publish(
                &submit_id(Some(env.message_id), env.peer, wall_ms()),
                STREAM,
                a.event_kind(),
                true,
                self.reply_within,
            )
            .await
    }

    pub async fn refused(&self, peer: &str, user: &str, from: &str, reason: &str) {
        let r = Refused {
            peer: peer.into(),
            user: user.into(),
            from: from.into(),
            reason: reason.into(),
        };
        let _ = self
            .link
            .publish(
                &submit_id(None, peer, wall_ms()),
                STREAM,
                r.event_kind(),
                false,
                self.reply_within,
            )
            .await;
    }

    async fn attempt(&self, peer: &str, user: &str, from: &str, outcome: &str) {
        let line = spira_submission::smtp::attempt_line(peer, user, from, outcome);
        let _ = blocking(move || eprintln!("spira-submission: {line}")).await;
        if let Some(reason) = spira_submission::smtp::refusal_reason(outcome) {
            self.refused(peer, user, from, reason).await;
        }
    }
}

/// A listener bound, serving until [`Serving::release`]d.
pub struct Serving {
    pub addr: std::net::SocketAddr,
    release: Option<oneshot::Sender<oneshot::Sender<()>>>,
}

impl Serving {
    /// Closes the listening socket, which the next bind of its address needs, and lets the open
    /// sessions go on to their end.
    pub async fn release(mut self) {
        if let Some(release) = self.release.take() {
            let (released, done) = oneshot::channel();
            if release.send(released).is_ok() {
                let _ = done.await;
            }
        }
    }
}

/// Serves the bound `listener` on its own task; the sessions are tasks of that one.
pub fn accept_on(
    listener: TcpListener,
    cfg: spira_submission::Config,
    delivery: Option<Delivery>,
    link: Arc<Link>,
    io: Duration,
    reply: Duration,
) -> Serving {
    let addr = listener.local_addr().unwrap_or_else(|_| cfg.socket());
    let (release, released) = oneshot::channel();
    tokio::spawn(serve(listener, cfg, delivery, link, released, io, reply));
    Serving {
        addr,
        release: Some(release),
    }
}

async fn serve(
    listener: TcpListener,
    cfg: spira_submission::Config,
    delivery: Option<Delivery>,
    link: Arc<Link>,
    release: oneshot::Receiver<oneshot::Sender<()>>,
    io: Duration,
    reply: Duration,
) {
    tokio::pin!(release);
    let cfg = Arc::new(cfg);
    let sink = Arc::new(EventSink {
        link,
        delivery,
        reply_within: reply,
    });
    let mut sessions = JoinSet::new();
    let mut listener = Some(listener);
    loop {
        tokio::select! {
            released = &mut release, if listener.is_some() => {
                listener = None;
                if let Ok(released) = released {
                    let _ = released.send(());
                }
            }
            accepted = async { listener.as_ref().expect("guarded").accept().await }, if listener.is_some() => match accepted {
                Ok((tcp, _)) => {
                    sessions.spawn(connection(tcp, cfg.clone(), sink.clone(), io));
                }
                Err(e) => {
                    say(format!("accept: {e}")).await;
                    tokio::time::sleep(ACCEPT_BACKOFF).await; // clock-safe: backs off a failing accept on the listener's own task
                }
            },
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
            else => return,
        }
    }
}

/// One connection, start to finish: the TLS handshake with the certificate read now, then the
/// SMTP session against `sink`.
async fn connection(
    tcp: TcpStream,
    cfg: Arc<spira_submission::Config>,
    sink: Arc<EventSink>,
    io: Duration,
) {
    let peer = tcp
        .peer_addr()
        .map_or("unknown".to_string(), |a| a.to_string());
    let (c, k) = (cfg.cert.clone(), cfg.key.clone());
    let tls_cfg = match blocking(move || spira_submission::server_config(&c, &k))
        .await
        .ok_or_else(|| "the certificate was not read".to_string())
        .and_then(|r| r)
    {
        Ok(c) => c,
        Err(e) => {
            return sink
                .attempt(&peer, "", "", &format!("tls: refused: {e}"))
                .await
        }
    };
    let mut tls = match timeout(io, TlsAcceptor::from(tls_cfg).accept(tcp)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            return sink
                .attempt(
                    &peer,
                    "",
                    "",
                    &format!("tls: refused: handshake failed: {e}"),
                )
                .await
        }
        Err(_) => {
            return sink
                .attempt(&peer, "", "", "tls: refused: handshake failed: timed out")
                .await
        }
    };
    let policy = cfg.policy(peer.clone());
    let mut session = Session::new(policy.clone());
    let mut steps: std::collections::VecDeque<Step> = session.start().into();
    'conn: loop {
        while let Some(step) = steps.pop_front() {
            match step {
                Step::Send(text) => {
                    let wrote = timeout(io, async {
                        tls.write_all(text.as_bytes()).await?;
                        tls.flush().await
                    })
                    .await;
                    if !matches!(wrote, Ok(Ok(()))) {
                        break 'conn;
                    }
                }
                Step::Attempt {
                    user,
                    from,
                    outcome,
                } => sink.attempt(&peer, &user, &from, &outcome).await,
                Step::Verify { password } => {
                    let p = policy.clone();
                    let password = password.clone();
                    let ok =
                        blocking(move || spira_submission::smtp::verify_credential(&p, &password))
                            .await
                            .unwrap_or(false);
                    steps.extend(session.verified(ok));
                }
                Step::Accept { envelope, message } => steps
                    .extend(session.accepted(sink.accept(&envelope.as_envelope(), message).await)),
                Step::Close => break 'conn,
            }
        }
        let mut chunk = [0u8; 4096];
        match timeout(io, tls.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => steps.extend(session.feed(&chunk[..n])),
            _ => break,
        }
    }
    let _ = timeout(io, tls.shutdown()).await;
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    #[test_id(tsm7d4k)]
    #[test]
    fn a_message_whose_id_is_already_in_a_mailbox_is_not_delivered_again() {
        let t = testkit::TempDir::new("smtp-dup");
        let delivery = Delivery {
            run_dir: t.path().join("run"),
            home: t.path().to_path_buf(),
            mail_root: t.path().join("mail"),
            mute: false,
        };
        let raw = b"From: Me <me@spira>\nSubject: hi\nMessage-ID: <foreign-1@other>\n\nbody\n";
        delivery.deliver(raw).unwrap();
        delivery.deliver(raw).unwrap();
        let held = mail::maildir::sorted_entries(&t.path().join("mail/concierge/new"));
        assert_eq!(held.len(), 1);
    }
}

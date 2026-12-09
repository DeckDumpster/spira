//! The real `submission` source (`tasks_cockpit::submission`): `spira-submission`'s implicit-TLS SMTP
//! listener on the scheduler's loop. The listener and each connection are tasks of one `JoinSet`:
//! `tokio-rustls` over `TcpStream`, every read, write and handshake step bounded by
//! `IO_TIMEOUT`, the protocol the pure `spira_submission::smtp::Session`. What blocks (the
//! certificate, the password file, in-process delivery, log lines) goes to the offload pool. An
//! accepted message is delivered, then submitted as `submission.accepted` with a reply channel,
//! and the client hears `250` only once the event is journaled, `451` otherwise; every refusal is
//! submitted as `submission.refused`. A full channel suspends the session whose submission
//! waits, never the loop.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtime::host::Submit;
use runtime::sources::on_pool;
use spira_submission::smtp::{Envelope, Session, Step};
use spira_submission::IO_TIMEOUT;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

use tasks_cockpit::submission::{submit_id, Accepted, Refused, STREAM};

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

/// What the sessions answer through.
pub struct EventSink {
    pub tx: mpsc::Sender<Submit>,
    pub delivery: Option<Delivery>,
    /// How long the client waits for its event to be journaled before it hears `451`.
    pub reply_within: Duration,
}

impl EventSink {
    async fn journaled(
        &self,
        s: Submit,
        rx: tokio::sync::oneshot::Receiver<Result<(), String>>,
    ) -> Result<(), String> {
        self.tx
            .send(s)
            .await
            .map_err(|_| "the scheduler is not taking submissions".to_string())?;
        match timeout(self.reply_within, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("the scheduler dropped the submission".into()),
            Err(_) => Err("the scheduler did not journal the submission in time".into()),
        }
    }

    /// Delivers `message`, then submits its event and waits for it to be journaled.
    pub async fn accept(&self, env: &Envelope<'_>, message: Vec<u8>) -> Result<(), String> {
        let delivery = self
            .delivery
            .clone()
            .ok_or("no mail environment configured")?;
        on_pool(
            "submission deliver",
            Arc::new(move || delivery.deliver(&message)),
        )
        .await
        .map_err(|e| e.to_string())??;
        let a = Accepted {
            peer: env.peer.into(),
            user: env.user.into(),
            from: env.from.into(),
            to: env.to.to_vec(),
            message_id: env.message_id.into(),
            in_reply_to: Some(env.in_reply_to.to_string()).filter(|s| !s.is_empty()),
        };
        let (s, rx) = Submit::with_reply(
            &submit_id(Some(env.message_id), env.peer, wall_ms()),
            STREAM,
            a.event_kind(),
        );
        self.journaled(s, rx).await
    }

    pub async fn refused(&self, peer: &str, user: &str, from: &str, reason: &str) {
        let r = Refused {
            peer: peer.into(),
            user: user.into(),
            from: from.into(),
            reason: reason.into(),
        };
        let _ = self
            .tx
            .send(Submit::new(
                &submit_id(None, peer, wall_ms()),
                STREAM,
                r.event_kind(),
            ))
            .await;
    }

    async fn attempt(&self, peer: &str, user: &str, from: &str, outcome: &str) {
        let line = spira_submission::smtp::attempt_line(peer, user, from, outcome);
        let _ = on_pool(
            "submission log",
            Arc::new(move || eprintln!("spira-submission: {line}")),
        )
        .await;
        if let Some(reason) = spira_submission::smtp::refusal_reason(outcome) {
            self.refused(peer, user, from, reason).await;
        }
    }
}

/// Parks until `stop` or until `tx` closes: the source registered but not configured, or its
/// listener unbound.
async fn dormant(tx: &mpsc::Sender<Submit>, stop: impl Future<Output = ()>) {
    tokio::select! {
        _ = stop => {}
        _ = tx.closed() => {}
    }
}

async fn say(what: String) {
    let _ = on_pool(
        "source",
        Arc::new(move || eprintln!("spira-runtime: source submission: {what}")),
    )
    .await;
}

/// Serves `cfg` until `tx` closes or `stop` resolves (a reload); `None` (the box is not
/// configured, as `spira_submission::Config::from_spira` says) or a certificate or key that is
/// not a file is dormant, never a failure. A
/// listener that cannot bind is said once and the source parks dormant. The listener is dropped
/// on return, so the next round can bind the same address; on `stop` the open sessions go on to
/// their end, on a closed channel they are cut.
pub async fn run(
    cfg: Option<spira_submission::Config>,
    delivery: Option<Delivery>,
    tx: mpsc::Sender<Submit>,
    stop: impl Future<Output = ()>,
) {
    run_within(cfg, delivery, tx, stop, IO_TIMEOUT, IO_TIMEOUT).await
}

/// [`run`] with `io` bounding every read, write and handshake step and `reply` the wait for a journaled reply.
pub async fn run_within(
    cfg: Option<spira_submission::Config>,
    delivery: Option<Delivery>,
    tx: mpsc::Sender<Submit>,
    stop: impl Future<Output = ()>,
    io: Duration,
    reply: Duration,
) {
    tokio::pin!(stop);
    let cfg = match cfg {
        Some(c) => on_pool(
            "submission config",
            Arc::new(move || Some(c.clone()).filter(|c| c.cert.is_file() && c.key.is_file())),
        )
        .await
        .unwrap_or(None),
        None => None,
    };
    let Some(cfg) = cfg else {
        return dormant(&tx, stop).await;
    };
    let listener = match TcpListener::bind(cfg.socket()).await {
        Ok(l) => l,
        Err(e) => {
            say(format!("bind {}: {e}", cfg.socket())).await;
            return dormant(&tx, stop).await;
        }
    };
    serve(listener, cfg, delivery, tx, stop, io, reply).await
}

/// [`run_within`] on a listener already bound.
async fn serve(
    listener: TcpListener,
    cfg: spira_submission::Config,
    delivery: Option<Delivery>,
    tx: mpsc::Sender<Submit>,
    stop: impl Future<Output = ()>,
    io: Duration,
    reply: Duration,
) {
    tokio::pin!(stop);
    let cfg = Arc::new(cfg);
    let sink = Arc::new(EventSink {
        tx: tx.clone(),
        delivery,
        reply_within: reply,
    });
    let mut sessions = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stop => {
                drop(listener);
                tokio::spawn(async move { while sessions.join_next().await.is_some() {} });
                return;
            }
            _ = tx.closed() => return,
            accepted = listener.accept() => match accepted {
                Ok((tcp, _)) => {
                    sessions.spawn(connection(tcp, cfg.clone(), sink.clone(), io));
                }
                Err(e) => {
                    say(format!("accept: {e}")).await;
                    tokio::time::sleep(ACCEPT_BACKOFF).await; // clock-safe: backs off a failing accept on the source's own task
                }
            },
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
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
    let tls_cfg = match on_pool(
        "submission tls",
        Arc::new(move || spira_submission::server_config(&c, &k)),
    )
    .await
    .map_err(|e| e.to_string())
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
                    let ok = on_pool(
                        "submission credential",
                        Arc::new({
                            let password = password.clone();
                            move || spira_submission::smtp::verify_credential(&p, &password)
                        }),
                    )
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

/// A TLS client and a configured box for tests of the listener, shared with `tests/`.
#[cfg(any(test, feature = "integration"))]
pub mod test_client {
    use super::*;

    pub struct Client {
        pub tls: tokio_rustls::client::TlsStream<TcpStream>,
        buf: Vec<u8>,
    }

    impl Client {
        pub async fn connect(addr: std::net::SocketAddr) -> Client {
            let tcp = loop {
                match TcpStream::connect(addr).await {
                    Ok(t) => break t,
                    Err(_) => tokio::task::yield_now().await,
                }
            };
            let name = tokio_rustls::rustls::pki_types::ServerName::IpAddress(addr.ip().into());
            let tls = tokio_rustls::TlsConnector::from(spira_submission::probe_config())
                .connect(name, tcp)
                .await
                .unwrap();
            Client {
                tls,
                buf: Vec::new(),
            }
        }

        pub async fn line(&mut self) -> String {
            timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                        let l: Vec<u8> = self.buf.drain(..=i).collect();
                        return String::from_utf8_lossy(&l).trim_end().to_string();
                    }
                    let mut chunk = [0u8; 1024];
                    let n = self.tls.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "the server closed the connection");
                    self.buf.extend_from_slice(&chunk[..n]);
                }
            })
            .await
            .expect("the server answered")
        }

        /// Waits for the server to end the connection.
        pub async fn until_closed(&mut self) {
            timeout(Duration::from_secs(30), async {
                let mut chunk = [0u8; 1024];
                while matches!(self.tls.read(&mut chunk).await, Ok(n) if n > 0) {}
            })
            .await
            .expect("the server closed the connection");
        }

        pub async fn say(&mut self, text: &str) {
            self.tls
                .write_all(format!("{text}\r\n").as_bytes())
                .await
                .unwrap();
        }
    }

    pub struct Box_ {
        pub dir: testkit::TempDir,
        pub cfg: spira_submission::Config,
        pub delivery: Delivery,
    }

    pub fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    pub fn fixture(name: &str) -> PathBuf {
        testkit::manifest_dir()
            .join("../spira-submission/tests/fixtures")
            .join(name)
    }

    pub fn setup(name: &str) -> Box_ {
        use std::os::unix::fs::PermissionsExt;
        let dir = testkit::TempDir::new(name);
        let pw = dir.path().join("pw");
        std::fs::write(&pw, "hunter2\n").unwrap();
        std::fs::set_permissions(&pw, std::fs::Permissions::from_mode(0o600)).unwrap();
        let run = dir.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let cfg = spira_submission::Config {
            addr: "127.0.0.1".parse().unwrap(),
            port: free_port(),
            cert: fixture("test-cert.pem"),
            key: fixture("test-key.pem"),
            password_file: pw,
            user: "ryan".into(),
            from: "me@example.org".into(),
            rcpt_domain: "spira".into(),
        };
        let delivery = Delivery {
            run_dir: run.clone(),
            home: run,
            mail_root: dir.path().join("mail"),
            mute: true,
        };
        Box_ { dir, cfg, delivery }
    }

    pub fn plain(user: &str, pass: &str) -> String {
        spira_submission::smtp::b64_encode(&format!("\0{user}\0{pass}"))
    }
}


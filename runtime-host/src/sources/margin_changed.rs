//! The `margin.changed` source: a long-poll held open on the reader's `GET /api/changes?after=&wait=`,
//! each answer with changes one memory-only event, a failing reader retried on a capped backoff.

use std::future::Future;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use margin_client::{Changes, ChangesRequest, HttpMargin};
use runtime::host::Submit;
use runtime::sources::{on_pool, Running, Source};
use runtime::{EventKind, MARGIN_CHANGED, MARGIN_STREAM, MARGIN_UNREACHABLE};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

pub const NAME: &str = "margin.changed";
pub const HOLD_SECS: u64 = 30;
pub const BACKOFF_FIRST: Duration = Duration::from_secs(1);
pub const BACKOFF_CAP: Duration = Duration::from_secs(30);
const MAX_BODY: usize = 8 << 20;
const TIMED_OUT: &str = "timed out";

/// The body of a `margin.unreachable` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unreachable {
    pub since_ms: u64,
    pub error: String,
}

/// Where the sequence a restart resumes from is kept, and the marks that move it.
pub fn dir(run_dir: &Path) -> PathBuf {
    run_dir.join("margin")
}

fn resume_file(run_dir: &Path) -> PathBuf {
    dir(run_dir).join("through")
}

fn done_dir(run_dir: &Path) -> PathBuf {
    dir(run_dir).join("done")
}

/// The highest sequence whose deliveries all succeeded; zero before any.
pub fn resume_point(run_dir: &Path) -> u64 {
    std::fs::read_to_string(resume_file(run_dir))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

/// Marks `seq` delivered and moves the resume point as far as `batch` (the actionable sequences of one
/// answer, in order) allows: to just before its first undelivered one, or to `through` when every one is done.
pub fn record_done(run_dir: &Path, seq: u64, batch: &[u64], through: u64) -> Result<(), String> {
    let done = done_dir(run_dir);
    std::fs::create_dir_all(&done).map_err(|e| format!("{}: {e}", done.display()))?;
    std::fs::write(done.join(seq.to_string()), "")
        .map_err(|e| format!("{}: {e}", done.display()))?;
    let at = resume_point(run_dir);
    let floor = batch
        .iter()
        .find(|s| **s > at && !done.join(s.to_string()).exists())
        .map_or(through, |first| first.saturating_sub(1));
    if floor <= at {
        return Ok(());
    }
    let (tmp, to) = (dir(run_dir).join("through.tmp"), resume_file(run_dir));
    std::fs::write(&tmp, floor.to_string())
        .and_then(|()| std::fs::rename(&tmp, &to))
        .map_err(|e| format!("{}: {e}", to.display()))?;
    for s in batch.iter().filter(|s| **s <= floor) {
        let _ = std::fs::remove_file(done.join(s.to_string()));
    }
    Ok(())
}

/// How the source waits out a backoff; a test hands it one that records the span and returns.
pub type Pause = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub struct MarginChanged {
    /// `None`: the reader is not configured, and the source parks.
    pub client: Option<HttpMargin>,
    pub run_dir: PathBuf,
    pub hold_secs: u64,
    pub backoff_first: Duration,
    pub backoff_cap: Duration,
    /// `None` waits on the runtime's clock.
    pub pause: Option<Pause>,
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64) // clock-safe: stamps an event on a source thread, not the loop
}

impl MarginChanged {
    pub fn configured(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
        let run_dir = PathBuf::from(cfg("SPIRA_RUN")?);
        let client = match cfg(margin_client::URL_KEY)?.trim() {
            "" => None,
            _ => Some(HttpMargin::configured(cfg)?),
        };
        Ok(MarginChanged {
            client,
            run_dir,
            hold_secs: HOLD_SECS,
            backoff_first: BACKOFF_FIRST,
            backoff_cap: BACKOFF_CAP,
            pause: None,
        })
    }
}

impl Source for MarginChanged {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(self.serve(tx))
    }
}

/// Where a request goes: scheme, the name the certificate must carry, and the addresses it resolved to.
#[derive(Debug)]
struct Target {
    tls: bool,
    host: String,
    addrs: Vec<SocketAddr>,
    path: String,
}

struct Prepared {
    request: ChangesRequest,
    target: Target,
}

fn target_of(url: &str) -> Result<Target, String> {
    let (tls, rest, default_port) = if let Some(r) = url.strip_prefix("https://") {
        (true, r, 443)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r, 80)
    } else {
        return Err(format!(
            "{}: {url} is not an http:// or https:// address",
            margin_client::URL_KEY
        ));
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (
            h,
            p.parse::<u16>()
                .map_err(|_| format!("{}: {url} has no usable port", margin_client::URL_KEY))?,
        ),
        _ => (authority, default_port),
    };
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let addrs: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("the reader at {url}: cannot resolve {host}: {e}"))?
        .collect();
    Ok(Target {
        tls,
        host,
        addrs,
        path: path.to_string(),
    })
}

fn prepare(client: &HttpMargin, after: u64, hold: u64) -> Result<Prepared, String> {
    let request = client.changes_request(after, hold)?;
    let target = target_of(&request.url)?;
    Ok(Prepared { request, target })
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map(|b| b.with_root_certificates(roots).with_no_client_auth());
            Arc::new(config.expect("ring provides the default protocol versions"))
        })
        .clone()
}

/// One request on one connection of its own, the whole exchange inside the request's timeout.
async fn exchange(p: &Prepared) -> Result<(u16, String), String> {
    let t = &p.target;
    let whole = async {
        let tcp = tokio::net::TcpStream::connect(t.addrs.as_slice())
            .await
            .map_err(|e| format!("connect: {e}"))?;
        if t.tls {
            let name = rustls::pki_types::ServerName::try_from(t.host.clone())
                .map_err(|e| format!("{}: not a name a certificate can carry: {e}", t.host))?;
            let tls = tokio_rustls::TlsConnector::from(tls_config())
                .connect(name, tcp)
                .await
                .map_err(|e| format!("tls: {e}"))?;
            send(p, hyper_util::rt::TokioIo::new(tls)).await
        } else {
            send(p, hyper_util::rt::TokioIo::new(tcp)).await
        }
    };
    tokio::time::timeout(p.request.timeout, whole)
        .await
        .unwrap_or_else(|_| Err(TIMED_OUT.to_string()))
}

async fn send<I>(p: &Prepared, io: I) -> Result<(u16, String), String>
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(io)
        .await
        .map_err(|e| e.to_string())?;
    let host = if p.target.host.contains(':') {
        format!("[{}]", p.target.host)
    } else {
        p.target.host.clone()
    };
    let req = hyper::Request::get(&p.target.path)
        .header(hyper::header::HOST, host)
        .header(
            hyper::header::AUTHORIZATION,
            format!("Bearer {}", p.request.token),
        )
        .header(hyper::header::ACCEPT, ChangesRequest::ACCEPT)
        .header(hyper::header::CONNECTION, "close")
        .body(Empty::<Bytes>::new())
        .map_err(|e| e.to_string())?;
    let work = async {
        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = Limited::new(resp.into_body(), MAX_BODY)
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    };
    tokio::pin!(work, conn);
    tokio::select! {
        biased;
        r = &mut work => r,
        c = &mut conn => match c {
            Err(e) => Err(e.to_string()),
            Ok(()) => work.await,
        },
    }
}

/// The request last built, kept while the same one is asked again: a hold that ends with no change
/// is renewed with no read of the token file and no name lookup.
#[derive(Default)]
struct Asking(Option<(u64, u64, Arc<Prepared>)>);

impl Asking {
    /// A failed request is not kept, so the next is built anew. A kept one the reader does not
    /// admit, or whose connection fails, is built anew at once: a rotated token or a moved address
    /// is no outage. One that ran out its timeout is not asked again before its backoff.
    async fn fetch(
        &mut self,
        client: &HttpMargin,
        after: u64,
        hold: u64,
    ) -> Result<Changes, String> {
        if let Some((_, _, p)) = self
            .0
            .as_ref()
            .filter(|(a, h, _)| (*a, *h) == (after, hold))
        {
            let (rebuild, answer) = ask(p).await;
            if !rebuild {
                if answer.is_err() {
                    self.0 = None;
                }
                return answer;
            }
        }
        self.0 = None;
        let c = client.clone();
        let p = on_pool(
            "margin request",
            Arc::new(move || prepare(&c, after, hold).map(Arc::new)),
        )
        .await
        .map_err(|e| e.to_string())??;
        let (_, answer) = ask(&p).await;
        if answer.is_ok() {
            self.0 = Some((after, hold, p));
        }
        answer
    }
}

/// One exchange: whether a request built anew could fare better, and what this one got.
async fn ask(p: &Prepared) -> (bool, Result<Changes, String>) {
    match exchange(p).await {
        Ok((status, body)) => (matches!(status, 401 | 403), p.request.reply(status, &body)),
        Err(why) => (why != TIMED_OUT, Err(p.request.silent(&why))),
    }
}

impl MarginChanged {
    async fn serve(self, tx: mpsc::Sender<Submit>) {
        let Some(client) = &self.client else {
            tx.closed().await;
            return;
        };
        let dir = self.run_dir.clone();
        let Ok(mut after) = on_pool("margin resume", Arc::new(move || resume_point(&dir))).await
        else {
            let _ = on_pool(
                "source",
                Arc::new(|| {
                    eprintln!(
                        "runtime: {NAME}: the resume point could not be read; the source ends"
                    )
                }),
            )
            .await;
            return;
        };
        let mut failing: Option<Duration> = None;
        let mut asking = Asking::default();
        let mut heard = false;
        let mut stamped = 0u64;
        let mut stamp = move || {
            stamped = wall_ms().max(stamped + 1);
            stamped
        };
        loop {
            let hold = if heard && failing.is_none() {
                self.hold_secs
            } else {
                0
            };
            let got = tokio::select! {
                _ = tx.closed() => return,
                got = asking.fetch(client, after, hold) => got,
            };
            match got {
                Ok(answer) => {
                    let said = !heard || failing.is_some();
                    heard = true;
                    failing = None;
                    after = after.max(answer.through);
                    if answer.changes.is_empty() && !said {
                        continue;
                    }
                    let body = serde_json::to_string(&answer).unwrap_or_default();
                    let id = if answer.changes.is_empty() {
                        format!("{MARGIN_CHANGED}/{}/{}", answer.through, stamp())
                    } else {
                        format!("{MARGIN_CHANGED}/{}", answer.through)
                    };
                    if tx
                        .send(Submit::new(
                            &id,
                            MARGIN_STREAM,
                            EventKind::new(MARGIN_CHANGED, &body),
                        ))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(error) => {
                    let wait = match failing {
                        None => {
                            let body = serde_json::to_string(&Unreachable {
                                since_ms: wall_ms(),
                                error,
                            })
                            .unwrap_or_default();
                            let id = format!("{MARGIN_UNREACHABLE}/{after}/{}", stamp());
                            if tx
                                .send(Submit::new(
                                    &id,
                                    MARGIN_STREAM,
                                    EventKind::new(MARGIN_UNREACHABLE, &body),
                                ))
                                .await
                                .is_err()
                            {
                                return;
                            }
                            self.backoff_first
                        }
                        Some(last) => (last * 2).min(self.backoff_cap),
                    };
                    failing = Some(wait);
                    let waited: Pin<Box<dyn Future<Output = ()> + Send>> = match &self.pause {
                        Some(pause) => pause(wait),
                        None => Box::pin(tokio::time::sleep(wait)), // clock-safe: the retry wait on the source's own task
                    };
                    tokio::select! {
                        _ = tx.closed() => return,
                        () = waited => {}
                    }
                }
            }
        }
    }
}

//! The one-active-installation lease (design "One active installation"): one object in S3 that
//! says which installation is active. It only watches: nothing here refuses a change.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub(crate) mod s3;
pub(crate) mod served;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) const EXTEND_EVERY: Duration = Duration::from_secs(60);
/// Counted from when the last successful extension was sent, so it ends before [`TAKE_AFTER`].
pub(crate) const HOLD_FOR: Duration = Duration::from_secs(8 * 60);
/// By S3's clock.
pub(crate) const TAKE_AFTER: Duration = Duration::from_secs(10 * 60);
/// Writes sent and never answered that are remembered, beside the last confirmed one.
const PENDING: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Body {
    /// Empty: nobody holds it.
    pub installation: String,
    pub nonce: String,
    pub backed_up_to: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Fault {
    Missing,
    Denied,
    Damaged(String),
    /// A conditional write found another write had landed.
    Changed,
    Unanswered(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::Missing => f.write_str("the lease object is missing"),
            Fault::Denied => f.write_str(
                "S3 answered 403: the lease object is missing, or the lease credential is bad (S3 answers 403 for both)",
            ),
            Fault::Damaged(why) => write!(f, "the lease object is damaged: {why}"),
            Fault::Changed => f.write_str("another write of the lease landed first"),
            Fault::Unanswered(why) => write!(f, "S3 did not answer: {why}"),
        }
    }
}

pub(crate) struct Head {
    pub etag: String,
    /// S3's `Date` minus `Last-Modified`.
    pub age: Option<Duration>,
}

pub(crate) enum Cond<'a> {
    Match(&'a str),
    Absent,
}

pub(crate) trait Bucket: Send + Sync {
    fn head(&self) -> Result<Head, Fault>;
    fn get(&self) -> Result<(String, Vec<u8>), Fault>;
    /// The new ETag.
    fn put(&self, body: &[u8], cond: Cond) -> Result<String, Fault>;
}

/// Elapsed time on a clock that keeps counting while the machine sleeps.
pub(crate) trait Awake: Send + Sync {
    fn now(&self) -> Duration;
}

pub(crate) struct Kernel;

impl Awake for Kernel {
    fn now(&self) -> Duration {
        // Linux's CLOCK_MONOTONIC stops in suspend; macOS's does not.
        #[cfg(target_os = "linux")]
        const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
        #[cfg(not(target_os = "linux"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: writes one timespec this frame owns.
        let rc = unsafe { libc::clock_gettime(CLOCK, &mut t) };
        assert_eq!(rc, 0, "clock_gettime: {}", std::io::Error::last_os_error());
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    }
}

/// The control store's backup, as this process knows it.
pub(crate) struct Backup {
    pub shipped_through: u64,
    pub complete: bool,
}

pub(crate) trait Facts: Send + Sync {
    /// This installation's control store revision.
    fn head(&self) -> Result<u64, String>;
    fn backup(&self) -> Result<Backup, String>;
}

/// What survives an lc-serve restart. It names the boot it was written in, so a reboot or a
/// copied disk starts as a newcomer.
#[derive(Serialize, Deserialize, Default)]
struct Record {
    boot: String,
    nonces: Vec<String>,
}

struct Sent {
    nonce: String,
    /// `None` for one an earlier process sent.
    at: Option<Duration>,
}

struct Held {
    etag: String,
    until: Duration,
}

#[derive(Default)]
struct State {
    sent: Vec<Sent>,
    held: Option<Held>,
    cached: Option<(String, Body)>,
    trouble: Option<String>,
}

pub(crate) struct Lease {
    id: String,
    boot: String,
    record: PathBuf,
    bucket: Box<dyn Bucket>,
    clock: Arc<dyn Awake>,
    facts: Box<dyn Facts>,
    state: Mutex<State>,
    /// Held across every exchange that can change what `state` says is ours.
    writing: Mutex<()>,
}

fn random_hex() -> Result<String, String> {
    use std::io::Read;
    let mut raw = [0u8; 16];
    std::fs::File::open(system_paths::DEV_URANDOM)
        .and_then(|mut f| f.read_exact(&mut raw))
        .map_err(|e| format!("reading {}: {e}", system_paths::DEV_URANDOM))?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

fn write_atomically(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The id of this installation, made on first use. It lives in the run directory, which no
/// backup holds, so a restored store does not bring another machine's id with it.
fn installation_id(run: &Path) -> Result<String, String> {
    let path = run.join("installation-id");
    match std::fs::read_to_string(&path) {
        Ok(t) if !t.trim().is_empty() => return Ok(t.trim().to_string()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    let id = random_hex()?;
    write_atomically(&path, &format!("{id}\n"))?;
    Ok(id)
}

impl Lease {
    pub(crate) fn open(
        run: &Path,
        boot: String,
        bucket: Box<dyn Bucket>,
        clock: Arc<dyn Awake>,
        facts: Box<dyn Facts>,
    ) -> Result<Lease, String> {
        let record = run.join("lease-holding.json");
        let kept: Record = std::fs::read_to_string(&record)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let sent = if kept.boot == boot {
            kept.nonces
                .into_iter()
                .map(|nonce| Sent { nonce, at: None })
                .collect()
        } else {
            Vec::new()
        };
        Ok(Lease {
            id: installation_id(run)?,
            boot,
            record,
            bucket,
            clock,
            facts,
            state: Mutex::new(State {
                sent,
                ..State::default()
            }),
            writing: Mutex::new(()),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn persist(&self) -> Result<(), String> {
        let record = Record {
            boot: self.boot.clone(),
            nonces: self.state().sent.iter().map(|s| s.nonce.clone()).collect(),
        };
        let text = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        write_atomically(&self.record, &text)
    }

    fn lose(&self, why: String) {
        {
            let mut s = self.state();
            s.held = None;
            s.sent.clear();
            s.trouble = Some(why);
        }
        if let Err(e) = self.persist() {
            eprintln!("spira-lc: lease: {e}");
        }
    }

    fn troubled(&self, fault: &Fault) {
        match fault {
            Fault::Missing | Fault::Damaged(_) => self.lose(fault.to_string()),
            _ => self.state().trouble = Some(fault.to_string()),
        }
    }

    /// Seconds left, or why a change would be refused. Memory only.
    pub(crate) fn status(&self) -> Result<u64, String> {
        let s = self.state();
        let trouble = s.trouble.as_deref();
        match &s.held {
            Some(h) if self.clock.now() < h.until => Ok((h.until - self.clock.now()).as_secs()),
            Some(_) => Err(format!(
                "the {} minutes since the last successful extension ran out{}",
                HOLD_FOR.as_secs() / 60,
                trouble.map(|t| format!(" ({t})")).unwrap_or_default()
            )),
            None => Err(trouble
                .unwrap_or("this installation does not hold the lease")
                .to_string()),
        }
    }

    /// The object's body, fetched only when the ETag is not the cached one.
    fn body(&self, etag: &str) -> Result<(String, Body), Fault> {
        if let Some((tag, body)) = &self.state().cached {
            if tag == etag {
                return Ok((tag.clone(), body.clone()));
            }
        }
        let (etag, bytes) = self.bucket.get()?;
        let body: Body =
            serde_json::from_slice(&bytes).map_err(|e| Fault::Damaged(e.to_string()))?;
        self.state().cached = Some((etag.clone(), body.clone()));
        Ok((etag, body))
    }

    fn observe(&self) -> Result<(Head, Body), Fault> {
        let head = self.bucket.head()?;
        let (etag, body) = self.body(&head.etag)?;
        Ok((
            Head {
                etag,
                age: head.age,
            },
            body,
        ))
    }

    /// Takes what the object says as the truth about whether it is ours.
    fn adopt(&self, etag: &str, body: &Body) {
        let found = {
            let s = self.state();
            (body.installation == self.id)
                .then(|| s.sent.iter().position(|x| x.nonce == body.nonce))
                .flatten()
        };
        let Some(i) = found else {
            return self.lose(match body.installation.as_str() {
                "" => "nobody holds the lease".to_string(),
                other => format!("installation {other} holds the lease"),
            });
        };
        let mut s = self.state();
        s.sent.drain(..i);
        if let Some(at) = s.sent[0].at {
            s.held = Some(Held {
                etag: etag.to_string(),
                until: at + HOLD_FOR,
            });
        }
    }

    fn write(&self, installation: &str, backed_up_to: u64, cond: Cond) -> Result<(), Fault> {
        let body = Body {
            installation: installation.to_string(),
            nonce: random_hex().map_err(Fault::Unanswered)?,
            backed_up_to,
        };
        let sent = self.clock.now();
        {
            let mut s = self.state();
            s.sent.push(Sent {
                nonce: body.nonce.clone(),
                at: Some(sent),
            });
            while s.sent.len() > PENDING + 1 {
                s.sent.remove(1);
            }
        }
        // Written before it is sent, so a restart knows its own write.
        self.persist().map_err(Fault::Unanswered)?;
        let bytes = serde_json::to_vec(&body).map_err(|e| Fault::Unanswered(e.to_string()))?;
        match self.bucket.put(&bytes, cond) {
            Ok(etag) => {
                let mut s = self.state();
                s.trouble = None;
                s.cached = Some((etag.clone(), body.clone()));
                if body.installation.is_empty() {
                    s.held = None;
                    s.sent.clear();
                } else {
                    let last = s.sent.len() - 1;
                    s.sent.drain(..last);
                    s.held = Some(Held {
                        etag,
                        until: sent + HOLD_FOR,
                    });
                }
                drop(s);
                self.persist().map_err(Fault::Unanswered)
            }
            Err(fault) => {
                self.troubled(&fault);
                if fault != Fault::Missing {
                    match self.observe() {
                        Ok((head, now)) => self.adopt(&head.etag, &now),
                        Err(e) => self.troubled(&e),
                    }
                }
                // The write landed and only its answer was lost.
                let landed = self
                    .state()
                    .cached
                    .as_ref()
                    .is_some_and(|(_, b)| b.nonce == body.nonce);
                match landed {
                    true => {
                        self.state().trouble = None;
                        Ok(())
                    }
                    false => Err(fault),
                }
            }
        }
    }

    fn backed_up(&self, so_far: u64) -> u64 {
        self.facts
            .backup()
            .map_or(so_far, |b| b.shipped_through.max(so_far))
    }

    /// The holder's minute: nothing to do on an installation that does not hold it.
    pub(crate) fn extend(&self) {
        let _writing = self.writing();
        if self.state().sent.is_empty() {
            return;
        }
        let held = self.state().held.as_ref().map(|h| h.etag.clone());
        let etag = match held {
            Some(etag) => etag,
            None => match self.observe() {
                Ok((head, body)) => {
                    self.adopt(&head.etag, &body);
                    head.etag
                }
                Err(e) => return self.troubled(&e),
            },
        };
        if self.state().sent.is_empty() {
            return;
        }
        let so_far = self
            .state()
            .cached
            .as_ref()
            .map_or(0, |(_, b)| b.backed_up_to);
        // A failure is in `trouble`, which `status` reports.
        let _ = self.write(&self.id, self.backed_up(so_far), Cond::Match(&etag));
    }

    /// Whether an outside change would be let through, asking S3 anew.
    pub(crate) fn check(&self) -> Result<u64, String> {
        let _writing = self.writing();
        self.status()?;
        let head = match self.bucket.head() {
            Ok(h) => h,
            Err(e) => {
                self.troubled(&e);
                return Err(e.to_string());
            }
        };
        if self
            .state()
            .held
            .as_ref()
            .is_none_or(|h| h.etag != head.etag)
        {
            match self.body(&head.etag) {
                Ok((etag, body)) => self.adopt(&etag, &body),
                Err(e) => {
                    self.troubled(&e);
                    return Err(e.to_string());
                }
            }
        }
        self.status()
    }

    /// `force` recreates a missing or damaged lease; it takes no live one.
    pub(crate) fn acquire(&self, force: bool) -> Result<String, String> {
        const RECREATE: &str = "only `lease acquire --force --why` recreates it";
        let _writing = self.writing();
        let (cond_etag, so_far) = match self.observe() {
            Ok((head, body)) => {
                if body.installation == self.id && self.status().is_ok() {
                    return Ok("this installation already holds the lease".into());
                }
                if !body.installation.is_empty() {
                    let age = head.age.ok_or("S3 did not say how old the lease is")?;
                    if age < TAKE_AFTER {
                        return Err(format!(
                            "installation {} holds the lease; it can be taken in {} seconds",
                            body.installation,
                            (TAKE_AFTER - age).as_secs()
                        ));
                    }
                }
                let ours = self.facts.head()?;
                if ours < body.backed_up_to {
                    return Err(format!(
                        "this installation's store is at revision {ours}, behind the {} the last holder backed up: restore that backup first",
                        body.backed_up_to
                    ));
                }
                (Some(head.etag), body.backed_up_to)
            }
            Err(Fault::Missing | Fault::Denied) if force => (None, 0),
            Err(Fault::Damaged(_)) if force => {
                (Some(self.bucket.head().map_err(|e| e.to_string())?.etag), 0)
            }
            Err(e @ (Fault::Missing | Fault::Denied | Fault::Damaged(_))) => {
                self.troubled(&e);
                return Err(format!("{e}; {RECREATE}"));
            }
            Err(e) => return Err(e.to_string()),
        };
        let cond = cond_etag.as_deref().map_or(Cond::Absent, Cond::Match);
        self.write(&self.id, self.backed_up(so_far), cond)
            .map_err(|e| e.to_string())?;
        self.status()?;
        Ok("this installation holds the lease".into())
    }

    /// Empties the holder; the object stays, so `backed_up_to` outlives it.
    pub(crate) fn release(&self) -> Result<String, String> {
        let _writing = self.writing();
        self.status()?;
        let backup = self
            .facts
            .backup()
            .map_err(|e| format!("the control store's backup: {e}"))?;
        if !backup.complete {
            return Err("the control store's backup is not complete: `spira-lc admin-ship-drain`, then release again".into());
        }
        let ours = {
            let s = self.state();
            s.held
                .as_ref()
                .zip(s.cached.as_ref())
                .map(|(h, (_, b))| (h.etag.clone(), b.backed_up_to))
        };
        let Some((etag, so_far)) = ours else {
            return Err("this installation does not hold the lease".into());
        };
        self.write("", backup.shipped_through.max(so_far), Cond::Match(&etag))
            .map_err(|e| e.to_string())?;
        self.state().trouble = None;
        Ok("released: nobody holds the lease".into())
    }

    pub(crate) fn show(&self) -> Result<String, String> {
        let observed = self.observe();
        let mut said = serde_json::json!({
            "this_installation": self.id,
            "holds": self.status().is_ok(),
            "seconds_left": self.status().ok(),
            "why_not": self.status().err(),
        });
        match observed {
            Ok((head, body)) => {
                said["installation"] = body.installation.into();
                said["backed_up_to"] = body.backed_up_to.into();
                said["age_seconds"] = head.age.map(|a| a.as_secs()).into();
            }
            Err(e) => said["error"] = e.to_string().into(),
        }
        Ok(said.to_string())
    }
}

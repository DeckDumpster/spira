//! The control store's off-box copy as spira-lc runs it: lc-serve's shipper thread and its snapshot thread, and the
//! operator's `admin-restore` and `admin-drill`, which read local files only; and lc-backup's
//! put-only upload of a dolt store, `admin-dolt-ship`, with `admin-dolt-assemble` for its restore.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use runtime::ports::Clock;
use spira_otel::metrics::{MetricsSink, Point};
use state_store_sqlite::durability::dolt;
use state_store_sqlite::durability::put::{Dest, PutNew, S3Creds, Uploader, MAX_PUT_BYTES};
use state_store_sqlite::durability::revlog::{REVLOG, SNAPSHOT};
use state_store_sqlite::durability::ship::{self, ShipConfig, Shipper, Snapshotter};
use state_store_sqlite::SqliteBackend;
use watcher_pure::off_box::cycle_s;

use crate::{CANNOT_TELL, REFUSED};

pub const GAUGE: &str = "spira_lc_ship_oldest_unshipped_seconds";
const SINCE_GAUGE: &str = "spira_lc_unshipped_since";
const BOUND_GAUGE: &str = "spira_lc_unshipped_bound_seconds";
const REFUSED_GAUGE: &str = "spira_lc_upload_refused";
const REFUSED_BOUND_GAUGE: &str = "spira_lc_unshipped_refused_bound_seconds";
const SNAPSHOT_SINCE_GAUGE: &str = "spira_lc_snapshot_staged_since";
const SNAPSHOT_BOUND_GAUGE: &str = "spira_lc_snapshot_staged_bound_seconds";
const MAX_MAINS: usize = 10_000;
const LAST_DRAIN: &str = "last-drain.json";

pub struct Shipping {
    pub shipper: Shipper,
    pub snapshotter: Snapshotter,
    pub every: Duration,
    bound_s: u64,
    refused_bound_s: u64,
    snapshot_bound_s: u64,
    published: Arc<Published>,
}

/// What the shipper last saw waiting, kept apart from the shipper: a tick holds the shipper's
/// lock across its disk writes, longer than a request may wait.
struct Published {
    clock: Arc<dyn Clock>,
    stale_after_ms: u64,
    seen: Mutex<Seen>,
}

struct Seen {
    at_ms: u64,
    waiting: Result<Waiting, String>,
}

#[derive(Clone, Copy, Debug)]
struct Waiting {
    shipped: u64,
    /// The oldest revision not yet off-box and when it was first seen waiting.
    oldest: Option<(u64, u64)>,
}

impl Waiting {
    fn of(shipper: &mut Shipper) -> Result<Waiting, String> {
        let oldest = shipper.oldest_unshipped()?;
        Ok(Waiting {
            shipped: shipper.shipped_through()?,
            oldest,
        })
    }
}

impl Published {
    fn new(
        waiting: Result<Waiting, String>,
        clock: Arc<dyn Clock>,
        stale_after_ms: u64,
    ) -> Published {
        let seen = Seen {
            waiting,
            at_ms: clock.now_ms(),
        };
        Published {
            clock,
            stale_after_ms,
            seen: Mutex::new(seen),
        }
    }

    /// The oldest unshipped revision as published, which is what `oldest_at` answers; `None`
    /// for a publication that cannot say.
    fn publish(&self, mut waiting: Result<Waiting, String>) -> Option<Option<(u64, u64)>> {
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        if let (
            Ok(new),
            Ok(Waiting {
                oldest: Some(said), ..
            }),
        ) = (&mut waiting, &seen.waiting)
        {
            // A wait `oldest_at` already reported keeps the start it was reported with.
            if said.0 > new.shipped
                && new
                    .oldest
                    .is_none_or(|(rev, since)| rev == said.0 && said.1 < since)
            {
                new.oldest = Some(*said);
            }
        }
        let published = waiting.as_ref().ok().map(|w| w.oldest);
        *seen = Seen {
            waiting,
            at_ms: self.clock.now_ms(),
        };
        published
    }

    /// The oldest unshipped revision with the store at `head`. A revision committed since the
    /// last publication starts waiting when it is first asked about. A publication older than
    /// `stale_after_ms` is an error: its watcher goes blind, not all clear.
    fn oldest_at(&self, head: u64) -> Result<Option<(u64, u64)>, String> {
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        let now = self.clock.now_ms();
        let age = now.saturating_sub(seen.at_ms);
        if age > self.stale_after_ms {
            return Err(format!("the shipper last published {age} ms ago, past {} ms: its tick is still running or stuck", self.stale_after_ms));
        }
        let waiting = seen.waiting.as_mut().map_err(|e| e.clone())?;
        if waiting.oldest.is_none() && head > waiting.shipped {
            waiting.oldest = Some((waiting.shipped + 1, now));
        }
        Ok(waiting.oldest)
    }
}

static SERVED: OnceLock<Arc<Published>> = OnceLock::new();

/// Makes `shipping` the one `ship-status` reports on; the lock is its tick thread's.
pub fn serve_shipping(shipping: Shipping) -> Arc<Mutex<Shipping>> {
    SERVED.get_or_init(|| shipping.published.clone());
    Arc::new(Mutex::new(shipping))
}

/// The served shipper's oldest unshipped revision and when it started waiting, with the store at
/// `head`; `None` in a process that ships nothing, which is not the same as nothing waiting.
/// It takes no lock a tick holds and reads no disk.
pub fn served_oldest_unshipped(head: u64) -> Option<Result<Option<(u64, u64)>, String>> {
    SERVED.get().map(|p| read_published(p, head))
}

fn read_published(published: &Published, head: u64) -> Result<Option<(u64, u64)>, String> {
    state_store::phases::time(state_store::phases::Phase::ShipPublished, || {
        published.oldest_at(head)
    })
}

/// `SPIRA_LC_SHIP_DIR`, or `SPIRA_RUN/lc-ship` while it is unset.
pub(crate) fn ship_dir(run: &Path) -> PathBuf {
    ship_dir_at(spira_config::process::cfg("SPIRA_LC_SHIP_DIR").ok(), run)
}

fn ship_dir_at(configured: Option<String>, run: &Path) -> PathBuf {
    ship::dir_at(configured, run)
}

/// Where the control store ships to and how often, as the config declares it.
#[derive(Clone)]
pub(crate) struct OffBox {
    pub url: String,
    pub ship_dir: PathBuf,
    pub every_secs: u64,
    pub snapshot_secs: u64,
    pub max_age_secs: u64,
}

impl OffBox {
    /// `None` while `SPIRA_LC_BACKUP_URL` is empty, so a store with no destination ships nothing
    /// (and `lc-backup.sh age` stays red for it).
    pub(crate) fn from_process(run: &Path) -> Option<Result<OffBox, String>> {
        let url = spira_config::process::cfg("SPIRA_LC_BACKUP_URL")
            .ok()
            .filter(|u| !u.is_empty())?;
        Some((|| {
            Ok(OffBox {
                url,
                ship_dir: ship_dir(run),
                every_secs: cfg_u64("SPIRA_LC_SHIP_SECS")?,
                snapshot_secs: cfg_u64("SPIRA_LC_SHIP_SNAPSHOT_SECS")?,
                max_age_secs: cfg_u64("SPIRA_LC_SHIP_MAX_AGE_SECS")?,
            })
        })())
    }
}

fn cfg_u64(key: &str) -> Result<u64, String> {
    spira_config::process::cfg_parse::<u64>(key)
}

/// The shipper for the declared destination, staging on `clock`.
pub(crate) fn configured(
    backend: SqliteBackend,
    off_box: &OffBox,
    clock: Arc<dyn Clock>,
) -> Result<Shipping, String> {
    staging(
        backend,
        off_box.ship_dir.clone(),
        &off_box.url,
        (
            off_box.every_secs,
            off_box.snapshot_secs,
            off_box.max_age_secs,
        ),
        clock,
    )
}

/// The shipper for a destination: it stages in `dir` and uploads nothing, because lc-serve
/// starts no process; `ship::drain`, run by the scheduler's `lc.ship` task, uploads.
fn staging(
    backend: SqliteBackend,
    dir: PathBuf,
    url: &str,
    (every, snapshot_secs, max_age_secs): (u64, u64, u64),
    clock: Arc<dyn Clock>,
) -> Result<Shipping, String> {
    if !(1..=5).contains(&every) {
        return Err(format!(
            "SPIRA_LC_SHIP_SECS is {every}; it ships every 1 to 5 seconds"
        ));
    }
    Dest::parse(url)?;
    let cfg = ShipConfig {
        dir,
        max_mains: MAX_MAINS,
        snapshot_every_ms: snapshot_secs.saturating_mul(1_000),
        stage_every_ms: ship::stage_every_ms(every, max_age_secs),
    };
    let mut shipper = Shipper::open_staging(backend, cfg, clock.clone())?;
    let stale_after_ms = max_age_secs.max(every * 2).saturating_mul(1_000);
    Ok(Shipping {
        published: Arc::new(Published::new(
            Waiting::of(&mut shipper),
            clock,
            stale_after_ms,
        )),
        snapshotter: shipper.snapshotter(),
        shipper,
        every: Duration::from_secs(every),
        bound_s: cycle_s(max_age_secs, every),
        refused_bound_s: max_age_secs,
        snapshot_bound_s: snapshot_secs,
    })
}

/// `ship-status`'s answer: the head, and with a shipper (`waiting` is `Some`) its oldest
/// unshipped revision and when it started waiting.
pub fn status_json(head: u64, waiting: Option<Option<(u64, u64)>>) -> serde_json::Value {
    let mut said = serde_json::json!({ "head": head });
    if let Some(waiting) = waiting {
        said["oldest_unshipped"] =
            serde_json::json!(waiting
                .map(|(rev, since_ms)| serde_json::json!({ "rev": rev, "since_ms": since_ms })));
    }
    said
}

/// Whether the last drain of runs was refused. `lc.ship` records each drain in
/// `<ship dir>/last-drain.json`; none yet is none refused.
fn upload_refused(dir: &Path) -> Result<bool, String> {
    let path = dir.join(LAST_DRAIN);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let drain: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(drain["kind"] == REVLOG && drain["error"].is_string())
}

/// When the oldest snapshot still staged was written, in epoch seconds; 0 with none staged.
fn oldest_snapshot_s(dir: &Path) -> Result<f64, String> {
    let staged = dir.join("queue").join(SNAPSHOT);
    let oldest = ship::names(&runtime::ports::RealFs, &staged)?
        .iter()
        .filter_map(|n| std::fs::metadata(staged.join(n)).ok()?.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .min();
    Ok(oldest.map_or(0.0, |d| d.as_secs_f64()))
}

/// One shipper tick as lc-serve runs it. It pushes when the oldest unshipped revision began
/// waiting (0: none) and the bound on that wait, both or, unable to say, neither; then whether
/// the last upload was refused and when the oldest staged snapshot was written, with their bounds.
pub fn tick(s: &mut Shipping, metrics: &MetricsSink) {
    let oldest = match s.shipper.tick() {
        Ok(t) => {
            if let Some(f) = &t.failed {
                eprintln!("spira-lc serve: ship: {f}");
            }
            t.oldest_unshipped_ms
        }
        Err(e) => {
            eprintln!("spira-lc serve: ship: {e}");
            s.shipper.lag_ms().unwrap_or_else(|e| {
                eprintln!("spira-lc serve: ship: {e}");
                None
            })
        }
    };
    let published = s.published.publish(Waiting::of(&mut s.shipper));
    let gauge = |name, value| Point::Gauge { name, value };
    let mut points = vec![gauge(GAUGE, oldest.unwrap_or(0) as f64 / 1_000.0)];
    if let Some(waiting) = published {
        let since_ms = waiting.map_or(0, |(_, since)| since);
        points.push(gauge(SINCE_GAUGE, since_ms as f64 / 1_000.0));
        points.push(gauge(BOUND_GAUGE, s.bound_s as f64));
    }
    match upload_refused(s.shipper.dir()) {
        Ok(refused) => {
            points.push(gauge(REFUSED_GAUGE, f64::from(u8::from(refused))));
            points.push(gauge(REFUSED_BOUND_GAUGE, s.refused_bound_s as f64));
        }
        Err(e) => eprintln!("spira-lc serve: ship: {e}"),
    }
    match oldest_snapshot_s(s.shipper.dir()) {
        Ok(since) => {
            points.push(gauge(SNAPSHOT_SINCE_GAUGE, since));
            points.push(gauge(SNAPSHOT_BOUND_GAUGE, s.snapshot_bound_s as f64));
        }
        Err(e) => eprintln!("spira-lc serve: ship: {e}"),
    }
    metrics.push(&points, &[]);
}

pub(crate) fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

const DOLT_SHIP_USAGE: &str =
    "usage: spira-lc admin-dolt-ship --url <s3://bucket/prefix/|file://dir> --db <name> --sync <dir> --state <dir> --stamp <UTC stamp> --head <commit>";
// batch-job: one table file's upload, bounded by its size, not a round trip
const TABLE_PUT_DEADLINE: Duration = Duration::from_secs(1_500);

/// `admin-dolt-ship`: uploads what `--sync` (a `DOLT_BACKUP('sync-url')` directory) holds that
/// the ledger in `--state` lacks, then its manifest. Exit 0 uploaded, 1 failed (the previous
/// manifest is still the newest off-box), 2 usage.
pub fn admin_dolt_ship(args: &[String]) -> (i32, String) {
    let get = |n| flag(args, n);
    let (Some(url), Some(db), Some(sync), Some(state), Some(stamp), Some(head)) = (
        get("--url"),
        get("--db"),
        get("--sync"),
        get("--state"),
        get("--stamp"),
        get("--head"),
    ) else {
        return (CANNOT_TELL, DOLT_SHIP_USAGE.into());
    };
    let run = || -> Result<dolt::Shipped, String> {
        let dest = Dest::parse(url)?;
        let creds = match dest {
            Dest::S3 { .. } => Some(S3Creds::from_env()?),
            Dest::File(_) => None,
        };
        let put = Uploader {
            dest,
            creds,
            deadline: TABLE_PUT_DEADLINE,
        };
        dolt::ship(&put, Path::new(sync), Path::new(state), db, stamp, head)
    };
    let (start, began, before) = (
        std::time::SystemTime::now(),
        std::time::Instant::now(),
        spira_otel::cgroup::Mark::own(),
    );
    let (code, line) = match run() {
        Ok(s) => (
            0,
            format!(
                "admin-dolt-ship: {db}: {} table file(s) and manifest {}, {} bytes",
                s.uploaded.len(),
                s.key,
                s.bytes
            ),
        ),
        Err(e) => (1, format!("admin-dolt-ship: {db}: {e}")),
    };
    let cost = before
        .zip(spira_otel::cgroup::Mark::own())
        .map(|(b, a)| a.cost_since(&b));
    if let Some(op) = ship_op(db, start, began.elapsed(), code, cost) {
        spira_otel::ops::emit(
            &spira_config::process::collector_endpoint(),
            "spira-lc",
            &op,
        );
    }
    (code, line)
}

fn ship_op(
    db: &str,
    start: std::time::SystemTime,
    duration: Duration,
    exit: i32,
    cost: Option<spira_otel::ops::Cost>,
) -> Option<spira_otel::ops::Op> {
    let result = match exit {
        0 => "ok",
        1 => "failed",
        _ => return None,
    };
    Some(spira_otel::ops::Op {
        operation: "store-backup".into(),
        phase: None,
        subject: db.into(),
        repo: None,
        start,
        duration,
        result: result.into(),
        cost,
        tests: None,
        place: None,
    })
}

/// `admin-ship-drain`: uploads what lc-serve has staged, runs before snapshots. The scheduler's
/// `lc.ship` does this while it turns; a halt holds it, so a halted installation's last changes
/// leave the machine through here. Exit 0 with nothing left staged, 1 when an upload failed, 2 with
/// no destination or credentials.
pub fn admin_ship_drain(backup_url: &str, dir: &Path) -> (i32, String) {
    if backup_url.is_empty() {
        return (
            CANNOT_TELL,
            "admin-ship-drain: SPIRA_LC_BACKUP_URL is empty: there is nowhere to ship to".into(),
        );
    }
    let put = match uploader(backup_url) {
        Ok(u) => u,
        Err(e) => return (CANNOT_TELL, format!("admin-ship-drain: {e}")),
    };
    match ship::drain(&runtime::ports::RealFs, dir, &put) {
        Err(e) => (1, format!("admin-ship-drain: {e}")),
        Ok(d) => {
            let went = format!("admin-ship-drain: {} object(s) uploaded", d.uploaded.len());
            match d.failed {
                Some(e) => (1, format!("{went}, then: {e}")),
                None => (0, went),
            }
        }
    }
}

/// The destination and, for a bucket, the credentials the environment holds.
fn uploader(backup_url: &str) -> Result<Uploader, String> {
    let dest = Dest::parse(backup_url)?;
    let creds = match dest {
        Dest::S3 { .. } => Some(S3Creds::from_env()?),
        Dest::File(_) => None,
    };
    Ok(Uploader {
        dest,
        creds,
        deadline: ARCHIVE_PUT_DEADLINE,
    })
}

const ARCHIVE_PUT_USAGE: &str = "usage: spira-lc admin-archive-put --file <path> --key <name>";
// batch-job: one archive's upload, bounded by its size (up to one PUT's limit), not a round trip
const ARCHIVE_PUT_DEADLINE: Duration = Duration::from_secs(3_600);

/// A key is one plain file name: the archive is flat, and a name cannot reach outside it.
fn archive_key_ok(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('.')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// `admin-archive-put --file <path> --key <name>`: uploads the file once, put-only, to
/// `<backup_url>/archive/<name>`. Exit 0 uploaded, 1 failed, 3 refused (the key is already
/// stored, the key is not a plain name, or the file is over one PUT's limit), 2 usage or no
/// destination.
pub fn admin_archive_put(args: &[String], backup_url: &str) -> (i32, String) {
    let (Some(file), Some(key)) = (flag(args, "--file"), flag(args, "--key")) else {
        return (CANNOT_TELL, ARCHIVE_PUT_USAGE.into());
    };
    if backup_url.is_empty() {
        return (
            CANNOT_TELL,
            "admin-archive-put: SPIRA_LC_BACKUP_URL is empty: there is nowhere to archive to"
                .into(),
        );
    }
    if !archive_key_ok(key) {
        return (REFUSED, format!("admin-archive-put: refused: --key {key:?} is not a plain file name ([A-Za-z0-9._-], not starting with a dot)"));
    }
    let len = match std::fs::metadata(file) {
        Ok(m) => m.len(),
        Err(e) => return (1, format!("admin-archive-put: {file}: {e}")),
    };
    if len > MAX_PUT_BYTES {
        return (REFUSED, format!("admin-archive-put: refused: {file} is {len} bytes, over the single-PUT limit of {MAX_PUT_BYTES}; this verb has no multipart upload"));
    }
    let name = format!("archive/{key}");
    let up = match uploader(backup_url) {
        Ok(u) => u,
        Err(e) => return (CANNOT_TELL, format!("admin-archive-put: {e}")),
    };
    match up.put_new(Path::new(file), &name) {
        Ok(()) => (0, format!("admin-archive-put: {name}: {len} bytes")),
        Err(PutNew::Exists) => (REFUSED, format!("admin-archive-put: refused: {name} exists; an archive is put once and never overwritten")),
        Err(PutNew::Failed(e)) => (1, format!("admin-archive-put: {name}: {e}")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use runtime::ports::{VirtualClock, WallClock};
    use serde_json::json;
    use state_store::conformance as suite;
    use state_store::{Object, Request, Txn};
    use state_store_sqlite::durability::put::Put;
    use state_store_sqlite::durability::revlog::REVLOG;
    use state_store_sqlite::Options;
    use testkit::TempDir;

    pub(crate) const PUT_DEADLINE: Duration = Duration::from_secs(300);

    #[test_id(tfundoe)]
    #[test]
    fn a_dolt_ship_exit_of_zero_or_one_is_a_store_backup_op_and_a_usage_exit_is_none() {
        let at = std::time::UNIX_EPOCH;
        let op = |exit| ship_op("spira_x", at, Duration::from_secs(3), exit, None);
        let ok = op(0).expect("exit 0");
        assert_eq!(
            (
                ok.operation.as_str(),
                ok.subject.as_str(),
                ok.result.as_str()
            ),
            ("store-backup", "spira_x", "ok")
        );
        assert_eq!(op(1).expect("exit 1").result, "failed");
        assert!(op(2).is_none());
    }

    pub(crate) fn s(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }

    pub(crate) fn shipped(dir: &Path, clock: &VirtualClock) -> Shipper {
        let b = SqliteBackend::open(
            &dir.join("live.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let c = suite::open(b.clone(), clock);
        let put: Arc<dyn Put> = Arc::new(Uploader {
            dest: Dest::File(dir.join("off")),
            creds: None,
            deadline: PUT_DEADLINE,
        });
        let cfg = ShipConfig {
            dir: dir.join("lc-ship"),
            max_mains: 2,
            snapshot_every_ms: u64::MAX,
            stage_every_ms: 0,
        };
        let mut sh = Shipper::open(b, cfg, put, Arc::new(clock.clone())).unwrap();
        sh.snapshotter().step().unwrap();
        sh.tick().unwrap();
        for i in 0..6 {
            let t = Txn::new().put(&format!("lifecycle/sp-{i}"), Object::new(json!(i)));
            assert!(
                c.txn(&t, &Request::new(&format!("r{i}"), "t", "t.write"))
                    .unwrap()
                    .succeeded
            );
            sh.tick().unwrap();
        }
        sh
    }

    #[test_id(to7wmpp)]
    #[test]
    fn ship_status_says_since_when_the_oldest_unshipped_revision_has_waited_and_that_nothing_is_waiting(
    ) {
        let dir = TempDir::new("lc-ship-status");
        let clock = VirtualClock::new(1_000);
        let b = SqliteBackend::open(
            &dir.path().join("live.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let c = suite::open(b.clone(), &clock);
        let cfg = ShipConfig {
            dir: dir.path().join("lc-ship"),
            max_mains: 100,
            snapshot_every_ms: u64::MAX,
            stage_every_ms: 0,
        };
        let mut sh = Shipper::open_staging(b, cfg, Arc::new(clock.clone())).unwrap();
        let said =
            |sh: &mut Shipper| status_json(c.head().unwrap(), Some(sh.oldest_unshipped().unwrap()));
        assert_eq!(said(&mut sh)["oldest_unshipped"], json!(null));
        let start = c.head().unwrap();
        for (i, at) in [2_000u64, 9_000].into_iter().enumerate() {
            clock.advance_to(at);
            let t = Txn::new().put(&format!("lifecycle/sp-{i}"), Object::new(json!(i)));
            assert!(
                c.txn(&t, &Request::new(&format!("r{i}"), "t", "t.write"))
                    .unwrap()
                    .succeeded
            );
            sh.tick().unwrap();
        }
        assert_eq!(
            said(&mut sh)["oldest_unshipped"],
            json!({ "rev": start + 1, "since_ms": 2_000 }),
            "the wait counts from the first revision"
        );
        assert_eq!(
            status_json(7, None),
            json!({ "head": 7 }),
            "a process that ships nothing does not say nothing is waiting"
        );
    }

    fn waiting(shipped: u64, oldest: Option<(u64, u64)>) -> Result<Waiting, String> {
        Ok(Waiting { shipped, oldest })
    }

    fn published(clock: &VirtualClock, first: Result<Waiting, String>) -> Published {
        Published::new(first, Arc::new(clock.clone()), 60_000)
    }

    #[test_id(t2jr1yv)]
    #[test]
    fn a_publication_older_than_the_bound_is_an_error_and_not_nothing_waiting() {
        let clock = VirtualClock::new(1_000);
        let p = published(&clock, waiting(3, None));
        clock.advance(60_000);
        assert_eq!(p.oldest_at(3), Ok(None));
        clock.advance(1);
        let why = p.oldest_at(3).unwrap_err();
        assert!(
            why.contains("last published 60001 ms ago")
                && why.contains("tick is still running or stuck"),
            "{why}"
        );
        p.publish(waiting(3, None));
        assert_eq!(p.oldest_at(3), Ok(None));
    }

    #[test_id(tu9gnx0)]
    #[test]
    fn a_commit_no_tick_has_seen_waits_from_the_first_ask_and_a_later_tick_keeps_that_start() {
        let clock = VirtualClock::new(1_000);
        let p = published(&clock, waiting(3, None));
        clock.advance(500);
        assert_eq!(p.oldest_at(4), Ok(Some((4, 1_500))));
        p.publish(waiting(3, None));
        assert_eq!(
            p.oldest_at(4),
            Ok(Some((4, 1_500))),
            "a tick that read the head before the commit"
        );
        clock.advance(2_000);
        p.publish(waiting(3, Some((4, 3_500))));
        assert_eq!(p.oldest_at(5), Ok(Some((4, 1_500))));
    }

    #[test_id(t91v25z)]
    #[test]
    fn a_wait_that_has_shipped_is_dropped_and_the_next_commit_starts_its_own() {
        let clock = VirtualClock::new(1_000);
        let p = published(&clock, waiting(3, None));
        assert_eq!(p.oldest_at(4), Ok(Some((4, 1_000))));
        clock.advance(2_000);
        p.publish(waiting(4, None));
        assert_eq!(p.oldest_at(4), Ok(None));
        clock.advance(500);
        assert_eq!(p.oldest_at(5), Ok(Some((5, 3_500))));
    }

    #[test_id(t3u8rei)]
    #[test]
    fn a_tick_that_cannot_say_what_is_waiting_publishes_its_error() {
        let clock = VirtualClock::new(1_000);
        let p = published(&clock, waiting(3, Some((4, 900))));
        p.publish(Err("shipped: not a number".into()));
        assert_eq!(p.oldest_at(4), Err("shipped: not a number".into()));
    }

    #[test_id(t4y7f50)]
    #[test]
    fn a_read_of_the_publication_is_a_ship_published_phase_on_the_requests_span() {
        let clock = VirtualClock::new(1_000);
        let p = published(&clock, waiting(3, None));
        let recorder = Arc::new(state_store::phases::Recorder::default());
        let _tracking = state_store::phases::track_scoped(recorder.clone());
        assert_eq!(read_published(&p, 3), Ok(None));
        assert_eq!(
            recorder
                .snapshot()
                .phases
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>(),
            ["ship_published"]
        );
    }

    #[test_id(txbjuqn)]
    #[test]
    fn a_staging_shipper_uploads_nothing_and_the_drain_ships_what_it_queued() {
        let dir = TempDir::new("lc-ship-staging");
        let clock = VirtualClock::new(1_000);
        let b = SqliteBackend::open(
            &dir.path().join("live.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let c = suite::open(b.clone(), &clock);
        let cfg = ShipConfig {
            dir: dir.path().join("lc-ship"),
            max_mains: 100,
            snapshot_every_ms: u64::MAX,
            stage_every_ms: 0,
        };
        let mut sh = Shipper::open_staging(b, cfg, Arc::new(clock.clone())).unwrap();
        sh.snapshotter().step().unwrap();
        sh.tick().unwrap();
        let t = Txn::new().put("lifecycle/sp-1", Object::new(json!(1)));
        assert!(
            c.txn(&t, &Request::new("1", "t", "t.write"))
                .unwrap()
                .succeeded
        );
        let staged = sh.tick().unwrap();
        assert_eq!(
            (staged.uploaded.len(), staged.failed, staged.shipped_through),
            (0, None, 0)
        );
        assert!(
            !ship::names(
                &runtime::ports::RealFs,
                &sh.dir().join("queue").join(REVLOG)
            )
            .unwrap()
            .is_empty(),
            "the run waits in queue/"
        );

        assert_eq!(admin_ship_drain("", sh.dir()).0, CANNOT_TELL);
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        let (code, said) = admin_ship_drain(&format!("file://{}", blocked.display()), sh.dir());
        assert_eq!(code, 1, "{said}");
        let off = dir.path().join("off");
        let url = format!("file://{}", off.display());
        let (code, said) = admin_ship_drain(&url, sh.dir());
        assert_eq!(
            (code, said.as_str()),
            (0, "admin-ship-drain: 3 object(s) uploaded")
        );
        assert!(off.join("hourly-chain").join(REVLOG).is_dir());
        assert_eq!(
            sh.tick().unwrap().shipped_through,
            1,
            "the staging shipper reads what the drain recorded"
        );
    }

    #[test_id(tbd0vxr)]
    #[test]
    fn the_served_shippers_tick_leaves_a_queued_segment_for_the_scheduler() {
        let dir = TempDir::new("lc-ship-served");
        let clock = VirtualClock::new(1_000);
        let b = SqliteBackend::open(
            &dir.path().join("live.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let c = suite::open(b.clone(), &clock);
        let off = dir.path().join("off");
        let url = format!("file://{}", off.display());
        let mut s = staging(
            b,
            dir.path().join("lc-ship"),
            &url,
            (1, 3_600, 60),
            Arc::new(WallClock),
        )
        .unwrap();
        let metrics = MetricsSink::new(None, "spira-lc", Duration::from_millis(10));
        tick(&mut s, &metrics);
        let t = Txn::new().put("lifecycle/sp-1", Object::new(json!(1)));
        assert!(
            c.txn(&t, &Request::new("1", "t", "t.write"))
                .unwrap()
                .succeeded
        );
        s.published.publish(Err("replaced by the next tick".into()));
        tick(&mut s, &metrics);
        assert_eq!(
            s.published
                .oldest_at(c.head().unwrap())
                .unwrap()
                .map(|(rev, _)| rev),
            Some(1),
            "the tick publishes what it saw"
        );
        assert!(!ship::names(
            &runtime::ports::RealFs,
            &s.shipper.dir().join("queue").join(REVLOG)
        )
        .unwrap()
        .is_empty());
        assert!(!off.exists(), "lc-serve uploads nothing");
        assert_eq!(s.published.stale_after_ms, 60_000, "the freshness bound");
        let short = staging(
            SqliteBackend::open(&dir.path().join("y.db"), Options::default()).unwrap(),
            dir.path().join("s3"),
            &url,
            (5, 1, 7),
            Arc::new(WallClock),
        )
        .unwrap();
        assert_eq!(
            short.published.stale_after_ms, 10_000,
            "never less than two ticks"
        );
        assert!(
            matches!(staging(SqliteBackend::open(&dir.path().join("x.db"), Options::default()).unwrap(), dir.path().join("s2"), &url, (9, 1, 60), Arc::new(WallClock)), Err(e) if e.contains("1 to 5"))
        );
    }

    fn pushed(s: &mut Shipping) -> std::collections::BTreeMap<String, f64> {
        let ((), got) = spira_otel::metrics::fixture::capture(|sink| tick(s, sink));
        got.into_iter().map(|p| (p.name, p.value)).collect()
    }

    #[test_id(tq7v2md)]
    #[test]
    fn only_a_refused_run_upload_is_told_and_a_staged_snapshot_by_its_age() {
        let dir = TempDir::new("lc-ship-facts");
        let said = |text: &str| {
            std::fs::write(dir.path().join(LAST_DRAIN), text).unwrap();
            upload_refused(dir.path())
        };
        assert_eq!(upload_refused(dir.path()), Ok(false));
        assert_eq!(said(r#"{"kind":"revlog","error":"403"}"#), Ok(true));
        assert_eq!(said(r#"{"kind":"snapshot","error":"403"}"#), Ok(false));
        assert_eq!(said(r#"{"kind":"revlog","error":null}"#), Ok(false));
        assert!(said("torn").is_err());

        assert_eq!(oldest_snapshot_s(dir.path()), Ok(0.0));
        let staged = dir.path().join("queue").join(SNAPSHOT);
        std::fs::create_dir_all(&staged).unwrap();
        let file = std::fs::File::create(staged.join("snap-1")).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(700))
            .unwrap();
        assert_eq!(oldest_snapshot_s(dir.path()), Ok(700.0));
    }

    #[test_id(tni32sc)]
    #[test]
    fn a_tick_pushes_when_the_oldest_unshipped_revision_began_waiting_and_its_bound() {
        let dir = TempDir::new("lc-ship-since");
        let clock = VirtualClock::new(1_000);
        let b = SqliteBackend::open(
            &dir.path().join("live.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let c = suite::open(b.clone(), &clock);
        let off = dir.path().join("off");
        let mut s = staging(
            b,
            dir.path().join("lc-ship"),
            &format!("file://{}", off.display()),
            (2, 3_600, 60),
            Arc::new(clock.clone()),
        )
        .unwrap();
        let commit = |key: &str| {
            let t = Txn::new().put(&format!("lifecycle/{key}"), Object::new(json!(1)));
            assert!(
                c.txn(&t, &Request::new(key, "t", "t.write"))
                    .unwrap()
                    .succeeded
            );
        };
        let drain = |s: &Shipping| {
            let put = Uploader {
                dest: Dest::File(off.clone()),
                creds: None,
                deadline: PUT_DEADLINE,
            };
            let drained = ship::drain(&runtime::ports::RealFs, s.shipper.dir(), &put).unwrap();
            assert!(drained.failed.is_none(), "{drained:?}");
        };
        let said = |s: &Shipping| {
            let head = c.head().unwrap();
            status_json(head, Some(s.published.oldest_at(head).unwrap()))["oldest_unshipped"]
                ["since_ms"]
                .as_u64()
                .map(|ms| ms as f64 / 1_000.0)
        };

        s.snapshotter.step().unwrap();
        commit("sp-1");
        clock.advance_to(5_500);
        let first = pushed(&mut s);
        clock.advance_to(9_000);
        let second = pushed(&mut s);
        for got in [&first, &second] {
            assert_eq!(got.get("spira_lc_unshipped_since"), Some(&5.5), "{got:?}");
            assert_eq!(
                got.get("spira_lc_unshipped_bound_seconds"),
                Some(&319.0),
                "{got:?}"
            );
        }
        assert_eq!(said(&s), Some(5.5));

        drain(&s);
        clock.advance_to(11_000);
        let got = pushed(&mut s);
        assert_eq!(got.get("spira_lc_unshipped_since"), Some(&0.0), "{got:?}");

        commit("sp-2");
        clock.advance_to(12_000);
        assert_eq!(said(&s), Some(12.0), "ship-status sees it first");
        clock.advance_to(14_000);
        let got = pushed(&mut s);
        assert_eq!(got.get("spira_lc_unshipped_since"), Some(&12.0), "{got:?}");
        assert_eq!(said(&s), Some(12.0));

        std::fs::write(s.shipper.dir().join("shipped"), "garbage").unwrap();
        clock.advance_to(16_000);
        let got = pushed(&mut s);
        assert!(
            !got.contains_key(SINCE_GAUGE) && !got.contains_key(BOUND_GAUGE),
            "a tick that cannot say pushes neither the wait nor its bound: {got:?}"
        );
    }

    #[test_id(tg8ps54)]
    #[test]
    fn the_shipper_stages_in_the_configured_directory_and_falls_back_to_the_run_dir() {
        let run = Path::new("run-here");
        assert_eq!(
            ship_dir_at(Some("ssd/ship".into()), run),
            Path::new("ssd/ship")
        );
        assert_eq!(
            ship_dir_at(Some(String::new()), run),
            Path::new("run-here/lc-ship")
        );
        assert_eq!(ship_dir_at(None, run), Path::new("run-here/lc-ship"));
    }

    #[test_id(t6ifb45)]
    #[test]
    fn admin_archive_put_lands_the_file_byte_identical_and_refuses_a_second_put_of_the_key() {
        let dir = TempDir::new("lc-archive-put");
        let url = format!("file://{}", dir.path().join("off").display());
        let export = dir.path().join("export.jsonl");
        let body: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
        std::fs::write(&export, &body).unwrap();
        let file = export.display().to_string();

        let (rc, out) = admin_archive_put(
            &s(&["--file", &file, "--key", "lifecycle-export.jsonl"]),
            &url,
        );
        assert_eq!(rc, 0, "{out}");
        assert_eq!(
            std::fs::read(dir.path().join("off/archive/lifecycle-export.jsonl")).unwrap(),
            body
        );

        std::fs::write(&export, b"something else").unwrap();
        let (rc, out) = admin_archive_put(
            &s(&["--file", &file, "--key", "lifecycle-export.jsonl"]),
            &url,
        );
        assert_eq!(rc, REFUSED, "{out}");
        assert!(
            out.contains("archive/lifecycle-export.jsonl exists"),
            "{out}"
        );
        assert_eq!(
            std::fs::read(dir.path().join("off/archive/lifecycle-export.jsonl")).unwrap(),
            body,
            "never overwritten"
        );
    }

    #[test_id(tgwigmb)]
    #[test]
    fn admin_archive_put_refuses_by_name_what_one_put_cannot_carry() {
        let dir = TempDir::new("lc-archive-refuse");
        let url = format!("file://{}", dir.path().join("off").display());
        let big = dir.path().join("big");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_PUT_BYTES + 1)
            .unwrap();
        let (rc, out) = admin_archive_put(
            &s(&["--file", &big.display().to_string(), "--key", "big"]),
            &url,
        );
        assert_eq!(rc, REFUSED, "{out}");
        assert!(out.contains("over the single-PUT limit"), "{out}");
        assert!(!dir.path().join("off").exists());

        let small = dir.path().join("small");
        std::fs::write(&small, b"x").unwrap();
        let small = small.display().to_string();
        for key in ["../escape", "a/b", ".hidden", ""] {
            let (rc, out) = admin_archive_put(&s(&["--file", &small, "--key", key]), &url);
            assert_eq!(rc, REFUSED, "{key}: {out}");
        }
        let (rc, out) = admin_archive_put(&s(&["--file", &small, "--key", "k"]), "");
        assert_eq!(rc, CANNOT_TELL, "{out}");
        assert!(out.contains("SPIRA_LC_BACKUP_URL is empty"), "{out}");
        assert_eq!(
            admin_archive_put(&s(&["--file", &small]), &url).0,
            CANNOT_TELL
        );
    }
}

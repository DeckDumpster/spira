//! Two installations against a stand-in for S3 that honours `If-Match` and `If-None-Match`,
//! speaks `Date` and `Last-Modified` on its own clock, and can be made to fail.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use testkit::TempDir;

use super::s3::{http_date, S3};
use super::served::{described, is_change, lacking, release_wait, Gate};
use super::{Awake, Backup, Body, Facts, Lease, HOLD_FOR, OUTSIDE_RUNS, TAKE_AFTER};

/// Sunday 6 September 2026, noon.
const EPOCH: u64 = 1_788_696_000;
const DAY: &str = "Sun, 06 Sep 2026";

#[derive(Clone, Copy, PartialEq, Default)]
enum Mode {
    #[default]
    Up,
    Cut,
    BadKey,
    /// The next PUT is applied and its answer dropped.
    LoseApplied,
    /// The next PUT is dropped before it is applied.
    LoseUnapplied,
}

#[derive(Default)]
struct S3State {
    /// Body, version and when it was written.
    object: Option<(Vec<u8>, u64, u64)>,
    version: u64,
    mode: Mode,
    now: u64,
    puts: u64,
    gets: u64,
    /// Holds each of the next two GETs until both have arrived.
    meet: Option<Arc<Barrier>>,
}

#[derive(Clone)]
pub(crate) struct StandIn {
    state: Arc<Mutex<S3State>>,
    url: String,
}

fn stamp(at: u64) -> String {
    let s = at - EPOCH + 12 * 3600;
    format!(
        "{DAY} {:02}:{:02}:{:02} GMT",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

fn answer(mut to: TcpStream, status: u16, headers: &[(&str, String)], body: &[u8]) {
    let mut out = format!(
        "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let _ = to.write_all(out.as_bytes());
    let _ = to.write_all(body);
}

fn serve(state: &Mutex<S3State>, stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let method = first.split(' ').next().unwrap().to_string();
    let mut headers = std::collections::BTreeMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let Some((k, v)) = line.trim_end().split_once(':') else {
            break;
        };
        headers.insert(k.to_ascii_lowercase(), v.trim().to_string());
    }
    let len = headers
        .get("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();

    let meet = (method == "GET")
        .then(|| state.lock().unwrap().meet.clone())
        .flatten();
    let mut s = state.lock().unwrap();
    let date = ("Date", stamp(s.now));
    match s.mode {
        Mode::Cut => return,
        Mode::BadKey => return answer(stream, 403, &[date], b""),
        _ => {}
    }
    let held = |o: &(Vec<u8>, u64, u64)| {
        [
            ("ETag", format!("\"v{}\"", o.1)),
            ("Last-Modified", stamp(o.2)),
        ]
    };
    if method == "PUT" {
        s.puts += 1;
        if s.mode == Mode::LoseUnapplied {
            s.mode = Mode::Up;
            return;
        }
        let current = s.object.as_ref().map(|o| format!("\"v{}\"", o.1));
        match (headers.get("if-match"), headers.get("if-none-match")) {
            (Some(_), _) if current.is_none() => return answer(stream, 404, &[date], b""),
            (Some(want), _) if Some(want) != current.as_ref() => {
                return answer(stream, 412, &[date], b"")
            }
            (None, Some(_)) if current.is_some() => return answer(stream, 412, &[date], b""),
            (None, None) => return answer(stream, 400, &[date], b"unconditional"),
            _ => {}
        }
        s.version += 1;
        s.object = Some((body, s.version, s.now));
        if s.mode == Mode::LoseApplied {
            s.mode = Mode::Up;
            return;
        }
        let etag = ("ETag", format!("\"v{}\"", s.version));
        return answer(stream, 200, &[date, etag], b"");
    }
    if method == "GET" {
        s.gets += 1;
    }
    let Some(object) = s.object.clone() else {
        return answer(stream, 404, &[date], b"");
    };
    let [etag, modified] = held(&object);
    drop(s);
    if let Some(meet) = meet {
        meet.wait();
    }
    let body = if method == "GET" {
        object.0
    } else {
        Vec::new()
    };
    answer(stream, 200, &[date, etag, modified], &body);
}

impl StandIn {
    pub(crate) fn start() -> StandIn {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(S3State {
            now: EPOCH,
            ..S3State::default()
        }));
        let served = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let served = served.clone();
                std::thread::spawn(move || serve(&served, stream));
            }
        });
        StandIn { state, url }
    }

    /// A credential file pointing at this stand-in.
    pub(crate) fn key_file(&self, dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("lease.env");
        std::fs::write(
            &path,
            format!(
                "AWS_ACCESS_KEY_ID=k\nAWS_SECRET_ACCESS_KEY=s\nAWS_DEFAULT_REGION=r\nAWS_ENDPOINT_URL_S3={}\n",
                self.url
            ),
        )
        .unwrap();
        path
    }

    fn set(&self, mode: Mode) {
        self.state.lock().unwrap().mode = mode;
    }

    fn pass(&self, d: Duration) {
        self.state.lock().unwrap().now += d.as_secs();
    }

    pub(crate) fn plant(&self, body: &[u8]) {
        let mut s = self.state.lock().unwrap();
        s.version += 1;
        s.object = Some((body.to_vec(), s.version, s.now));
    }

    fn remove(&self) {
        self.state.lock().unwrap().object = None;
    }

    fn body(&self) -> Body {
        serde_json::from_slice(&self.state.lock().unwrap().object.as_ref().unwrap().0).unwrap()
    }

    pub(crate) fn puts(&self) -> u64 {
        self.state.lock().unwrap().puts
    }
}

#[derive(Clone, Default)]
struct Clock(Arc<AtomicU64>);

impl Awake for Clock {
    fn now(&self) -> Duration {
        Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Clone)]
struct Store {
    head: Arc<AtomicU64>,
    shipped: Arc<AtomicU64>,
}

impl Store {
    fn at(rev: u64) -> Store {
        Store {
            head: Arc::new(AtomicU64::new(rev)),
            shipped: Arc::new(AtomicU64::new(rev)),
        }
    }
}

impl Facts for Store {
    fn head(&self) -> Result<u64, String> {
        Ok(self.head.load(Ordering::SeqCst))
    }
    fn backup(&self) -> Result<Backup, String> {
        let shipped = self.shipped.load(Ordering::SeqCst);
        Ok(Backup {
            shipped_through: shipped,
            complete: shipped == self.head.load(Ordering::SeqCst),
        })
    }
}

struct Install {
    s3: StandIn,
    dir: TempDir,
    clock: Clock,
    store: Store,
    boot: String,
    lease: Arc<Lease>,
}

impl Install {
    fn new(s3: &StandIn, name: &str) -> Install {
        let dir = TempDir::new(name);
        let (clock, store) = (Clock::default(), Store::at(5));
        let lease = Self::open(s3, dir.path(), "boot-1", &clock, &store);
        Install {
            s3: s3.clone(),
            dir,
            clock,
            store,
            boot: "boot-1".into(),
            lease,
        }
    }

    fn open(
        s3: &StandIn,
        dir: &std::path::Path,
        boot: &str,
        clock: &Clock,
        store: &Store,
    ) -> Arc<Lease> {
        let key = s3.key_file(dir);
        let bucket = S3::new("s3://b/lease/active.json", key.to_str().unwrap()).unwrap();
        Arc::new(
            Lease::open(
                dir,
                boot.into(),
                Box::new(bucket),
                Arc::new(clock.clone()),
                Box::new(store.clone()),
            )
            .unwrap(),
        )
    }

    /// lc-serve again, on the same run directory.
    fn restart(&mut self) {
        self.lease = Self::open(
            &self.s3,
            self.dir.path(),
            &self.boot,
            &self.clock,
            &self.store,
        );
    }

    /// Time passes here and at S3.
    fn pass(&self, secs: u64) {
        self.clock.0.fetch_add(secs, Ordering::SeqCst);
        self.s3.pass(Duration::from_secs(secs));
    }
}

/// An S3 with one installation, `a`, and the lease it can only have by recreating it.
fn held() -> (StandIn, Install) {
    let s3 = StandIn::start();
    let a = Install::new(&s3, "lease-a");
    a.lease.acquire(true).unwrap();
    (s3, a)
}

#[test_id(tqr8kmf)]
#[test]
fn of_two_newcomers_one_wins() {
    let s3 = StandIn::start();
    s3.plant(br#"{"installation":"","nonce":"0","backed_up_to":0}"#);
    let (a, b) = (Install::new(&s3, "lease-a"), Install::new(&s3, "lease-b"));
    s3.state.lock().unwrap().meet = Some(Arc::new(Barrier::new(2)));
    let (won_a, won_b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| a.lease.acquire(false));
        let b = scope.spawn(|| b.lease.acquire(false));
        (a.join().unwrap(), b.join().unwrap())
    });
    s3.state.lock().unwrap().meet = None;
    assert_ne!(won_a.is_ok(), won_b.is_ok(), "{won_a:?} {won_b:?}");
    let (winner, loser) = if won_a.is_ok() { (&a, &b) } else { (&b, &a) };
    assert!(winner.lease.status().is_ok());
    assert!(loser.lease.status().is_err());
    assert_eq!(s3.body().installation, winner.lease.id);
}

#[test_id(t3xw0ha)]
#[test]
fn a_newcomer_waits_out_a_live_lease_and_takes_one_that_ran_out_at_once() {
    let (s3, a) = held();
    let b = Install::new(&s3, "lease-b");
    b.pass(TAKE_AFTER.as_secs() - 1);
    let said = b.lease.acquire(false).unwrap_err();
    assert!(said.contains("in 1 seconds"), "{said}");
    b.pass(1);
    b.lease.acquire(false).unwrap();
    assert_eq!(s3.body().installation, b.lease.id);
    a.lease.extend();
    let said = a.lease.check().unwrap_err();
    assert!(said.contains(&b.lease.id), "{said}");

    s3.pass(Duration::from_secs(5 * 3600));
    let c = Install::new(&s3, "lease-c");
    c.lease.acquire(false).unwrap();
}

#[test_id(tm5c1qe)]
#[test]
fn a_newcomer_takes_a_released_lease_at_once_unless_its_store_is_behind() {
    let (s3, a) = held();
    a.store.head.store(9, Ordering::SeqCst);
    let said = a.lease.release().unwrap_err();
    assert!(said.contains("not complete"), "{said}");
    a.store.shipped.store(9, Ordering::SeqCst);
    a.lease.release().unwrap();
    assert_eq!(
        (s3.body().installation.as_str(), s3.body().backed_up_to),
        ("", 9)
    );
    assert!(a.lease.status().is_err());
    a.lease.extend();
    assert_eq!(
        s3.body().installation,
        "",
        "a released holder extends nothing"
    );

    let b = Install::new(&s3, "lease-b");
    let said = b.lease.acquire(false).unwrap_err();
    assert!(said.contains("behind the 9"), "{said}");
    b.store.head.store(9, Ordering::SeqCst);
    b.lease.acquire(false).unwrap();
}

#[test_id(tb7n2dv)]
#[test]
fn an_extension_whose_answer_is_lost_leaves_the_holder_knowing_the_truth() {
    for (mode, left) in [
        (Mode::LoseApplied, HOLD_FOR.as_secs()),
        (Mode::LoseUnapplied, HOLD_FOR.as_secs() - 60),
    ] {
        let (s3, a) = held();
        a.pass(60);
        s3.set(mode);
        a.lease.extend();
        assert_eq!(a.lease.status().unwrap(), left);
        assert_eq!(a.lease.check().unwrap(), left);
        a.pass(60);
        a.lease.extend();
        assert_eq!(a.lease.status().unwrap(), HOLD_FOR.as_secs());
    }
}

#[test_id(ty4jf8s)]
#[test]
fn a_holder_that_slept_past_its_deadline_does_not_think_it_holds() {
    let (_s3, a) = held();
    a.pass(HOLD_FOR.as_secs());
    let said = a.lease.status().unwrap_err();
    assert!(said.contains("ran out"), "{said}");
    assert!(a.lease.check().is_err());
    a.lease.extend();
    assert!(a.lease.status().is_ok(), "nobody took it: it resumes");
}

#[test_id(tw0p6ru)]
#[test]
fn cut_from_s3_it_stops_at_eight_minutes_and_resumes() {
    let (s3, a) = held();
    s3.set(Mode::Cut);
    a.pass(HOLD_FOR.as_secs() - 1);
    a.lease.extend();
    assert_eq!(a.lease.status().unwrap(), 1);
    assert!(a.lease.check().unwrap_err().contains("did not answer"));
    a.pass(1);
    a.lease.extend();
    assert!(a.lease.status().unwrap_err().contains("did not answer"));
    s3.set(Mode::Up);
    a.lease.extend();
    assert!(a.lease.status().is_ok());
}

#[test_id(tc9e3lg)]
#[test]
fn a_bad_key_stops_the_holder_by_its_deadline_lets_nobody_take_it_and_names_both_causes() {
    let (s3, a) = held();
    let b = Install::new(&s3, "lease-b");
    s3.set(Mode::BadKey);
    a.pass(60);
    a.lease.extend();
    let said = a.lease.check().unwrap_err();
    assert!(
        said.contains("missing") && said.contains("credential is bad"),
        "{said}"
    );
    b.pass(TAKE_AFTER.as_secs());
    let said = b.lease.acquire(false).unwrap_err();
    assert!(
        said.contains("missing") && said.contains("credential is bad"),
        "{said}"
    );
    assert!(b.lease.acquire(true).is_err(), "force cannot write with it");
    a.pass(HOLD_FOR.as_secs());
    assert!(a.lease.status().unwrap_err().contains("403"));
}

#[test_id(tj2m7oz)]
#[test]
fn a_missing_or_damaged_lease_stops_everyone_and_only_force_recreates_it() {
    for damage in [false, true] {
        let (s3, a) = held();
        let b = Install::new(&s3, "lease-b");
        match damage {
            true => s3.plant(b"not json"),
            false => s3.remove(),
        }
        let puts = s3.puts();
        a.pass(60);
        a.lease.extend();
        let said = a.lease.status().unwrap_err();
        let word = if damage { "damaged" } else { "missing" };
        assert!(said.contains(word), "{said}");
        a.lease.extend();
        assert!(
            s3.puts() <= puts + 1,
            "a stopped holder writes no more: {damage}"
        );
        assert!(
            s3.state
                .lock()
                .unwrap()
                .object
                .as_ref()
                .map(|o| o.0.clone())
                == damage.then(|| b"not json".to_vec()),
            "no extension recreates it"
        );
        let said = b.lease.acquire(false).unwrap_err();
        assert!(said.contains("--force"), "{said}");
        b.lease.acquire(true).unwrap();
        assert_eq!(s3.body().installation, b.lease.id);
    }
}

#[test_id(th8s4bn)]
#[test]
fn a_restarted_holder_carries_on_and_a_rebooted_one_is_a_newcomer() {
    let (s3, mut a) = held();
    a.restart();
    assert!(
        a.lease.status().is_err(),
        "not before an extension succeeds"
    );
    a.lease.extend();
    assert!(a.lease.status().is_ok());

    a.boot = "boot-2".into();
    a.restart();
    let puts = s3.puts();
    a.lease.extend();
    assert_eq!(s3.puts(), puts);
    let said = a.lease.acquire(false).unwrap_err();
    assert!(said.contains("can be taken in"), "{said}");
    a.pass(TAKE_AFTER.as_secs());
    a.lease.acquire(false).unwrap();
}

#[test_id(tq1v5yk)]
#[test]
fn the_body_is_fetched_only_when_the_etag_changes() {
    let (s3, a) = held();
    let gets = s3.state.lock().unwrap().gets;
    a.lease.check().unwrap();
    a.lease.check().unwrap();
    assert_eq!(s3.state.lock().unwrap().gets, gets);
}

fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[test_id(tn6a9wc)]
#[test]
fn a_change_to_work_is_told_apart_from_reads_and_a_standbys_own_bookkeeping() {
    for change in [
        &["event", "bead", "sp-a", "--kind", "{\"Claim\":{}}"][..],
        &["submit-apply", "sp-a"],
        &["cut", "batch-1"],
        &["land", "batch-1"],
        &["create-bead", "sp-a"],
        &["content", "note", "sp-a", "text", "--writer", "w"],
        &["work", "sp-a", "submit"],
        &["reconcile-asks", "--apply"],
        &["a-verb-added-later"],
        // `dwarf direct` begins with these: refused, so nothing is slain or started.
        &["takeover", "sp-a", "me", "owner"],
        &["holder-dead", "sp-a"],
        &["hold", "sp-a", "wait", "snooze-until:1"],
    ] {
        assert!(is_change(&argv(change)), "{change:?}");
    }
    for not in [
        &["show", "sp-a"][..],
        &["list", "--live"],
        &["content", "show", "sp-a"],
        &["journal", "turn"],
        &["rc", "set", "k"],
        &["incidents", "raise", "{}"],
        &["work", "sp-a", "show"],
        &["reconcile-asks"],
        &["lease", "acquire"],
        &["admin-store-gc"],
        &[
            "hold",
            "sp-a",
            "wait",
            &spira_store::lc_state::checkpoint_reason(9),
            "dwarf",
        ],
    ] {
        assert!(!is_change(&argv(not)), "{not:?}");
    }
    assert_eq!(
        described(&argv(&["content", "note", "sp-a", "a secret body"])),
        "content note sp-a"
    );
    assert_eq!(
        described(&argv(&["event", "bead", "sp-a", "--kind", "Claim"])),
        "event bead sp-a --kind Claim"
    );
}

/// A gate over `install`'s lease, counting the restores and answering `restored` claims each.
fn gate(install: &Install, restored: usize) -> (Gate, Arc<AtomicU64>) {
    let restores = Arc::new(AtomicU64::new(0));
    let counted = restores.clone();
    let gate = Gate::new(
        install.lease.clone(),
        Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(restored)
        }),
    );
    gate.extend();
    (gate, restores)
}

#[test_id(tg4w1cx)]
#[test]
fn through_a_cut_no_two_installations_may_change_anything_and_the_claims_come_back_first() {
    let (s3, a) = held();
    let b = Install::new(&s3, "lease-b");
    let (gate, restores) = gate(&a, 1);
    let claim = argv(&["event", "bead", "sp-a", "--kind", "{\"Claim\":{}}"]);
    let reclaim = argv(&["event", "bead", "sp-a", "--kind", "HolderDead"]);
    assert_eq!(gate.refusal(&claim), None);
    assert_eq!(restores.load(Ordering::SeqCst), 1);
    a.lease.admit().unwrap();

    s3.set(Mode::Cut);
    assert!(a.lease.admit().unwrap_err().contains("did not answer"));
    assert_eq!(
        gate.refusal(&claim),
        None,
        "work goes on until the deadline"
    );
    a.pass(HOLD_FOR.as_secs());
    gate.extend();
    assert!(gate.refusal(&claim).unwrap().contains("ran out"));
    assert_eq!(gate.refusal(&argv(&["show", "sp-a"])), None);

    s3.set(Mode::Up);
    let said = b.lease.acquire(false).unwrap_err();
    assert!(said.contains("can be taken in 120 seconds"), "{said}");
    a.pass(15 * 60 - HOLD_FOR.as_secs());
    gate.extend();
    assert_eq!(gate.refusal(&claim), None, "the same holder resumes");
    assert_eq!(restores.load(Ordering::SeqCst), 2);
    assert!(gate.refusal(&reclaim).unwrap().contains("grace"));
    a.pass(120);
    gate.extend();
    assert_eq!(gate.refusal(&reclaim), None);

    s3.set(Mode::Cut);
    a.pass(TAKE_AFTER.as_secs());
    s3.set(Mode::Up);
    b.lease.acquire(false).unwrap();
    assert!(
        gate.refusal(&claim).is_some(),
        "the old holder claims nothing"
    );
    assert!(a.lease.admit().is_err(), "and pushes nothing");
}

#[test_id(tr2k8vd)]
#[test]
fn a_restart_of_a_holder_that_never_lapsed_restores_nothing() {
    let (_s3, mut a) = held();
    a.restart();
    let (gate, restores) = gate(&a, 1);
    gate.held().unwrap();
    assert_eq!(restores.load(Ordering::SeqCst), 0);

    a.pass(HOLD_FOR.as_secs());
    a.restart();
    let (gate, restores) = self::gate(&a, 1);
    gate.held().unwrap();
    assert_eq!(restores.load(Ordering::SeqCst), 1, "it had lapsed");
}

#[test_id(tq8d3nf)]
#[test]
fn a_release_waits_until_no_outside_change_can_still_be_running() {
    let (_s3, a) = held();
    a.lease.admit().unwrap();
    let said = a.lease.release().unwrap_err();
    let wait = release_wait(&format!("refused: {said}")).unwrap();
    assert_eq!(wait, OUTSIDE_RUNS.as_secs() + 1);
    assert!(a.lease.admit().unwrap_err().contains("being released"));
    a.pass(wait);
    a.lease.release().unwrap();
    assert!(a.lease.admit().is_err());
}

#[test_id(ta5r9mb)]
#[test]
fn the_alarm_is_for_a_running_installation_without_the_lease() {
    let said = |status, halted| {
        let sample = lacking(&status, halted, std::time::UNIX_EPOCH);
        (sample.value, sample.labels)
    };
    let lost = || Err("nobody holds it".to_string());
    let why = vec![("why".to_string(), "nobody holds it".to_string())];
    assert_eq!(said(lost(), false), (1.0, why));
    assert_eq!(said(lost(), true), (0.0, vec![]));
    assert_eq!(said(Ok(1), false), (0.0, vec![]));
}

#[test_id(tz4k2he)]
#[test]
fn s3s_dates_are_read() {
    assert_eq!(
        http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(784_111_777)
    );
    assert_eq!(http_date(&stamp(EPOCH)), Some(EPOCH));
    assert_eq!(http_date("yesterday"), None);
    assert!(S3::new("s3://bucket", "k").is_err());
    assert!(S3::new("s3://bucket/lease/active.json", "").is_err());
}

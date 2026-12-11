//! Bulk reads of the lifecycle store (`spira-lc list`). `None` is CANNOT TELL — the program
//! is missing, timed out or answered unparseably — kept apart from `Some(empty)`, a real zero.

use crate::io;
use crate::quoting::parse_iso8601;
use ports::state::{write_if_changed, Unchanged};
use serde_json::Value;
use spira_store::lc_call::LcError;
pub use spira_store::lc_state::{self, Row};
use std::collections::HashMap;

pub struct LcRow {
    pub id: String,
    pub state: String,
    pub reason: String,
    pub updated_at: Option<i64>,
}

fn epoch(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s
            .trim()
            .parse()
            .ok()
            .or_else(|| parse_iso8601(&s.replace(' ', "T"))),
        _ => None,
    }
}

pub fn parse_rows(raw: &str) -> Option<Vec<LcRow>> {
    let Value::Array(rows) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let text = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Some(
        rows.iter()
            .map(|r| LcRow {
                id: text(r, "bead_id"),
                state: text(r, "state"),
                reason: text(r, "reason"),
                updated_at: r.get("updated_at").and_then(epoch),
            })
            .collect(),
    )
}

const FAIL_LIMIT: u32 = 3;
const FAIL_WINDOW_SECS: i64 = 30;

/// Why a read has no answer: no store was running at the socket, or anything else.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gone {
    NotRunning,
    Failed,
}

/// Keeps the last good answer of a lifecycle read across probe processes. A failed read serves
/// it, marked stale with the time it was taken, until `FAIL_LIMIT` consecutive failures or `FAIL_WINDOW_SECS`
/// since the first one — only then is it CANNOT TELL. A store that is not running is served
/// for as long as it stays so, and marked `.not-running` beside `.stale`.
fn last_good(
    dir: &std::path::Path,
    key: &str,
    now: i64,
    fetch: impl FnOnce() -> Result<String, Gone>,
) -> Option<String> {
    let _ = std::fs::create_dir_all(dir);
    let (good, fails, stale, gone) = (
        dir.join(format!("{key}.json")),
        dir.join(format!("{key}.fails")),
        dir.join(format!("{key}.stale")),
        dir.join(format!("{key}.not-running")),
    );
    let why = match fetch() {
        Ok(raw) => {
            let _ = write_if_changed(&good, &raw, Unchanged::Touch);
            let _ = std::fs::remove_file(&fails);
            let _ = std::fs::remove_file(&stale);
            let _ = std::fs::remove_file(&gone);
            return Some(raw);
        }
        Err(why) => why,
    };
    let (n, since) = std::fs::read_to_string(&fails)
        .ok()
        .and_then(|t| {
            let (n, since) = t.trim().split_once(' ')?;
            Some((n.parse::<u32>().ok()?, since.parse::<i64>().ok()?))
        })
        .unwrap_or((0, now));
    let (n, since) = (n + 1, since);
    let _ = write_if_changed(&fails, format!("{n} {since}"), Unchanged::Touch);
    let within_limit =
        why == Gone::NotRunning || (n < FAIL_LIMIT && now - since < FAIL_WINDOW_SECS);
    let raw = std::fs::read_to_string(&good).ok().filter(|_| within_limit);
    if raw.is_some() && why == Gone::NotRunning {
        let _ = write_if_changed(&gone, "1", Unchanged::Touch);
    } else {
        let _ = std::fs::remove_file(&gone);
    }
    let raw = raw?;
    let taken = std::fs::metadata(&good)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(now, |d| d.as_secs() as i64);
    let _ = write_if_changed(&stale, taken.to_string(), Unchanged::Leave);
    Some(raw)
}

fn cache_dir() -> std::path::PathBuf {
    cache_dir_in(&io::run_dir())
}

/// The directory the lifecycle snapshots and their stale markers are kept in, under `run`.
pub(super) fn cache_dir_in(run: &std::path::Path) -> std::path::PathBuf {
    run.join("lc-snapshot")
}

/// How long a cached read no read has rewritten is kept, and counted.
pub(super) const READ_FORGOTTEN_SECS: i64 = 600;
const FUNNEL_STATES: &str = "SUBMITTED,CERTIFIED,REWORK,IN_DELIVERY";

/// Rows in `state` (one of the funnel states), filtered from the single shared funnel read.
pub fn list(state: Option<&str>) -> Option<Vec<LcRow>> {
    let rows = funnel_rows()?;
    Some(
        rows.into_iter()
            .filter(|r| state.is_none_or(|s| r.state == s))
            .collect(),
    )
}

pub fn funnel_raw() -> Option<String> {
    let why = std::cell::Cell::new(Gone::Failed);
    last_good(&cache_dir(), "list-funnel", io::now(), || {
        shared_live("list-funnel", || {
            list_live(FUNNEL_STATES).map_err(|g| why.set(g)).ok()
        })
        .ok_or(why.get())
    })
}

fn funnel_rows() -> Option<Vec<LcRow>> {
    parse_rows(&funnel_raw()?)
}

/// One lifecycle read per `SPIRA_PANE_READ_TTL` across every probe process; a watched process
/// shares nothing, its views being newer than any copy.
pub fn shared_live(key: &str, fetch: impl FnOnce() -> Option<String>) -> Option<String> {
    if store_view::watched() {
        return fetch();
    }
    let ttl = io::ttl_from_env("SPIRA_PANE_READ_TTL", io::PANE_TTL_SECS);
    io::shared_read(&cache_dir().join("live"), key, ttl, io::now(), fetch)
}

pub(crate) fn gone_of(e: &LcError) -> Gone {
    if matches!(e, LcError::NotRunning(_)) {
        Gone::NotRunning
    } else {
        Gone::Failed
    }
}

fn list_live(states: &str) -> Result<String, Gone> {
    list_live_in(store_view::shared().as_deref(), states)
}

fn list_live_in(held: Option<&store_view::Projection>, states: &str) -> Result<String, Gone> {
    let names: Vec<&str> = states.split(',').collect();
    let raw = match held.and_then(|p| {
        p.rows(&store_view::RowQuery {
            states: &names,
            ..Default::default()
        })
    }) {
        Some(rows) => serde_json::Value::Array(rows.map_err(|e| gone_of(&e))?.value).to_string(),
        None => verb_read(&["list", "--state", states])?,
    };
    parse_rows(&raw).map(|_| raw).ok_or(Gone::Failed)
}

/// `spira-lc <args>` over the store's client (in-process on the socket), bounded at the
/// configured timeout; `None` when it failed.
pub fn verb(args: &[&str]) -> Option<String> {
    verb_read(args).ok()
}

/// [`verb`] with the failure's kind kept.
pub fn verb_read(args: &[&str]) -> Result<String, Gone> {
    verb_read_on(&crate::store::client().ok_or(Gone::Failed)?, args)
}

fn verb_read_on(client: &spira_store::lc_call::LcClient, args: &[&str]) -> Result<String, Gone> {
    crate::store::answer_kind(&store_view::through_views(client.clone()), args)
}

/// Ids per `list --ids` read: keeps each answer far under the 64 KiB a probe may draw.
pub const IDS_PER_READ: usize = 40;

pub fn id_chunks(ids: &[String]) -> Vec<String> {
    let mut sorted: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|i| !i.is_empty())
        .collect();
    sorted.sort_unstable();
    sorted.dedup();
    sorted.chunks(IDS_PER_READ).map(|c| c.join(",")).collect()
}

fn digest(s: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn forget_old_reads(prefix: &str) {
    if let Ok(run) = io::try_run_dir() {
        forget_old_reads_in(&cache_dir_in(&run), prefix);
    }
}

fn forget_old_reads_in(cache: &std::path::Path, prefix: &str) {
    for dir in [cache.to_path_buf(), cache.join("live")] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let old = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|a| a.as_secs() as i64 > READ_FORGOTTEN_SECS);
            if old && e.file_name().to_string_lossy().starts_with(prefix) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn read_rows(key: &str, args: &[&str]) -> Option<HashMap<String, Row>> {
    let held = if store_view::watched() {
        store_view::held_read(args)
    } else {
        store_view::held_list(args)
    };
    if let Some(held) = held {
        return lc_state::parse_rows(&held.ok()?).ok().map(lc_state::index);
    }
    let why = std::cell::Cell::new(Gone::Failed);
    let raw = last_good(&cache_dir(), key, io::now(), || {
        shared_live(key, || match verb_read(args) {
            Ok(r) => lc_state::parse_rows(&r).is_ok().then_some(r),
            Err(g) => {
                why.set(g);
                None
            }
        })
        .ok_or(why.get())
    })?;
    lc_state::parse_rows(&raw).ok().map(lc_state::index)
}

/// The lifecycle rows of `ids` only, keyed by bead id: a work bead's state, holder and holds
/// for the probes that used to read bd `status` (design §3.4: "people and the cockpit read state
/// from spira-lc"). A bead with no row is absent. `None` is CANNOT TELL.
pub fn state_index_of(ids: &[String]) -> Option<HashMap<String, Row>> {
    let mut all = HashMap::new();
    for csv in id_chunks(ids) {
        all.extend(read_rows(
            &format!("ids-{}", digest(&csv)),
            &["list", "--ids", &csv],
        )?);
    }
    forget_old_reads("ids-");
    Some(all)
}

/// Rows carrying hold `kind` that are not long terminal (`list --hold <kind> --live`).
pub fn held_rows(kind: &str) -> Option<HashMap<String, Row>> {
    read_rows(&format!("hold-{kind}"), &["list", "--hold", kind, "--live"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct Counting(
        Arc<Mutex<Vec<String>>>,
        Mutex<std::sync::mpsc::Receiver<()>>,
    );

    impl Transport for Counting {
        fn exchange(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
            _d: Duration,
        ) -> Result<Reply, String> {
            self.0.lock().unwrap().push(argv[0].clone());
            let out = match argv[0].as_str() {
                "rc" => r#"{"ok":{"items":[],"list_rev":4}}"#.to_string(),
                "list" => "[]".to_string(),
                "watch" => {
                    if argv.windows(2).any(|w| w[0] == "--wait-ms" && w[1] != "0") {
                        let _ = self.1.lock().unwrap().recv();
                    }
                    r#"{"progress_rev":5}"#.to_string()
                }
                _ => "no conditions".to_string(),
            };
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    /// The client, what it was asked, and the handle whose drop ends the watch it holds open.
    fn counting() -> (
        LcClient,
        Arc<Mutex<Vec<String>>>,
        std::sync::mpsc::Sender<()>,
    ) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (end, ended) = std::sync::mpsc::channel();
        (
            LcClient::over(
                Arc::new(Counting(Arc::clone(&seen), Mutex::new(ended))),
                true,
            ),
            seen,
            end,
        )
    }

    fn asked(seen: &Mutex<Vec<String>>, verb: &str) -> usize {
        seen.lock().unwrap().iter().filter(|v| *v == verb).count()
    }

    struct StopOnDrop<'a> {
        stop: &'a std::sync::atomic::AtomicBool,
        _end_watch: std::sync::mpsc::Sender<()>,
    }

    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn aged(path: &std::path::Path, secs_ago: i64) {
        let at = std::time::SystemTime::now() - Duration::from_secs(secs_ago as u64);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test_id(t3ly9f1)]
    #[test]
    fn forgotten_reads_of_a_prefix_are_swept_and_fresh_ones_and_other_prefixes_kept() {
        let dir = testkit::TempDir::new("lc-markers");
        std::fs::create_dir(dir.path().join("live")).unwrap();
        let old = [
            "ids-a.json",
            "ids-a.stale",
            "ids-a.fails",
            "live/ids-a.json",
        ];
        for f in old.iter().chain(&["ids-new.json", "hold-x.json"]) {
            std::fs::write(dir.path().join(f), "1").unwrap();
        }
        for f in old.iter().chain(&["hold-x.json"]) {
            aged(&dir.path().join(f), READ_FORGOTTEN_SECS + 1);
        }
        forget_old_reads_in(dir.path(), "ids-");
        for f in old {
            assert!(!dir.path().join(f).exists(), "{f} should be swept");
        }
        assert!(
            dir.path().join("ids-new.json").exists() && dir.path().join("hold-x.json").exists()
        );
    }

    #[test_id(t0qp6d0)]
    #[test]
    fn the_condition_list_is_asked_of_the_store_each_time_until_a_watch_holds_it_and_then_once() {
        let (fallback, fallback_seen, _) = counting();
        let (views, views_seen, end_watch) = counting();
        let own = Arc::new(store_view::Projection::new(
            views,
            Duration::from_secs(10),
            Arc::new(std::time::Instant::now),
        ));
        let p = store_view::install(Arc::clone(&own));
        assert!(
            Arc::ptr_eq(&p, &own),
            "another test in this binary installed the global store view first"
        );
        p.poll().unwrap();
        let args = ["condition", "list", "--owner", "heimdall"];
        verb_read_on(&fallback, &args).unwrap();
        verb_read_on(&fallback, &args).unwrap();
        assert_eq!(
            asked(&fallback_seen, "condition"),
            2,
            "with no watch each call asks the store"
        );

        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|sc| {
            // A panic below must still end `p.run`, or the scope never joins.
            let _stop = StopOnDrop {
                stop: &stop,
                _end_watch: end_watch,
            };
            sc.spawn(|| p.run(&stop, &mut |_| {}));
            // clock-safe: a cap on the wait for the watch to start
            while !p.watching() {
                // clock-safe: a poll interval under that cap
                std::thread::sleep(Duration::from_millis(2));
            }
            verb_read_on(&fallback, &args).unwrap();
            verb_read_on(&fallback, &args).unwrap();
            assert_eq!(
                asked(&views_seen, "condition"),
                1,
                "a watching view asks the store once"
            );
            assert_eq!(
                asked(&fallback_seen, "condition"),
                2,
                "and the fallback client no more"
            );
        });
    }

    /// Answers the load and one watch; from the second watch on, nothing is listening.
    #[derive(Default)]
    struct Stopping {
        watches: std::sync::atomic::AtomicUsize,
    }

    impl Transport for Stopping {
        fn exchange(&self, _: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            Err("exchange_kind only".into())
        }
        fn exchange_kind(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: Duration,
            _: Duration,
        ) -> Result<Reply, LcError> {
            use std::sync::atomic::Ordering::SeqCst;
            let ok = |out: &str| {
                Ok(Reply {
                    code: 0,
                    out: out.into(),
                    err: String::new(),
                    read_ended: false,
                })
            };
            let watches = if argv[0] == "watch" {
                self.watches.fetch_add(1, SeqCst) + 1
            } else {
                self.watches.load(SeqCst)
            };
            match argv[0].as_str() {
                _ if watches > 1 => Err(LcError::NotRunning("store not running".into())),
                "rc" => ok(r#"{"ok":{"items":[],"list_rev":4}}"#),
                "list" => ok(r#"[{"bead_id":"sp-a","state":"SUBMITTED"}]"#),
                "watch" => ok(r#"{"progress_rev":5}"#),
                other => panic!("unscripted {other}"),
            }
        }
    }

    #[test_id(tv7a2uj)]
    #[test]
    fn a_stale_held_funnel_whose_store_stopped_keeps_serving_its_rows_marked_not_running() {
        let t = testkit::TempDir::new("lc-held-not-running");
        let d = t.join("snap");
        let now = Arc::new(Mutex::new(std::time::Instant::now()));
        let clock = Arc::clone(&now);
        let views = LcClient::over(Arc::new(Stopping::default()), true);
        let p = store_view::Projection::new(
            views,
            Duration::from_secs(1),
            Arc::new(move || *clock.lock().unwrap()),
        );
        p.poll().unwrap();
        p.poll().unwrap();
        let read = |at| {
            last_good(&d, "list-funnel", at, || {
                list_live_in(Some(&p), FUNNEL_STATES)
            })
        };
        let first = read(0);
        assert!(
            first.as_deref().is_some_and(|r| r.contains("sp-a")),
            "{first:?}"
        );
        assert!(p.poll().is_err(), "the store stopped");
        *now.lock().unwrap() += Duration::from_secs(120);
        for at in [31, 63] {
            assert_eq!(read(at), first, "at {at}s");
            assert!(
                d.join("list-funnel.stale").exists() && d.join("list-funnel.not-running").exists(),
                "at {at}s"
            );
        }
    }

    #[test_id(tcqzon1)]
    #[test]
    fn ids_are_read_in_bounded_sorted_deduplicated_chunks() {
        let ids: Vec<String> = (0..IDS_PER_READ * 2 + 1)
            .rev()
            .map(|n| format!("sp-{n:04}"))
            .chain(["sp-0000".to_string(), String::new()])
            .collect();
        let chunks = id_chunks(&ids);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|c| c.split(',').count() <= IDS_PER_READ));
        assert!(chunks[0].starts_with("sp-0000,sp-0001"));
        assert_eq!(
            chunks.iter().map(|c| c.split(',').count()).sum::<usize>(),
            IDS_PER_READ * 2 + 1
        );
        assert!(id_chunks(&[]).is_empty());
    }

    #[test_id(t6ud686)]
    #[test]
    fn parses_rows_with_null_reason_and_string_or_numeric_time() {
        let r = parse_rows(r#"[{"bead_id":"a","state":"REWORK","reason":null,"updated_at":"2026-09-30 00:00:00"},{"bead_id":"b","state":"X","reason":"gate","updated_at":"5"}]"#).unwrap();
        assert_eq!(
            (r[0].reason.as_str(), r[0].updated_at),
            ("", Some(1790726400))
        );
        assert_eq!((r[1].reason.as_str(), r[1].updated_at), ("gate", Some(5)));
    }

    #[test_id(t2au5vs)]
    #[test]
    fn unparseable_or_non_array_is_cannot_tell() {
        assert!(parse_rows("cannot tell: x").is_none());
        assert!(parse_rows("{}").is_none());
        assert_eq!(parse_rows("[]").unwrap().len(), 0);
    }

    #[test_id(te1z7b9)]
    #[test]
    fn a_failed_read_serves_the_last_good_snapshot_then_gives_up() {
        let t = testkit::TempDir::new("lc-limit");
        let d = t.join("snap");
        assert_eq!(
            last_good(&d, "k", 100, || Ok("[1]".into())).as_deref(),
            Some("[1]")
        );
        assert_eq!(
            last_good(&d, "k", 101, || Err(Gone::Failed)).as_deref(),
            Some("[1]"),
            "first failure is stale, not cannot-tell"
        );
        assert_eq!(
            last_good(&d, "k", 102, || Err(Gone::Failed)).as_deref(),
            Some("[1]")
        );
        assert_eq!(
            last_good(&d, "k", 103, || Err(Gone::Failed)),
            None,
            "third consecutive failure shows"
        );
        assert_eq!(
            last_good(&d, "k", 104, || Ok("[2]".into())).as_deref(),
            Some("[2]")
        );
        assert_eq!(
            last_good(&d, "k", 105, || Err(Gone::Failed)).as_deref(),
            Some("[2]"),
            "a success resets the count"
        );
    }

    #[test_id(t7oo6ul)]
    #[test]
    fn an_unchanged_snapshot_is_not_rewritten_but_keeps_its_age() {
        let t = testkit::TempDir::new("lc-nowrite");
        let d = t.join("snap");
        last_good(&d, "k", 100, || Ok("[1]".into()));
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(d.join("k.json"))
            .unwrap()
            .set_modified(past)
            .unwrap();
        let before = ports::state::data_writes();
        last_good(&d, "k", 101, || Ok("[1]".into()));
        assert_eq!(
            ports::state::data_writes(),
            before,
            "same content writes no data"
        );
        assert!(
            std::fs::metadata(d.join("k.json"))
                .unwrap()
                .modified()
                .unwrap()
                > past,
            "mtime still marks the last good read"
        );
        last_good(&d, "k", 102, || Ok("[2]".into()));
        assert_eq!(
            ports::state::data_writes(),
            before + 1,
            "changed content is written"
        );
    }

    #[test_id(tzxdihw)]
    #[test]
    fn failures_older_than_the_window_show_even_below_the_count() {
        let t = testkit::TempDir::new("lc-window");
        let d = t.join("snap");
        last_good(&d, "k", 100, || Ok("[1]".into()));
        assert!(last_good(&d, "k", 101, || Err(Gone::Failed)).is_some());
        assert_eq!(last_good(&d, "k", 140, || Err(Gone::Failed)), None);
    }

    #[test_id(t6tunnz)]
    #[test]
    fn a_failure_with_nothing_remembered_is_cannot_tell_and_a_stale_serve_marks_when_its_copy_was_taken(
    ) {
        let t = testkit::TempDir::new("lc-age");
        let d = t.join("snap");
        assert_eq!(last_good(&d, "k", 100, || Err(Gone::Failed)), None);
        last_good(&d, "j", 100, || Ok("[]".into()));
        let taken = std::time::UNIX_EPOCH + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(d.join("j.json"))
            .unwrap()
            .set_modified(taken)
            .unwrap();
        last_good(&d, "j", 105, || Err(Gone::Failed));
        let marker = d.join("j.stale");
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "60");
        let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
        std::fs::File::options()
            .write(true)
            .open(&marker)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        last_good(&d, "j", 110, || Err(Gone::Failed));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "60");
        assert_eq!(
            std::fs::metadata(&marker).unwrap().modified().unwrap(),
            long_ago,
            "a second failed read rewrote the marker"
        );
        last_good(&d, "j", 111, || Ok("[]".into()));
        assert!(!d.join("j.stale").exists(), "a live read clears the marker");
    }

    #[test_id(ty34xmf)]
    #[test]
    fn a_store_that_is_not_running_keeps_serving_the_last_good_read_past_the_failure_window() {
        let t = testkit::TempDir::new("lc-not-running");
        let d = t.join("snap");
        assert_eq!(
            last_good(&d, "k", 0, || Ok("[1]".into())).as_deref(),
            Some("[1]")
        );
        for at in [0, 31, 63] {
            assert_eq!(
                last_good(&d, "k", at, || Err(Gone::NotRunning)).as_deref(),
                Some("[1]"),
                "at {at}s"
            );
            assert!(d.join("k.stale").exists() && d.join("k.not-running").exists());
        }
        assert_eq!(
            last_good(&d, "k", 64, || Ok("[2]".into())).as_deref(),
            Some("[2]")
        );
        assert!(
            !d.join("k.stale").exists() && !d.join("k.not-running").exists(),
            "a success clears the age and the marker"
        );
    }

    #[test_id(t625rcz)]
    #[test]
    fn a_fault_after_not_running_gives_up_on_the_usual_rule_and_drops_the_marker() {
        let t = testkit::TempDir::new("lc-not-running-then-fault");
        let d = t.join("snap");
        last_good(&d, "k", 0, || Ok("[1]".into()));
        last_good(&d, "k", 1, || Err(Gone::NotRunning));
        assert_eq!(last_good(&d, "k", 40, || Err(Gone::Failed)), None);
        assert!(!d.join("k.not-running").exists());
    }
}

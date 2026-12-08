//! `publish-section lifecycle`: spira-lc's own section. Goodput from typed loop events, the
//! CERTIFIED dwell, and `BelowFloor`, published through `section publish-status` when a status
//! field changed, and otherwise every `target_latency` as a keepalive.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lifecycle::bead::BeadState;
use serde_json::{json, Value};
use spira_desired_state::section::{
    section_key, Condition, ConditionStatus, Distance, Flow, Numeric, Section, SectionMeta,
    Unobservable, WarmingUp, Windowed, API_VERSION,
};
use spira_desired_state::sections::lifecycle::{
    Evidence, Goodput, Harm, Signal, Status, BELOW_FLOOR, NAME, OWNER, SECTION,
};
use spira_otel::metrics::Series;
use state_store::phases::{self, Phase};
use state_store::Backend;

use super::{cannot, publish, read_section, record_series, render, rfc3339, Answer, Call};
use crate::control::store::Store;
use crate::goodput::{self, LoopEvent, Measure, Scope, StopKind, Window, DAY_SECS};

pub const VERB: &str = "publish-section";
const HOUR_SECS: u64 = 3600;
const TARGET_LATENCY: &str = "5m";
const TARGET_LATENCY_SECS: u64 = 300;
const MAX_AGE: &str = "15m";
/// Below a minute, so a 60 s timer's jitter never skips every other tick.
const MIN_GAP_SECS: u64 = 50;
const DISTANCE_OPEN: f64 = 0.05;
const DISTANCE_CLOSE: f64 = 0.02;
const ALL: &str = "all";
const SHORT_INDEX: &str = "audit index short of the window";
const ROUND_ATTRIBUTION: &str = "round-attribution";

/// The loop events spira-lc does not hold itself.
pub trait Outside {
    /// Halts, releases and landing stops, whenever they happened.
    fn stops(&self) -> Result<Vec<LoopEvent>, String>;
    /// Attributed reds, ejects and over-cap passes stamped at or after `since`.
    fn rounds(&self, since: u64) -> Result<Vec<LoopEvent>, String>;
    /// Whether a release of the world is recorded. Without it a past halt is invisible, its
    /// time reads as running, and the trailing day drains to 0 after every release.
    fn records_releases(&self) -> bool;
    /// Each landed bead that reverts another, as `(reverting, reverted)`, from the typed
    /// `reverts` of its landing record.
    fn reverts(&self) -> Result<BTreeMap<String, String>, String> {
        Ok(BTreeMap::new())
    }
}

pub fn run<B: Backend>(
    store: &Store<B>,
    args: &[String],
    call: &Call,
    outside: &dyn Outside,
) -> (i32, String) {
    let answer = match args.get(1).map(String::as_str) {
        Some("lifecycle") => publish_lifecycle(store, call, outside),
        other => cannot(format!(
            "{other:?} is not a section spira-lc publishes: publish-section lifecycle"
        )),
    };
    if !matches!(&answer, Answer::Ok(v) if v["published"] == false) {
        crate::slow::hold_gauges(vec![record_series(VERB, NAME, &answer)]);
    }
    render(answer)
}

fn windowed(m: &Measure, window: &str) -> Windowed {
    match m {
        Measure::Value(v) => Windowed::Value(Numeric {
            value: *v,
            window: window.into(),
        }),
        Measure::Unobservable(why) => Windowed::Unobservable(Unobservable {
            unobservable: (*why).into(),
            window: window.into(),
        }),
        Measure::WarmingUp => Windowed::WarmingUp(WarmingUp::WarmingUp),
    }
}

/// Which windows the audit index reaches back across, and how far it does.
struct Cover {
    horizon: u64,
    hour: bool,
    day: bool,
}

impl Cover {
    fn windowed(&self, covered: bool, m: &Measure, window: &str) -> Windowed {
        if covered {
            return windowed(m, window);
        }
        let why = format!(
            "the audit index reaches back only to {}",
            rfc3339(self.horizon * 1000)
        );
        Windowed::Unobservable(Unobservable {
            unobservable: why,
            window: window.into(),
        })
    }
}

fn fields(hour: &goodput::Goodput, day: &goodput::Goodput, cover: &Cover) -> Goodput {
    Goodput {
        goodput_ratio_1h: Some(cover.windowed(cover.hour, &hour.ratio, "1h")),
        goodput_rate_1h: Some(cover.windowed(cover.hour, &hour.rate, "1h")),
        goodput_ratio_24h: Some(cover.windowed(cover.day, &day.ratio, "24h")),
        goodput_rate_24h: Some(cover.windowed(cover.day, &day.rate, "24h")),
        landed_1h: Some(cover.windowed(cover.hour, &hour.landed, "1h")),
        landed_24h: Some(cover.windowed(cover.day, &day.landed, "24h")),
    }
}

fn signal(s: goodput::Signal) -> Signal {
    match s {
        goodput::Signal::LandingStop => Signal::LandingStop,
        goodput::Signal::Revert => Signal::Revert,
        goodput::Signal::RedWithInnocents => Signal::RedWithInnocents,
        goodput::Signal::RepeatEject => Signal::RepeatEject,
        goodput::Signal::OverCap => Signal::OverCap,
    }
}

fn minutes(secs: u64) -> f64 {
    secs as f64 / 60.0
}

fn harm(h: &goodput::Harm, repo_of: &BTreeMap<String, String>) -> Harm {
    Harm {
        bead: h.bead.clone(),
        repo: repo_of.get(&h.bead).cloned(),
        cost_minutes: minutes(h.cost_secs),
        evidence: h
            .evidence
            .iter()
            .map(|e| Evidence {
                signal: signal(e.signal),
                at: rfc3339(e.at * 1000),
                minutes: minutes(e.secs),
                batch: e.batch.clone(),
            })
            .collect(),
    }
}

/// Each stay in CERTIFIED that ended, as `(left_at, secs)`, from one bead's applied history.
fn certified_stays(changes: &[crate::control::feed::Change]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut entered: Option<i64> = None;
    for a in changes.iter().map(|c| &c.audit).filter(|a| a.applied) {
        let certified = BeadState::Certified.as_str();
        if a.to_state == certified && a.from_state != certified {
            entered = Some(a.at);
        } else if a.from_state == certified && a.to_state != certified {
            if let Some(t) = entered.take() {
                out.push((a.at.max(0) as u64, (a.at - t).max(0) as u64));
            }
        }
    }
    out
}

/// The repos any windowed event names.
fn repos_in(
    events: &[LoopEvent],
    day: &Window,
    repo_of: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for e in events {
        let (repo, at) = match e {
            LoopEvent::Landed { repo, at, .. } | LoopEvent::OverCapPass { repo, at, .. } => {
                (Some(repo.clone()), *at)
            }
            LoopEvent::Stop {
                repo: Some(r), at, ..
            } => (Some(r.clone()), *at),
            LoopEvent::Stop { .. } => continue,
            LoopEvent::RedAttributed { bead, at, .. } | LoopEvent::Eject { bead, at, .. } => {
                (repo_of.get(bead).cloned(), *at)
            }
        };
        if let Some(r) = repo.filter(|r| !r.is_empty() && day.contains(at)) {
            out.insert(r);
        }
    }
    out
}

fn spec_value(s: Option<&Section>, name: &str) -> Option<f64> {
    s?.spec.get(name)?.value.as_f64()
}

fn below_floor(
    rate: &Measure,
    floor: Option<f64>,
    until: Option<u64>,
    releases: bool,
) -> (ConditionStatus, String) {
    match (rate, floor) {
        (_, None) => (
            ConditionStatus::Unknown,
            "no goodput_rate_floor in this section's spec".into(),
        ),
        _ if !releases => (
            ConditionStatus::Unknown,
            "no release of the world is recorded, so the trailing day cannot exclude a past halt"
                .into(),
        ),
        (Measure::Value(v), Some(f)) if *v < f => (
            ConditionStatus::True,
            format!("goodput rate {v:.1}/day over 24h of unhalted time is below the floor {f}"),
        ),
        (Measure::Value(v), Some(f)) => (
            ConditionStatus::False,
            format!("goodput rate {v:.1}/day over 24h of unhalted time meets the floor {f}"),
        ),
        (_, Some(_)) => (
            ConditionStatus::False,
            format!(
                "warming up after a release of the world, until {}",
                rfc3339(until.unwrap_or_default() * 1000)
            ),
        ),
    }
}

fn distance(
    rate: &Measure,
    floor: Option<f64>,
    dwell: &Measure,
    dwell_target: Option<f64>,
) -> Option<Distance> {
    let mut terms = Vec::new();
    if let (Measure::Value(_), Some(f)) = (rate, floor.filter(|f| *f > 0.0)) {
        terms.push(format!("max(0, 1 - goodput_rate_24h / {f})"));
    }
    if let (Measure::Value(_), Some(t)) = (dwell, dwell_target.filter(|t| *t > 0.0)) {
        terms.push(format!("max(0, certified_dwell_p95_secs / {t} - 1)"));
    }
    (!terms.is_empty()).then(|| Distance {
        expr: terms.join(" + "),
        open: DISTANCE_OPEN,
        close: DISTANCE_CLOSE,
    })
}

fn hold_metrics(
    held: &mut Vec<Series>,
    repo: &str,
    hour: &goodput::Goodput,
    day: &goodput::Goodput,
    cover: &Cover,
) {
    let at = std::time::SystemTime::now();
    for (window, g, covered) in [("1h", hour, cover.hour), ("24h", day, cover.day)] {
        if !covered {
            continue;
        }
        for (name, m) in [
            ("spira_goodput_ratio", &g.ratio),
            ("spira_goodput_rate", &g.rate),
            ("spira_goodput_landed", &g.landed),
        ] {
            if let Measure::Value(value) = m {
                let labels = vec![
                    ("repo".to_string(), repo.to_string()),
                    ("window".to_string(), window.to_string()),
                ];
                held.push(Series {
                    name: name.into(),
                    value: *value,
                    labels,
                    at,
                });
            }
        }
    }
}

fn lookback_of(day: &Window, now: u64) -> u64 {
    now.saturating_sub(day.start.saturating_sub(DAY_SECS))
}

/// How far back the audit index must reach for the section's rates: two days of running time,
/// plus the time the world was halted inside them.
pub fn lookback_s(outside: &dyn Outside, now: u64) -> Result<u64, String> {
    let events = outside.stops()?;
    Ok(lookback_of(&Window::new(&events, now, DAY_SECS), now))
}

fn publish_lifecycle<B: Backend>(store: &Store<B>, call: &Call, outside: &dyn Outside) -> Answer {
    let now = call.now_ms / 1000;
    let key = section_key(NAME, SECTION);
    let mut existing =
        match phases::time(Phase::SectionRead, || read_section(store.contract(), &key)) {
            Ok(e) => e,
            Err(a) => return a,
        };
    if let Some((s, item)) = &mut existing {
        call.heard.overlay(item, s);
    }
    let last = existing
        .as_ref()
        .and_then(|(s, _)| s.metadata.observed_at.as_deref())
        .and_then(spira_desired_state::section::parse_rfc3339);
    if let Some(at) = last.filter(|at| now < at + MIN_GAP_SECS) {
        return Answer::Ok(
            json!({ "published": false, "reason": format!("published {}s ago", now.saturating_sub(at)) }),
        );
    }

    let mut events = match outside.stops() {
        Ok(e) => e,
        Err(e) => return cannot(format!("the loop's stops: {e}")),
    };
    let day = Window::new(&events, now, DAY_SECS);
    let lookback = lookback_of(&day, now);
    let hour = Window::new(&events, now, HOUR_SECS);
    match outside.rounds(day.start.saturating_sub(DAY_SECS)) {
        Ok(r) => events.extend(r),
        Err(e) => return cannot(format!("the loop's rounds: {e}")),
    }
    let reverts = match outside.reverts() {
        Ok(r) => r,
        Err(e) => return cannot(format!("the loop's landings: {e}")),
    };
    let seen = match phases::time(Phase::LoopTransitions, || {
        store.loop_transitions(now as i64, lookback)
    }) {
        Ok(t) => t,
        Err(e) => return cannot(e),
    };
    let head = seen.rev;
    let certified = match phases::time(Phase::RecordsPage, || {
        store.records_page(
            head,
            Some(&[BeadState::Certified]),
            None,
            None,
            None,
            |_| true,
        )
    }) {
        Ok(r) => r,
        Err(e) => return cannot(e),
    };
    let mut repo_of = BTreeMap::new();
    let mut stays = seen.stays;
    for a in &seen.arrivals {
        repo_of.insert(a.bead.clone(), a.repo.clone());
        events.push(LoopEvent::Landed {
            bead: a.bead.clone(),
            repo: a.repo.clone(),
            at: a.at,
            reverts: reverts.get(&a.bead).cloned(),
            subject: String::new(),
        });
    }
    for r in &certified {
        let row = &r.value.row;
        if let Some(repo) = &r.value.repo {
            repo_of.insert(row.bead_id.clone(), repo.clone());
        }
        if let Some(at) = row.since {
            stays.push((now, now.saturating_sub(at.max(0) as u64)));
        }
    }
    let unnamed: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            LoopEvent::RedAttributed { bead, .. } | LoopEvent::Eject { bead, .. } => {
                Some(bead.clone())
            }
            _ => None,
        })
        .filter(|b| !repo_of.contains_key(b))
        .collect();
    if !unnamed.is_empty() {
        match phases::time(Phase::RecordsPage, || {
            store.records_page(head, None, Some(&unnamed), None, None, |_| true)
        }) {
            Ok(rs) => repo_of.extend(
                rs.into_iter()
                    .filter_map(|r| Some((r.value.row.bead_id, r.value.repo?))),
            ),
            Err(e) => return cannot(e),
        }
    }
    let cover = Cover {
        horizon: seen.horizon.max(0) as u64,
        hour: seen.horizon <= hour.start as i64,
        day: seen.complete,
    };

    let total = (
        goodput::goodput(&events, &hour, Scope::All, &repo_of),
        goodput::goodput(&events, &day, Scope::All, &repo_of),
    );
    let dwell = if cover.day {
        goodput::dwell_p95(&stays, &day)
    } else {
        Measure::Unobservable(SHORT_INDEX)
    };
    let mut status = Status {
        certified_dwell_p95_secs: Some(cover.windowed(cover.day, &dwell, "24h")),
        harmful: if cover.day {
            total.1.harmful.iter().map(|h| harm(h, &repo_of)).collect()
        } else {
            Vec::new()
        },
        warming_up_until: day
            .warming_until
            .max(hour.warming_until)
            .map(|u| rfc3339(u * 1000)),
        ..Status::default()
    };
    status.set_total(fields(&total.0, &total.1, &cover));
    let mut held = Vec::new();
    hold_metrics(&mut held, ALL, &total.0, &total.1, &cover);
    for repo in repos_in(&events, &day, &repo_of) {
        let scope = Scope::Repo(&repo);
        let g = (
            goodput::goodput(&events, &hour, scope, &repo_of),
            goodput::goodput(&events, &day, scope, &repo_of),
        );
        hold_metrics(&mut held, &repo, &g.0, &g.1, &cover);
        status.repos.insert(repo, fields(&g.0, &g.1, &cover));
    }

    crate::slow::hold_gauges(held);
    let prev = existing.as_ref().map(|(s, _)| s);
    let floor = spec_value(prev, "goodput_rate_floor");
    let releases = outside.records_releases();
    let (cond, reason) = if cover.day {
        below_floor(&total.1.rate, floor, day.warming_until, releases)
    } else {
        (
            ConditionStatus::Unknown,
            format!(
                "unobservable: the audit index reaches back only to {}",
                rfc3339(cover.horizon * 1000)
            ),
        )
    };
    let rate = if cover.day {
        total.1.rate.clone()
    } else {
        Measure::Unobservable(SHORT_INDEX)
    };
    let since = prev
        .and_then(|s| {
            s.status
                .conditions
                .iter()
                .find(|c| c.type_ == BELOW_FLOOR && c.status == cond)
        })
        .map_or_else(|| rfc3339(call.now_ms), |c| c.last_transition_time.clone());
    let fields = serde_json::to_value(&status)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut section = Section {
        api_version: API_VERSION.into(),
        kind: NAME.into(),
        metadata: SectionMeta {
            name: SECTION.into(),
            owner: OWNER.into(),
            observed_at: Some(rfc3339(call.now_ms)),
            target_latency: Some(TARGET_LATENCY.into()),
            max_age: Some(MAX_AGE.into()),
            ..SectionMeta::default()
        },
        spec: Default::default(),
        status: Default::default(),
        flow: Flow {
            consumes: Vec::new(),
            produces: Vec::new(),
        },
        distance: distance(
            &rate,
            floor.filter(|_| releases),
            &dwell,
            spec_value(prev, "certified_dwell_p95_secs"),
        ),
        actions: Vec::new(),
    };
    section.status.observed_generation = prev.and_then(|s| s.metadata.generation).unwrap_or(0);
    section.status.fields = fields;
    section.status.conditions = vec![Condition {
        type_: BELOW_FLOOR.into(),
        status: cond,
        reason,
        key: String::new(),
        runbook: String::new(),
        last_transition_time: since,
    }];

    let unchanged =
        prev.is_some_and(|p| p.status == section.status && p.distance == section.distance);
    if let Some(at) = last.filter(|at| unchanged && now < at + TARGET_LATENCY_SECS) {
        return Answer::Ok(
            json!({ "published": false, "reason": format!("unchanged since {}s ago", now - at) }),
        );
    }
    let rev = existing
        .as_ref()
        .map_or(0, |(_, i)| i.mod_rev.main)
        .to_string();
    let args: Vec<String> = ["--actor", OWNER, "--expect-rev", &rev]
        .map(String::from)
        .to_vec();
    phases::time(Phase::SectionPublish, || {
        publish(store.contract(), &args, call, section)
    })
}

/// What one family file held when it was last read: which file, how far, and its rows.
struct Cached {
    dev: u64,
    ino: u64,
    len: u64,
    rows: Arc<Vec<Value>>,
}

/// The production source: the run directory's own typed records. Each family file is parsed
/// once; a later read parses only the complete lines appended since.
pub struct RunDir {
    root: PathBuf,
    cache: Mutex<BTreeMap<String, Cached>>,
    parsed: AtomicU64,
}

impl RunDir {
    pub fn new(root: PathBuf) -> RunDir {
        RunDir {
            root,
            cache: Mutex::new(BTreeMap::new()),
            parsed: AtomicU64::new(0),
        }
    }

    /// Rows parsed from the family files since this value was made.
    pub fn parsed(&self) -> u64 {
        self.parsed.load(Ordering::Relaxed)
    }

    /// Shared, not copied: a publish reads every row of four families under its deadline.
    fn rows(&self, family: &str) -> Result<Arc<Vec<Value>>, String> {
        let _timed = phases::begin(Phase::RunRows);
        let _family = family_phase(family).map(phases::begin);
        if tsd::store::moved(family) {
            let src = tsd::query::Source {
                reader: None,
                root: &self.root,
            };
            return match src.rows(family, 0) {
                Ok(rows) => Ok(Arc::new(rows)),
                Err(f) if f.code == tsd::query::ERR_NO_FAMILY => Ok(Arc::default()),
                Err(f) => Err(f.message),
            };
        }
        let path = tsd::family_path(&self.root, family);
        let opened = phases::time(Phase::RunRowsOpen, || {
            std::fs::File::open(&path).and_then(|f| f.metadata().map(|m| (f, m)))
        });
        let (mut file, meta) = match opened {
            Ok(o) => o,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Arc::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let mut cache = phases::time(Phase::RunRowsLockWait, || {
            self.cache.lock().unwrap_or_else(|e| e.into_inner())
        });
        let hit = cache
            .get(family)
            .is_some_and(|c| (c.dev, c.ino) == (meta.dev(), meta.ino()) && c.len <= meta.len());
        if !hit {
            cache.insert(
                family.to_string(),
                Cached {
                    dev: meta.dev(),
                    ino: meta.ino(),
                    len: 0,
                    rows: Arc::default(),
                },
            );
        }
        let cached = cache.get_mut(family).expect("inserted above");
        let mut appended = Vec::new();
        phases::time(Phase::RunRowsRead, || {
            file.seek(SeekFrom::Start(cached.len))
                .and_then(|_| file.read_to_end(&mut appended))
        })
        .map_err(|e| format!("{}: {e}", path.display()))?;
        let _parse = phases::begin(Phase::RunRowsParse);
        let mut consumed = 0;
        for line in appended.split_inclusive(|b| *b == b'\n') {
            let row = serde_json::from_slice::<Value>(line.strip_suffix(b"\n").unwrap_or(line));
            if !line.ends_with(b"\n") && row.is_err() {
                break;
            }
            consumed += line.len();
            if let Some(row) = row
                .ok()
                .filter(|r| r.is_object() && tsd::query::ts_of(r).is_some())
            {
                self.parsed.fetch_add(1, Ordering::Relaxed);
                Arc::make_mut(&mut cached.rows).push(row);
            }
        }
        cached.len += consumed as u64;
        Ok(Arc::clone(&cached.rows))
    }
}

fn family_phase(family: &str) -> Option<Phase> {
    match family {
        tsd::land::FAMILY => Some(Phase::RunRowsLand),
        tsd::stop::FAMILY => Some(Phase::RunRowsLoopStop),
        tsd::pass::FAMILY => Some(Phase::RunRowsCertPass),
        ROUND_ATTRIBUTION => Some(Phase::RunRowsRoundAttribution),
        _ => None,
    }
}

fn mtime_secs(m: &std::fs::Metadata) -> Result<u64, String> {
    m.modified()
        .map_err(|e| e.to_string())?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| e.to_string())
}

/// The stops and releases the `loop-stop` rows record. A row outside the closed shape is no stop.
pub fn stop_events(rows: &[Value]) -> Vec<LoopEvent> {
    use tsd::stop::{Kind, StopRecord};
    rows.iter()
        .filter_map(|row| {
            let (rec, at) = (StopRecord::from_row(row).ok()?, tsd::query::ts_of(row)?);
            let kind = match rec.kind {
                Kind::Halt => StopKind::Halt,
                Kind::Release => StopKind::Release,
                Kind::Pause => StopKind::Pause,
            };
            Some(LoopEvent::Stop {
                kind,
                repo: rec.repo,
                bead: rec.bead,
                at,
                reason: rec.detail,
            })
        })
        .collect()
}

/// Each bead whose landing record carries `reverts`, mapped to the bead whose landing it
/// reverts: the record whose commit is the one named. A commit no landing names charges no one.
pub fn revert_map(rows: &[Value]) -> BTreeMap<String, String> {
    let lands: Vec<tsd::land::LandRecord> = rows
        .iter()
        .filter_map(|r| tsd::land::LandRecord::from_row(r).ok())
        .collect();
    let mut out = BTreeMap::new();
    for l in &lands {
        let Some(target) = &l.reverts else { continue };
        if let Some(hit) = lands
            .iter()
            .find(|o| o.bead != l.bead && tsd::land::same_commit(&o.commit, target))
        {
            out.insert(l.bead.clone(), hit.bead.clone());
        }
    }
    out
}

impl Outside for RunDir {
    fn stops(&self) -> Result<Vec<LoopEvent>, String> {
        let mut out = stop_events(&self.rows(tsd::stop::FAMILY)?);
        let stamp = self.root.join("world.halted");
        match std::fs::metadata(&stamp) {
            Ok(m)
                if !out.iter().any(|e| {
                    matches!(
                        e,
                        LoopEvent::Stop {
                            kind: StopKind::Halt,
                            ..
                        }
                    )
                }) =>
            {
                out.push(LoopEvent::Stop {
                    kind: StopKind::Halt,
                    repo: None,
                    bead: None,
                    at: mtime_secs(&m)?,
                    reason: String::new(),
                });
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", stamp.display())),
        }
        Ok(out)
    }

    fn records_releases(&self) -> bool {
        true
    }

    fn reverts(&self) -> Result<BTreeMap<String, String>, String> {
        Ok(revert_map(&self.rows(tsd::land::FAMILY)?))
    }

    fn rounds(&self, since: u64) -> Result<Vec<LoopEvent>, String> {
        let passes = self.rows(tsd::pass::FAMILY)?;
        let attributions = self.rows(ROUND_ATTRIBUTION)?;
        Ok(round_events(&passes, &attributions, since))
    }
}

/// Over-cap passes from `cert-pass`; each bead a `round-attribution` row names as owner, once
/// per round, as an eject numbered across every round that named it and a red that cost the
/// round's other members and its wall time.
pub fn round_events(passes: &[Value], attributions: &[Value], since: u64) -> Vec<LoopEvent> {
    let mut out = Vec::new();
    let mut rounds: BTreeMap<String, (Vec<String>, u64)> = BTreeMap::new();
    for row in passes {
        let (Ok(p), Some(at)) = (tsd::pass::PassRecord::from_row(row), tsd::query::ts_of(row))
        else {
            continue;
        };
        let wall = p.capacity_wait_s + p.boot_s + p.build_s + p.suites_s;
        if p.cause == tsd::pass::Cause::OverCap && at >= since {
            out.push(LoopEvent::OverCapPass {
                repo: p.repo.clone(),
                at,
                wall_secs: wall,
            });
        }
        rounds.insert(p.batch, (p.members, wall));
    }
    let mut named: Vec<(u64, String, Vec<String>)> = attributions
        .iter()
        .filter_map(|r| {
            let owners: Vec<String> = tsd::query::text(r, "owner")?
                .split(',')
                .filter(|o| !o.is_empty())
                .map(str::to_string)
                .collect();
            Some((
                tsd::query::ts_of(r)?,
                tsd::query::text(r, "round")?.to_string(),
                owners,
            ))
        })
        .filter(|(_, _, owners)| !owners.is_empty())
        .collect();
    named.sort();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut ejects: BTreeMap<String, u32> = BTreeMap::new();
    for (at, round, owners) in named {
        for bead in &owners {
            if !seen.insert((bead.clone(), round.clone())) {
                continue;
            }
            let n = ejects.entry(bead.clone()).or_default();
            *n += 1;
            if at < since {
                continue;
            }
            let (members, wall) = rounds.get(&round).cloned().unwrap_or_default();
            out.push(LoopEvent::Eject {
                bead: bead.clone(),
                batch: round.clone(),
                at,
                repeat_n: *n,
            });
            out.push(LoopEvent::RedAttributed {
                bead: bead.clone(),
                batch: round.clone(),
                innocent: members
                    .into_iter()
                    .filter(|m| !owners.contains(m))
                    .collect(),
                at,
                wall_secs: wall,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests;

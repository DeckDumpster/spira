//! The D-Bus listener: systemd's own PropertiesChanged signals on unit objects, folded into the
//! same `Record` the journal fold produces. A unit reaching `inactive`/`failed` is read back with
//! GetAll, so the record carries the manager's final Result, exit status and timestamps rather than
//! whatever the signal happened to include.

use crate::dbus::{Conn, Msg, Val, SIGNAL};
use crate::Record;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

/// The result of a run whose end was not observed: only its start is known.
pub const UNKNOWN: &str = "unknown";

pub const MANAGER: &str = "org.freedesktop.systemd1";
const UNIT_PATH: &str = "/org/freedesktop/systemd1/unit/";
const UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";
const SERVICE_IFACE: &str = "org.freedesktop.systemd1.Service";
const SCOPE_IFACE: &str = "org.freedesktop.systemd1.Scope";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

pub const MATCH_RULES: [&str; 2] = [
    "type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',path_namespace='/org/freedesktop/systemd1/unit'",
    "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.freedesktop.systemd1'",
];

/// The manager unloading a unit. Apart from [`MATCH_RULES`], which other listeners arm.
const GONE_RULE: &str = "type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.systemd1.Manager',member='UnitRemoved'";

/// Executions remembered as already recorded, so a daemon-reload re-announcing an idle unit
/// cannot record it again.
const DONE_CAP: usize = 8192;

/// `x_2eservice` -> `x.service`: the bus object-path escaping of a unit name.
pub fn unit_name(path: &str) -> Option<String> {
    let esc = path.strip_prefix(UNIT_PATH)?;
    let b = esc.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The unit name a metric label carries: transient `run-r<hex>` names collapse to one series.
pub(crate) fn metric_unit(unit: &str) -> String {
    let id = unit
        .strip_prefix("run-")
        .and_then(|r| r.split('.').next())
        .unwrap_or("");
    let hex = id.strip_prefix(['r', 'u', 'p']).unwrap_or(id);
    if hex.len() >= 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("run-*.{}", unit.rsplit('.').next().unwrap_or("service"));
    }
    unit.to_string()
}

#[derive(Debug, Clone, Default)]
struct Props {
    live: bool,
    active_state: Option<String>,
    invocation: Option<String>,
    started_us: Option<u64>,
    ended_us: Option<u64>,
    result: Option<String>,
    exit_code: Option<i64>,
    exit_status: Option<i64>,
    cpu_usec: Option<u64>,
    memory_peak: Option<u64>,
    io_read: Option<u64>,
    io_write: Option<u64>,
}

fn nonzero(v: &Val) -> Option<u64> {
    v.as_u64().filter(|u| *u != 0 && *u != u64::MAX)
}

impl Props {
    fn merge(&mut self, iface: &str, changed: &[(String, Val)]) {
        for (k, v) in changed {
            match (iface, k.as_str()) {
                (UNIT_IFACE, "ActiveState") => self.active_state = v.as_str().map(String::from),
                (UNIT_IFACE, "InvocationID") => {
                    if let Some(b) = v
                        .as_bytes()
                        .filter(|b| b.len() == 16 && b.iter().any(|x| *x != 0))
                    {
                        self.invocation = Some(b.iter().map(|x| format!("{x:02x}")).collect());
                    }
                }
                (UNIT_IFACE, "InactiveExitTimestamp") => {
                    self.started_us = nonzero(v).or(self.started_us)
                }
                (UNIT_IFACE, "InactiveEnterTimestamp") => {
                    self.ended_us = nonzero(v).or(self.ended_us)
                }
                (SERVICE_IFACE | SCOPE_IFACE, "Result") => {
                    self.result = v.as_str().map(String::from)
                }
                (SERVICE_IFACE, "ExecMainCode") => self.exit_code = v.as_i64(),
                (SERVICE_IFACE, "ExecMainStatus") => self.exit_status = v.as_i64(),
                (SERVICE_IFACE, "CPUUsageNSec") => self.cpu_usec = nonzero(v).map(|n| n / 1000),
                (SERVICE_IFACE, "MemoryPeak") => self.memory_peak = nonzero(v),
                (SERVICE_IFACE, "IOReadBytes") => self.io_read = nonzero(v),
                (SERVICE_IFACE, "IOWriteBytes") => self.io_write = nonzero(v),
                _ => {}
            }
        }
    }
}

fn exit_code_name(code: i64) -> Option<&'static str> {
    match code {
        1 => Some("exited"),
        2 => Some("killed"),
        3 => Some("dumped"),
        _ => None,
    }
}

pub enum Next {
    Nothing,
    /// A live state: read the unit's properties now, in case it is gone by the time it ends.
    Snapshot(String),
    /// A terminal state: read the final properties, then call `finish`.
    Close(String),
}

pub struct Tracker {
    since_us: u64,
    open: BTreeMap<String, Props>,
    done: BTreeSet<String>,
    done_order: VecDeque<String>,
    announced: BTreeSet<String>,
    started: Vec<Started>,
}

/// A run seen going: stored before it ends, so a watcher that is down when it ends can still
/// record it.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    pub invocation_id: String,
    pub unit: String,
    pub started_us: u64,
}

fn is_run(unit: &str) -> bool {
    unit.ends_with(".service") || unit.ends_with(".scope")
}

impl Tracker {
    /// `since_us`: executions that ended before this are history, not events.
    pub fn new(since_us: u64) -> Tracker {
        Tracker {
            since_us,
            open: BTreeMap::new(),
            done: BTreeSet::new(),
            done_order: VecDeque::new(),
            announced: BTreeSet::new(),
            started: Vec::new(),
        }
    }

    fn invocation(&self, path: &str) -> Option<String> {
        self.open.get(path)?.invocation.clone()
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    /// Queues the start marker of the live run at `path`, once per invocation, when its
    /// invocation and start time are known.
    pub fn announce(&mut self, path: &str) {
        let Some(unit) = unit_name(path) else { return };
        let Some(p) = self.open.get(path).filter(|p| p.live) else {
            return;
        };
        let (Some(invocation_id), Some(started_us)) = (p.invocation.clone(), p.started_us) else {
            return;
        };
        if self.announced.insert(invocation_id.clone()) {
            self.started.push(Started {
                invocation_id,
                unit,
                started_us,
            });
        }
    }

    /// Queues the marker of every live run again, so a run outlasting the resume window keeps
    /// a marker inside it.
    pub fn reannounce(&mut self) {
        let live: Vec<String> = self
            .open
            .iter()
            .filter(|(_, p)| p.live)
            .map(|(path, _)| path.clone())
            .collect();
        for path in live {
            if let Some(id) = self.open.get(&path).and_then(|p| p.invocation.clone()) {
                self.announced.remove(&id);
            }
            self.announce(&path);
        }
    }

    pub fn take_started(&mut self) -> Vec<Started> {
        std::mem::take(&mut self.started)
    }

    /// Invocations of the runs this tracker is waiting on.
    pub fn live_invocations(&self) -> BTreeSet<String> {
        self.open
            .values()
            .filter(|p| p.live)
            .filter_map(|p| p.invocation.clone())
            .collect()
    }

    /// A run found already going when the listener started: its later terminal signal records it.
    pub fn adopt(&mut self, path: &str) {
        if let Some(p) = self.open.get_mut(path) {
            p.live = true;
        }
    }

    /// Fold one interface's properties for the unit at `path`. `signal` marks a
    /// PropertiesChanged (which may start or end a run) as against a GetAll read-back.
    pub fn apply(
        &mut self,
        path: &str,
        iface: &str,
        changed: &[(String, Val)],
        signal: bool,
    ) -> Next {
        if !unit_name(path).is_some_and(|u| is_run(&u)) {
            return Next::Nothing;
        }
        let p = self.open.entry(path.to_string()).or_default();
        p.merge(iface, changed);
        if !signal {
            return Next::Nothing;
        }
        match changed
            .iter()
            .find(|(k, _)| k == "ActiveState")
            .and_then(|(_, v)| v.as_str())
        {
            Some("inactive" | "failed") if p.live => Next::Close(path.to_string()),
            Some("inactive" | "failed") | None => Next::Nothing,
            Some(_) => {
                p.live = true;
                Next::Snapshot(path.to_string())
            }
        }
    }

    /// The record for the run that just ended at `path`, if it is one not already recorded.
    pub fn finish(&mut self, path: &str, now_us: u64) -> Option<Record> {
        let unit = unit_name(path)?;
        let p = self.open.remove(path)?;
        let invocation = p.invocation?;
        if self.done.contains(&invocation) {
            return None;
        }
        let ended_us = p.ended_us.unwrap_or(now_us);
        if ended_us < self.since_us || p.started_us.is_none() {
            return None;
        }
        self.done.insert(invocation.clone());
        self.done_order.push_back(invocation.clone());
        while self.done_order.len() > DONE_CAP {
            if let Some(old) = self.done_order.pop_front() {
                self.done.remove(&old);
            }
        }
        let failed = p.active_state.as_deref() == Some("failed");
        Some(Record {
            invocation_id: invocation,
            unit,
            started_us: p.started_us,
            ended_us,
            result: p.result.unwrap_or_else(|| {
                if failed {
                    "failed".into()
                } else {
                    "success".into()
                }
            }),
            exit_code: p.exit_code.and_then(exit_code_name).map(String::from),
            exit_status: p.exit_status.filter(|_| p.exit_code.is_some_and(|c| c > 0)),
            cpu_usec: p.cpu_usec,
            memory_peak: p.memory_peak,
            io_read_bytes: p.io_read,
            io_write_bytes: p.io_write,
        })
    }
}

#[allow(clippy::type_complexity)]
fn properties_changed(m: &Msg) -> Option<(&str, String, Vec<(String, Val)>)> {
    if m.kind != SIGNAL || m.member.as_deref() != Some("PropertiesChanged") {
        return None;
    }
    let path = m.path.as_deref().filter(|p| p.starts_with(UNIT_PATH))?;
    Some((
        path,
        m.body.first()?.as_str()?.to_string(),
        m.body.get(1)?.dict(),
    ))
}

/// Read the unit's properties back. A unit already collected answers GetAll with a blank stub
/// (no invocation id), which would overwrite what the signals carried, so a read whose invocation
/// is blank or not the tracked one is dropped.
fn read_back(conn: &mut Conn, t: &mut Tracker, path: &str) {
    let get = |conn: &mut Conn, iface: &str| {
        conn.call(MANAGER, path, PROPS_IFACE, "GetAll", Some(iface))
            .ok()
            .and_then(|b| b.first().map(Val::dict))
    };
    let Some(unit) = get(conn, UNIT_IFACE) else {
        return;
    };
    let mut probe = Props::default();
    probe.merge(UNIT_IFACE, &unit);
    if probe.invocation.is_none()
        || t.invocation(path)
            .is_some_and(|known| Some(&known) != probe.invocation.as_ref())
    {
        return;
    }
    t.apply(path, UNIT_IFACE, &unit, false);
    for iface in [SERVICE_IFACE, SCOPE_IFACE] {
        if let Some(d) = get(conn, iface) {
            t.apply(path, iface, &d, false);
        }
    }
}

/// The latest `ended_at` among stored rows, in microseconds: where a restarted listener
/// resumes from.
pub(crate) fn last_ended_us(rows: &[serde_json::Value]) -> Option<u64> {
    rows.iter()
        .filter_map(|v| tsd::parse_ts(v.get("ended_at")?.as_str()?))
        .max()
        .map(|s| s.saturating_mul(1_000_000))
}

/// Records for runs stored as started that have no record and are not going now: the manager
/// dropped them while nobody listened, so only their start is known and the end is the moment
/// they were found gone.
pub(crate) fn orphans(
    marks: &[serde_json::Value],
    recorded: &BTreeSet<String>,
    live: &BTreeSet<String>,
    now_us: u64,
) -> Vec<Record> {
    let mut found = BTreeSet::new();
    marks
        .iter()
        .filter_map(|m| {
            let id = m.get("invocation_id")?.as_str()?;
            let unit = m.get("unit")?.as_str()?;
            let started_us =
                tsd::parse_ts(m.get("started_at")?.as_str()?)?.saturating_mul(1_000_000);
            (!recorded.contains(id) && !live.contains(id) && found.insert(id.to_string())).then(
                || Record {
                    invocation_id: id.into(),
                    unit: unit.into(),
                    started_us: Some(started_us),
                    ended_us: now_us.max(started_us),
                    result: UNKNOWN.into(),
                    exit_code: None,
                    exit_status: None,
                    cpu_usec: None,
                    memory_peak: None,
                    io_read_bytes: None,
                    io_write_bytes: None,
                },
            )
        })
        .collect()
}

/// Records for the runs that ended since the tracker's `since_us` while nobody was listening,
/// read from the manager's loaded units; runs still going are marked live, so their end is
/// recorded when it signals. Call after `arm`, so a run ending during the catch-up is
/// a signal rather than a gap; the caller's dedupe on invocation id absorbs any overlap.
pub(crate) fn catch_up(
    conn: &mut Conn,
    t: &mut Tracker,
    now_us: impl Fn() -> u64,
) -> Result<Vec<Record>, String> {
    let mut out = Vec::new();
    for unit in loaded_units(conn)? {
        if !is_run(&unit.name) {
            continue;
        }
        read_back(conn, t, &unit.path);
        if unit.ended {
            out.extend(t.finish(&unit.path, now_us()));
        } else {
            t.adopt(&unit.path);
            t.announce(&unit.path);
        }
    }
    Ok(out)
}

/// A unit the manager holds loaded.
pub(crate) struct Loaded {
    pub(crate) name: String,
    path: String,
    ended: bool,
}

pub(crate) fn loaded_units(conn: &mut Conn) -> Result<Vec<Loaded>, String> {
    let listed = conn.call(
        MANAGER,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "ListUnits",
        None,
    )?;
    let Some(Val::Arr(units)) = listed.first() else {
        return Err("ListUnits: unexpected reply".into());
    };
    Ok(units
        .iter()
        .filter_map(|u| {
            let Val::Struct(f) = u else { return None };
            Some(Loaded {
                name: f.first()?.as_str()?.into(),
                path: f.get(6)?.as_str()?.into(),
                ended: matches!(f.get(3).and_then(Val::as_str), Some("inactive" | "failed")),
            })
        })
        .collect())
}

fn subscribe(conn: &mut Conn) -> Result<(), String> {
    conn.call(
        MANAGER,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "Subscribe",
        None,
    )?;
    Ok(())
}

pub(crate) fn arm(conn: &mut Conn) -> Result<(), String> {
    for rule in MATCH_RULES.into_iter().chain([GONE_RULE]) {
        conn.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            Some(rule),
        )?;
    }
    subscribe(conn)
}

/// What one signal came to.
#[derive(Default)]
pub(crate) struct Stepped {
    /// The runs it completed.
    pub(crate) ended: Vec<Record>,
    /// The unit the manager unloaded.
    pub(crate) gone: Option<String>,
    /// The unit whose ActiveState the signal changed.
    pub(crate) active_changed: Option<String>,
}

/// Wait up to `timeout` for the next signal and fold it.
pub(crate) fn step(
    conn: &mut Conn,
    t: &mut Tracker,
    now_us: impl Fn() -> u64,
    timeout: Duration,
) -> Result<Stepped, String> {
    let Some(m) = conn.next_signal(timeout)? else {
        return Ok(Stepped::default());
    };
    if m.member.as_deref() == Some("NameOwnerChanged") {
        if m.body
            .get(2)
            .and_then(Val::as_str)
            .is_some_and(|new| !new.is_empty())
        {
            subscribe(conn)?;
        }
        return Ok(Stepped::default());
    }
    if m.member.as_deref() == Some("UnitRemoved") {
        return Ok(Stepped {
            gone: m.body.first().and_then(Val::as_str).map(String::from),
            ..Stepped::default()
        });
    }
    let Some((path, iface, changed)) = properties_changed(&m) else {
        return Ok(Stepped::default());
    };
    let active_changed = (iface == UNIT_IFACE && changed.iter().any(|(k, _)| k == "ActiveState"))
        .then(|| unit_name(path))
        .flatten();
    let mut out = Vec::new();
    match t.apply(path, &iface, &changed, true) {
        Next::Nothing => {}
        Next::Snapshot(p) => {
            read_back(conn, t, &p);
            t.announce(&p);
        }
        Next::Close(p) => {
            read_back(conn, t, &p);
            out.extend(t.finish(&p, now_us()));
        }
    }
    Ok(Stepped {
        ended: out,
        gone: None,
        active_changed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Val {
        Val::Var(Box::new(Val::S(v.into())))
    }
    fn u(v: u64) -> Val {
        Val::Var(Box::new(Val::U(v)))
    }
    fn inv(b: u8) -> Val {
        Val::Var(Box::new(Val::Arr(vec![Val::U(b as u64); 16])))
    }
    const P: &str = "/org/freedesktop/systemd1/unit/job_2dx_2eservice";

    #[test_id(t9ultmr)]
    #[test]
    fn a_unit_object_path_decodes_to_its_unit_name() {
        assert_eq!(unit_name(P).as_deref(), Some("job-x.service"));
        assert_eq!(unit_name("/org/freedesktop/systemd1/unit/bad_zz"), None);
        assert_eq!(unit_name("elsewhere"), None);
    }

    #[test_id(tysfxqj)]
    #[test]
    fn transient_run_units_share_one_metric_label() {
        assert_eq!(
            metric_unit("run-r1a2b3c4d5e6f7081.service"),
            "run-*.service"
        );
        assert_eq!(metric_unit("spira-loom.service"), "spira-loom.service");
        assert_eq!(
            metric_unit("run-of-the-mill.service"),
            "run-of-the-mill.service"
        );
    }

    fn close(t: &mut Tracker, state: &str, extra: Vec<(String, Val)>, now: u64) -> Option<Record> {
        t.apply(
            P,
            UNIT_IFACE,
            &[("ActiveState".into(), s("activating"))],
            true,
        );
        t.apply(
            P,
            UNIT_IFACE,
            &[
                ("InvocationID".into(), inv(7)),
                ("InactiveExitTimestamp".into(), u(1_000_000)),
            ],
            false,
        );
        let next = t.apply(P, UNIT_IFACE, &[("ActiveState".into(), s(state))], true);
        assert!(matches!(next, Next::Close(_)));
        t.apply(
            P,
            UNIT_IFACE,
            &[("InactiveEnterTimestamp".into(), u(4_000_000))],
            false,
        );
        t.apply(P, SERVICE_IFACE, &extra, false);
        t.finish(P, now)
    }

    #[test_id(t36c4nn)]
    #[test]
    fn a_successful_run_is_one_record_with_success_and_its_duration() {
        let mut t = Tracker::new(0);
        let r = close(
            &mut t,
            "inactive",
            vec![
                ("Result".into(), s("success")),
                ("ExecMainCode".into(), Val::I(1)),
                ("ExecMainStatus".into(), Val::I(0)),
            ],
            9,
        )
        .unwrap();
        assert_eq!(
            (
                r.unit.as_str(),
                r.result.as_str(),
                r.exit_code.as_deref(),
                r.exit_status
            ),
            ("job-x.service", "success", Some("exited"), Some(0))
        );
        assert_eq!(
            (r.started_us, r.ended_us, r.invocation_id.as_str()),
            (
                Some(1_000_000),
                4_000_000,
                "07070707070707070707070707070707"
            )
        );
        assert_eq!(t.open_count(), 0);
    }

    #[test_id(t0fr5ug)]
    #[test]
    fn a_nonzero_exit_and_a_timeout_carry_their_result_and_status() {
        let mut t = Tracker::new(0);
        let r = close(
            &mut t,
            "failed",
            vec![
                ("Result".into(), s("exit-code")),
                ("ExecMainCode".into(), Val::I(1)),
                ("ExecMainStatus".into(), Val::I(3)),
            ],
            9,
        )
        .unwrap();
        assert_eq!((r.result.as_str(), r.exit_status), ("exit-code", Some(3)));
        let mut t = Tracker::new(0);
        let r = close(
            &mut t,
            "failed",
            vec![
                ("Result".into(), s("timeout")),
                ("ExecMainCode".into(), Val::I(2)),
                ("ExecMainStatus".into(), Val::I(15)),
            ],
            9,
        )
        .unwrap();
        assert_eq!(
            (r.result.as_str(), r.exit_code.as_deref(), r.exit_status),
            ("timeout", Some("killed"), Some(15))
        );
    }

    #[test_id(twev453)]
    #[test]
    fn a_run_is_recorded_once_and_history_is_not_an_event() {
        let mut t = Tracker::new(0);
        assert!(close(&mut t, "inactive", vec![], 9).is_some());
        assert!(close(&mut t, "inactive", vec![], 9).is_none());
        let mut late = Tracker::new(5_000_000);
        assert!(close(&mut late, "inactive", vec![], 9).is_none());
    }

    #[test_id(tt5t0gp)]
    #[test]
    fn non_run_units_and_idle_signals_open_nothing() {
        let mut t = Tracker::new(0);
        assert!(matches!(
            t.apply(
                "/org/freedesktop/systemd1/unit/x_2etimer",
                UNIT_IFACE,
                &[("ActiveState".into(), s("inactive"))],
                true
            ),
            Next::Nothing
        ));
        assert!(matches!(
            t.apply(P, UNIT_IFACE, &[("Description".into(), s("d"))], true),
            Next::Nothing
        ));
        assert!(t.finish(P, 1).is_none());
        assert!(
            matches!(
                t.apply(
                    P,
                    UNIT_IFACE,
                    &[("ActiveState".into(), s("inactive"))],
                    true
                ),
                Next::Nothing
            ),
            "an inactive state seen before any live one is not a run's end"
        );
    }

    #[test_id(tdjnk4k)]
    #[test]
    fn the_resume_point_is_the_latest_recorded_end() {
        let rows = [
            serde_json::json!({"ended_at": "2026-10-17T10:00:05Z"}),
            serde_json::json!({"ended_at": "2026-10-17T10:00:01Z"}),
            serde_json::json!({"unit": "x"}),
        ];
        assert_eq!(
            last_ended_us(&rows),
            tsd::parse_ts("2026-10-17T10:00:05Z").map(|s| s * 1_000_000)
        );
        assert_eq!(last_ended_us(&[]), None);
    }
}

#[cfg(test)]
mod adopt_tests {
    use super::*;

    #[test_id(t18jyqw)]
    #[test]
    fn a_live_run_is_announced_once_and_again_only_on_reannounce() {
        let mut t = Tracker::new(0);
        let p = "/org/freedesktop/systemd1/unit/job_2dx_2eservice";
        let var = |v: Val| Val::Var(Box::new(v));
        t.apply(
            p,
            UNIT_IFACE,
            &[
                ("InvocationID".into(), var(Val::Arr(vec![Val::U(7); 16]))),
                ("InactiveExitTimestamp".into(), var(Val::U(5_000_000))),
            ],
            false,
        );
        t.adopt(p);
        t.announce(p);
        t.announce(p);
        assert_eq!(t.take_started().len(), 1);
        t.reannounce();
        let again = t.take_started();
        assert_eq!((again.len(), again[0].started_us), (1, 5_000_000));
        assert!(t.take_started().is_empty());
    }

    #[test_id(taehauf)]
    #[test]
    fn a_run_found_going_is_adopted_so_its_end_is_recorded() {
        let mut t = Tracker::new(0);
        let p = "/org/freedesktop/systemd1/unit/job_2dx_2eservice";
        t.apply(
            p,
            UNIT_IFACE,
            &[("Description".into(), Val::Var(Box::new(Val::S("d".into()))))],
            false,
        );
        assert!(
            matches!(
                t.apply(
                    p,
                    UNIT_IFACE,
                    &[(
                        "ActiveState".into(),
                        Val::Var(Box::new(Val::S("inactive".into())))
                    )],
                    true
                ),
                Next::Nothing
            ),
            "unseen live, an end is ignored"
        );
        t.adopt(p);
        assert!(matches!(
            t.apply(
                p,
                UNIT_IFACE,
                &[(
                    "ActiveState".into(),
                    Val::Var(Box::new(Val::S("inactive".into())))
                )],
                true
            ),
            Next::Close(_)
        ));
    }
}

#[cfg(test)]
mod adoption_tests {
    use super::*;
    use crate::dbus::encode_signal;
    use crate::fakebus::UNIT_IFACE;
    use crate::fakebus::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};

    #[test_id(twu25qy)]
    #[test]
    fn a_unit_listed_active_is_recorded_once_when_its_inactive_signal_follows() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut signals = b.try_clone().unwrap();
        let bus = Arc::new(Mutex::new(Bus {
            listed: Some("active"),
            props_ended: false,
            started_us: 1_000_000,
            ended_us: 4_000_000,
            others: vec![],
            matches: vec![],
            timers: vec![],
            ..Bus::default()
        }));
        let peer = serve(b, bus.clone());
        let mut conn = Conn::over(a);
        let mut t = Tracker::new(0);
        assert!(
            catch_up(&mut conn, &mut t, || 9).unwrap().is_empty(),
            "a run still going is not yet a record"
        );
        bus.lock().unwrap().props_ended = true;
        let mut body = Vec::new();
        str_(&mut body, UNIT_IFACE);
        array(&mut body, 8, |b| {
            entry(b, "ActiveState", "s", |b| str_(b, "inactive"))
        });
        array(&mut body, 4, |_| {});
        signals
            .write_all(&encode_signal(
                5,
                P,
                PROPS_IFACE,
                "PropertiesChanged",
                "sa{sv}as",
                &body,
            ))
            .unwrap();
        let records = step(&mut conn, &mut t, || 9, Duration::from_secs(5))
            .unwrap()
            .ended;
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(
            (
                records[0].invocation_id.as_str(),
                records[0].started_us,
                records[0].ended_us
            ),
            (
                "07070707070707070707070707070707",
                Some(1_000_000),
                4_000_000
            )
        );
        drop(conn);
        peer.join().unwrap();
    }
}

//! `incident.alarms`: the alarms pass as a scheduler task. Each pass reads the store's
//! `section snapshot` and the attempt record, pages the page-on-raise conditions through
//! `incident::page::decide` against the carried rows, files the floor's one standing ask, and
//! publishes the Alarms section. The carry holds the page rows, the floor's
//! binding and ask, and the last status asked for.

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "incident.alarms";
pub const STREAM: &str = "task.incident.alarms";
pub const TICK: EventKindTag = "incident.alarms.tick";
pub const STATE: EventKindTag = "incident.alarms.state";

pub const OBSERVE: &str = "incident.alarms.observe";
pub const PAGE: &str = "incident.alarms.page";
pub const FLOOR_ASK: &str = "incident.alarms.floor_ask";
pub const ATTEMPT: &str = "incident.alarms.attempt";
pub const PUBLISH: &str = "incident.alarms.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PAGE, FLOOR_ASK, ATTEMPT, PUBLISH];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_INCIDENT_ALARMS_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_RUN", "SPIRA_MAIL"];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 5_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    /// The store's `section snapshot`: sections with freshness.
    pub section_snapshot: serde_json::Value,
    /// The attempt record's reading at observe time.
    pub attempts: incident::alarms_pass::AttemptReading,
}

/// The floor rows run a machine (T3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Floor {
    #[default]
    None,
    /// The ask is in flight.
    Asking,
    Asked,
    Cleared,
}

/// A second floor ask for an asked binding is refused, naming `asked`.
pub const FLOORS: &[(Floor, &str, Floor)] = &[
    (Floor::None, "below_floor", Floor::Asking),
    (Floor::Asking, "asked", Floor::Asked),
    (Floor::Asked, "cleared", Floor::Cleared),
    (Floor::Cleared, "below_floor", Floor::Asking),
];

/// One page row, `incident::page::Row` carried: what was paged, under which identity, and when.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageRow {
    pub section: String,
    pub condition: String,
    pub identity: String,
    pub sent: i64,
}

impl PageRow {
    fn of(r: &incident::page::Row) -> PageRow {
        PageRow {
            section: r.section.clone(),
            condition: r.condition.clone(),
            identity: r.identity.clone(),
            sent: r.sent,
        }
    }

    fn row(&self) -> incident::page::Row {
        incident::page::Row {
            section: self.section.clone(),
            condition: self.condition.clone(),
            identity: self.identity.clone(),
            sent: self.sent,
        }
    }
}

/// The page rows (once `run/alarms-pages.tsv`) and the floor's binding (once
/// `run/alarms-floor.tsv`), carried.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub pages: Vec<PageRow>,
    /// The floor's standing ask, by binding condition.
    pub floors: BTreeMap<String, Floor>,
    /// The ask each binding was filed as.
    pub floor_asks: BTreeMap<String, String>,
    /// The last Alarms status asked to publish, without its clock fields.
    pub status: String,
}

pub struct IncidentAlarms {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// What a page or floor ask sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    /// The attempt reference: `page:<section>:<conditions>` or `floor:<binding>`.
    pub reference: String,
    pub kind: String,
    pub message: tsd::alarm::Message,
    pub binding: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Publish {
    pub body: serde_json::Value,
    pub rev: String,
}

pub const STORE_DEADLINE_MS: u64 = 15_000;
pub const SHORT_DEADLINE_MS: u64 = 5_000;

fn act(
    name: &str,
    key: String,
    input: &impl Serialize,
    deadline_ms: u64,
    probe: bool,
) -> Result<Act, String> {
    Ok(Act {
        name: name.into(),
        key,
        input: serde_json::to_string(input).map_err(|e| e.to_string())?,
        deadline_ms,
        probe,
    })
}

/// The status without its clock field (each condition's transition time), so one standing
/// status is asked for once.
fn status_key(status: &serde_json::Value) -> String {
    let mut s = status.clone();
    if let Some(cs) = s
        .get_mut("conditions")
        .and_then(serde_json::Value::as_array_mut)
    {
        for c in cs.iter_mut().filter_map(serde_json::Value::as_object_mut) {
            c.remove("lastTransitionTime");
        }
    }
    s.to_string()
}

fn floor_name(f: Floor) -> &'static str {
    match f {
        Floor::None => "none",
        Floor::Asking => "asking",
        Floor::Asked => "asked",
        Floor::Cleared => "cleared",
    }
}

/// The raised conditions through `page::decide` against the carried rows; the floor's one
/// standing ask; and the Alarms section, asked once per status and refreshed as a memory-only
/// probe while it stands.
pub fn decide(_cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    use incident::alarms_pass as ap;
    let snap = match input {
        Input::Fire => return Ok((carry.clone(), vec![])),
        Input::Observed(s) => s,
        Input::Outcome { effect, ok, body } => return outcome(carry, effect, *ok, body),
        // The store refuses a second ask of one binding, so the floor stays asking.
        Input::Lost(a) => {
            return Ok((
                carry.clone(),
                Some(a.clone())
                    .into_iter()
                    .filter(|a| a.name == FLOOR_ASK)
                    .collect(),
            ))
        }
        Input::Ran(r) => return Err(format!("{NAME}: no unit is expected, got {r:?}")),
    };
    let now = now_ms / 1000;
    let seen = ap::seen(&snap.section_snapshot);
    let mut next = carry.clone();
    let mut acts = vec![];
    let cands = ap::raised(&seen, now);
    let mut rows: Vec<incident::page::Row> = carry.pages.iter().map(PageRow::row).collect();
    let now_i = now as i64;
    for c in &cands {
        if incident::page::decide(&rows, c) == incident::page::Verdict::Send {
            rows = incident::page::sent(&rows, c, now_i);
            acts.push(act(
                PAGE,
                format!("{NAME}:page:{}", c.reference()),
                &Send {
                    reference: c.reference(),
                    kind: ap::PAGE.into(),
                    message: ap::message_of(c),
                    binding: None,
                },
                STORE_DEADLINE_MS,
                false,
            )?);
        }
    }
    next.pages = rows.iter().map(PageRow::of).collect();
    match ap::floor_ask(&seen) {
        None => {
            next.floors.clear();
            next.floor_asks.clear();
        }
        Some((binding, _)) if carry.floors.contains_key(&binding) => {}
        Some((binding, message)) => {
            next.floors = BTreeMap::from([(binding.clone(), Floor::Asking)]);
            next.floor_asks.clear();
            acts.push(act(
                FLOOR_ASK,
                format!("{NAME}:floor:{binding}"),
                &Send {
                    reference: format!("floor:{binding}"),
                    kind: ap::FLOOR.into(),
                    message,
                    binding: Some(binding),
                },
                STORE_DEADLINE_MS,
                false,
            )?);
        }
    }
    let prev = ap::previous(&seen);
    let (status, unchanged) = ap::status_of(prev, &snap.attempts, now);
    if !unchanged {
        let key = status_key(&status);
        let rev = prev
            .and_then(|s| s.metadata.resource_version.clone())
            .unwrap_or_else(|| "0".into());
        let publish = Publish {
            body: ap::section_body(&status, now),
            rev,
        };
        if key != carry.status {
            next.status = key;
            acts.push(act(
                PUBLISH,
                format!("{NAME}:publish:{}", publish.rev),
                &publish,
                SHORT_DEADLINE_MS,
                false,
            )?);
        } else {
            acts.push(act(
                PUBLISH,
                format!("{NAME}:publish:{}", publish.rev),
                &publish,
                SHORT_DEADLINE_MS,
                true,
            )?);
        }
    }
    Ok((next, acts))
}

fn outcome(carry: &Carry, effect: &str, ok: bool, body: &str) -> Decision<Carry> {
    match effect {
        FLOOR_ASK => {
            let (binding, ask) = body.split_once('\t').unwrap_or((body, ""));
            let binding = binding.trim();
            match carry.floors.get(binding).copied() {
                Some(Floor::Asking) => {
                    let mut next = carry.clone();
                    next.floors.insert(binding.to_string(), Floor::Asked);
                    next.floor_asks.insert(
                        binding.to_string(),
                        if ok { ask.to_string() } else { String::new() },
                    );
                    Ok((next, vec![]))
                }
                Some(f) if ok => Err(format!(
                    "{NAME}: the floor for {binding} is {}; it is asked once",
                    floor_name(f)
                )),
                _ if !ok => {
                    // A failed ask names no binding: the one in flight is asked, unanswered, as the
                    // pass's own row was written with an empty ask.
                    let mut next = carry.clone();
                    for f in next.floors.values_mut().filter(|f| **f == Floor::Asking) {
                        *f = Floor::Asked;
                    }
                    Ok((next, vec![]))
                }
                _ => Err(format!("{NAME}: no floor ask for {binding} is in flight")),
            }
        }
        PAGE | PUBLISH | ATTEMPT => Ok((carry.clone(), vec![])),
        other => Err(format!("{NAME}: no outcome of {other} is expected")),
    }
}

/// The observe probe's inputs, read here and nowhere else.
pub struct Observed<'a> {
    pub lc: &'a spira_store::lc_call::LcClient,
    pub run_dir: &'a std::path::Path,
    pub now_ms: u64,
}

/// The runner of [`OBSERVE`]: the store's `section snapshot` and the attempt record's reading.
pub fn observe(o: &Observed) -> Result<String, String> {
    let section_snapshot: serde_json::Value = serde_json::from_str(
        o.lc.answer(&["section", "snapshot"])
            .map_err(String::from)?
            .trim(),
    )
    .map_err(|e| format!("section snapshot answered non-JSON: {e}"))?;
    let attempts =
        incident::alarms_pass::AttemptReading::of(&tsd::alarm::read(o.run_dir), o.now_ms / 1000);
    serde_json::to_string(&Snapshot {
        section_snapshot,
        attempts,
    })
    .map_err(|e| e.to_string())
}

/// The ports a page delivers through: the store, mail in-process with its
/// mailbox fallback, the wall clock.
pub struct Delivery {
    pub lc: reconciler_engine::lc::Socket,
    pub primary: incident::alarms_pass::MailPrimary,
    pub fallback: incident::alarms_pass::MaildirFallback,
    pub cfg: incident::alarms_pass::Config,
}

impl Delivery {
    /// Delivery through the edges `e` was composed with: its mail environment, store socket and run directory.
    pub fn over(e: &(impl crate::Host + Needs)) -> Result<Delivery, String> {
        let env = e
            .base_mail()
            .ok_or("no mail environment configured")?
            .clone();
        Delivery::of(env, crate::lc(e), e.run_dir())
    }

    /// Delivery through the mail environment `env`, the store behind `lc` and the run directory.
    pub fn of(
        env: mail::env::Env,
        lc: spira_store::lc_call::LcClient,
        run_dir: &std::path::Path,
    ) -> Result<Delivery, String> {
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        let fallback = incident::alarms_pass::MaildirFallback {
            mail_root: env.mail_root.clone(),
            mute: env.mute,
        };
        let cfg = incident::alarms_pass::Config {
            run_dir: run_dir.to_path_buf(),
            host: incident::intake::hostname(),
            fallback: true,
        };
        Ok(Delivery {
            lc: reconciler_engine::lc::Socket(lc),
            primary: incident::alarms_pass::MailPrimary { env, bd },
            fallback,
            cfg,
        })
    }

    fn with<R>(&self, f: impl FnOnce(&incident::alarms_pass::Ports) -> R) -> R {
        let ports = incident::alarms_pass::Ports {
            lc: &self.lc,
            primary: &self.primary,
            fallback: &self.fallback,
            clock: &runtime::ports::WallClock,
        };
        f(&ports)
    }
}

/// The observe runner over the process's run dir and socket.
pub fn observe_with(
    lc: &spira_store::lc_call::LcClient,
    run_dir: &std::path::Path,
    now_ms: u64,
) -> Result<String, String> {
    observe(&Observed {
        lc,
        run_dir,
        now_ms,
    })
}

/// The runner of [`PAGE`] and [`FLOOR_ASK`]: `deliver` (primary, then the fallback), which
/// records each attempt itself. A page answers the ask; a floor ask answers `<binding>\t<ask>`.
pub fn send(d: &Delivery, input: &str) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let ask = d.with(|p| {
        incident::alarms_pass::deliver(
            p,
            &d.cfg,
            incident::alarms_pass::CALLER,
            &s.kind,
            &s.reference,
            &s.message,
            d.cfg.fallback,
        )
    })?;
    match s.binding {
        Some(b) => Ok(format!("{b}\t{ask}")),
        None => Ok(ask),
    }
}

/// The runner of [`PUBLISH`]: `section publish-status --expect-rev`.
pub fn publish(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let p: Publish = serde_json::from_str(input).map_err(|e| e.to_string())?;
    incident::alarms_pass::publish_section(
        &reconciler_engine::lc::Socket(lc.clone()),
        &p.body,
        &p.rev,
    )
    .map(|()| "published".into())
}

/// The runner of [`ATTEMPT`]: one attempt row, as `incident alarm` writes it. The page
/// runners record their own; this is for an attempt made outside them.
pub fn attempt(run_dir: &std::path::Path, input: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let outcome = if v["delivered"].as_bool() == Some(true) {
        tsd::alarm::Outcome::Delivered { id: s("id") }
    } else {
        tsd::alarm::Outcome::Failed {
            reason: s("reason"),
        }
    };
    let a = tsd::alarm::Attempt {
        at: v["at"].as_u64().unwrap_or(0),
        caller: s("caller"),
        kind: s("kind"),
        reference: s("reference"),
        outcome,
        message: None,
    };
    a.write(run_dir, &incident::intake::hostname())
        .map(|_| "recorded".into())
        .map_err(|e| e.to_string())
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("pages"),
    runtime::rows::Part::Map {
        name: "floors",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "floor_asks",
        drop: &[],
    },
    runtime::rows::Part::Field("status"),
];

/// An observe arms one deadline: the Alarms section reaching its target latency.
fn due_on(snap: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    let Input::Observed(snap) = snap else {
        return None;
    };
    Some(republish_due(snap, now_ms)).filter(|at| *at > now_ms)
}

fn republish_due(snap: &Snapshot, now_ms: u64) -> u64 {
    use incident::alarms_pass as ap;
    ap::republish_at(&ap::seen(&snap.section_snapshot), now_ms / 1000).saturating_add(1) * 1000
}

/// With no period, nothing else retries a publish the store refused before the next deadline.
fn retry_at(cfg: &Cfg, effect: &str, ok: bool, now_ms: u64) -> Option<u64> {
    (effect == PUBLISH && !ok)
        .then(|| task_kernel::kit::first_cadence_ms(cfg, &SPEC).map(|gap| now_ms + gap))
        .flatten()
}

task_kernel::hosted!(
    IncidentAlarms,
    extra = {
        const RETRY_PROBE: bool = true;
        const QUIET: &'static [&'static str] = &[PUBLISH];
        fn due_after_outcome(
            cfg: &Cfg,
            _carry: &Carry,
            effect: &str,
            ok: bool,
            now_ms: u64,
        ) -> Option<u64> {
            retry_at(cfg, effect, ok, now_ms)
        }
        fn due_on(_cfg: &Cfg, _carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
            due_on(input, now_ms)
        }
    },
    failure = task_kernel::kit::plain_failure
);

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn base_mail(&self) -> Option<&mail::env::Env>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["telemetry/sections/"]),
        plane: runtime::Plane::Work,
        signal: &[PAGE, FLOOR_ASK],
        boot: IncidentAlarms::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<IncidentAlarms, S>,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| {
                observe_with(&crate::lc(e), e.run_dir(), now_ms())
            }),
            (PAGE, |e, _, s| send(&Delivery::over(e)?, &s.input)),
            (FLOOR_ASK, |e, _, s| send(&Delivery::over(e)?, &s.input)),
            (ATTEMPT, |e, _, s| attempt(e.run_dir(), &s.input)),
            (PUBLISH, |e, _, s| publish(&crate::lc(e), &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<IncidentAlarms, S>,
    };
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn base_mail(&self) -> Option<&mail::env::Env> {
        None
    }
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("incident.alarms.attempt", runtime::pools::EffectClass::Host),
    (
        "incident.alarms.floor_ask",
        runtime::pools::EffectClass::Store,
    ),
    (
        "incident.alarms.observe",
        runtime::pools::EffectClass::Store,
    ),
    ("incident.alarms.page", runtime::pools::EffectClass::Store),
    (
        "incident.alarms.publish",
        runtime::pools::EffectClass::Store,
    ),
];

pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    vec![tsd::family_path(s.run_dir(), "alarm-attempt")]
}

/// Wall time in ms, for a runner whose reading is an age (the effect itself runs on the host).
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn section(kind: &str, name: &str, condition: &str, at: &str) -> serde_json::Value {
        json!({
            "section": {
                "apiVersion": "spira/v1",
                "kind": kind,
                "metadata": {"name": name, "owner": "x", "observedAt": at, "target_latency": "5m", "max_age": "15m"},
                "status": {"conditions": [{
                    "type": condition, "status": "True", "reason": "r",
                    "lastTransitionTime": at,
                }]},
            },
            "freshness": {"state": "Fresh"},
        })
    }

    fn snapshot(sections: Vec<serde_json::Value>) -> Input<Snapshot> {
        Input::Observed(Snapshot {
            section_snapshot: json!({ "sections": sections }),
            attempts: Default::default(),
        })
    }

    fn wedged() -> serde_json::Value {
        section("Probe", "p", "Wedged", "2026-01-01T00:00:00Z")
    }

    fn below_floor() -> serde_json::Value {
        section("Lifecycle", "all", "BelowFloor", "2026-01-01T00:00:00Z")
    }

    fn run(carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> (Carry, Vec<Act>) {
        decide(&Cfg::new(), carry, input, now_ms).unwrap()
    }

    fn names(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    fn outcome(effect: &str, ok: bool, body: &str) -> Input<Snapshot> {
        Input::Outcome {
            effect: effect.into(),
            ok,
            body: body.into(),
        }
    }

    fn asking() -> Carry {
        Carry {
            floors: BTreeMap::from([("BelowFloor".to_string(), Floor::Asking)]),
            ..Carry::default()
        }
    }

    const NOW: u64 = 1_800_000_000_000;

    #[test_id(ti34c3j)]
    #[test]
    fn a_fire_changes_nothing() {
        let c = asking();
        assert_eq!(run(&c, &Input::Fire, NOW), (c, vec![]));
    }

    #[test_id(tlz2d5d)]
    #[test]
    fn an_empty_snapshot_asks_for_the_alarms_section_once_and_then_as_a_probe() {
        let (next, acts) = run(&Carry::default(), &snapshot(vec![]), NOW);
        assert_eq!(names(&acts), [PUBLISH]);
        assert!(!acts[0].probe);
        assert_eq!(acts[0].deadline_ms, SHORT_DEADLINE_MS);
        assert_eq!(acts[0].key, format!("{NAME}:publish:0"));
        assert!(!next.status.is_empty());
        let (_, again) = run(&next, &snapshot(vec![]), NOW);
        assert_eq!(names(&again), [PUBLISH]);
        assert!(again[0].probe);
    }

    #[test_id(tek2sdt)]
    #[test]
    fn a_raised_page_condition_is_sent_once_and_then_stays_quiet() {
        let snap = snapshot(vec![wedged()]);
        let (next, acts) = run(&Carry::default(), &snap, NOW);
        assert_eq!(names(&acts)[0], PAGE);
        assert_eq!(acts[0].deadline_ms, STORE_DEADLINE_MS);
        assert!(!acts[0].probe);
        let sent: Send = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(sent.reference, "page:Probe/p:Wedged");
        assert_eq!(sent.kind, incident::alarms_pass::PAGE);
        assert_eq!(sent.binding, None);
        assert_eq!(next.pages.len(), 1);
        assert_eq!(next.pages[0].sent, (NOW / 1000) as i64);
        let (_, again) = run(&next, &snap, NOW + 60_000);
        assert!(!names(&again).contains(&PAGE));
    }

    #[test_id(tekzqzu)]
    #[test]
    fn a_condition_that_is_not_raised_pages_nothing() {
        let (next, acts) = run(
            &Carry::default(),
            &snapshot(vec![section("Probe", "p", "Deep", "2026-01-01T00:00:00Z")]),
            NOW,
        );
        assert!(!names(&acts).contains(&PAGE));
        assert!(next.pages.is_empty());
    }

    #[test_id(trw5bl9)]
    #[test]
    fn a_lifecycle_below_its_floor_asks_once_and_the_ask_stands() {
        let snap = snapshot(vec![below_floor()]);
        let (next, acts) = run(&Carry::default(), &snap, NOW);
        let ask = acts.iter().find(|a| a.name == FLOOR_ASK).unwrap();
        assert_eq!(ask.key, format!("{NAME}:floor:BelowFloor"));
        let sent: Send = serde_json::from_str(&ask.input).unwrap();
        assert_eq!(sent.binding.as_deref(), Some("BelowFloor"));
        assert_eq!(sent.reference, "floor:BelowFloor");
        assert_eq!(next.floors["BelowFloor"], Floor::Asking);
        let (kept, again) = run(&next, &snap, NOW);
        assert!(!names(&again).contains(&FLOOR_ASK));
        assert_eq!(kept.floors, next.floors);
    }

    #[test_id(t50d0lb)]
    #[test]
    fn a_floor_that_holds_forgets_its_standing_ask() {
        let mut c = asking();
        c.floor_asks.insert("BelowFloor".into(), "ask-1".into());
        let (next, _) = run(&c, &snapshot(vec![]), NOW);
        assert!(next.floors.is_empty() && next.floor_asks.is_empty());
    }

    #[test_id(tar85gv)]
    #[test]
    fn a_lost_floor_ask_is_asked_again_and_a_lost_page_is_not() {
        let lost = |name: &str| Act {
            name: name.into(),
            key: "k".into(),
            input: "i".into(),
            deadline_ms: 1,
            probe: false,
        };
        let c = asking();
        let (next, acts) = run(&c, &Input::Lost(lost(FLOOR_ASK)), NOW);
        assert_eq!((next, acts), (c.clone(), vec![lost(FLOOR_ASK)]));
        assert!(run(&c, &Input::Lost(lost(PAGE)), NOW).1.is_empty());
    }

    #[test_id(ty5wnq4)]
    #[test]
    fn a_unit_end_is_refused() {
        let ran = Input::Ran(runtime::units::UnitRan {
            handle: runtime::units::UnitHandle::of(NAME, "leg").unwrap(),
            exit: runtime::units::Exit::Code(0),
            duration_ms: 1,
        });
        let err = decide(&Cfg::new(), &Carry::default(), &ran, 0).unwrap_err();
        assert!(err.contains("no unit is expected"), "{err}");
    }

    #[test_id(tluqksv)]
    #[test]
    fn an_answered_floor_ask_is_recorded_with_the_ask_it_was_filed_as() {
        let (next, _) = run(
            &asking(),
            &outcome(FLOOR_ASK, true, "BelowFloor\task-7"),
            NOW,
        );
        assert_eq!(next.floors["BelowFloor"], Floor::Asked);
        assert_eq!(next.floor_asks["BelowFloor"], "ask-7");
    }

    #[test_id(txbbspt)]
    #[test]
    fn a_failed_floor_ask_marks_the_one_in_flight_asked_with_no_ask() {
        let (next, _) = run(&asking(), &outcome(FLOOR_ASK, false, "refused"), NOW);
        assert_eq!(next.floors["BelowFloor"], Floor::Asked);
        assert!(next.floor_asks.is_empty());
    }

    #[test_id(tx5h67x)]
    #[test]
    fn a_second_answer_for_an_asked_floor_is_refused_naming_asked() {
        let mut c = asking();
        c.floors.insert("BelowFloor".into(), Floor::Asked);
        let err = decide(
            &Cfg::new(),
            &c,
            &outcome(FLOOR_ASK, true, "BelowFloor\ta"),
            NOW,
        )
        .unwrap_err();
        assert!(err.contains("floor for BelowFloor is asked"), "{err}");
    }

    #[test_id(tfo8nru)]
    #[test]
    fn an_answer_for_a_floor_never_asked_is_refused() {
        let err = decide(
            &Cfg::new(),
            &Carry::default(),
            &outcome(FLOOR_ASK, true, "BelowFloor\ta"),
            NOW,
        )
        .unwrap_err();
        assert!(
            err.contains("no floor ask for BelowFloor is in flight"),
            "{err}"
        );
    }

    #[test_id(tifvftr)]
    #[test]
    fn page_publish_and_attempt_outcomes_change_nothing_and_others_are_refused() {
        let c = asking();
        for e in [PAGE, PUBLISH, ATTEMPT] {
            assert_eq!(run(&c, &outcome(e, false, "x"), NOW), (c.clone(), vec![]));
        }
        let err = decide(&Cfg::new(), &c, &outcome("zzz", true, ""), NOW).unwrap_err();
        assert!(err.contains("no outcome of zzz is expected"), "{err}");
    }

    #[test_id(t56zos4)]
    #[test]
    fn the_status_key_ignores_the_transition_clock() {
        let a = json!({"conditions":[{"type":"U","lastTransitionTime":"a"}],"n":1});
        let b = json!({"conditions":[{"type":"U","lastTransitionTime":"b"}],"n":1});
        let c = json!({"conditions":[{"type":"U","lastTransitionTime":"a"}],"n":2});
        assert_eq!(status_key(&a), status_key(&b));
        assert_ne!(status_key(&a), status_key(&c));
    }

    #[test_id(t9ya6sa)]
    #[test]
    fn an_observe_is_due_when_the_section_reaches_its_target_latency() {
        let at = due_on(&snapshot(vec![]), NOW).unwrap();
        assert_eq!(
            at,
            NOW + (incident::alarms_pass::TARGET_LATENCY_S + 1) * 1000
        );
        assert_eq!(due_on(&Input::Fire, NOW), None);
        assert_eq!(due_on(&outcome(PUBLISH, true, ""), NOW), None);
    }

    #[test_id(tdr9le6)]
    #[test]
    fn a_refused_publish_is_retried_a_cadence_on_and_nothing_else_is() {
        let cfg: Cfg = [(CADENCE_KEY.to_string(), "30".to_string())].into();
        assert_eq!(retry_at(&cfg, PUBLISH, false, 1_000), Some(31_000));
        assert_eq!(retry_at(&cfg, PUBLISH, true, 1_000), None);
        assert_eq!(retry_at(&cfg, PAGE, false, 1_000), None);
        assert_eq!(retry_at(&Cfg::new(), PUBLISH, false, 1_000), None);
    }
}

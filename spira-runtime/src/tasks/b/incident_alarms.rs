//! `incident.alarms`: the alarms pass as a scheduler task. Each pass reads the store's
//! `section snapshot` and the attempt record, pages the page-on-raise conditions through
//! `incident::page::decide` against the carried rows, files the floor's one standing ask, and
//! publishes the Alarms section. The carry holds the page rows, the floor's
//! binding and ask, and the last status asked for.

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use super::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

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
    pub fn over(e: &crate::Effects) -> Result<Delivery, String> {
        let env = e
            .base_mail
            .as_deref()
            .ok_or("no mail environment configured")?
            .clone();
        let (lc, run_dir) = (crate::tasks::b::lc(e), &e.world.run_dir);
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        let fallback = incident::alarms_pass::MaildirFallback {
            mail_root: env.mail_root.clone(),
            mute: env.mute,
        };
        let cfg = incident::alarms_pass::Config {
            run_dir: run_dir.clone(),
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

pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Alert {
            mailbox: "operator",
            subject: "composition page",
        },
        drive: |hosted, _| crate::compose::run_with(hosted, PAGE, &Send::ask("composition page")),
    }]
}

impl Send {
    /// An operator ask under `subject`, for a drive.
    pub fn ask(subject: &str) -> Send {
        let default = "Leave it.";
        let body = format!("## Question\nIs this ask delivered?\n\n## Default\n{default}\n\n## What was read\nlaw-escalate-decisions-not-problems: no statute says whether this one ask is delivered.\n\n## Class basis\nWhether it is delivered is policy.\n");
        let message = tsd::alarm::Message {
            mailbox: "operator".into(),
            subject: subject.into(),
            kind: "question".into(),
            class: Some("policy".into()),
            default: default.into(),
            body,
        };
        Send {
            reference: subject.into(),
            kind: "page".into(),
            message,
            binding: None,
        }
    }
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
        .then(|| super::kit::first_cadence_ms(cfg, &SPEC).map(|gap| now_ms + gap))
        .flatten()
}

super::hosted!(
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
    failure = super::kit::plain_failure
);

#[cfg(test)]
mod due_tests {
    use super::*;

    #[test_id(tquo9gd)]
    #[test]
    fn the_only_wake_owed_is_the_sections_target_latency() {
        assert_eq!(
            due_on(&Input::Observed(Snapshot::default()), 0),
            Some(301_000)
        );
        assert_eq!(due_on(&Input::Fire, 0), None);
    }
}

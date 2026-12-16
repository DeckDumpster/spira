//! What the reconciler's row engine keeps for a row it steps, as the carried state of a decider:
//! the gap's history, the step awaiting its judgement, the backoff after an ineffectual one, and
//! the handoff of a gap the steps do not close to an incident.

use decider::{Effect, Request, Values};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const BACKSTOP_KEY: &str = "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS";
pub const HANDOFF_KEY: &str = "SPIRA_RECONCILER_INEFFECTUAL_HANDOFF";
pub const GRACE_KEY: &str = "SPIRA_RECONCILER_GRACE_SECS";
pub const PRIORITY_KEY: &str = "SPIRA_INCIDENT_PRIORITY";
pub const LABEL_KEY: &str = "SPIRA_INCIDENT_LABEL";
pub const SCOPE_KEY: &str = "SPIRA_SCOPE_LABEL";

/// The keys [`Limits::configure`] reads; a row's declaration names these and its own.
pub const KEYS: [&str; 6] = [
    BACKSTOP_KEY,
    HANDOFF_KEY,
    GRACE_KEY,
    PRIORITY_KEY,
    LABEL_KEY,
    SCOPE_KEY,
];

/// The most a store call may wait: the scheduler's bound for any request.
pub const CALL_DEADLINE_MS: u64 = 5_000;
pub const BACKOFF_CAP_MS: u64 = 24 * 3600 * 1000;
/// What the carry keeps of a gap's history; the oldest entries go first.
pub const MEASUREMENTS_KEPT: usize = 100;
pub const STEPS_KEPT: usize = 50;

const REFERENCE_PREFIX: &str = "reconciler:";
const INCIDENT_KIND: &str = "bug";
const INCIDENT_CAUSE: &str = "unrecorded";

/// What every row reads of the config: how often it looks, how many ineffectual steps and how long
/// a gap it takes before an incident, and what an incident is filed under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub backstop_ms: u64,
    pub handoff: u32,
    pub grace_ms: u64,
    pub priority: String,
    pub labels: String,
}

impl Limits {
    pub fn configure(values: &Values) -> Result<Limits, String> {
        let secs = |key: &str| -> Result<u64, String> {
            values
                .positive::<u64>(key)?
                .checked_mul(1000)
                .ok_or_else(|| format!("{key} is too large"))
        };
        let (backstop_ms, handoff, grace_ms) = (
            secs(BACKSTOP_KEY)?,
            values.positive(HANDOFF_KEY)?,
            secs(GRACE_KEY)?,
        );
        let priority = values.get(PRIORITY_KEY)?.trim().to_string();
        let label = values.get(LABEL_KEY)?.trim();
        let scope = values.get(SCOPE_KEY)?.trim();
        let scope = if scope.is_empty() { "spira" } else { scope };
        Ok(Limits {
            backstop_ms,
            handoff,
            grace_ms,
            priority,
            labels: if label.split(',').any(|l| l == scope) {
                label.to_string()
            } else {
                format!("{scope},{label}")
            },
        })
    }
}

/// How the engine's row was named to the incident it hands on.
#[derive(Clone, Copy, Debug)]
pub struct Row<'a> {
    pub name: &'a str,
    /// What its step acts on.
    pub resource: &'a str,
    /// The step's name in the record.
    pub verb: &'a str,
}

/// What a row's reading of its store facts came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Reading {
    /// The facts could not be read, or a pass may not act: no step, nothing handed on.
    Unknown,
    /// The facts were read and cannot be understood; handed on if it stays so past the grace.
    Unreadable(String),
    /// What the row reads of answered that it is too slow to say; handed on if it stays so past
    /// the grace.
    Slow { who: String, why: String },
    /// The size of the gap, zero when there is none.
    Gap(f64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Awaiting {
    pub step: String,
    pub expected_gap: f64,
    pub taken_ms: u64,
    pub by_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Judged {
    pub at_ms: u64,
    pub measured_gap: f64,
    pub effective: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepTaken {
    pub label: String,
    pub taken_ms: u64,
    pub gap_before: f64,
    pub expected_gap: f64,
    pub judged: Option<Judged>,
}

/// One gap's history, from the turn that first saw it to the turn that finds none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keep {
    pub first_seen_ms: Option<u64>,
    pub measurements: Vec<(u64, f64)>,
    pub measurements_dropped: u64,
    pub steps: Vec<StepTaken>,
    pub awaiting: Option<Awaiting>,
    pub ineffectual: u32,
    pub backoff_ms: u64,
    /// No step before this time; zero when none is held back.
    pub next_step_ms: u64,
    /// When the gap was handed on as an incident; no step is taken while it is set.
    pub handed_off_ms: Option<u64>,
    /// Since when the reading has gone unanswered, and whether that was handed on.
    pub unreadable: Option<(u64, bool)>,
}

/// What looking at the gap decided.
#[derive(Debug, Default, PartialEq)]
pub struct Looked {
    /// The gap a step may be taken on now.
    pub step_on: Option<f64>,
    pub effects: Vec<Effect>,
}

fn trim<T>(items: &mut Vec<T>, kept: usize) -> usize {
    let over = items.len().saturating_sub(kept);
    items.drain(..over);
    over
}

/// A store call that raises the incident `reconciler:<row>`; a repeat is a recurrence on one bead.
pub fn raise(limits: &Limits, row: &Row, at_ms: u64, title: &str, body: &str) -> Effect {
    let payload = json!({
        "reference": format!("{REFERENCE_PREFIX}{}", row.name),
        "title": title,
        "body": body,
        "unit": "",
        "path": "",
        "cause": INCIDENT_CAUSE,
        "repo": null,
        "kind": INCIDENT_KIND,
        "priority": limits.priority,
        "express": false,
        "actor": null,
        "labels": limits.labels,
        "fenrir_exempt": false,
        "lookback_days": null,
        "clear": "NoClear",
    });
    Effect::Request(Request::store_call(
        &format!("{}:incident:{at_ms}", row.name),
        &["incidents", "raise", &payload.to_string()],
        CALL_DEADLINE_MS,
    ))
}

/// Whether `asked` is a call that raised an incident.
pub fn is_raise(asked_input: &str) -> bool {
    decider::store_argv(asked_input)
        .is_some_and(|argv| argv.starts_with(&["incidents".to_string(), "raise".to_string()]))
}

impl Keep {
    /// When a judgement or the end of a backoff falls due; none for a gap handed on.
    pub fn due_ms(&self) -> Option<u64> {
        if self.handed_off_ms.is_some() {
            return None;
        }
        match &self.awaiting {
            Some(a) => Some(a.by_ms),
            None => (self.next_step_ms > 0).then_some(self.next_step_ms),
        }
    }

    /// The next wake the row asks for: its judgement or backoff, or the end of the grace an
    /// unanswered reading still has. The engine runs the backstop.
    pub fn next_wake_ms(&self, now: u64, limits: &Limits) -> Option<u64> {
        let grace_ends = self
            .unreadable
            .filter(|(_, raised)| !raised)
            .map(|(since, _)| since.saturating_add(limits.grace_ms))
            .filter(|at| *at > now);
        let due = self.due_ms().map(|due| due.max(now));
        due.into_iter().chain(grace_ends).min()
    }

    /// An incident request that failed: the gap is not handed on yet, and the next turn raises it again.
    pub fn handoff_refused(&mut self) {
        self.handed_off_ms = None;
        if let Some((_, raised)) = self.unreadable.as_mut() {
            *raised = false;
        }
    }

    /// Reads one turn's gap: judges the step awaited, raises the incident a standing gap earns,
    /// and says whether a step may be taken.
    pub fn look(&mut self, now: u64, reading: Reading, row: &Row, limits: &Limits) -> Looked {
        let mut out = Looked::default();
        let standing = match &reading {
            Reading::Unreadable(why) => Some(("its reading has gone unanswered".into(), why)),
            Reading::Slow { who, why } => Some((format!("{who} is slow to answer"), why)),
            Reading::Unknown | Reading::Gap(_) => None,
        };
        if let Some((what, why)) = standing {
            let (since, raised) = self.unreadable.get_or_insert((now, false));
            if !*raised && now.saturating_sub(*since) >= limits.grace_ms {
                let title = format!("reconciler row {}: {what} past grace", row.name);
                let body = format!(
                    "row: {}\nunit: {}\nunreadable since: {}ms\nraised: {now}ms\nlast answer: {why}\n",
                    row.name, row.resource, since
                );
                *raised = true;
                out.effects.push(raise(limits, row, now, &title, &body));
            }
        }
        let gap = match reading {
            Reading::Gap(g) if g.is_finite() && g >= 0.0 => g,
            _ => return out,
        };
        self.unreadable = None;
        if gap == 0.0 {
            *self = Keep::default();
            return out;
        }
        self.first_seen_ms.get_or_insert(now);
        if self.handed_off_ms.is_none() {
            self.measurements.push((now, gap));
            self.measurements_dropped += trim(&mut self.measurements, MEASUREMENTS_KEPT) as u64;
        }
        if self.awaiting.as_ref().is_some_and(|a| now < a.by_ms) {
            return out;
        }
        if let Some(awaiting) = self.awaiting.take() {
            let effective = gap <= awaiting.expected_gap;
            if let Some(step) = self.steps.last_mut().filter(|s| s.judged.is_none()) {
                step.judged = Some(Judged {
                    at_ms: now,
                    measured_gap: gap,
                    effective,
                });
            }
            if effective {
                self.ineffectual = 0;
                self.backoff_ms = (awaiting.by_ms - awaiting.taken_ms).max(1);
                self.next_step_ms = 0;
            } else {
                self.ineffectual += 1;
                self.backoff_ms = self.backoff_ms.saturating_mul(2).min(BACKOFF_CAP_MS);
                self.next_step_ms = now.saturating_add(self.backoff_ms);
            }
        }
        if self.handed_off_ms.is_none() && self.ineffectual >= limits.handoff {
            let title = format!("reconciler row {}: its steps do not close the gap", row.name);
            out.effects
                .push(raise(limits, row, now, &title, &self.handoff_body(row, limits, now, gap)));
            self.handed_off_ms = Some(now);
        }
        if self.handed_off_ms.is_some()
            || self.ineffectual >= limits.handoff
            || now < self.next_step_ms
        {
            return out;
        }
        out.step_on = Some(gap);
        out
    }

    /// The step just recorded is expected to leave `gap`, not one less than it had.
    pub fn expecting(&mut self, gap: f64) {
        if let Some(step) = self.steps.last_mut() {
            step.expected_gap = gap;
        }
        if let Some(awaiting) = self.awaiting.as_mut() {
            awaiting.expected_gap = gap;
        }
    }

    /// Records the step taken on `gap`, which is judged `limits.backstop_ms` from now.
    pub fn stepped(&mut self, now: u64, gap: f64, row: &Row, limits: &Limits) {
        let expected_gap = (gap - 1.0).max(0.0);
        self.steps.push(StepTaken {
            label: row.verb.to_string(),
            taken_ms: now,
            gap_before: gap,
            expected_gap,
            judged: None,
        });
        trim(&mut self.steps, STEPS_KEPT);
        self.awaiting = Some(Awaiting {
            step: row.verb.to_string(),
            expected_gap,
            taken_ms: now,
            by_ms: now + limits.backstop_ms,
        });
        if self.backoff_ms == 0 {
            self.backoff_ms = limits.backstop_ms.max(1);
        }
    }

    fn handoff_body(&self, row: &Row, limits: &Limits, now: u64, gap: f64) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "row: {}\nunit: {}\nfirst seen: {}ms\nraised: {now}ms\ngap now: {gap}",
            row.name,
            row.resource,
            self.first_seen_ms.unwrap_or(now)
        );
        let _ = writeln!(
            out,
            "handed on after {} ineffectual steps (limit {})",
            self.ineffectual, limits.handoff
        );
        let _ = writeln!(out, "\nmeasurements:");
        if self.measurements_dropped > 0 {
            let _ = writeln!(out, "  ({} earlier measurements omitted)", self.measurements_dropped);
        }
        for (at, gap) in &self.measurements {
            let _ = writeln!(out, "  {at}ms gap {gap}");
        }
        let _ = writeln!(out, "\nsteps:");
        for (n, s) in self.steps.iter().enumerate() {
            let _ = write!(
                out,
                "  {}. {}ms {}: gap {} expecting {}",
                n + 1,
                s.taken_ms,
                s.label,
                s.gap_before,
                s.expected_gap
            );
            match &s.judged {
                Some(j) => {
                    let _ = writeln!(
                        out,
                        "; judged at {}ms: measured {}, {}",
                        j.at_ms,
                        j.measured_gap,
                        if j.effective { "effective" } else { "ineffectual" }
                    );
                }
                None => {
                    let _ = writeln!(out, "; not yet judged");
                }
            }
        }
        out
    }
}

/// The one turn of a row that reads its gap and steps on it: looks, then takes the step `step`
/// builds for the gap when one is due. The effects are the incident and the step; the wake is the
/// row's judgement, backoff or backstop, whichever is first.
pub fn advance(
    keep: &mut Keep,
    now: u64,
    reading: Reading,
    row: &Row,
    limits: &Limits,
    step: impl FnOnce(f64) -> Option<Effect>,
) -> (Vec<Effect>, Option<u64>) {
    let mut looked = keep.look(now, reading, row, limits);
    if let Some(effect) = looked.step_on.and_then(step) {
        let gap = looked.step_on.unwrap_or_default();
        keep.stepped(now, gap, row, limits);
        looked.effects.push(effect);
    }
    (looked.effects, keep.next_wake_ms(now, limits))
}

/// What a decider's tests are given: the limits every row reads, and what its turns asked for.
#[cfg(test)]
pub mod fixture {
    use decider::{Effect, Values};

    use super::{Limits, KEYS};

    pub const BACKSTOP_MS: u64 = 60_000;
    pub const HANDOFF: u32 = 3;
    pub const GRACE_MS: u64 = 600_000;

    /// The values of [`KEYS`], each not what the shipped default is.
    pub fn values(extra: &[(&str, &str)]) -> Values {
        let ours = [
            (super::BACKSTOP_KEY, "60"),
            (super::HANDOFF_KEY, "3"),
            (super::GRACE_KEY, "600"),
            (super::PRIORITY_KEY, "3"),
            (super::LABEL_KEY, "incident"),
            (super::SCOPE_KEY, "spira-test"),
        ];
        assert_eq!(ours.len(), KEYS.len());
        Values::of(ours.into_iter().chain(extra.iter().copied()))
    }

    pub fn limits() -> Limits {
        Limits::configure(&values(&[])).expect("the fixture's values are good")
    }

    /// The argv of each store call among `effects`, in order.
    pub fn calls(effects: &[Effect]) -> Vec<Vec<String>> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == decider::STORE_CALL => {
                    decider::store_argv(&r.input)
                }
                _ => None,
            })
            .collect()
    }

    /// The incidents raised among `effects`: (reference, title).
    pub fn incidents(effects: &[Effect]) -> Vec<(String, String)> {
        calls(effects)
            .into_iter()
            .filter(|argv| argv.starts_with(&["incidents".to_string(), "raise".to_string()]))
            .map(|argv| {
                let payload: serde_json::Value =
                    serde_json::from_str(&argv[2]).expect("the payload is json");
                (
                    payload["reference"].as_str().unwrap_or_default().to_string(),
                    payload["title"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    const ROW: Row = Row {
        name: "r",
        resource: "things",
        verb: "fix-thing",
    };

    fn turn(keep: &mut Keep, now: u64, reading: Reading) -> (Vec<Effect>, Option<u64>) {
        advance(keep, now, reading, &ROW, &limits(), |_| {
            Some(Effect::Request(Request::store_call("k", &["fix"], 1)))
        })
    }

    #[test_id(tzh1zf8)]
    #[test]
    fn a_gap_is_stepped_once_and_not_again_until_the_step_is_judged() {
        let mut keep = Keep::default();
        let (first, wake) = turn(&mut keep, 1_000, Reading::Gap(2.0));
        assert_eq!(calls(&first), [["fix"]]);
        assert_eq!(wake, Some(1_000 + BACKSTOP_MS));
        let (again, _) = turn(&mut keep, 1_000 + BACKSTOP_MS - 1, Reading::Gap(2.0));
        assert!(again.is_empty());
    }

    #[test_id(tyytz6f)]
    #[test]
    fn a_step_that_shrank_the_gap_is_effective_and_the_next_step_is_taken_at_once() {
        let mut keep = Keep::default();
        turn(&mut keep, 0, Reading::Gap(2.0));
        let (next, _) = turn(&mut keep, BACKSTOP_MS, Reading::Gap(1.0));
        assert_eq!(calls(&next), [["fix"]]);
        assert_eq!(keep.ineffectual, 0);
        assert_eq!(keep.steps.len(), 2);
        assert!(keep.steps[0].judged.as_ref().is_some_and(|j| j.effective));
    }

    #[test_id(tm01i2h)]
    #[test]
    fn a_gap_that_closes_forgets_its_history() {
        let mut keep = Keep::default();
        turn(&mut keep, 0, Reading::Gap(1.0));
        let (effects, wake) = turn(&mut keep, BACKSTOP_MS, Reading::Gap(0.0));
        assert!(effects.is_empty());
        assert_eq!(keep, Keep::default());
        assert_eq!(wake, None);
    }

    #[test_id(tm4fvau)]
    #[test]
    fn an_ineffectual_step_doubles_the_backoff_and_holds_the_next_step_back() {
        let mut keep = Keep::default();
        turn(&mut keep, 0, Reading::Gap(1.0));
        let (held, wake) = turn(&mut keep, BACKSTOP_MS, Reading::Gap(1.0));
        assert!(held.is_empty());
        assert_eq!((keep.ineffectual, keep.backoff_ms), (1, 2 * BACKSTOP_MS));
        assert_eq!(wake, Some(3 * BACKSTOP_MS));
        let (early, _) = turn(&mut keep, 3 * BACKSTOP_MS - 1, Reading::Gap(1.0));
        assert!(early.is_empty());
        let (due, _) = turn(&mut keep, 3 * BACKSTOP_MS, Reading::Gap(1.0));
        assert_eq!(calls(&due), [["fix"]]);
    }

    #[test_id(twhza04)]
    #[test]
    fn the_handoff_count_of_ineffectual_steps_raises_the_incident_once_and_stops_stepping() {
        let mut keep = Keep::default();
        let (mut now, mut steps, mut raised) = (0, 0, vec![]);
        for _ in 0..40 {
            let (effects, wake) = turn(&mut keep, now, Reading::Gap(1.0));
            steps += calls(&effects).iter().filter(|c| c[0] == "fix").count();
            raised.extend(incidents(&effects));
            now = wake.unwrap_or(now + BACKSTOP_MS);
        }
        assert_eq!(steps, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:r".to_string(),
                "reconciler row r: its steps do not close the gap".to_string()
            )]
        );
        assert!(keep.handed_off_ms.is_some());
    }

    #[test_id(tt2sggv)]
    #[test]
    fn the_incident_names_the_steps_and_what_each_was_judged() {
        let mut keep = Keep::default();
        let mut now = 0;
        let mut body = String::new();
        for _ in 0..12 {
            let (effects, wake) = turn(&mut keep, now, Reading::Gap(1.0));
            for argv in calls(&effects).iter().filter(|c| c[0] == "incidents") {
                let payload: serde_json::Value = serde_json::from_str(&argv[2]).unwrap();
                body = payload["body"].as_str().unwrap().to_string();
                assert_eq!(payload["priority"], "3");
                assert_eq!(payload["labels"], "spira-test,incident");
                assert_eq!(payload["clear"], "NoClear");
            }
            now = wake.unwrap_or(now + BACKSTOP_MS);
        }
        assert!(body.contains("handed on after 3 ineffectual steps (limit 3)"), "{body}");
        assert!(body.contains("1. 0ms fix-thing: gap 1 expecting 0; judged at 60000ms"), "{body}");
        assert!(body.contains("unit: things"), "{body}");
    }

    #[test_id(tvrerdd)]
    #[test]
    fn a_reading_that_stays_unreadable_past_the_grace_is_handed_on_once() {
        let mut keep = Keep::default();
        let why = || Reading::Unreadable("no answer".into());
        let (first, wake) = turn(&mut keep, 0, why());
        assert_eq!((first.len(), wake), (0, Some(GRACE_MS)), "the grace end is armed");
        assert!(turn(&mut keep, GRACE_MS - 1, why()).0.is_empty());
        let (effects, _) = turn(&mut keep, GRACE_MS, why());
        assert_eq!(
            incidents(&effects),
            [(
                "reconciler:r".to_string(),
                "reconciler row r: its reading has gone unanswered past grace".to_string()
            )]
        );
        assert!(turn(&mut keep, GRACE_MS + BACKSTOP_MS, why()).0.is_empty());
    }

    #[test_id(tg1zzu5)]
    #[test]
    fn a_reading_that_answers_again_starts_the_grace_over() {
        let mut keep = Keep::default();
        turn(&mut keep, 0, Reading::Unreadable("no answer".into()));
        turn(&mut keep, 1_000, Reading::Gap(0.0));
        turn(&mut keep, GRACE_MS, Reading::Unreadable("no answer".into()));
        let (effects, _) = turn(&mut keep, GRACE_MS + 1, Reading::Unreadable("no answer".into()));
        assert!(effects.is_empty());
    }

    #[test_id(tdcuqs7)]
    #[test]
    fn a_reading_nobody_could_take_neither_steps_nor_raises() {
        let mut keep = Keep::default();
        for at in [0, GRACE_MS, 10 * GRACE_MS] {
            assert!(turn(&mut keep, at, Reading::Unknown).0.is_empty());
        }
        assert_eq!(keep, Keep::default());
    }

    #[test_id(t3iyqcr)]
    #[test]
    fn an_incident_the_store_refused_is_raised_again_by_the_next_turn() {
        let mut keep = Keep::default();
        let mut now = 0;
        let mut raised_at = None;
        for _ in 0..12 {
            let (effects, wake) = turn(&mut keep, now, Reading::Gap(1.0));
            if !incidents(&effects).is_empty() {
                raised_at = Some(now);
                break;
            }
            now = wake.unwrap_or(now + BACKSTOP_MS);
        }
        assert!(raised_at.is_some());
        keep.handoff_refused();
        let (again, _) = turn(&mut keep, now + 1, Reading::Gap(1.0));
        assert_eq!(incidents(&again).len(), 1);
    }

    #[test_id(t7rbmrh)]
    #[test]
    fn a_limit_missing_or_zero_is_refused_by_the_key() {
        for (key, value) in [(BACKSTOP_KEY, "0"), (HANDOFF_KEY, "x"), (GRACE_KEY, "-1")] {
            let why = Limits::configure(&values(&[(key, value)])).unwrap_err();
            assert!(why.contains(key), "{why}");
        }
        let why = Limits::configure(&Values::of([])).unwrap_err();
        assert!(why.contains(BACKSTOP_KEY), "{why}");
    }

    #[test_id(t7ex4yw)]
    #[test]
    fn an_incident_is_filed_under_the_scope_and_label_the_config_names() {
        let with = |scope: &str, label: &str| {
            Limits::configure(&values(&[(SCOPE_KEY, scope), (LABEL_KEY, label)]))
                .unwrap()
                .labels
        };
        assert_eq!(with("ops", "incident"), "ops,incident");
        assert_eq!(with("ops", "ops,incident"), "ops,incident");
        assert_eq!(with("", "incident"), "spira,incident");
    }
}

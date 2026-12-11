//! What the alarms pass decides from the store's section snapshot: the pages its page-on-raise
//! conditions ask, the floor's standing ask, and the Alarms section's status and when it is next
//! due. Sending, recording and publishing are `incident`'s.

use desired_state_pure::section::{
    format_rfc3339, parse_rfc3339, parse_section, Condition, ConditionStatus, Freshness, Section,
};
use desired_state_pure::sections::{self, alarms, lifecycle};
use reconciler_pure::alert::{classify_escalation, EscalationClass};
pub use round_codes::Message;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::page::{Candidate, Decision};

/// The attempt kinds this component records.
pub const PAGE: &str = "page";
pub const FLOOR: &str = "floor";
pub const TARGET_LATENCY_S: u64 = 300;

/// A section as the snapshot shows it, and its freshness.
pub struct Seen {
    pub section: Section,
    pub fresh: bool,
}

impl Seen {
    fn reference(&self) -> String {
        format!("{}/{}", self.section.kind, self.section.metadata.name)
    }

    fn open(&self) -> impl Iterator<Item = &Condition> {
        self.section
            .status
            .conditions
            .iter()
            .filter(|c| c.status == ConditionStatus::True)
    }
}

/// Every section the snapshot lists, parsed, with its freshness.
pub fn seen(snap: &Value) -> Vec<Seen> {
    let items = snap
        .get("sections")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|i| {
            let section = parse_section(i.get("section")?).ok()?;
            let fresh = serde_json::from_value::<Freshness>(i.get("freshness")?.clone()).ok()?
                == Freshness::Fresh;
            Some(Seen { section, fresh })
        })
        .collect()
}

fn class_of(section: &str) -> Option<String> {
    let kind = sections::lookup(section.split_once('/').map_or(section, |(k, _)| k))?;
    Some(
        match classify_escalation(kind.escalation?)? {
            EscalationClass::Permissions => "permissions",
            EscalationClass::Policy => "policy",
            EscalationClass::Destructive => "destructive",
        }
        .into(),
    )
}

fn condition_fact(c: &Condition, now: u64) -> String {
    let age = parse_rfc3339(&c.last_transition_time)
        .map_or("unknown".into(), |t| format!("{}s", now.saturating_sub(t)));
    format!("condition: {} — {} (open {age})", c.type_, c.reason)
}

/// The pages for conditions declared page-on-raise.
pub fn raised(seen: &[Seen], now: u64) -> Vec<Candidate> {
    let mut out = Vec::new();
    for s in seen.iter().filter(|s| s.section.kind != alarms::NAME) {
        let Some(kind) = sections::lookup(&s.section.kind) else {
            continue;
        };
        for c in s
            .open()
            .filter(|c| kind.condition(&c.type_).is_some_and(|d| d.page_on_raise))
        {
            let r = s.reference();
            let decision = Decision {
                question: format!("{} is raised on {r}: what should be done?", c.type_),
                default: "The Concierge works it from the runbook entry.".into(),
            };
            let mut cand = Candidate::new(
                &r,
                c.last_transition_time.clone(),
                vec![c.type_.clone()],
                decision,
            );
            cand.class = class_of(&r);
            cand.key = c.key.clone();
            cand.runbook = Some(c.runbook.clone()).filter(|b| !b.is_empty());
            cand.facts = vec![condition_fact(c, now)];
            if !s.fresh {
                cand.facts.push("the section is stale".into());
            }
            out.push(cand);
        }
    }
    out
}

/// What a page sends.
pub fn message_of(c: &Candidate) -> Message {
    Message {
        mailbox: if c.class.is_some() {
            "operator"
        } else {
            "concierge"
        }
        .into(),
        subject: c.subject(),
        kind: "question".into(),
        class: c.class.clone(),
        default: c.decision.default.clone(),
        body: c.body(),
    }
}

fn numeric(s: &Section, field: &str) -> Option<f64> {
    s.status.fields.get(field)?.get("value")?.as_f64()
}

/// The floor's standing ask while the Lifecycle section is below its floor: the binding
/// condition it is filed under, and what it sends. `None` when the floor holds.
pub fn floor_ask(seen: &[Seen]) -> Option<(String, Message)> {
    let lc = seen.iter().find(|s| {
        s.section.kind == lifecycle::NAME && s.section.metadata.name == lifecycle::SECTION
    });
    let below = lc.is_some_and(|s| s.open().any(|c| c.type_ == lifecycle::BELOW_FLOOR));
    let lc = lc.filter(|_| below)?;
    let binding = lifecycle::BELOW_FLOOR.to_string();
    let rate = numeric(&lc.section, "goodput_rate_24h")
        .map_or("unmeasured".into(), |v| format!("{v:.1}/day"));
    let floor = lc
        .section
        .spec
        .get("goodput_rate_floor")
        .map_or("undeclared".into(), |t| t.value.to_string());
    let evidence = format!("goodput rate (24 h, unhalted): {rate}, floor {floor}\n");
    let default = "The world runs below the floor while the binding constraint is structural, and law-throughput-floor is amended to say so.";
    let body = format!(
        "## Question\nThe 24 h goodput rate is below the floor (law-throughput-floor). Does the world run below the floor while its binding constraint is structural?\n\n## Default\n{default}\n\n## Evidence\n{evidence}\n## What was read\nlaw-a-landing-stall-starts-a-repair, which replaced law-throughput-floor: it says what a stall starts and that a low daily rate halts nothing, not whether a rate below this floor is accepted while its cause is structural.\n\n## Class basis\nWhether the world runs below a statute's floor is policy (law-throughput-floor).\n"
    );
    let m = Message {
        mailbox: "operator".into(),
        subject: "goodput below the floor".into(),
        kind: "question".into(),
        class: Some("policy".into()),
        default: default.into(),
        body,
    };
    Some((binding, m))
}

fn level(v: f64) -> Value {
    json!({ "value": v, "window": "level" })
}

fn day(v: u64) -> Value {
    json!({ "value": v as f64, "window": "24h" })
}

fn condition(prev: Option<&Section>, type_: &str, on: bool, reason: &str, now: u64) -> Value {
    let status = if on { "True" } else { "False" };
    let want = if on {
        ConditionStatus::True
    } else {
        ConditionStatus::False
    };
    let since = prev
        .and_then(|s| {
            s.status
                .conditions
                .iter()
                .find(|c| c.type_ == type_ && c.status == want)
        })
        .map_or_else(|| format_rfc3339(now), |c| c.last_transition_time.clone());
    json!({ "type": type_, "status": status, "reason": reason, "lastTransitionTime": since })
}

/// One undelivered alarm as the Alarms section lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Undelivered {
    pub reference: String,
    pub kind: String,
    pub at: u64,
}

/// The attempt record's reading at `now`: what reached no one, and the 24 h counts.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AttemptReading {
    pub undelivered: Vec<Undelivered>,
    pub attempts: u64,
    pub delivered: u64,
    pub failed: u64,
    pub pages: u64,
}

/// The Alarms section as the snapshot shows it.
pub fn previous(seen: &[Seen]) -> Option<&Section> {
    seen.iter()
        .find(|s| s.section.kind == alarms::NAME && s.section.metadata.name == alarms::SECTION)
        .map(|s| &s.section)
}

/// The second at which the Alarms section next reaches its target latency: its recorded
/// observation plus the latency while that is inside it, otherwise a publish this pass starts it from `now`.
pub fn republish_at(seen: &[Seen], now: u64) -> u64 {
    let observed =
        previous(seen).and_then(|s| s.metadata.observed_at.as_deref().and_then(parse_rfc3339));
    observed
        .filter(|at| now.saturating_sub(*at) < TARGET_LATENCY_S)
        .unwrap_or(now)
        + TARGET_LATENCY_S
}

/// The Alarms section's status for this pass, and whether it is unchanged from `prev` and
/// observed inside the target latency (so it is not published).
pub fn status_of(prev: Option<&Section>, reading: &AttemptReading, now: u64) -> (Value, bool) {
    let open = &reading.undelivered;
    let status = json!({
        "observedGeneration": prev.and_then(|s| s.metadata.generation).unwrap_or(0),
        "conditions": [
            condition(prev, alarms::UNDELIVERED, !open.is_empty(), &format!("{} alarm(s) reached no one", open.len()), now),
        ],
        alarms::UNDELIVERED_OPEN: level(open.len() as f64),
        "attempts_24h": day(reading.attempts),
        "delivered_24h": day(reading.delivered),
        "failed_24h": day(reading.failed),
        "pages_sent_24h": day(reading.pages),
        "undelivered": open.iter().map(|a| json!({ "reference": a.reference, "kind": a.kind, "at": format_rfc3339(a.at) })).collect::<Vec<_>>(),
    });
    let unchanged = prev.is_some_and(|s| {
        let was = serde_json::to_value(&s.status).unwrap_or(Value::Null);
        let kept = s
            .metadata
            .observed_at
            .as_deref()
            .and_then(parse_rfc3339)
            .is_some_and(|t| now.saturating_sub(t) < TARGET_LATENCY_S);
        kept && was == status
    });
    (status, unchanged)
}

/// The Alarms section document for `status`, observed at `now`.
pub fn section_body(status: &Value, now: u64) -> Value {
    json!({
        "apiVersion": "spira/v1",
        "kind": alarms::NAME,
        "metadata": { "name": alarms::SECTION, "owner": alarms::OWNER, "observedAt": format_rfc3339(now), "target_latency": "5m", "max_age": "15m" },
        "status": status,
        "distance": { "fn": alarms::UNDELIVERED_OPEN, "open": 0.5, "close": 0.25 },
        "actions": [{
            "name": alarms::RETRY_DELIVERY, "class": "local", "step": "one failed alarm", "moves": alarms::UNDELIVERED_OPEN,
            "addresses": [alarms::UNDELIVERED], "expected_effect": -1.0, "horizon": "10m",
        }],
    })
}

/// What a page or the floor's ask sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Send {
    /// The attempt reference: `page:<section>:<conditions>` or `floor:<binding>`.
    pub reference: String,
    pub kind: String,
    pub message: Message,
    pub binding: Option<String>,
}

/// The `spira-lc` call that publishes `body` as the Alarms status against revision `rev`.
pub fn publish_argv(body: &Value, rev: &str) -> Vec<String> {
    [
        "section",
        "publish-status",
        "--actor",
        alarms::OWNER,
        "--expect-rev",
        rev,
        "--json",
        &body.to_string(),
    ]
    .map(String::from)
    .to_vec()
}

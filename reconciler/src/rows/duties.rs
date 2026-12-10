//! The structural duties that are rows of the one engine: each reads a gap in the owner's own
//! terms, takes one bounded step through the owner's own verb, and is judged by the gap it leaves.

use std::sync::{Arc, Mutex};

use reconciler_engine::core::RawStatus;
use reconciler_engine::table::{Awaiting, Judgement, Observation, Parts, Reads, Stepped};
use serde_json::json;

use super::reads_of;
use crate::{Check, Remedy};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duty {
    LcOrphans,
}

impl Duty {
    pub const ALL: [Duty; 1] = [Duty::LcOrphans];

    pub fn name(self) -> &'static str {
        "lc-orphans"
    }

    /// What its step acts on; the engine refuses a second row of the same one.
    pub fn resource(self) -> &'static str {
        "delivery-items"
    }

    /// The step's own name in the record.
    pub fn verb(self) -> &'static str {
        "requeue-item"
    }

    /// Units its gap is counted in.
    pub fn gap_unit(self) -> &'static str {
        "orphaned items"
    }

    fn reads(self) -> Reads {
        Reads {
            backstop: true,
            ..reads_of(self.name())
        }
    }

    fn measure(self, gaps: &[Check]) -> f64 {
        gaps.iter().map(|c| orphans_named(&c.raw)).sum()
    }
}

fn orphans_named(raw: &RawStatus) -> f64 {
    match raw {
        RawStatus::Gap { observed, .. } => observed.split_whitespace().count().max(1) as f64,
        _ => 0.0,
    }
}

fn acts(check: &Check) -> bool {
    !matches!(check.remedy, Remedy::Escalate)
}

/// A row over what `observe` reads: a gap is a check that reads `Gap`; a pass that may not act is
/// unknown, and one that finds no gap and cannot read some check is unreadable.
pub fn duty_row(
    duty: Duty,
    observe: impl Fn() -> Result<Vec<Check>, String> + Send + 'static,
    mut run: impl FnMut(&Check) + Send + 'static,
    judge_after_ms: u64,
) -> Parts {
    let seen: Arc<Mutex<Vec<Check>>> = Arc::default();
    let stepping = seen.clone();
    let row = Parts::named(duty.name())
        .desired(|| Some(json!(0)))
        .observe(move || {
            let checks = match observe() {
                Ok(checks) => checks,
                Err(why) => return Observation::Unknown(why),
            };
            let unreadable = checks.iter().find_map(|c| {
                if let RawStatus::Unobservable { reason } = &c.raw {
                    Some(reason.clone())
                } else {
                    None
                }
            });
            let gaps: Vec<Check> = checks
                .into_iter()
                .filter(|c| matches!(c.raw, RawStatus::Gap { .. }))
                .collect();
            if let (true, Some(why)) = (gaps.is_empty(), unreadable) {
                return Observation::Unreadable(why);
            }
            let size = duty.measure(&gaps);
            *seen.lock().unwrap_or_else(|p| p.into_inner()) = gaps;
            Observation::Known(json!(size))
        })
        .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
        .judge(judge_by_shrinkage)
        .reads(duty.reads());
    row.step(duty.resource(), move |gap| {
        let gaps = stepping.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(check) = gaps.iter().find(|c| acts(c)) {
            run(check);
        }
        Stepped {
            label: duty.verb().into(),
            expected_gap: (gap - 1.0).max(0.0),
            horizon_ms: judge_after_ms,
        }
    })
}

fn judge_by_shrinkage(awaiting: &Awaiting, now: f64) -> Judgement {
    if now <= awaiting.expected_gap {
        Judgement::Effective
    } else {
        Judgement::Ineffectual
    }
}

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
    Units,
    LcOrphans,
    BatchLanded,
    QueueMergeable,
    StrandedRuns,
    JunkRow,
    Disk,
    Cockpit,
    Release,
    UntaggedImages,
    QueueLockAge,
    EpicEdges,
    MainHealth,
}

impl Duty {
    pub const ALL: [Duty; 13] = [
        Duty::Units,
        Duty::LcOrphans,
        Duty::BatchLanded,
        Duty::QueueMergeable,
        Duty::StrandedRuns,
        Duty::JunkRow,
        Duty::Disk,
        Duty::Cockpit,
        Duty::Release,
        Duty::UntaggedImages,
        Duty::QueueLockAge,
        Duty::EpicEdges,
        Duty::MainHealth,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Duty::Units => "units",
            Duty::LcOrphans => "lc-orphans",
            Duty::BatchLanded => "batch-landed",
            Duty::QueueMergeable => "queue-mergeable",
            Duty::StrandedRuns => "queue-stranded-runs",
            Duty::JunkRow => "junk-row",
            Duty::Disk => "disk",
            Duty::Cockpit => "cockpit",
            Duty::Release => "release",
            Duty::UntaggedImages => "untagged-images",
            Duty::QueueLockAge => "queue-lock-age",
            Duty::EpicEdges => "epic-edges",
            Duty::MainHealth => "main-health",
        }
    }

    /// What its step acts on; the engine refuses a second row of the same one.
    pub fn resource(self) -> &'static str {
        match self {
            Duty::Units => "units",
            Duty::LcOrphans => "delivery-items",
            Duty::BatchLanded => "batches",
            Duty::QueueMergeable => "certified-branches",
            Duty::StrandedRuns => "ci-jobs",
            Duty::JunkRow => "ready-rows",
            Duty::Disk => "disk",
            Duty::Cockpit => "cockpit",
            Duty::Release => "release-checkout",
            Duty::UntaggedImages => "untagged-images",
            Duty::QueueLockAge => "queue-locks",
            Duty::EpicEdges => "epic-edges",
            Duty::MainHealth => "main-branch",
        }
    }

    /// Whether the owner has a verb that closes this gap; a duty without one is measured and handed to Ops.
    pub fn declares_step(self) -> bool {
        !matches!(
            self,
            Duty::Release | Duty::UntaggedImages | Duty::QueueLockAge | Duty::MainHealth
        )
    }

    /// The step's own name in the record.
    pub fn verb(self) -> &'static str {
        match self {
            Duty::Units => "start-unit",
            Duty::LcOrphans => "requeue-item",
            Duty::BatchLanded => "land-batch",
            Duty::QueueMergeable => "eject-branch",
            Duty::StrandedRuns => "rerun-job",
            Duty::JunkRow => "drop-row",
            Duty::Disk => "prune-path",
            Duty::Cockpit => "rebuild-cockpit",
            Duty::EpicEdges => "convert-edge",
            Duty::Release | Duty::UntaggedImages | Duty::QueueLockAge | Duty::MainHealth => {
                "none declared"
            }
        }
    }

    /// Units its gap is counted in.
    pub fn gap_unit(self) -> &'static str {
        match self {
            Duty::Units => "units not running",
            Duty::LcOrphans => "orphaned items",
            Duty::BatchLanded => "unlanded green batches",
            Duty::QueueMergeable => "unmergeable certified branches",
            Duty::StrandedRuns => "stranded jobs",
            Duty::JunkRow => "junk rows",
            Duty::Disk => "percentage points under the floor",
            Duty::Cockpit => "missing sessions or dashboards",
            Duty::Release => "checkouts off the activated release",
            Duty::UntaggedImages => "dangling images over the cap",
            Duty::QueueLockAge => "queue locks past their bound",
            Duty::EpicEdges => "blocks edges onto open epics",
            Duty::MainHealth => "fences red on the landing ref",
        }
    }

    fn reads(self, units: &[String]) -> Reads {
        match self {
            Duty::Units => Reads {
                units: units.to_vec(),
                backstop: true,
                ..Reads::default()
            },
            Duty::StrandedRuns => Reads {
                forge: ["job_queued", "job_left_queue"].map(String::from).to_vec(),
                backstop: true,
                ..Reads::default()
            },
            Duty::Disk
            | Duty::Cockpit
            | Duty::Release
            | Duty::UntaggedImages
            | Duty::QueueLockAge
            | Duty::MainHealth => Reads::backstop_only(),
            _ => Reads {
                backstop: true,
                ..reads_of(self.name())
            },
        }
    }

    fn measure(self, gaps: &[Check]) -> f64 {
        match self {
            Duty::Disk => gaps.iter().map(|c| shortfall_pct(&c.raw)).sum(),
            Duty::LcOrphans => gaps.iter().map(|c| orphans_named(&c.raw)).sum(),
            _ => gaps.len() as f64,
        }
    }

    /// One step runs the remedy of one gap, except a path under its floor, which takes one prune step each.
    fn steps_each(self) -> bool {
        self == Duty::Disk
    }
}

/// `desired` reads `>= F% free` and `observed` `N% free`.
fn shortfall_pct(raw: &RawStatus) -> f64 {
    let RawStatus::Gap {
        desired, observed, ..
    } = raw
    else {
        return 0.0;
    };
    let pct = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_digit() || *c == '-')
            .collect::<String>()
            .parse::<f64>()
            .ok()
    };
    match (pct(desired), pct(observed)) {
        (Some(floor), Some(free)) => (floor - free).max(1.0),
        _ => 1.0,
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
    units: &[String],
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
        .reads(duty.reads(units));
    if !duty.declares_step() {
        return row.no_step(duty.resource());
    }
    row.step(duty.resource(), move |gap| {
        let gaps = stepping.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut actionable = gaps.iter().filter(|c| acts(c));
        if duty.steps_each() {
            actionable.for_each(&mut run);
        } else if let Some(check) = actionable.next() {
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

/// A wait whose recorded time has passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElapsedWait {
    pub bead: String,
    pub until: u64,
}

/// The hold-lift row: an elapsed wait the no-progress breaker has not tripped is lifted, one hold a step.
pub fn hold_lift_row(
    observe: impl Fn() -> Result<Vec<ElapsedWait>, String> + Send + 'static,
    mut lift: impl FnMut(&ElapsedWait) + Send + 'static,
    judge_after_ms: u64,
) -> Parts {
    let seen: Arc<Mutex<Vec<ElapsedWait>>> = Arc::default();
    let stepping = seen.clone();
    Parts::named("hold-lift")
        .desired(|| Some(json!(0)))
        .observe(move || match observe() {
            Ok(waits) => {
                let size = waits.len();
                *seen.lock().unwrap_or_else(|p| p.into_inner()) = waits;
                Observation::Known(json!(size))
            }
            Err(why) => Observation::Unknown(why),
        })
        .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
        .step("holds", move |gap| {
            if let Some(wait) = stepping.lock().unwrap_or_else(|p| p.into_inner()).first() {
                lift(wait);
            }
            Stepped {
                label: "lift-wait".into(),
                expected_gap: (gap - 1.0).max(0.0),
                horizon_ms: judge_after_ms,
            }
        })
        .judge(judge_by_shrinkage)
        .reads(Reads {
            backstop: true,
            ..reads_of("hold-lift")
        })
}

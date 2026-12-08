//! The duty rows over the real world: each observes through the same readers the structural
//! pass's checks used and steps through the remedy the check named.

use std::collections::BTreeSet;
use std::sync::Arc;

use reconciler_engine::table::Parts;

use super::duties::{duty_row, hold_lift_row, Duty};
use crate::{Check, Config};

/// Where a row finds the world each time it looks: a configuration read afresh, and the
/// repositories whose queued-job deadline has fallen due.
#[derive(Clone)]
pub struct World {
    pub config: Arc<dyn Fn() -> Result<Config, String> + Send + Sync>,
    pub stranded_due: Arc<dyn Fn() -> BTreeSet<String> + Send + Sync>,
}

impl World {
    /// A configuration a pass may act under, or why it may not.
    fn acting(&self) -> Result<Config, String> {
        let cfg = (self.config)()?;
        match crate::held(&cfg) {
            Some(why) => Err(why),
            None => Ok(cfg),
        }
    }

    fn checks(&self, duty: Duty) -> Result<Vec<Check>, String> {
        let mut cfg = self.acting()?;
        Ok(match duty {
            Duty::Units => crate::observe_units(&cfg),
            Duty::LcOrphans => vec![crate::observe_lc_orphans(&cfg)],
            Duty::BatchLanded => crate::observe_landed_batches(&cfg),
            Duty::QueueMergeable => crate::observe_queue_mergeable(&cfg),
            Duty::StrandedRuns => {
                cfg.stranded_due = (self.stranded_due)();
                crate::observe_queue_stranded_runs(&cfg)
            }
            Duty::JunkRow => crate::observe_junk_rows(&cfg),
            Duty::Disk => crate::observe_disk(&cfg),
            Duty::Cockpit => vec![crate::observe_cockpit(&cfg)],
            Duty::Release => vec![crate::observe_release(&cfg)],
            Duty::UntaggedImages => crate::observe_untagged_images(&cfg),
            Duty::QueueLockAge => crate::observe_queue_lock_age(&cfg),
            Duty::EpicEdges => crate::observe_epic_edges(&cfg),
            Duty::MainHealth => crate::observe_main_health(&cfg),
        })
    }

    fn remedy(&self, check: &Check) {
        let Ok(cfg) = self.acting() else { return };
        let steps: Vec<(String, Vec<String>)> = check
            .remedy
            .steps()
            .into_iter()
            .map(|(program, args)| {
                (
                    program.to_string(),
                    args.into_iter().map(String::from).collect(),
                )
            })
            .collect();
        crate::perform_remedy(&cfg, &steps);
    }
}

/// Every duty row but the fleet's, over `world`. A step is judged `judge_after_ms` after it is taken.
pub fn duties(world: &World, judge_after_ms: u64) -> Result<Vec<Parts>, String> {
    let units = crate::declared_units(&(world.config)()?);
    let mut rows: Vec<Parts> = Duty::ALL
        .into_iter()
        .map(|duty| {
            let (looks, acts) = (world.clone(), world.clone());
            duty_row(
                duty,
                &units,
                move || looks.checks(duty),
                move |check| acts.remedy(check),
                judge_after_ms,
            )
        })
        .collect();
    let (looks, acts) = (world.clone(), world.clone());
    rows.push(hold_lift_row(
        move || crate::elapsed_waits(&looks.acting()?),
        move |wait| {
            if let Ok(cfg) = acts.acting() {
                crate::lift_wait(&cfg, wait);
            }
        },
        judge_after_ms,
    ));
    Ok(rows)
}

//! The duty rows over the real world: each observes through the same readers the structural
//! pass's checks used and steps through the remedy the check named.

use std::sync::Arc;

use reconciler_engine::table::Parts;

use super::duties::{duty_row, Duty};
use crate::{Check, Config};

/// Where a row finds the world each time it looks: a configuration read afresh.
#[derive(Clone)]
pub struct World {
    pub config: Arc<dyn Fn() -> Result<Config, String> + Send + Sync>,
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
        let cfg = self.acting()?;
        Ok(match duty {
            Duty::LcOrphans => vec![crate::observe_lc_orphans(&cfg)],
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
    let rows: Vec<Parts> = Duty::ALL
        .into_iter()
        .map(|duty| {
            let (looks, acts) = (world.clone(), world.clone());
            duty_row(
                duty,
                move || looks.checks(duty),
                move |check| acts.remedy(check),
                judge_after_ms,
            )
        })
        .collect();
    Ok(rows)
}

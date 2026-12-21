//! The host that reads the live store, units and scheduler through strand and runs its requests.

use deciders::strand_check::{Classified, Episodes};
use spira_pub::report::Reporter;

use crate::Host;

#[derive(Default)]
pub struct Real;

/// strand's configuration from the one config door, read afresh for each message.
fn config() -> Result<strand::config::Config, String> {
    strand::config::Config::resolve(&strand::config::Live::load())
}

/// The claimable set under one partition's predicate, from spira-claim in this process; a non-zero
/// code is `Err`.
fn ready_in_process(
    labels: &str,
    exclude: &[String],
) -> Result<std::collections::HashSet<String>, String> {
    let argv = [
        "ready-count".to_string(),
        labels.to_string(),
        exclude.join(","),
        "--json".to_string(),
    ];
    let o = spira_claim::cli::dispatch_in(&argv, &mut std::io::empty(), &|k| std::env::var(k).ok());
    if o.code != 0 {
        return Err(format!(
            "spira-claim ready-count {labels}: exit {}: {}",
            o.code,
            o.err.trim()
        ));
    }
    strand::probe::ready_ids(&o.out).map_err(|e| format!("spira-claim ready-count {labels}: {e}"))
}

impl Host for Real {
    fn classified(&self, now_s: i64) -> Result<Classified, String> {
        let cfg = config()?;
        let _one_view = spira_claim::store::TickView::begin();
        let c = strand::check::classify_live(&cfg, &ready_in_process)?;
        let snooze = spira_claim::store::TickView::next_due(now_s);
        Ok(crate::wire(&c, snooze))
    }

    fn clear_alarm(&self, key: &str) -> Result<(), String> {
        strand::check::clear_alarm(&Reporter::new("strand"), key)
    }

    fn record(&self, episodes: &Episodes) -> Result<(), String> {
        record(&config()?, episodes)
    }
}

/// Writes the decider's episodes where `strand condition` and `strand report` read them.
pub fn record(cfg: &strand::config::Config, episodes: &Episodes) -> Result<(), String> {
    let st: strand::state::State = episodes
        .iter()
        .map(|(k, e)| {
            (
                k.clone(),
                strand::model::StateEntry {
                    first: e.first,
                    acted: e.acted,
                    escalated: e.escalated,
                },
            )
        })
        .collect();
    strand::check::record(cfg, &st)
}

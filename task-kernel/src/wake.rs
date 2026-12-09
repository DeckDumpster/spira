//! The wake a row declares: what it reads, the files and units it watches, its topics and its period.

use std::path::PathBuf;

use crate::topics::topics_for;
use crate::{Duty, Settings, Task};

/// Row `t`'s wake under `s`, with the files whose arrival is a cause of its own and the ones whose change is not.
pub fn of<S: Settings, E>(
    t: &Task<S, E>,
    s: &S,
    arrivals: Vec<PathBuf>,
    ignored: Vec<PathBuf>,
) -> runtime::Wake {
    runtime::Wake {
        reads: t.reads.prefixes().to_vec(),
        files: (t.files)(s),
        arrivals,
        ignored,
        units: (t.units)(s),
        forge: t.forge.to_vec(),
        topics: topics_for(t, s),
        min_gap_ms: (t.cadence_ms)(s),
        period_ms: t
            .period
            .filter(|p| p.duty != Duty::Backstop)
            .map(|p| (p.every)(s)),
        backstop_ms: t
            .period
            .filter(|p| p.duty == Duty::Backstop)
            .map(|p| (p.every)(s)),
        ..Default::default()
    }
}

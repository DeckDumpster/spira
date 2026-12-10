//! `content.close`'s row: its decision is the `content.close` decider's, called on the decider
//! contract; here are the runners that read the halt stamp and call the store for it.

use std::collections::BTreeMap;

use decider::{Decider, Values};
pub use deciders::content_close::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the event head it declares read by the scheduler.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "content.close.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("content.close/boot", STREAM, EventKind::new(TICK, ""))
}

/// The store's dry run as closes: each `would close <id> (<why>)` line, and each
/// `would withdraw ask <id> (<why>)` line under the ask's id. The reason is the store's own,
/// written when it closes the id.
pub fn parse_dry_run(out: &str) -> Vec<Close> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim();
            l.strip_prefix("would close ")
                .or_else(|| l.strip_prefix("would withdraw ask "))
        })
        .map(|rest| {
            let (id, why) = rest.split_once(' ').unwrap_or((rest, ""));
            let why = why
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .to_string();
            Close {
                id: id.to_string(),
                reason: why.clone(),
                why,
            }
        })
        .collect()
}

/// The runner of [`OBSERVE`], by `input`, answering nothing but the halt while the world is
/// halted: `head:<N>` answers that head; `since:<N> [<id>…]` is the store's incremental dry
/// run, with those ids named. A cannot-tell on the ask or epic half still lists the work closes,
/// as the store's own pass does.
pub fn observe(
    lc: &spira_store::lc_call::LcClient,
    run_dir: &std::path::Path,
    input: &str,
) -> Result<String, String> {
    if run_dir.join("world.halted").exists() {
        return serde_json::to_string(&Snapshot {
            world_halted: true,
            ..Snapshot::default()
        })
        .map_err(|e| e.to_string());
    }
    if let Some(head) = input.strip_prefix("head:") {
        let head = head
            .parse::<u64>()
            .map_err(|_| format!("{OBSERVE}: unknown input {input:?}"))?;
        return serde_json::to_string(&Snapshot {
            through_seq: Some(head),
            ..Snapshot::default()
        })
        .map_err(|e| e.to_string());
    }
    let mut words = input.split(' ');
    let since = words
        .next()
        .and_then(|w| w.strip_prefix("since:"))
        .and_then(|n| n.parse::<u64>().ok())
        .ok_or_else(|| format!("{OBSERVE}: unknown input {input:?}"))?
        .to_string();
    let named: Vec<String> = words.map(String::from).collect();
    if named.iter().any(|id| id.is_empty() || id.starts_with('-')) {
        return Err(format!("{OBSERVE}: unknown input {input:?}"));
    }
    let mut argv = vec!["reconcile-content", "--dry-run", "--since-seq", &since];
    argv.extend(named.iter().map(String::as_str));
    let r = lc
        .within(spira_store::lc_call::SWEEP_DEADLINE)
        .call(&argv)
        .map_err(String::from)?;
    let cannot_tell = match r.code {
        0 => None,
        spira_store::lc_call::CANNOT_TELL
            if r.out.contains("would close") || r.out.contains("reconcile-content: ") =>
        {
            Some(r.why())
        }
        _ => {
            return Err(format!(
                "reconcile-content --dry-run: exit {}: {}",
                r.code,
                r.why()
            ))
        }
    };
    let through_seq = r
        .out
        .lines()
        .find_map(|l| l.trim().strip_prefix("through-seq: "))
        .and_then(|n| n.trim().parse().ok());
    serde_json::to_string(&Snapshot {
        pass: Pass::Since,
        through_seq,
        named,
        work: parse_dry_run(&r.out),
        cannot_tell,
        ..Snapshot::default()
    })
    .map_err(|e| e.to_string())
}

/// The runner of [`SKEW_CHECK`]: the store's `skew-check`; exit 3 (the planes disagree) fails it.
pub fn skew_check(lc: &spira_store::lc_call::LcClient) -> Result<String, String> {
    lc.answer(&["skew-check"]).map_err(String::from)
}

/// The runner of [`CLOSE`]: the store's `reconcile-content --apply <id>`, which re-derives the
/// close for that one id behind its own skew guard and writes it with its own reason. An id the
/// store no longer lists is already closed, which is success (the idempotency rule).
pub fn close(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let c: Close = serde_json::from_str(input).map_err(|e| format!("close input: {e}"))?;
    if c.id.is_empty() || c.id.starts_with('-') {
        return Err(format!("{}: not a bead id", c.id));
    }
    let r = lc
        .within(spira_store::lc_call::SWEEP_DEADLINE)
        .call(&["reconcile-content", "--apply", c.id.as_str()])
        .map_err(|e| format!("{}: {e}", c.id))?;
    match r.code {
        0 => Ok(c.id),
        _ => Err(format!("{}: exit {}: {}", c.id, r.code, r.why())),
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("through_seq"),
    runtime::rows::Part::Map {
        name: "beads",
        drop: &[],
    },
    runtime::rows::Part::Field("pending"),
];

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["lifecycle/", "planning/", "asks/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                observe(&crate::lc(e), e.run_dir(), &s.input)
            }),
            (SKEW_CHECK, |e, _, _| skew_check(&crate::lc(e))),
            (CLOSE, |e, _, s| close(&crate::lc(e), &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("content.close.close", runtime::pools::EffectClass::Store),
    ("content.close.observe", runtime::pools::EffectClass::Store),
    (
        "content.close.skew_check",
        runtime::pools::EffectClass::Store,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tux4yrj)]
    #[test]
    fn the_dry_run_parses_each_would_close_and_would_withdraw_line_and_skips_the_rest() {
        let out = "scanning\nwould close sp-1 (landed)\n  would withdraw ask ask-2 (work item sp-1 LANDED)\nwould close sp-3\nnoise would close sp-9 (x)\n";
        let c = |id: &str, why: &str| Close {
            id: id.into(),
            why: why.into(),
            reason: why.into(),
        };
        assert_eq!(
            parse_dry_run(out),
            [
                c("sp-1", "landed"),
                c("ask-2", "work item sp-1 LANDED"),
                c("sp-3", "")
            ]
        );
    }
}

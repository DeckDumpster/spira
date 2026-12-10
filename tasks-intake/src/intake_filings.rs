//! `intake.filings`'s row: the decision is the `intake-filings` decider's, called on the decider
//! contract with the store's live items as a declared fact. Here are the observe, which lists
//! each host's outbox over ssh and parses the filings, the runners that file and append to a
//! bead, and the acknowledgement that moves a filing on its host.

use std::collections::BTreeMap;

use crate::Host as HostEffects;
use decider::{Decider, Values};
pub use deciders::intake_filings::*;
use filings_collect::World;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the live read it declares made by the scheduler. An
/// observing task's applies are shadowed and never answer, so none is kept in flight.
pub fn registration(pinned: &BTreeMap<String, String>, observing: bool) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Config {
        observing,
        ..Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"))
    };
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "intake.filings.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("intake.filings/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "beads",
        drop: &[],
    },
    runtime::rows::Part::Field("applied"),
    runtime::rows::Part::Field("inflight"),
    runtime::rows::Part::Field("acking"),
    runtime::rows::Part::Field("alarmed"),
    runtime::rows::Part::Field("watch"),
];

fn lib_host(h: &Host) -> filings_collect::Host {
    filings_collect::Host {
        name: h.name.clone(),
        ssh: h.ssh.clone(),
        home: h.home.clone(),
    }
}

fn lib_filing(f: &Filing) -> filings_collect::Filing {
    let action = if f.action == "append" {
        filings_collect::Action::Append
    } else {
        filings_collect::Action::Open
    };
    filings_collect::Filing {
        class: f.class.clone(),
        action,
        repo: f.repo.clone(),
        title: f.title.clone(),
        body: f.body.clone(),
    }
}

fn real<E: HostEffects>(e: &E) -> filings_collect::real::Real {
    filings_collect::real::Real::over(spira_store::lc_call::LcClient::socket(e.lc_socket()))
}

/// `intake.filings.observe`, which the host program runs: each host's outbox through `w`, the
/// unapplied filings parsed.
pub fn observe(w: &dyn World, input: &str) -> Result<String, String> {
    let input: ObserveInput =
        serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))?;
    let hosts = filings_collect::parse_hosts(
        input
            .config
            .get("SPIRA_FILINGS_HOSTS")
            .map(String::as_str)
            .unwrap_or(""),
    )?;
    let mut outbox = BTreeMap::new();
    for h in &hosts {
        let listed = w.list(h).map(|names| {
            names
                .into_iter()
                .map(|name| {
                    let at = format!("{}/{name}", h.name);
                    let filing = if !name.ends_with(".json") {
                        Err("not a filing name".to_string())
                    } else if input.skip.contains(&at) {
                        Err("applied; not read again".to_string())
                    } else {
                        w.read(h, &name)
                            .and_then(|t| filings_collect::parse_filing(&t))
                            .map(|f| Filing {
                                class: f.class,
                                action: if f.action == filings_collect::Action::Append {
                                    "append"
                                } else {
                                    "open"
                                }
                                .into(),
                                repo: f.repo,
                                title: f.title,
                                body: f.body,
                            })
                    };
                    Outboxed { name, filing }
                })
                .collect()
        });
        outbox.insert(h.name.clone(), listed);
    }
    let hosts = hosts
        .into_iter()
        .map(|h| Host {
            name: h.name,
            ssh: h.ssh,
            home: h.home,
        })
        .collect();
    serde_json::to_string(&Snapshot { hosts, outbox })
    .map_err(|e| e.to_string())
}

/// `intake.filings.file`: a new builder bead; answers its id under its key.
pub fn run_file<E: HostEffects>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let a: Apply = serde_json::from_str(&s.input).map_err(|e| format!("file input: {e}"))?;
    let id = real(e).file(&lib_filing(&a.filing), &a.body)?;
    serde_json::to_string(&Filed { key: a.key, id }).map_err(|e| e.to_string())
}

/// `intake.filings.append`: the filing appended to its open bead.
pub fn run_append<E: HostEffects>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let a: Apply = serde_json::from_str(&s.input).map_err(|e| format!("append input: {e}"))?;
    let id = a.bead.ok_or("an append names no bead")?;
    real(e)
        .append(
            &id,
            &a.body,
            &format!("filings-collect: {} from {}", a.name, a.host.name),
        )
        .map(|()| id)
}

/// `intake.filings.ack`, which the host program runs: the filing moved through `w` from the
/// host's outbox to its acked directory.
pub fn ack(w: &dyn World, input: &str) -> Result<String, String> {
    let a: Ack = serde_json::from_str(input).map_err(|e| format!("ack input: {e}"))?;
    w.ack(&lib_host(&a.host), &a.name)
        .map(|()| format!("{}/{}", a.host.name, a.name))
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: HostEffects> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/"],
            looks: &["planning/", "readiness/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: Some(task_kernel::Period::new(
            task_kernel::Duty::Poll,
            "the outboxes are on other hosts, read over ssh",
            |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        )),
        effects: EFFECTS,
        runners: &[(FILE, run_file), (APPEND, run_append)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS), s.observing(NAME)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("intake.filings.ack", runtime::pools::EffectClass::Host),
    ("intake.filings.append", runtime::pools::EffectClass::Store),
    ("intake.filings.file", runtime::pools::EffectClass::Store),
    ("intake.filings.observe", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ti6v3g9)]
    #[test]
    fn every_carry_field_survives_the_row_codec() {
        let mut carry = Carry {
            beads: [("h/c".to_string(), "sp-1".to_string())].into(),
            applied: ["h/a".to_string()].into(),
            inflight: [("h/i".to_string(), "file".to_string())].into(),
            acking: ["h/k".to_string()].into(),
            alarmed: ["h/l".to_string()].into(),
            watch: Default::default(),
        };
        carry.watch.seeded = true;
        let body = serde_json::to_string(&carry).unwrap();
        let rows = runtime::rows::split(&body, ROW_PARTS);
        let back: Carry = serde_json::from_str(&runtime::rows::join(&rows, ROW_PARTS)).unwrap();
        assert_eq!(back, carry);
    }

    #[test_id(tl7uarv)]
    #[test]
    fn a_rows_cadence_is_read_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build() {
        use crate::tests::{pins, Nowhere, Pins};
        let row = Row::<Pins, Nowhere>::TASK;
        let keys = row.keys.concat();
        let s = pins(&keys, &[(CADENCE_KEY, "4242")]);
        assert_eq!((row.cadence_ms)(&s), 4_242_000);
        let mut lacking = pins(&keys, &[]);
        lacking.0.remove("SPIRA_FILINGS_HOSTS");
        assert!(std::panic::catch_unwind(|| (row.build)(&lacking)).is_err());
    }
}

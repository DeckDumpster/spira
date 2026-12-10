//! `sift`'s row: its decision is the `sift` decider's, called on the decider contract; here are
//! the runners that read git, the identity pages and the registry for it and make the writes it
//! asks for.

use std::collections::BTreeMap;
use std::path::Path;

mod sifts;
use decider::Decider;
pub use deciders::sift::*;
use runtime::event::*;
pub use sifts::{observe_repo, Reads};
use spira_store::lc_call::LcClient;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the pool it declares read by the scheduler.
pub fn registration(pinned: BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "sift.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, Config { pinned }, wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("sift/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "beads",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "pending",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "sent",
        drop: &[],
    },
];

// The runners.

/// What the runners the git program runs reach outside themselves through.
pub struct Ports<'a> {
    pub lc_socket: &'a Path,
    pub run_dir: &'a Path,
    pub refs: &'a spira_pub::refs::RefBus,
}

fn client(socket: &Path, deadline_ms: u64) -> LcClient {
    LcClient::socket(socket).within(std::time::Duration::from_millis(deadline_ms))
}

fn registry(pinned: &BTreeMap<String, String>) -> Result<spira_config::repos::Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let env: BTreeMap<String, String> = std::env::vars().chain(pinned.clone()).collect();
    Ok(spira_config::repos::Registry::from_env(env, &home))
}

/// `sift.observe`: every screened repository's facts. A repository that cannot be read is left
/// out (its pass waits); when none can be, the probe fails.
pub fn observe(e: &Ports, input: &str) -> Result<String, String> {
    let req: ObserveIn = serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: {e}"))?;
    let pool = req.pool.as_deref().ok_or_else(|| {
        format!(
            "{OBSERVE}: the pool could not be read: {}",
            req.unread
                .as_deref()
                .unwrap_or("the scheduler handed over none")
        )
    })?;
    let pool: Vec<serde_json::Value> = serde_json::from_str(pool)
        .map_err(|e| format!("{OBSERVE}: the pool is unreadable: {e}"))?; // BDQ_READ_CONSIDERED="the decider's declared control-store read, handed over"
    let secs = req
        .pinned
        .get("SPIRA_LC_TIMEOUT")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(5);
    let lc = client(e.lc_socket, secs * 1000);
    let views = store_view::Projection::hot(lc.clone())?;
    let reg = registry(&req.pinned)?;
    let run = req
        .pinned
        .get("SPIRA_RUN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| e.run_dir.to_path_buf());
    let pin = |k: &str| req.pinned.get(k).cloned().unwrap_or_default();
    let (wiki, projects) = (pin("SPIRA_WIKI"), pin("SPIRA_IDENTITY_PROJECTS"));
    let reads = sifts::Reads {
        lc: &lc,
        views: &views,
        reg: &reg,
        wiki: &wiki,
        identity_projects: &projects,
        work: run.join("sift"),
        refs: e.refs,
        pool,
        now_ms: req.now_ms,
    };
    let mut snap = Snapshot::default();
    let mut failed = vec![];
    let repos = sifts::screened_repos(&reg);
    for (name, local) in &repos {
        match sifts::observe_repo(&reads, name, *local) {
            Ok(mut f) => {
                f.read_at_ms = req.now_ms;
                snap.repos.insert(name.clone(), f);
            }
            Err(err) => failed.push(format!("{name}: {err}")),
        }
    }
    if !repos.is_empty() && snap.repos.is_empty() {
        return Err(format!(
            "no repository could be read: {}",
            failed.join("; ")
        ));
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn write_of(input: &str, what: &str) -> Result<Write, String> {
    serde_json::from_str(input).map_err(|e| format!("{what}: {e}"))
}

/// `sift.fetch_base`: the repository's base remote, fetched so the next probe judges against it.
pub fn fetch_base(refs: &spira_pub::refs::RefBus, input: &str) -> Result<String, String> {
    let reg = registry(&BTreeMap::new())?;
    let local = sifts::screened_repos(&reg)
        .into_iter()
        .find(|(n, _)| n == input)
        .map(|(_, l)| l)
        .ok_or_else(|| format!("{FETCH_BASE}: {input} is not a screened repository"))?;
    if local {
        return Err(format!(
            "{FETCH_BASE}: {input} lands on a local ref and has no remote"
        ));
    }
    sifts::fetch_repo_base(refs, &reg, input, local).map(|()| format!("fetched {input}"))
}

pub fn note<E: crate::Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, NOTE)?;
    sifts::lc_note(&client(e.lc_socket(), spec.deadline_ms), &w.id, &w.text)
        .map(|()| format!("noted {}", w.id))
}

/// `sift.send_back`: the send-back's logs copied into the run directory, then the send-back.
pub fn send_back(e: &Ports, input: &str, deadline_ms: u64) -> Result<String, String> {
    let w = write_of(input, SEND_BACK)?;
    let lc = client(e.lc_socket, deadline_ms);
    sifts::keep_sift_logs(&lc, e.run_dir, &w.id, &w.text);
    sifts::lc_gate_red(&lc, &w.id, &w.tip, &w.text)?;
    let fact = if w.brief.is_empty() {
        Ok(())
    } else {
        sifts::lc_send_back_fact(&lc, &w.id, &w.tip, &w.brief)
    };
    if let Err(e) = fact {
        eprintln!(
            "{SEND_BACK}: {} is sent back; its send-back fact was not recorded: {e}",
            w.id
        );
    }
    Ok(format!("sent {} back", w.id))
}

pub fn record_pass<E: crate::Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, RECORD_PASS)?;
    let mut said = Vec::new();
    sifts::lc_sifted(
        &client(e.lc_socket(), spec.deadline_ms),
        &w.id,
        &w.tip,
        &mut said,
    )?;
    Ok(String::from_utf8_lossy(&said).trim().to_string()).map(|s| {
        if s.is_empty() {
            format!("sifted {} at {}", w.id, w.tip)
        } else {
            s
        }
    })
}

pub fn supersede<E: crate::Host>(e: &E, spec: &EffectSpec) -> Result<String, String> {
    let w = write_of(&spec.input, SUPERSEDE)?;
    sifts::lc_supersede(&client(e.lc_socket(), spec.deadline_ms), &w.id, &w.keeper)
        .map(|()| format!("{} superseded by {}", w.id, w.keeper))
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: row_files::<S>,
        units: |_| vec![],
        forge: &[],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            task_kernel::topics::SPIRA_BRANCH_TOPICS,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (NOTE, |e, _, s| note(e, s)),
            (RECORD_PASS, |e, _, s| record_pass(e, s)),
            (SUPERSEDE, |e, _, s| supersede(e, s)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("sift.fetch_base", runtime::pools::EffectClass::Git),
    ("sift.note", runtime::pools::EffectClass::Store),
    ("sift.observe", runtime::pools::EffectClass::Git),
    ("sift.record_pass", runtime::pools::EffectClass::Store),
    ("sift.send_back", runtime::pools::EffectClass::Store),
    ("sift.supersede", runtime::pools::EffectClass::Store),
];

fn row_files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    [
        task_kernel::decide::watched::<Decide, S>(s),
        identity_files(s),
    ]
    .concat()
}

fn identity_files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let Some(rel) = s
        .task_config()
        .get("SPIRA_IDENTITY_PROJECTS")
        .filter(|r| !r.is_empty())
    else {
        return vec![];
    };
    task_kernel::dirs::dirs_to_depth(&s.wiki().join(rel), 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Wiki {
        wiki: std::path::PathBuf,
        config: BTreeMap<String, String>,
    }

    impl task_kernel::Settings for Wiki {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.config
        }
        fn run_dir(&self) -> &std::path::Path {
            std::path::Path::new("run")
        }
        fn queue_dir(&self) -> &std::path::Path {
            std::path::Path::new("queue")
        }
        fn repo_map(&self) -> &std::path::Path {
            std::path::Path::new("map-of-repos")
        }
        fn wiki(&self) -> &std::path::Path {
            &self.wiki
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    #[test_id(tq4mb9y)]
    #[test]
    fn a_change_to_the_repository_map_the_wiki_or_an_identity_project_directory_wakes_the_row() {
        let dir = testkit::TempDir::new("sift-watch");
        let wiki = dir.path().join("wiki");
        std::fs::create_dir_all(wiki.join("proj/one/deep")).unwrap();
        std::fs::create_dir_all(wiki.join("other")).unwrap();
        let settings = |projects: &str| Wiki {
            wiki: wiki.clone(),
            config: [("SPIRA_IDENTITY_PROJECTS".to_string(), projects.to_string())].into(),
        };
        let files = |s: &Wiki| {
            let mut f = row_files(s);
            f.sort();
            f
        };
        assert_eq!(
            files(&settings("proj")),
            [
                wiki.clone(),
                wiki.join("proj"),
                wiki.join("proj/one"),
                std::path::PathBuf::from("map-of-repos"),
            ]
        );
        assert_eq!(
            files(&settings("")),
            [wiki.clone(), std::path::PathBuf::from("map-of-repos")]
        );
    }

    /// `sift::machine::Sifted` standing at `s`: the events that lead there.
    fn machine_at(id: &str, s: Sifted) -> sift::machine::Sifted {
        use sift::machine::{Recorded, SiftEvent};
        let mut m = sift::machine::Sifted::new(id);
        let tip = String::new();
        let mut push = |e: SiftEvent| m.events.push(Recorded { event: e, at: 0 });
        let sent = |n: u32| SiftEvent::SentBack {
            n,
            tip: String::new(),
            reason: String::new(),
        };
        match s {
            Sifted::Unrecorded => {}
            Sifted::Screened => push(SiftEvent::Screened { tip }),
            Sifted::SentBack(n) => (1..=u32::from(n)).for_each(|n| push(sent(n))),
            Sifted::Capped => {
                (1..=sift::SEND_BACK_CAP).for_each(|n| push(sent(n)));
                push(SiftEvent::Capped { tip });
            }
            Sifted::Mending => push(SiftEvent::Mending {
                tip,
                bead: String::new(),
            }),
        }
        m
    }

    #[test_id(tb3nq8w)]
    #[test]
    fn the_decider_s_table_of_moves_accepts_exactly_the_moves_the_sift_crate_s_machine_accepts() {
        use sift::machine::SiftEvent;
        let states = [
            Sifted::Unrecorded,
            Sifted::Screened,
            Sifted::SentBack(1),
            Sifted::SentBack(2),
            Sifted::SentBack(3),
            Sifted::Capped,
            Sifted::Mending,
        ];
        for from in states {
            for to in states {
                let tip = String::new();
                let event = match to {
                    Sifted::Unrecorded => continue,
                    Sifted::Screened => SiftEvent::Screened { tip },
                    Sifted::SentBack(n) => SiftEvent::SentBack {
                        n: u32::from(n),
                        tip,
                        reason: String::new(),
                    },
                    Sifted::Capped => SiftEvent::Capped { tip },
                    Sifted::Mending => SiftEvent::Mending {
                        tip,
                        bead: String::new(),
                    },
                };
                assert_eq!(
                    record("b", from, to).is_ok(),
                    machine_at("b", from).refusal(&event).is_none(),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test_id(tx2fk6h)]
    #[test]
    fn the_names_the_decider_shares_with_the_machine_the_kit_and_the_batchers_are_the_ones_they_use(
    ) {
        assert_eq!(u32::from(SEND_BACK_CAP), sift::SEND_BACK_CAP);
        assert_eq!(INFRA_FAULT, sift::INFRA_FAULT);
        assert_eq!(
            HANDOFF,
            task_kernel::shape::targets(task_kernel::shape::WORK_SUBMITTED)
        );
        assert_eq!(WORK_SUBMITTED, task_kernel::shape::WORK_SUBMITTED);
        assert_eq!((STREAM, NAME), ("task.sift", "sift"));
    }

    #[test_id(tp6ew1z)]
    #[test]
    fn a_target_gap_is_read_as_spira_config_reads_it() {
        let texts = [
            "",
            "plain",
            "Target: x < 1",
            "  Target:   x < 1  \nTARGET VERDICT: MET [x < 1] 0.5",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 follow-on: sp-f",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 escalation: sp-e",
            "Target: \nTARGET VERDICT: MET",
            "TARGET VERDICT: MET [y] 1",
            "Target: a\nTarget: b\nTARGET VERDICT: MET [a] 1\nTARGET VERDICT: SHORT [a] 3",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 follow-on: sp-f\nTARGET VERDICT: SHORT [x < 1] 3",
            "Target: x < 1\nTARGET VERDICT: SHORTER [x < 1] 2",
            "Target: x < 1\nTARGET VERDICT: SHORT follow-on: sp-f",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 follow-on:sp-f",
            "Target: x < 1\r\nTARGET VERDICT: MET [x < 1] 1\r\n",
            "target: x < 1",
            "  TARGET VERDICT: SHORT [x] 1 escalation: e\nTarget: x",
            "Target: x < 1\nTARGET VERDICT:MET",
            "Target: x < 1\nTARGET VERDICT: ",
        ];
        for text in texts {
            assert_eq!(
                target_gap(text),
                spira_config::target::gap(text),
                "{text:?}"
            );
        }
    }

    #[test_id(tf0ga4s)]
    #[test]
    fn a_hold_leaves_a_bead_in_the_screen_exactly_when_the_store_reads_it_as_manual() {
        use lifecycle::bead::HoldKind;
        let kinds = [
            HoldKind::Poison,
            HoldKind::Ask,
            HoldKind::Wait,
            HoldKind::Manual,
        ];
        let _every_kind_is_listed = |k: HoldKind| match k {
            HoldKind::Poison | HoldKind::Ask | HoldKind::Wait | HoldKind::Manual => (),
        };
        let spelled: Vec<&str> = kinds
            .iter()
            .map(|k| k.as_str())
            .chain(["operator", "Operator", "MANUAL", " manual", "", "odd"])
            .collect();
        for hold in spelled {
            let manual = spira_store::lc_state::hold_kind(hold) == Some(HoldKind::Manual);
            let repo = Repo {
                rows: vec![PoolRow {
                    id: "a".into(),
                    state: "SUBMITTED".into(),
                    tip: "t1".into(),
                    holds: vec![hold.into()],
                    ..PoolRow::default()
                }],
                branch_tips: [("a".to_string(), "t1".to_string())].into(),
                items: [("a".to_string(), String::new())].into(),
                ..Repo::default()
            };
            assert_eq!(!repo.pool().is_empty(), manual, "{hold:?}");
        }
    }
}

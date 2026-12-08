//! Family F, fleet and intake, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{Duty, Period, Reads, Task};
use crate::watchers::answers_observe;

pub mod duties;
pub mod incident_file;
pub mod intake_filings;
pub mod intake_gh;
pub mod intake_gh_closeout;
pub mod intake_kit_bump;
pub mod persona_ops;
pub mod trigger_groom;
pub mod trigger_mimir;
pub mod trigger_warden;

pub static TASKS: &[Task] = &[
    Task {
        name: duties::NAME,
        reads: Reads::Looks {
            wakes: duties::READS,
            looks: duties::LOOKS,
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: duties::Duties::boot,
        cadence_ms: |_| 1_000,
        files: duties::files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: duties::EFFECTS,
        runners: &[
            (duties::LOOK, duties::run_look),
            (duties::MARK_DUE, |e, _, s| {
                duties::mark_due(&crate::tasks::b::lc(e), &s.input)
            }),
            (duties::MARK_OVERDUE, |e, _, s| {
                duties::mark_overdue(&crate::tasks::b::lc(e), &s.input)
            }),
            (duties::MAIL, |e, _, s| {
                duties::mail(&s.input, &|subject, body| {
                    e.operator_alert(duties::OPERATOR_FROM, subject, body)
                })
            }),
        ],
        keys: &[duties::KEYS],
        build: |s| {
            duties::Duties {
                releases: s
                    .task_config
                    .get("SPIRA_RELEASES")
                    .cloned()
                    .unwrap_or_default(),
            }
            .registration()
        },
    },
    Task {
        name: intake_gh::NAME,
        reads: Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: intake_gh::IntakeGh::boot,
        cadence_ms: |_| intake_gh::WAKE_GAP_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[runtime::ForgeKind::Issue],
        topics: &[],
        period: None,
        effects: intake_gh::EFFECTS,
        runners: &[
            (intake_gh::OBSERVE, intake_gh::run_observe),
            (intake_gh::FILE_WORK, intake_gh::run_file_work),
            (intake_gh::FILE_UNTRUSTED, intake_gh::run_file_untrusted),
            (intake_gh::NOTE_SEEN, intake_gh::run_note_seen),
            (intake_gh::CLOSE_PROMOTED, intake_gh::run_close_promoted),
            (intake_gh::DIGEST, intake_gh::run_digest),
            (intake_gh::UNVERIFIABLE, intake_gh::run_unverifiable),
            (intake_gh::PUBLISH, intake_gh::run_publish),
        ],
        keys: &[intake_gh::KEYS],
        build: |s| refuse(intake_gh::NAME, intake_gh::IntakeGh::from_settings(s)).registration(),
    },
    Task {
        name: intake_gh_closeout::NAME,
        reads: Reads::Looks {
            wakes: &["gh-closeout/"],
            looks: &[
                "deliveries/",
                "lifecycle/",
                "locks/lifecycle/",
                "readiness/",
            ],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: intake_gh_closeout::IntakeGhCloseout::boot,
        cadence_ms: |s| cadence(s, intake_gh_closeout::CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: super::HEARS_WORLD,
        period: None,
        effects: intake_gh_closeout::EFFECTS,
        runners: &[
            (intake_gh_closeout::OBSERVE, intake_gh_closeout::run_observe),
            (intake_gh_closeout::DRAIN, intake_gh_closeout::run_drain),
        ],
        keys: &[intake_gh_closeout::KEYS],
        build: |s| {
            refuse(
                intake_gh_closeout::NAME,
                intake_gh_closeout::IntakeGhCloseout::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: incident_file::NAME,
        reads: Reads::Looks {
            wakes: &["incidents/"],
            looks: &["lifecycle/", "locks/lifecycle/", "planning/", "readiness/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: incident_file::IncidentFile::boot,
        cadence_ms: |_| incident_file::CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: incident_file::EFFECTS,
        runners: &[
            (incident_file::OBSERVE, incident_file::run_observe),
            (incident_file::RUN, incident_file::run_file),
        ],
        keys: &[incident_file::KEYS],
        build: |s| {
            refuse(
                incident_file::NAME,
                incident_file::IncidentFile::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: persona_ops::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: persona_ops::PersonaOps::boot,
        cadence_ms: |s| cadence(s, persona_ops::CADENCE_KEY),
        files: persona_ops::files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
            spira_pub::persona::OPS_TOPIC,
        ],
        period: None,
        effects: persona_ops::EFFECTS,
        runners: &[
            (persona_ops::OBSERVE, persona_ops::run_observe),
            (persona_ops::INTAKE_INSTALL, persona_ops::run_intake_install),
            (persona_ops::BRIEF, persona_ops::run_brief),
            (persona_ops::LEDGER, persona_ops::run_ledger),
            (persona_ops::CLEANUP, persona_ops::run_cleanup),
        ],
        keys: &[persona_ops::KEYS],
        build: |s| {
            refuse(persona_ops::NAME, persona_ops::PersonaOps::from_settings(s)).registration()
        },
    },
    Task {
        name: trigger_groom::NAME,
        reads: Reads::Looks {
            wakes: &["planning/", "lifecycle/"],
            looks: &["readiness/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: trigger_groom::TriggerGroom::boot,
        cadence_ms: |s| cadence(s, trigger_groom::CADENCE_KEY),
        files: trigger_groom::files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            super::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::persona::GROOM_TOPIC,
        ],
        period: None,
        effects: trigger_groom::EFFECTS,
        runners: &[
            (trigger_groom::OBSERVE, trigger_groom::run_observe),
            (trigger_groom::FILE, trigger_groom::run_file),
        ],
        keys: &[trigger_groom::KEYS],
        build: |s| {
            refuse(
                trigger_groom::NAME,
                trigger_groom::TriggerGroom::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: trigger_warden::NAME,
        reads: Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: trigger_warden::TriggerWarden::boot,
        cadence_ms: |s| cadence(s, trigger_warden::CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: super::HEARS_WORLD,
        period: None,
        effects: trigger_warden::EFFECTS,
        runners: &[
            (trigger_warden::OBSERVE, trigger_warden::run_observe),
            (trigger_warden::FILE, trigger_warden::run_file),
        ],
        keys: &[trigger_warden::KEYS],
        build: |s| {
            refuse(
                trigger_warden::NAME,
                trigger_warden::TriggerWarden::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: trigger_mimir::NAME,
        reads: Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: trigger_mimir::TriggerMimir::boot,
        cadence_ms: |s| cadence(s, trigger_mimir::CADENCE_KEY),
        files: trigger_mimir::files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            super::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::persona::MIMIR_TOPIC,
        ],
        period: None,
        effects: trigger_mimir::EFFECTS,
        runners: &[
            (trigger_mimir::OBSERVE, trigger_mimir::run_observe),
            (trigger_mimir::FILE, trigger_mimir::run_file),
        ],
        keys: &[trigger_mimir::KEYS],
        build: |s| {
            refuse(
                trigger_mimir::NAME,
                trigger_mimir::TriggerMimir::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: intake_filings::NAME,
        reads: Reads::Only(&["lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: intake_filings::IntakeFilings::boot,
        cadence_ms: |s| cadence(s, intake_filings::CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        // remote poll: the outboxes are on other hosts, read over ssh
        forge: &[],
        topics: &[],
        period: Some(Period::new(
            Duty::Poll,
            "the outboxes are on other hosts, read over ssh",
            |s| cadence(s, intake_filings::CADENCE_KEY),
        )),
        effects: intake_filings::EFFECTS,
        runners: &[
            (intake_filings::OBSERVE, intake_filings::run_observe),
            (intake_filings::FILE, intake_filings::run_file),
            (intake_filings::APPEND, intake_filings::run_append),
            (intake_filings::ACK, intake_filings::run_ack),
        ],
        keys: &[intake_filings::KEYS],
        build: |s| {
            refuse(
                intake_filings::NAME,
                intake_filings::IntakeFilings::from_settings(s),
            )
            .registration()
        },
    },
    Task {
        name: intake_kit_bump::NAME,
        reads: Reads::Only(&["lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: intake_kit_bump::IntakeKitBump::boot,
        cadence_ms: |s| cadence(s, intake_kit_bump::CADENCE_KEY),
        files: super::repo_map_files,
        units: |_| vec![],
        // remote poll: the crates index is read over HTTP
        forge: &[],
        topics: &[super::LAND_REF_TOPICS],
        period: Some(Period::new(
            Duty::Poll,
            "the crates index is read over HTTP",
            |s| cadence(s, intake_kit_bump::CADENCE_KEY),
        )),
        effects: intake_kit_bump::EFFECTS,
        runners: &[
            (intake_kit_bump::OBSERVE, intake_kit_bump::run_observe),
            (intake_kit_bump::FILE, intake_kit_bump::run_file),
            (intake_kit_bump::AMEND, intake_kit_bump::run_amend),
        ],
        keys: &[intake_kit_bump::KEYS],
        build: |s| {
            refuse(
                intake_kit_bump::NAME,
                intake_kit_bump::IntakeKitBump::from_settings(s),
            )
            .registration()
        },
    },
];

/// One legal edge of a task's state machine: in `from`, on `on`, the task moves to `to` and asks
/// for `effects`. A task's `TRANSITIONS` is the whole table; any (state, on) pair not in it is
/// refused naming the state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition<S: 'static> {
    pub from: S,
    pub on: &'static str,
    pub to: S,
    pub effects: &'static [&'static str],
}

/// A bead a trigger task files: the fields `bead.sh file` / `bdq create` write today.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bead {
    pub title: String,
    pub kind: String,
    pub priority: u8,
    pub labels: Vec<String>,
    pub body: String,
    pub persona: Option<String>,
    pub repo: Option<String>,
}

/// A stateless trigger's decision over one snapshot: skip with a reason (a wide-event field), or file one bead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Skip(String),
    File(Bead),
}

/// Every key in `keys`, each read from the `Settings` the row is built with (`task_config`, as
/// `Settings::from_lookup` read it), never the process's own config door. The first key the
/// settings do not hold refuses, naming it; there is no default.
pub fn pinned(
    settings: &crate::Settings,
    keys: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    keys.iter()
        .map(|k| setting(settings, k).map(|v| (k.to_string(), v)))
        .collect()
}

fn setting(settings: &crate::Settings, key: &str) -> Result<String, String> {
    settings.task_config.get(key).cloned().ok_or_else(|| {
        format!("{key} is not in the settings (no row of tasks::all() declares it) — refusing")
    })
}

/// A cadence key in seconds, as milliseconds, read from `settings`. A value that is not a
/// positive integer refuses, naming the key.
pub fn cadence_ms(settings: &crate::Settings, key: &str) -> Result<u64, String> {
    let raw = setting(settings, key)?;
    match raw.trim().parse::<u64>().map_err(|_| {
        format!("{key} must be a positive number of seconds, got {raw:?} — refusing")
    })? {
        0 => Err(format!(
            "{key} must be a positive number of seconds — refusing"
        )),
        s => Ok(s * 1000),
    }
}

/// [`cadence_ms`] for a row's `cadence_ms`, which cannot return an error: `check-config` has
/// already refused an unresolvable key at boot, so reaching the panic is a boot refusal.
pub fn cadence(settings: &crate::Settings, key: &str) -> u64 {
    cadence_ms(settings, key).unwrap_or_else(|e| panic!("{e}"))
}

/// A row's `build`, which cannot return an error: the refusal is raised at boot, naming the task.
pub fn refuse<T>(task: &str, built: Result<T, String>) -> T {
    built.unwrap_or_else(|e| panic!("{task}: {e}"))
}

/// What a P1 task's tick probes: on `tick` on `stream`, one memory-only `observe` probe with
/// `deadline_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cycle {
    pub stream: &'static str,
    pub tick: EventKindTag,
    pub observe: &'static str,
    pub deadline_ms: u64,
}

impl Cycle {
    /// The P1 tick: on `tick`, the observe probe with `input` and the next tick `every_ms` on;
    /// on the probe's answer, `answer(body)`. Anything on another stream, and any other outcome,
    /// is ignored.
    pub fn handle(
        &self,
        every_ms: u64,
        view: &Projection,
        ev: &Event,
        input: impl FnOnce() -> String,
        answer: impl FnOnce(&str) -> Vec<Command>,
    ) -> Vec<Command> {
        self.handle_due(every_ms, view, ev, input, answer, |_| None)
    }

    /// [`Cycle::handle`], and a `Command::Due` at the time `due` gives from the probe's answer.
    pub fn handle_due(
        &self,
        every_ms: u64,
        view: &Projection,
        ev: &Event,
        input: impl FnOnce() -> String,
        answer: impl FnOnce(&str) -> Vec<Command>,
        due: impl FnOnce(&str) -> Option<u64>,
    ) -> Vec<Command> {
        let mut out = self.on_cause(view, ev, input, answer);
        if ev.stream.0 == self.stream && ev.kind.tag == self.tick {
            out.push(Command::Timer {
                at: ev.at + every_ms,
                kind: EventKind::new(self.tick, ""),
            });
        }
        if ev.stream.0 == self.stream
            && ev.kind.tag == EFFECT_SUCCEEDED
            && answers_observe(view, ev, self.observe)
        {
            out.extend(due(&ev.kind.body).map(|at| Command::Due { at }));
        }
        out
    }

    /// The tick of a task with no period: on `tick`, the observe probe with `input` and no timer;
    /// on the probe's answer, `answer(body)`. The next run comes from a wake or a `Command::Due`.
    pub fn on_cause(
        &self,
        view: &Projection,
        ev: &Event,
        input: impl FnOnce() -> String,
        answer: impl FnOnce(&str) -> Vec<Command>,
    ) -> Vec<Command> {
        if ev.stream.0 != self.stream {
            return vec![];
        }
        if ev.kind.tag == self.tick {
            return vec![Command::Probe(EffectSpec::probe(
                self.observe,
                input(),
                self.deadline_ms,
            ))];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED || !answers_observe(view, ev, self.observe) {
            return vec![];
        }
        answer(&ev.kind.body)
    }
}

/// The commands for one decision: an Emit of the carry under `tag` only when it changed, then
/// each act as a journaled effect.
pub fn commands<C: Serialize + PartialEq>(
    before: &C,
    after: &C,
    tag: EventKindTag,
    acts: Vec<EffectSpec>,
) -> Vec<Command> {
    let mut out = vec![];
    if before != after {
        out.push(Command::Emit(EventKind::new(
            tag,
            &serde_json::to_string(after).unwrap_or_default(),
        )));
    }
    out.extend(acts.into_iter().map(Command::Effect));
    out
}

/// The row `name` as the service registers it, sweeping and waking, not yet booted.
#[cfg(test)]
pub(crate) fn swept(name: &str, s: &crate::Settings) -> runtime::taskrig::TaskRig {
    let t = TASKS
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("{name} is not a family f row"));
    runtime::taskrig::TaskRig::new(1, crate::waking(t, s, (t.build)(s)))
        .unwrap()
        .with_sweep()
}

/// `rig` after its row's boot tick.
#[cfg(test)]
pub(crate) fn boot(t: &Task, mut rig: runtime::taskrig::TaskRig) -> runtime::taskrig::TaskRig {
    let (_, stream, kind) = (t.boot)();
    rig.tick(stream, kind).unwrap();
    rig
}

/// How many times `rig` asked for `effect`.
#[cfg(test)]
pub(crate) fn asked(rig: &runtime::taskrig::TaskRig, effect: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == effect).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::event::{Ctx, Handler};

    /// A cycle row that asks for a due seven seconds after each answer.
    struct Asker;

    const CYCLE: Cycle = Cycle {
        stream: "casker",
        tick: "ctick",
        observe: "look",
        deadline_ms: 100,
    };

    impl Handler for Asker {
        fn interests(&self) -> &[EventKindTag] {
            &["ctick", EFFECT_SUCCEEDED]
        }
        fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
            CYCLE.handle_due(
                60_000,
                view,
                ev,
                String::new,
                |_| vec![],
                |_| Some(ev.at + 7_000),
            )
        }
    }

    #[test_id(tkfm49s)]
    #[test]
    fn an_answer_that_asks_for_a_due_gets_it_and_the_tick_runs_at_its_time() {
        let wake = runtime::Wake {
            period_ms: Some(60_000),
            ..Default::default()
        };
        let mut r =
            runtime::taskrig::TaskRig::new(1, Registration::new("casker", Asker).with_wake(wake))
                .unwrap()
                .with_sweep()
                .double("look", |_| Ok("1".into()));
        r.tick("casker", EventKind::new("ctick", "")).unwrap();
        assert_eq!(r.requested().len(), 1);
        r.advance(6_999).unwrap();
        assert_eq!(r.requested().len(), 1, "the due is not early");
        r.advance(1).unwrap();
        assert_eq!(
            r.requested().len(),
            2,
            "the answer's due ran the tick at its time"
        );
    }

    const MINUTE_MS: u64 = 60_000;

    fn answering(t: &Task, s: &crate::Settings) -> runtime::taskrig::TaskRig {
        let mut rig = swept(t.name, s);
        for effect in t.effects {
            rig = rig.double(effect, |_| Ok(String::new()));
        }
        boot(t, rig)
    }

    fn observes(t: &Task, rig: &runtime::taskrig::TaskRig) -> usize {
        rig.requested()
            .iter()
            .filter(|q| q.name == t.effects[0])
            .count()
    }

    #[test_id(tk5vi9a)]
    #[test]
    fn an_idle_hour_of_family_f_runs_none_of_its_observes() {
        let s = crate::settings::fixture();
        let (quiet, polled): (Vec<&Task>, Vec<&Task>) =
            TASKS.iter().partition(|t| t.period.is_none());
        assert_eq!(
            polled.iter().map(|t| t.name).collect::<Vec<_>>(),
            [intake_filings::NAME, intake_kit_bump::NAME],
            "only the remote polls keep a period"
        );
        for (rows, ticks) in [(polled, true), (quiet, false)] {
            for t in rows {
                let mut rig = answering(t, &s);
                assert!(
                    observes(t, &rig) > 0,
                    "{}: the boot asked for nothing, so the quiet below proves nothing",
                    t.name
                );
                for _ in 0..61 {
                    rig.advance(MINUTE_MS).unwrap();
                }
                assert_eq!(
                    observes(t, &rig) > 1,
                    ticks,
                    "{}: {} observes in an idle hour",
                    t.name,
                    observes(t, &rig)
                );
            }
        }
    }

    #[test_id(ttj4aq8)]
    #[test]
    fn every_declared_cause_of_a_family_f_row_wakes_it_once() {
        use runtime::event::{StoreChanged, STORE_STREAM};
        use runtime::{TopicChanged, TOPIC_STREAM};
        let s = crate::settings::fixture();
        for (name, topic) in [
            (persona_ops::NAME, spira_pub::persona::OPS_TOPIC),
            (trigger_groom::NAME, spira_pub::persona::GROOM_TOPIC),
            (trigger_mimir::NAME, spira_pub::persona::MIMIR_TOPIC),
        ] {
            let row = TASKS.iter().find(|t| t.name == name).unwrap();
            assert!(row.topics.contains(&topic), "{topic} wakes {name}");
        }
        let mut causes = 0;
        for t in TASKS.iter().filter(|t| t.period.is_none()) {
            let mut rig = answering(t, &s);
            let gap = (t.cadence_ms)(&s) + MINUTE_MS;
            for (rev, prefix) in (1..).zip(t.reads.prefixes()) {
                rig.advance(gap).unwrap();
                let before = observes(t, &rig);
                rig.deliver(
                    STORE_STREAM,
                    StoreChanged {
                        rev,
                        keys: vec![format!("{prefix}sp-x")],
                        reload: false,
                        ..Default::default()
                    }
                    .kind(),
                )
                .unwrap();
                rig.advance(MINUTE_MS).unwrap();
                assert_eq!(
                    observes(t, &rig),
                    before + 1,
                    "{}: a change under {prefix} did not wake it once",
                    t.name
                );
                causes += 1;
            }
            for file in (t.files)(&s) {
                rig.advance(gap).unwrap();
                let before = observes(t, &rig);
                rig.deliver_files(&[&file.to_string_lossy()]).unwrap();
                rig.advance(MINUTE_MS).unwrap();
                assert_eq!(
                    observes(t, &rig),
                    before + 1,
                    "{}: a change to {} did not wake it once",
                    t.name,
                    file.display()
                );
                causes += 1;
            }
            for filter in crate::tasks::topic_filters(t) {
                rig.advance(gap).unwrap();
                let before = observes(t, &rig);
                let said = TopicChanged {
                    topic: filter.replace('+', "x"),
                    payload: "{}".into(),
                };
                rig.deliver(TOPIC_STREAM, said.kind()).unwrap();
                rig.advance(MINUTE_MS).unwrap();
                assert_eq!(
                    observes(t, &rig),
                    before + 1,
                    "{}: a message on {filter} did not wake it once",
                    t.name
                );
                causes += 1;
            }
            rig.advance(gap).unwrap();
            let before = observes(t, &rig);
            rig.deliver_files(&["nowhere/declared/by/no/row"]).unwrap();
            rig.advance(MINUTE_MS).unwrap();
            assert_eq!(
                observes(t, &rig),
                before,
                "{}: a file no row declared woke it",
                t.name
            );
        }
        assert!(
            causes >= TASKS.len(),
            "the rows declare too few causes ({causes}) for the check above to prove anything"
        );
    }

    /// Every family-F and family-G row builds from the `Settings` it is handed, with no config
    /// door resolved: a planted value there is the cadence pinned, and a key the settings lack
    /// refuses.
    #[test_id(tg5srec)]
    #[test]
    fn the_helpers_read_the_settings_they_are_given_not_the_process_config() {
        let mut s = crate::settings::fixture();
        s.task_config.insert(
            super::super::intake_filings::CADENCE_KEY.into(),
            "42".into(),
        );
        assert_eq!(
            super::super::cadence(&s, super::super::intake_filings::CADENCE_KEY),
            42_000
        );
        assert_eq!(
            super::super::intake_filings::IntakeFilings::from_settings(&s).map(|t| t.interval_ms),
            Ok(42_000),
            "the row pins what the settings hold"
        );
        for row in super::super::TASKS
            .iter()
            .chain(super::super::super::g::TASKS)
        {
            let _ = (row.build)(&s);
            let _ = (row.cadence_ms)(&s);
        }
        assert!(
            super::super::pinned(&s, &["SPIRA_PLANTED_NOT_A_KEY"]).is_err(),
            "a key the settings lack refuses"
        );
        s.task_config
            .insert(super::super::intake_filings::CADENCE_KEY.into(), "0".into());
        assert!(super::super::cadence_ms(&s, super::super::intake_filings::CADENCE_KEY).is_err());
    }
}

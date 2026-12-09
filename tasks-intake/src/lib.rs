//! The intake and persona task group: `duties`, `incident.file`, `intake.filings`, `intake.gh`,
//! `intake.gh_closeout`, `intake.kit_bump`, `persona.ops` and the groom, Mimir and warden
//! triggers. A host lists the rows through [`Intake::TASKS`], naming its own settings and effects.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;

use serde::{Deserialize, Serialize};
use task_kernel::dirs::repo_map_files;
use task_kernel::topics::{HEARS_WORLD, LAND_REF_TOPICS};
use task_kernel::{Duty, Period, Reads, Settings, Task};

pub use task_kernel::flow::{
    cadence, cadence_ms, commands, pinned, refuse, Cycle, Transition,
};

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

/// What the intake group asks of its host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    /// The store's socket.
    fn lc_socket(&self) -> &std::path::Path;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    /// The checkout of the home repository, from the repo map.
    fn home_repo_root(&self) -> Result<String, String>;
    /// Runs git read-only in a directory and answers stdout on exit 0.
    fn git_read(dir: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String>;
    /// What a watch row's observe was asked with, for the topics it will publish.
    fn watch_track(&self, input: &str);
    fn issue_connect(&self);
    fn issue_publish(&self, input: &str) -> Result<String, String>;
    fn operator_alert(&self, from: &str, subject: &str, body: &str) -> Result<String, String>;
    /// The forge client's spend, reported once a pass has read.
    fn report_spend(&self);
    /// One GitHub API answer, counted under `caller`.
    fn count_api_call(caller: &str, status: Option<u16>);
    /// The registry of repositories under `home`, built again only when what it reads moved.
    fn held_registry(
        &self,
        run: &std::path::Path,
        who: &str,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry;
    /// A key that changes when any of `files` does.
    fn stamp_files(files: &[std::path::PathBuf]) -> String;
}

fn lc<E: Host>(e: &E) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.lc_socket())
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("incident.file.observe", Store),
        ("incident.file.run", Store),
        ("intake.filings.ack", Host),
        ("intake.filings.append", Store),
        ("intake.filings.file", Store),
        ("intake.filings.observe", Host),
        ("intake.gh.close_promoted", Store),
        ("intake.gh.digest", Store),
        ("intake.gh.file_untrusted", Store),
        ("intake.gh.file_work", Store),
        ("intake.gh.note_seen", Store),
        ("intake.gh.observe", Forge),
        ("intake.gh.publish", Host),
        ("intake.gh.unverifiable", Store),
        ("intake.gh_closeout.drain", Forge),
        ("intake.gh_closeout.observe", Store),
        ("intake.kit_bump.amend", Store),
        ("intake.kit_bump.file", Store),
        ("intake.kit_bump.observe", Host),
        ("duties.look", Store),
        ("duties.mail", Host),
        ("duties.mark-due", Store),
        ("duties.mark-overdue", Store),
        ("persona.ops.brief", Host),
        ("persona.ops.cleanup", Host),
        ("persona.ops.intake_install", Host),
        ("persona.ops.ledger", Host),
        ("persona.ops.observe", Host),
        ("trigger.groom.file", Store),
        ("trigger.groom.observe", Store),
        ("trigger.mimir.file", Store),
        ("trigger.mimir.observe", Store),
        ("trigger.warden.file", Store),
        ("trigger.warden.observe", Store),
    ]
};

/// The intake group's rows for a host whose settings are `S` and whose effects are `E`.
pub struct Intake<S, E>(PhantomData<(S, E)>);

impl<S: Settings + 'static, E: Host> Intake<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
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
                    duties::mark_due(&lc(e), &s.input)
                }),
                (duties::MARK_OVERDUE, |e, _, s| {
                    duties::mark_overdue(&lc(e), &s.input)
                }),
                (duties::MAIL, |e, _, s| {
                    duties::mail(&s.input, &|subject, body| {
                        e.operator_alert(duties::OPERATOR_FROM, subject, body)
                    })
                }),
            ],
            keys: &[duties::KEYS],
            wake: |_, w| runtime::Wake { keys: true, ..w },
            build: |s| {
                duties::Duties {
                    releases: s
                        .task_config()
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
            wake: |_, w| runtime::Wake { keys: true, ..w },
            build: |s| {
                refuse(intake_gh::NAME, intake_gh::IntakeGh::from_settings(s)).registration()
            },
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
            topics: HEARS_WORLD,
            period: None,
            effects: intake_gh_closeout::EFFECTS,
            runners: &[
                (intake_gh_closeout::OBSERVE, intake_gh_closeout::run_observe),
                (intake_gh_closeout::DRAIN, intake_gh_closeout::run_drain),
            ],
            keys: &[intake_gh_closeout::KEYS],
            wake: task_kernel::wake::keep,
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
            wake: task_kernel::wake::keep,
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
            wake: task_kernel::wake::keep,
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
                LAND_REF_TOPICS,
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
            wake: task_kernel::wake::keep,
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
            topics: HEARS_WORLD,
            period: None,
            effects: trigger_warden::EFFECTS,
            runners: &[
                (trigger_warden::OBSERVE, trigger_warden::run_observe),
                (trigger_warden::FILE, trigger_warden::run_file),
            ],
            keys: &[trigger_warden::KEYS],
            wake: task_kernel::wake::keep,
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
                LAND_REF_TOPICS,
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
            wake: task_kernel::wake::keep,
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
            wake: task_kernel::wake::keep,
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
            files: repo_map_files,
            units: |_| vec![],
            // remote poll: the crates index is read over HTTP
            forge: &[],
            topics: &[LAND_REF_TOPICS],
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
            wake: task_kernel::wake::keep,
            build: |s| {
                refuse(
                    intake_kit_bump::NAME,
                    intake_kit_bump::IntakeKitBump::from_settings(s),
                )
                .registration()
            },
        },
    ];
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::*;

    struct Pins(BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue-here")
        }
        fn repo_map(&self) -> &Path {
            Path::new("map-here")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki-here")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    struct Nowhere;

    impl Host for Nowhere {
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn units(&self) -> Option<&dyn runtime::units::Units> {
            None
        }
        fn home_repo_root(&self) -> Result<String, String> {
            unreachable!("no row is run here")
        }
        fn git_read(_: &Path, _: &[&str]) -> Result<Vec<u8>, String> {
            unreachable!("no row is run here")
        }
        fn watch_track(&self, _: &str) {}
        fn issue_connect(&self) {}
        fn issue_publish(&self, _: &str) -> Result<String, String> {
            unreachable!("no row is run here")
        }
        fn operator_alert(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
            unreachable!("no row is run here")
        }
        fn report_spend(&self) {}
        fn count_api_call(_: &str, _: Option<u16>) {}
        fn held_registry(&self, _: &Path, _: &str, _: &Path) -> spira_config::repos::Registry {
            unreachable!("no row is run here")
        }
        fn stamp_files(_: &[std::path::PathBuf]) -> String {
            unreachable!("no row is run here")
        }
    }

    type Rows = Intake<Pins, Nowhere>;

    fn pins(keys: &[&str], set: &[(&str, &str)]) -> Pins {
        Pins(
            keys.iter()
                .map(|k| {
                    let v = set.iter().find(|(n, _)| n == k).map_or("1", |(_, v)| *v);
                    (k.to_string(), v.to_string())
                })
                .collect(),
        )
    }

    #[test_id(tzdkj5g)]
    #[test]
    fn the_rows_are_named_once_each_with_a_stream_of_their_own_and_a_runner_for_nothing_undeclared()
    {
        let names: BTreeSet<_> = Rows::TASKS.iter().map(|t| t.name).collect();
        let streams: BTreeSet<_> = Rows::TASKS.iter().map(|t| t.stream()).collect();
        assert_eq!(names.len(), Rows::TASKS.len());
        assert_eq!(streams.len(), Rows::TASKS.len());
        for t in Rows::TASKS {
            for (effect, _) in t.runners {
                assert!(
                    t.effects.contains(effect),
                    "{} runs {effect}, which it does not declare",
                    t.name
                );
            }
        }
    }

    #[test_id(t26ibaj)]
    #[test]
    fn a_rows_cadence_is_read_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build()
    {
        let row = Rows::TASKS
            .iter()
            .find(|t| t.name == intake_gh_closeout::NAME)
            .unwrap();
        let keys = row.keys.concat();
        let s = pins(&keys, &[(intake_gh_closeout::CADENCE_KEY, "4242")]);
        assert_eq!((row.cadence_ms)(&s), 4_242_000);
        let mut lacking = pins(&keys, &[]);
        lacking.0.remove(intake_gh_closeout::CADENCE_KEY);
        assert!(std::panic::catch_unwind(|| (row.build)(&lacking)).is_err());
    }
}

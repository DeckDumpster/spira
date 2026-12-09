//! The reconcile task group: `asks.verify`, `incident.alarms`, `incident.settle`,
//! `mail.reconcile` and the content, heimdall and section reconcilers. Each module runs on
//! `task_kernel::kit`; a host lists the rows through [`Reconcile::TASKS`], naming its own
//! settings and effects.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;

use task_kernel::kit::{build, cadence_ms};
use task_kernel::topics::HEARS_WORLD;
use task_kernel::{Reads, Settings, Task};

pub mod asks_verify;
pub mod incident_alarms;
pub mod incident_settle;
pub mod mail_reconcile;
pub mod reconcile_content;
pub mod reconcile_heimdall;
pub mod reconcile_section;

use asks_verify::AsksVerify;
use incident_alarms::IncidentAlarms;
use incident_settle::IncidentSettle;
use mail_reconcile::MailReconcile;
use reconcile_content::ReconcileContent;
use reconcile_heimdall::ReconcileHeimdall;
use reconcile_section::ReconcileSection;

/// What the reconcile tasks ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    /// The store's socket.
    fn lc_socket(&self) -> &std::path::Path;
    fn mail_root(&self) -> &std::path::Path;
    /// The label an ask carries.
    fn ask_label(&self) -> &str;
    /// The mail environment the service was composed with.
    fn mail(&self) -> Option<&mail::env::Env>;
    fn base_mail(&self) -> Option<&mail::env::Env>;
    /// The unit manager the settle observe reads its detector through.
    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>>;
    fn broker(&self) -> &heimdall::broker::Bus;
    /// Puts `alarm/<key>` on the broker, answering the keys whose clear it took.
    fn heimdall_alarms(&self, input: &str) -> Result<String, String>;
    /// Hands the publisher what an observe was asked with.
    fn watch_track(&self, input: &str);
    fn watch_publish(&self, input: &str) -> Result<String, String>;
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("asks.verify.check", Host),
        ("asks.verify.close", Store),
        ("asks.verify.observe", Store),
        ("asks.verify.withdraw", Store),
        ("incident.alarms.attempt", Host),
        ("incident.alarms.floor_ask", Store),
        ("incident.alarms.observe", Store),
        ("incident.alarms.page", Store),
        ("incident.alarms.publish", Store),
        ("incident.settle.close", Store),
        ("incident.settle.label", Store),
        ("incident.settle.log", Host),
        ("incident.settle.note", Store),
        ("incident.settle.observe", Store),
        ("mail.publish", Host),
        ("mail.answers.answer", Store),
        ("mail.answers.close", Store),
        ("mail.answers.inbox", Host),
        ("mail.answers.lift", Store),
        ("mail.answers.mark", Host),
        ("mail.answers.note", Store),
        ("mail.answers.observe", Store),
        ("content.close.close", Store),
        ("content.close.observe", Store),
        ("content.close.skew_check", Store),
        ("heimdall.watch.alarms", Host),
        ("heimdall.watch.broker", Host),
        ("heimdall.watch.clear", Store),
        ("heimdall.watch.fallback", Host),
        ("heimdall.watch.observe", Store),
        ("heimdall.watch.raise", Store),
        ("heimdall.watch.refresh", Store),
        ("lifecycle.section.publish", Store),
    ]
};

/// The reconcile rows for a host whose settings are `S` and whose effects are `E`.
pub struct Reconcile<S, E>(PhantomData<(S, E)>);

impl<S: Settings + 'static, E: Host> Reconcile<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
        Task {
            name: reconcile_section::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/"],
                looks: &["telemetry/sections/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: ReconcileSection::boot,
            cadence_ms: cadence_ms::<ReconcileSection, S>,
            files: section_files,
            units: |_| vec![],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            effects: reconcile_section::EFFECTS,
            runners: &[(reconcile_section::PUBLISH, |e, _, _| {
                reconcile_section::publish(&lc(e))
            })],
            keys: &[reconcile_section::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<ReconcileSection, S>,
        },
        Task {
            name: reconcile_content::NAME,
            reads: Reads::Only(&["lifecycle/", "planning/", "asks/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: ReconcileContent::boot,
            cadence_ms: cadence_ms::<ReconcileContent, S>,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            effects: reconcile_content::EFFECTS,
            runners: &[
                (reconcile_content::OBSERVE, |e, _, s| {
                    reconcile_content::observe(&lc(e), e.run_dir(), &s.input)
                }),
                (reconcile_content::SKEW_CHECK, |e, _, _| {
                    reconcile_content::skew_check(&lc(e))
                }),
                (reconcile_content::CLOSE, |e, _, s| {
                    reconcile_content::close(&lc(e), &s.input)
                }),
            ],
            keys: &[reconcile_content::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<ReconcileContent, S>,
        },
        Task {
            name: reconcile_heimdall::NAME,
            reads: Reads::Only(&["conditions/", "telemetry/sections/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: ReconcileHeimdall::boot,
            cadence_ms: cadence_ms::<ReconcileHeimdall, S>,
            files: heimdall_files,
            units: |_| vec![],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            effects: reconcile_heimdall::EFFECTS,
            runners: &[
                (reconcile_heimdall::OBSERVE, |e, _, s| {
                    reconcile_heimdall::observe(&lc(e), e.run_dir(), &s.input, e.broker())
                }),
                (reconcile_heimdall::RAISE, |e, _, s| {
                    reconcile_heimdall::raise(&lc(e), &s.input)
                }),
                (reconcile_heimdall::CLEAR, |e, _, s| {
                    reconcile_heimdall::clear(&lc(e), &s.input)
                }),
                (reconcile_heimdall::REFRESH, |e, _, s| {
                    reconcile_heimdall::raise(&lc(e), &s.input)
                }),
                (reconcile_heimdall::FALLBACK, |e, _, s| {
                    reconcile_heimdall::fallback(e.run_dir(), &s.input)
                }),
                (reconcile_heimdall::ALARMS, |e, _, s| {
                    e.heimdall_alarms(&s.input)
                }),
                (reconcile_heimdall::BROKER, |e, _, s| {
                    reconcile_heimdall::broker(
                        &lc(e),
                        e.mail()
                            .cloned()
                            .ok_or_else(|| "no mail environment configured".into()),
                        &s.input,
                    )
                }),
            ],
            keys: &[reconcile_heimdall::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<ReconcileHeimdall, S>,
        },
        Task {
            name: mail_reconcile::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: MailReconcile::boot,
            cadence_ms: cadence_ms::<MailReconcile, S>,
            files: mail_files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: mail_reconcile::EFFECTS,
            runners: &[
                (mail_reconcile::OBSERVE, |e, _, s| mail_reconcile::run(e, s)),
                (mail_reconcile::NOTE, |e, _, s| mail_reconcile::run(e, s)),
                (mail_reconcile::CLOSE, |e, _, s| mail_reconcile::run(e, s)),
                (mail_reconcile::LIFT, |e, _, s| mail_reconcile::run(e, s)),
                (mail_reconcile::ANSWER, |e, _, s| mail_reconcile::run(e, s)),
                (mail_reconcile::INBOX, |e, _, s| mail_reconcile::run(e, s)),
                (mail_reconcile::MARK, |e, _, s| mail_reconcile::run(e, s)),
                (mail_reconcile::PUBLISH, |e, _, s| mail_reconcile::run(e, s)),
            ],
            keys: &[mail_reconcile::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<MailReconcile, S>,
        },
        Task {
            name: asks_verify::NAME,
            reads: Reads::Only(&["planning/", "lifecycle/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: AsksVerify::boot,
            cadence_ms: cadence_ms::<AsksVerify, S>,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: asks_verify::EFFECTS,
            runners: &[
                (asks_verify::OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    asks_verify::observe(e, e.ask_label())
                }),
                (asks_verify::CHECK, |e, _, s| asks_verify::run(e, s)),
                (asks_verify::CLOSE, |e, _, s| asks_verify::run(e, s)),
                (asks_verify::WITHDRAW, |e, _, s| asks_verify::run(e, s)),
            ],
            keys: &[asks_verify::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<AsksVerify, S>,
        },
        Task {
            name: incident_settle::NAME,
            reads: Reads::Looks {
                wakes: &[
                    "lifecycle/",
                    "planning/",
                    "incidents/",
                    "readiness/",
                    "deliveries/",
                ],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: IncidentSettle::boot,
            cadence_ms: cadence_ms::<IncidentSettle, S>,
            files: release_files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: incident_settle::EFFECTS,
            runners: &[
                (incident_settle::OBSERVE, |e, _, _| {
                    incident_settle::observe(e)
                }),
                (incident_settle::CLOSE, |e, _, s| incident_settle::run(e, s)),
                (incident_settle::NOTE, |e, _, s| incident_settle::run(e, s)),
                (incident_settle::LABEL, |e, _, s| incident_settle::run(e, s)),
                (incident_settle::LOG, |e, _, s| incident_settle::run(e, s)),
            ],
            keys: &[incident_settle::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<IncidentSettle, S>,
        },
        Task {
            name: incident_alarms::NAME,
            reads: Reads::Only(&["telemetry/sections/"]),
            plane: runtime::Plane::Work,
            signal: &[incident_alarms::PAGE, incident_alarms::FLOOR_ASK],
            boot: IncidentAlarms::boot,
            cadence_ms: cadence_ms::<IncidentAlarms, S>,
            files: alarms_files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: incident_alarms::EFFECTS,
            runners: &[
                (incident_alarms::OBSERVE, |e, _, _| {
                    incident_alarms::observe_with(&lc(e), e.run_dir(), now_ms())
                }),
                (incident_alarms::PAGE, |e, _, s| {
                    incident_alarms::send(&incident_alarms::Delivery::over(e)?, &s.input)
                }),
                (incident_alarms::FLOOR_ASK, |e, _, s| {
                    incident_alarms::send(&incident_alarms::Delivery::over(e)?, &s.input)
                }),
                (incident_alarms::ATTEMPT, |e, _, s| {
                    incident_alarms::attempt(e.run_dir(), &s.input)
                }),
                (incident_alarms::PUBLISH, |e, _, s| {
                    incident_alarms::publish(&lc(e), &s.input)
                }),
            ],
            keys: &[incident_alarms::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<IncidentAlarms, S>,
        },
    ];
}

/// The tsd families the section row's publish reads in the store.
fn section_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    [tsd::pass::FAMILY, "round-attribution"]
        .map(|family| tsd::family_path(s.run_dir(), family))
        .to_vec()
}

fn heimdall_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    vec![s.run_dir().join("dwarf")]
}

fn mail_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    let config = s.task_config();
    mail_reconcile::watched(
        std::path::Path::new(config.get("SPIRA_MAIL").map_or("", String::as_str)),
        config
            .get(mail_reconcile::READERS_KEY)
            .map_or("", String::as_str),
    )
}

fn release_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    s.task_config()
        .get("SPIRA_RELEASES")
        .map(std::path::PathBuf::from)
        .into_iter()
        .collect()
}

fn alarms_files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    vec![tsd::family_path(s.run_dir(), "alarm-attempt")]
}

/// Wall time in ms, for a runner whose reading is an age (the effect itself runs on the host).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The store client every reconcile runner reaches lc-serve through: the host's socket, with the
/// socket client's 5 s deadline.
pub fn lc(e: &impl Host) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.lc_socket().to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use super::*;

    struct Pins(BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run-pin")
        }
        fn repo_map(&self) -> &Path {
            Path::new("map-pin")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki-pin")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue-pin")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    #[test_id(tzd31vx)]
    #[test]
    fn the_files_a_row_watches_come_from_the_pinned_settings() {
        let dir = PathBuf::from("mail-pin");
        let pins = Pins(BTreeMap::from([
            ("SPIRA_MAIL".to_string(), dir.display().to_string()),
            ("SPIRA_RELEASES".to_string(), "releases-pin".to_string()),
        ]));
        assert_eq!(heimdall_files(&pins), [PathBuf::from("run-pin/dwarf")]);
        assert_eq!(release_files(&pins), [PathBuf::from("releases-pin")]);
        assert_eq!(mail_files(&pins), [dir]);
        assert!(alarms_files(&pins)[0].starts_with("run-pin"));
        assert!(section_files(&pins)
            .iter()
            .all(|f| f.starts_with("run-pin")));
        assert!(release_files(&Pins(BTreeMap::new())).is_empty());
    }
}

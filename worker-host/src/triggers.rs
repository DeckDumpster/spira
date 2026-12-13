//! The groom, Mimir and warden triggers' requests: the look at what lies outside the store, and
//! the filing behind its own recount of the open triggers.

use std::collections::BTreeMap;
use std::path::Path;

use deciders::trigger_groom::{Filing, Look};
use deciders::{trigger_groom as groom, trigger_mimir as mimir, trigger_warden as warden};
use mimir_trigger::observe as obs;
use spira_store::lc_call::LcClient;

/// Where the triggers' requests work: the run directory and the store's socket.
pub struct Place<'a> {
    pub run_dir: &'a Path,
    pub lc_socket: &'a Path,
}

fn halted(p: &Place) -> bool {
    p.run_dir.join("world.halted").exists()
}

fn config_of(input: &str) -> Result<BTreeMap<String, String>, String> {
    serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))
}

fn look_of(input: &str) -> Result<Look, String> {
    serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))
}

fn answer<T: serde::Serialize>(reading: &T) -> Result<String, String> {
    serde_json::to_string(reading).map_err(|e| e.to_string())
}

/// `trigger.groom.observe`: whether the world is halted, whether the groomer's lane is admitted
/// and the landings since the last pass.
pub fn groom_observe(p: &Place, input: &str) -> Result<String, String> {
    let Look { config, lastpass } = look_of(input)?;
    let reg = obs::registry(&config)?;
    let labels = obs::lane_labels(&config)?;
    let lane = obs::pinned(&config, "SPIRA_GROOMER_LABEL")?;
    let home_repo = reg.home_repo().to_string();
    answer(&groom::Reading {
        halted: halted(p),
        lane_admitted: obs::lane_admitted(&reg, lane, &labels),
        landings_since_lastpass: obs::landings_since(&reg, &home_repo, lastpass),
        home_repo,
    })
}

/// `trigger.mimir.observe`: whether the world is halted, whether Mimir's lane is admitted, the
/// watermark, the landings since it and the closed-record detector's rows.
pub fn mimir_observe(p: &Place, input: &str) -> Result<String, String> {
    let Look { config, .. } = look_of(input)?;
    let reg = obs::registry(&config)?;
    let labels = obs::lane_labels(&config)?;
    let run = std::path::PathBuf::from(obs::pinned(&config, "SPIRA_RUN")?);
    let watermark = obs::read_epoch(&run.join("mimir.watermark"));
    let map_text =
        std::fs::read_to_string(obs::pinned(&config, "SPIRA_REPO_MAP")?).unwrap_or_default();
    answer(&mimir::Reading {
        halted: halted(p),
        lane_admitted: obs::lane_admitted(&reg, &labels.mimir, &labels),
        watermark,
        landings_since_watermark: obs::landings_everywhere(&reg, &map_text, watermark),
        invalid_closed_raw: obs::invalid_closed_raw()?,
    })
}

/// `trigger.warden.observe`: whether the world is halted.
pub fn warden_observe(p: &Place, input: &str) -> Result<String, String> {
    config_of(input)?;
    answer(&warden::Reading { halted: halted(p) })
}

/// A trigger's file guard over a fresh count of its open beads: only a readable 0 files.
pub fn guard(recount: &Result<u64, String>) -> Result<(), String> {
    match recount {
        Ok(0) => Ok(()),
        Ok(n) => Err(format!("{n} trigger bead(s) already open — not filing")),
        Err(e) => Err(format!("cannot count open triggers ({e}) — not filing")),
    }
}

/// The warden's guard, naming the sweep.
pub fn warden_guard(recount: &Result<u64, String>) -> Result<(), String> {
    guard(recount).map_err(|e| format!("a sweep is open or unreadable: {e}"))
}

/// The filing every trigger shares: count the open triggers again, refuse through `guard` unless
/// none is open, then write the bead and its lifecycle row. Answers the new id.
pub fn file(
    p: &Place,
    input: &str,
    guard: fn(&Result<u64, String>) -> Result<(), String>,
) -> Result<String, String> {
    file_on(&LcClient::socket(p.lc_socket), input, guard)
}

fn file_on(
    lc: &LcClient,
    input: &str,
    guard: fn(&Result<u64, String>) -> Result<(), String>,
) -> Result<String, String> {
    let f: Filing = serde_json::from_str(input).map_err(|e| format!("file input: {e}"))?;
    guard(&obs::open_trigger_count_on(lc, &f.dedup))?;
    let b = &f.bead;
    groomer::trigger::file(
        lc,
        &groomer::trigger::Filing {
            title: &b.title,
            kind: &b.kind,
            priority: b.priority,
            labels: &b.labels,
            body: &b.body,
            persona: b.persona.as_deref(),
            repo: b.repo.as_deref(),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use spira_store::lc_call::{Reply, Transport};

    use super::*;

    /// A store holding the trigger beads and live rows it is given; every call is kept.
    struct Store {
        beads: &'static str,
        live: &'static str,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl Transport for Store {
        fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            self.calls.lock().unwrap().push(argv.to_vec());
            let out = if argv.first().map(String::as_str) == Some("content") {
                self.beads
            } else {
                self.live
            };
            Ok(Reply {
                out: out.into(),
                ..Reply::default()
            })
        }
    }

    fn filing() -> String {
        serde_json::to_string(&Filing {
            bead: groom::Bead {
                title: "t".into(),
                kind: "task".into(),
                priority: 3,
                labels: vec![],
                body: "b".into(),
                persona: Some("groomer".into()),
                repo: None,
            },
            dedup: "spira,groomer".into(),
        })
        .unwrap()
    }

    const OPEN_ONE: &str = r#"[{"id":"sp-open"}]"#;
    const READY_ONE: &str = r#"[{"bead_id":"sp-open","state":"READY"}]"#;

    fn refused(
        store: Store,
        guard: fn(&Result<u64, String>) -> Result<(), String>,
    ) -> (String, usize) {
        let store = Arc::new(store);
        let lc = LcClient::over(store.clone(), true);
        let why = file_on(&lc, &filing(), guard).unwrap_err();
        let creates = store
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.iter().any(|a| a == "create"))
            .count();
        (why, creates)
    }

    #[test_id(ttdkmh6)]
    #[test]
    fn a_trigger_whose_open_item_appeared_after_its_decision_files_nothing_whichever_trigger_files()
    {
        for guard in [guard as fn(&_) -> _, warden_guard] {
            let (why, creates) = refused(
                Store {
                    beads: OPEN_ONE,
                    live: READY_ONE,
                    calls: Mutex::default(),
                },
                guard,
            );
            assert!(why.contains("already open"), "{why}");
            assert_eq!(creates, 0);
        }
    }

    #[test_id(tsmr9rg)]
    #[test]
    fn a_recount_that_cannot_be_read_files_nothing() {
        let (why, creates) = refused(
            Store {
                beads: "not json",
                live: READY_ONE,
                calls: Mutex::default(),
            },
            guard,
        );
        assert!(why.contains("cannot count open triggers"), "{why}");
        assert_eq!(creates, 0);
    }

    #[test_id(t72d6k2)]
    #[test]
    fn only_a_readable_zero_passes_the_guard_and_the_wardens_names_its_sweep() {
        assert_eq!(guard(&Ok(0)), Ok(()));
        assert!(guard(&Ok(1)).is_err() && guard(&Err("x".into())).is_err());
        assert!(warden_guard(&Ok(2))
            .unwrap_err()
            .contains("a sweep is open or unreadable"));
    }
}

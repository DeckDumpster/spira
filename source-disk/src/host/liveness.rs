//! `liveness.read`, for `dead-holder-reclaim`, `takeover-end` and `stale-ask-holds`: whether each
//! WORKING row's holder is alive, whether the session behind each holder and takeover owner is
//! gone, and whether each repository an unmapped-repo ask hold waits on resolves. A holder it
//! cannot tell is left out of the answer; a store that cannot list rows is the answer's error.

use std::path::Path;

use deciders::sentinel_rows::{parse_rows, LcRow};
use deciders::sentinel_wire::Liveness;
use spira_store::lc_call::LcClient;

use crate::sentinel::Env;

pub const FACT: &str = deciders::sentinel_wire::LIVENESS;

/// What only the host can say.
pub trait Probe {
    /// `spira-lc list --live`'s answer.
    fn live_rows(&self) -> Result<String, String>;
    fn holder_alive(&self, bead: &str) -> Result<bool, String>;
    fn session_gone(&self, holder: &str) -> bool;
    fn is_checkout(&self, root: &Path) -> bool;
}

/// The host as it is.
pub struct Host;

impl Probe for Host {
    fn live_rows(&self) -> Result<String, String> {
        LcClient::configured()?
            .answer(&["list", "--live"])
            .map_err(|e| e.to_string())
    }

    fn holder_alive(&self, bead: &str) -> Result<bool, String> {
        hel::verbs::holder_alive(bead)
    }

    fn session_gone(&self, holder: &str) -> bool {
        spira_config::session::session_gone(holder, &spira_config::admission::RealProcs)
    }

    fn is_checkout(&self, root: &Path) -> bool {
        root.join(".git").exists()
    }
}

pub fn read(env: &Env) -> Result<String, String> {
    answer(&Host, &env.repos.roots().unwrap_or_default())
}

/// The liveness of what the live rows name, given the repositories' roots.
pub fn answer(probe: &dyn Probe, roots: &[(String, String)]) -> Result<String, String> {
    let rows = parse_rows(&probe.live_rows()?)?;
    serde_json::to_string(&liveness(probe, &rows, roots)).map_err(|e| format!("{FACT}: {e}"))
}

fn liveness(probe: &dyn Probe, rows: &[LcRow], roots: &[(String, String)]) -> Liveness {
    let mut out = Liveness::default();
    for owner in rows.iter().filter_map(|r| r.takeover_owner.as_deref()) {
        out.session_gone
            .insert(owner.to_string(), probe.session_gone(owner));
    }
    for r in rows.iter().filter(|r| r.state == "WORKING") {
        let gone = r.holder.as_deref().map(|h| probe.session_gone(h));
        if let (Some(h), Some(g)) = (&r.holder, gone) {
            out.session_gone.insert(h.clone(), g);
        }
        if let Ok(alive) = probe.holder_alive(&r.bead_id) {
            let session_alive = r
                .holder
                .as_deref()
                .zip(gone)
                .is_some_and(|(h, g)| spira_config::session::parse(h).is_some() && !g);
            out.holder_alive
                .insert(r.bead_id.clone(), alive || session_alive);
        }
    }
    for name in deciders::stale_ask_holds::unmapped_repos(rows) {
        let resolves = roots
            .iter()
            .find(|(n, _)| *n == name)
            .is_some_and(|(_, root)| probe.is_checkout(Path::new(root)));
        out.repo_resolves.insert(name, resolves);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    struct Fake {
        rows: Result<String, String>,
        alive: Vec<(&'static str, Result<bool, String>)>,
        gone: BTreeSet<&'static str>,
        checkouts: BTreeSet<&'static str>,
    }

    impl Probe for Fake {
        fn live_rows(&self) -> Result<String, String> {
            self.rows.clone()
        }

        fn holder_alive(&self, bead: &str) -> Result<bool, String> {
            self.alive
                .iter()
                .find(|(b, _)| *b == bead)
                .map(|(_, a)| a.clone())
                .unwrap_or(Err("unknown".into()))
        }

        fn session_gone(&self, holder: &str) -> bool {
            self.gone.contains(holder)
        }

        fn is_checkout(&self, root: &Path) -> bool {
            self.checkouts.contains(root.to_str().unwrap_or_default())
        }
    }

    const ROWS: &str = r#"[
        {"bead_id":"sp-a","state":"WORKING","holder":"dwarf-a@1.2"},
        {"bead_id":"sp-b","state":"WORKING","holder":"dwarf-b"},
        {"bead_id":"sp-c","state":"READY","takeover":{"owner":"sess-9"}},
        {"bead_id":"sp-d","state":"READY","holds":["ask"],"reason":"repo:docs has no mapping entry"}]"#;

    fn fake() -> Fake {
        Fake {
            rows: Ok(ROWS.into()),
            alive: vec![
                ("sp-a", Ok(false)),
                ("sp-b", Err("hel: cannot tell".into())),
            ],
            gone: ["dwarf-a@1.2", "sess-9"].into(),
            checkouts: ["roots/docs"].into(),
        }
    }

    fn roots() -> Vec<(String, String)> {
        vec![
            ("docs".into(), "roots/docs".into()),
            ("code".into(), "roots/code".into()),
        ]
    }

    #[test_id(tts3vbr)]
    #[test]
    fn the_answer_tells_each_holders_life_each_sessions_end_and_each_repository_an_ask_hold_waits_on(
    ) {
        let said: Liveness = serde_json::from_str(&answer(&fake(), &roots()).unwrap()).unwrap();
        assert_eq!(said.holder_alive, [("sp-a".to_string(), false)].into());
        assert_eq!(
            said.session_gone,
            [
                ("dwarf-a@1.2".to_string(), true),
                ("dwarf-b".to_string(), false),
                ("sess-9".to_string(), true)
            ]
            .into()
        );
        assert_eq!(said.repo_resolves, [("docs".to_string(), true)].into());
    }

    #[test_id(tgxjnsr)]
    #[test]
    fn a_holder_that_cannot_be_told_is_left_out_and_a_repository_without_a_checkout_does_not_resolve(
    ) {
        let bare = Fake {
            checkouts: BTreeSet::new(),
            ..fake()
        };
        let said: Liveness = serde_json::from_str(&answer(&bare, &roots()).unwrap()).unwrap();
        assert!(!said.holder_alive.contains_key("sp-b"));
        assert_eq!(said.repo_resolves, [("docs".to_string(), false)].into());
        let unmapped: Liveness = serde_json::from_str(&answer(&fake(), &[]).unwrap()).unwrap();
        assert_eq!(unmapped.repo_resolves, [("docs".to_string(), false)].into());
    }

    #[test_id(tb0hm2m)]
    #[test]
    fn rows_the_store_could_not_list_are_the_answers_error() {
        let down = Fake {
            rows: Err("store down".into()),
            ..fake()
        };
        assert_eq!(answer(&down, &roots()), Err("store down".to_string()));
    }

    #[test_id(t6r9v3c)]
    #[test]
    fn a_live_session_reads_holder_alive_without_a_pidfile_while_a_killed_or_bare_holder_does_not()
    {
        let rows = r#"[
            {"bead_id":"sp-live","state":"WORKING","holder":"dwarf-live@10.20"},
            {"bead_id":"sp-dead","state":"WORKING","holder":"dwarf-dead@11.21"},
            {"bead_id":"sp-held","state":"WORKING","holder":"dwarf-held@12.22"},
            {"bead_id":"sp-bare","state":"WORKING","holder":"dwarf-bare"}
        ]"#;
        let probe = Fake {
            rows: Ok(rows.into()),
            alive: vec![
                ("sp-live", Ok(false)),
                ("sp-dead", Ok(false)),
                ("sp-held", Ok(true)),
                ("sp-bare", Ok(false)),
            ],
            gone: ["dwarf-dead@11.21", "dwarf-held@12.22"].into(),
            checkouts: BTreeSet::new(),
        };
        let said: Liveness = serde_json::from_str(&answer(&probe, &[]).unwrap()).unwrap();
        assert_eq!(
            said.holder_alive,
            [
                ("sp-bare".to_string(), false),
                ("sp-dead".to_string(), false),
                ("sp-held".to_string(), true),
                ("sp-live".to_string(), true),
            ]
            .into()
        );
        assert_eq!(
            said.session_gone,
            [
                ("dwarf-bare".to_string(), false),
                ("dwarf-dead@11.21".to_string(), true),
                ("dwarf-held@12.22".to_string(), true),
                ("dwarf-live@10.20".to_string(), false),
            ]
            .into()
        );
    }
}

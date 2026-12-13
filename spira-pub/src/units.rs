//! The retained `unit/<name>/ran` topic: how the last run of a user unit ended, said by the
//! listener that records the run.

use serde::{Deserialize, Serialize};

use crate::segment;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    pub unit: String,
    pub result: String,
    pub exit_code: Option<String>,
    pub exit_status: Option<i64>,
    pub ended_at: String,
    pub invocation_id: String,
}

impl Ran {
    pub fn clean(&self) -> bool {
        self.result == "success"
    }
}

/// How long the broker keeps an end: one-off units leave names nothing will say again.
pub const KEPT_SECS: u32 = 7 * 24 * 3600;

pub fn topic(unit: &str) -> String {
    format!("unit/{}/ran", segment(unit))
}

/// The filter hearing every unit `pattern` can match: a glob cannot be said inside one level.
pub fn filter(pattern: &str) -> String {
    if pattern.contains(['*', '?', '[']) {
        "unit/+/ran".into()
    } else {
        topic(pattern)
    }
}

/// The scopes podman and buildah name after an id of their own.
const ID_SCOPES: [&str; 3] = ["libpod-conmon-", "libpod-", "crun-buildah-buildah"];
/// The transient names the harness makes outside `spira-run-`, each ending in a pid or a time.
const NUMBERED: [&str; 4] = [
    "spira-testenv-",
    "spira-gate-quota-",
    "spira-round-",
    "spira-dwarf-",
];

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A commit or digest, or a compact UTC time: what a task's key is named after for one run.
fn run_mark(token: &str) -> bool {
    let stamp = token
        .strip_suffix('Z')
        .and_then(|t| t.split_once('T'))
        .is_some_and(|(day, time)| digits(day) && digits(time));
    stamp || (token.len() >= 12 && hex(token))
}

fn ends_in_uuid(stem: &str) -> bool {
    let mut parts = stem.rsplit('-');
    [12, 4, 4, 4, 8]
        .iter()
        .all(|&n| parts.next().is_some_and(|p| p.len() == n && hex(p)))
}

/// Whether `unit` is a transient unit named for one run and never used again. A long-lived
/// unit, and a transient name reused run after run, are not.
pub fn one_off(unit: &str) -> bool {
    let Some((stem, kind)) = unit.rsplit_once('.') else {
        return false;
    };
    if kind != "service" && kind != "scope" {
        return false;
    }
    // `_2d` and `_2f` are a `-` and a `/` escaped into a task's key.
    let keyed = stem.rsplit_once("_2d").is_some_and(|(_, n)| digits(n));
    let marked = stem.strip_prefix("spira-run-").is_some_and(|rest| {
        rest.replace("_2d", "-")
            .replace("_2f", "-")
            .split(['-', '.', ':'])
            .any(run_mark)
    });
    let numbered = NUMBERED.iter().any(|p| stem.starts_with(p))
        && stem.rsplit_once('-').is_some_and(|(_, n)| digits(n));
    // What `systemd-run` names a unit it was given no name for.
    let unnamed = stem.strip_prefix("run-").is_some_and(|id| {
        id.strip_prefix(['r', 'p', 'u'])
            .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()) || hex(n))
    });
    let scope_id = kind == "scope"
        && ID_SCOPES
            .iter()
            .filter_map(|p| stem.strip_prefix(p))
            .any(hex);
    keyed || marked || numbered || unnamed || scope_id || ends_in_uuid(stem)
}

/// Whether a message is the clearing of a unit's retained end, which says nothing ended.
pub fn withdrawn(topic: &str, payload: &[u8]) -> bool {
    payload.is_empty() && unit_of(topic).is_some()
}

/// The unit a [`topic`] is of.
pub fn unit_of(topic: &str) -> Option<&str> {
    topic
        .strip_prefix("unit/")?
        .strip_suffix("/ran")
        .filter(|u| !u.is_empty() && !u.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::topics::filter_selects;

    #[test_id(tvdrypr)]
    #[test]
    fn a_units_filter_hears_its_own_topic_and_a_glob_hears_every_units() {
        let name = "spira-run-a_2db-k.service";
        assert_eq!(unit_of(&topic(name)), Some(name));
        assert!(filter_selects(&filter(name), &topic(name)));
        assert!(!filter_selects(&filter("other.service"), &topic(name)));
        assert!(filter_selects(&filter("*"), &topic(name)));
        assert!(filter_selects(&filter("spira-*"), &topic("x.service")));
        assert_eq!(unit_of("unit//ran"), None);
        assert_eq!(unit_of("bead/a/state"), None);
    }

    #[test_id(tjmt2g5)]
    #[test]
    fn only_a_transient_name_made_for_one_run_is_one_off() {
        for unit in [
            "spira-run-sentinel_2dcall-builder_2d1794009721297_2d1.service",
            "spira-run-source_2dcheck-x_2d7.scope",
            "libpod-0a9f.scope",
            "libpod-conmon-0a9f.scope",
            "crun-buildah-buildah123.scope",
            "spira-run-batcher.local-spira.49b8ff96a071.certify1.service",
            "spira-run-gate_2dprebuild-spira_2ffe024aa33b6ced798b8133a96df3ac3a160c3b95.service",
            "spira-run-hel.sweep-spira:spira_2fsp_2d5s6:a45277b2f60535ea.service",
            "spira-run-release_2dactivate-07f746461e75.service",
            "spira-run-queue.step-reconcile.deck_2d20261212T163152Z.service",
            "spira-testenv-1234.scope",
            "spira-round-spira.49b8ff96a0-1796154452-0.scope",
            "spira-gate-quota-99.scope",
            "spira-dwarf-builder-directed-1797178517.service",
            "run-p12-i13.scope",
            "run-r0a9f.service",
            "tmux-spawn-0232b18d-214b-4413-96d7-0a138afcc0f7.scope",
        ] {
            assert!(one_off(unit), "{unit}");
        }
        for unit in [
            "spira-run-landing_2dstart-landing.service",
            "spira-run-czar_2dpass-r7.service",
            "spira-run-gate.worker-0_2fgate_2f1.service",
            "spira-broker-prod.service",
            "user@1000.service",
            "libpod-payload.scope",
            "libpod-12.service",
            "x_2d.service",
        ] {
            assert!(!one_off(unit), "{unit}");
        }
    }
}

//! The cockpit's snapshot writer: what it reads, how it merges and judges what it read, and the
//! program that publishes it (`cockpit-snapshot`). The probes are `cockpit_collect::probes`; this
//! module holds the fragment lifecycle each probe carries, the merge into one `Kv`, the digest
//! that decides whether a snapshot is new, and the ops document's two groups of reads.

pub mod serve;
pub mod view;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::health::model::Snapshot as Pane;

/// The supervisor's fragment status (`never/ok/stale/error/timeout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FragmentState {
    #[default]
    Never,
    Ok,
    Stale,
    Error,
    Timeout,
}

impl FragmentState {
    /// The status word the supervisor wrote (`_PROBE_STATUS`), which is also the step's `on`.
    pub fn word(self) -> &'static str {
        match self {
            FragmentState::Never => "never",
            FragmentState::Ok => "ok",
            FragmentState::Stale => "stale",
            FragmentState::Error => "error",
            FragmentState::Timeout => "timeout",
        }
    }

    pub fn of_word(w: &str) -> Option<FragmentState> {
        [
            FragmentState::Never,
            FragmentState::Ok,
            FragmentState::Stale,
            FragmentState::Error,
            FragmentState::Timeout,
        ]
        .into_iter()
        .find(|s| s.word() == w)
    }

    /// Whether a fragment in this status contributes its values (the merge's rule).
    pub fn has_values(self) -> bool {
        matches!(self, FragmentState::Ok | FragmentState::Stale)
    }
}

pub const FRAGMENT_TRANSITIONS: &[(FragmentState, &str, FragmentState)] = &[
    (FragmentState::Never, "ok", FragmentState::Ok),
    (FragmentState::Never, "error", FragmentState::Error),
    (FragmentState::Never, "timeout", FragmentState::Timeout),
    (FragmentState::Ok, "ok", FragmentState::Ok),
    (FragmentState::Ok, "stale", FragmentState::Stale),
    (FragmentState::Ok, "error", FragmentState::Error),
    (FragmentState::Ok, "timeout", FragmentState::Timeout),
    (FragmentState::Stale, "ok", FragmentState::Ok),
    (FragmentState::Error, "ok", FragmentState::Ok),
    (FragmentState::Timeout, "ok", FragmentState::Ok),
];

/// A fragment's next status on `on`, or a refusal naming the status it is in.
pub fn step(from: FragmentState, on: &str) -> Result<FragmentState, String> {
    FRAGMENT_TRANSITIONS
        .iter()
        .find(|(f, w, _)| *f == from && *w == on)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("a fragment in {from:?} cannot take {on:?}"))
}

/// One sub-probe's answer: its status, when it was read, whether it was killed, its keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fragment {
    pub status: FragmentState,
    pub at: u64,
    pub killed: bool,
    pub kv: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FragmentCarry {
    pub at: u64,
    pub status: FragmentState,
    pub killed: bool,
}

/// `<tier>.state`: each probe's fragment status and the digest of the last published `Kv`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub fragments: BTreeMap<String, FragmentCarry>,
    pub digest: Option<String>,
}
/// The pinned key that names which scheduler instance is the cockpit snapshot's one
/// writer.
pub const WRITE_KEY: &str = "SPIRA_RUNTIME_COCKPIT_TIER_WRITE";

/// Ms from `now` until the earliest time a value in `fragments` names; `None` when none does.
/// A fragment that is stale still shows its last values, so only a time still to come counts.
pub fn read_again_in_ms(fragments: &BTreeMap<String, Fragment>, now: i64) -> Option<u64> {
    let named = |(name, f): (&String, &Fragment)| {
        let after = match f.status {
            FragmentState::Ok => f.at as i64,
            _ => now,
        };
        cockpit_collect::probes::inputs::named_time(
            registry_name(name),
            &f.kv.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            after,
        )
    };
    let at = fragments
        .iter()
        .filter(|(_, f)| f.status.has_values())
        .filter_map(named)
        .min()?;
    Some(u64::try_from(at - now).unwrap_or(0) * 1000)
}

/// The probe's name as the registry and the pane's meta keys spell it: `cockpit.now` is `now`.
pub fn registry_name(probe: &str) -> &str {
    probe.strip_prefix("cockpit.").unwrap_or(probe)
}

/// The tier's merged `Kv`: per probe in name order its meta keys, then every value key, the
/// first probe's value winning. A fragment with no values (`never`, `error`, `timeout`)
/// reads `?` for each key it names, never 0. `_PROBE_AT_` is when the status in `carried`
/// last moved, not when the probe was last read.
pub fn merged(
    fragments: &BTreeMap<String, Fragment>,
    carried: &BTreeMap<String, FragmentCarry>,
) -> Vec<(String, String)> {
    let mut out = vec![];
    for (name, f) in fragments {
        let n = registry_name(name);
        out.push((
            format!("_PROBE_AT_{n}"),
            carried.get(name).map_or(0, |c| c.at).to_string(),
        ));
        out.push((format!("_PROBE_STATUS_{n}"), f.status.word().to_string()));
        out.push((
            format!("SP_PROBE_KILLED_{n}"),
            u8::from(f.killed).to_string(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for f in fragments.values() {
        for (k, v) in &f.kv {
            if k != cockpit_collect::probes::inputs::DUE && seen.insert(k.clone()) {
                out.push((
                    k.clone(),
                    if f.status.has_values() {
                        v.clone()
                    } else {
                        "?".into()
                    },
                ));
            }
        }
    }
    out
}

/// `KEY=value` lines, unquoted: the publish writer quotes.
pub fn render(kv: &[(String, String)]) -> String {
    kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

/// The pass's own time: it is published with a change and never makes one, as are the
/// probes' [`cockpit_collect::probes::COMPUTED_AT_KEYS`].
const PASS_TIME: &str = "SP_AT";

/// Whether `key` can make a snapshot new. The pane draws a probe only while it is stalled
/// (`timeout`, `error`), so its status and kill flag count only then. `_PROBE_AT_` moves
/// only with the status, and every move the pane draws shows in the status line.
fn in_digest(kv: &[(String, String)], key: &str, value: &str) -> bool {
    if let Some(probe) = key.strip_prefix("SP_PROBE_KILLED_") {
        let status = format!("_PROBE_STATUS_{probe}");
        return kv.iter().any(|(k, v)| *k == status && Pane::is_stalled(v));
    }
    if key.starts_with("_PROBE_STATUS_") {
        return Pane::is_stalled(value);
    }
    key != PASS_TIME
        && !key.starts_with("_PROBE_AT_")
        && !cockpit_collect::probes::COMPUTED_AT_KEYS.contains(&key)
}

/// The digest of the keys [`in_digest`] keeps: what makes a snapshot new. A probe moving
/// among `ok`, `stale` and `never` leaves it where it was.
pub fn digest(kv: &[(String, String)]) -> String {
    let stable: String = kv
        .iter()
        .filter(|(k, v)| in_digest(kv, k, v))
        .map(|(k, v)| format!("{k}={v}\n"))
        .collect();
    let d = ring::digest::digest(&ring::digest::SHA256, stable.as_bytes());
    d.as_ref()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Each probe's carried status after this read. A status moves only along
/// [`FRAGMENT_TRANSITIONS`]; its `at` is the time it moved, so an idle read changes
/// nothing. A move the table does not have keeps the carried status.
pub fn carry_fragments(
    carry: &Carry,
    fragments: &BTreeMap<String, Fragment>,
) -> BTreeMap<String, FragmentCarry> {
    fragments
        .iter()
        .map(|(name, f)| {
            let was = carry.fragments.get(name).cloned().unwrap_or_default();
            let next = if was.status == f.status {
                FragmentCarry {
                    killed: f.killed,
                    ..was
                }
            } else {
                match step(was.status, f.status.word()) {
                    Ok(to) => FragmentCarry {
                        at: f.at,
                        status: to,
                        killed: f.killed,
                    },
                    Err(_) => was,
                }
            };
            (name.clone(), next)
        })
        .collect()
}

/// `wait_ms` from `now`, or the shorter wait until `due`.
fn no_later_than(wait_ms: Option<u64>, due: Option<i64>, now: i64) -> Option<u64> {
    let due = due.map(|at| u64::try_from(at - now).unwrap_or(0) * 1000);
    wait_ms.into_iter().chain(due).min()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::snapshot::FragmentState::{Error, Never, Ok as Good, Stale, Timeout};
    use crate::snapshot::{
        carry_fragments, digest, merged, read_again_in_ms, registry_name, render, step, Carry,
        Fragment, FragmentCarry, FragmentState,
    };

    fn frag(status: FragmentState, at: u64, kv: &[(&str, &str)]) -> Fragment {
        Fragment {
            status,
            at,
            killed: false,
            kv: kv
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn snap(_supervised: bool, fragments: &[(&str, Fragment)]) -> BTreeMap<String, Fragment> {
        fragments
            .iter()
            .map(|(n, f)| (n.to_string(), f.clone()))
            .collect()
    }

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test_id(t3v52ey)]
    #[test]
    fn a_snapshot_is_new_when_a_value_moves_and_not_when_only_the_pass_time_does() {
        let a = digest(&kv(&[("SP_AT", "1"), ("SP_READY", "4")]));
        assert_eq!(a, digest(&kv(&[("SP_AT", "2"), ("SP_READY", "4")])));
        assert_ne!(a, digest(&kv(&[("SP_AT", "1"), ("SP_READY", "5")])));
    }

    #[test_id(tq8huwu)]
    #[test]
    fn a_probe_moving_among_ok_and_stale_leaves_the_digest_but_a_timeout_does_not() {
        let at = |status| kv(&[("_PROBE_STATUS_p", status), ("SP_X", "1")]);
        assert_eq!(digest(&at("ok")), digest(&at("stale")));
        assert_ne!(digest(&at("ok")), digest(&at("timeout")));
    }

    #[test_id(tclj7qv)]
    #[test]
    fn a_fragment_moves_only_along_the_table_and_a_refusal_names_where_it_is() {
        assert_eq!(step(Never, "ok"), Ok(Good));
        assert_eq!(step(Good, "stale"), Ok(Stale));
        assert_eq!(step(Good, "timeout"), Ok(Timeout));
        assert_eq!(step(Error, "ok"), Ok(Good));
        assert_eq!(step(Timeout, "ok"), Ok(Good));
        assert_eq!(step(Stale, "ok"), Ok(Good));
        let refused = step(Stale, "error").expect_err("stale cannot go to error");
        assert!(
            refused.contains("Stale") && refused.contains("error"),
            "{refused}"
        );
        assert!(step(Error, "stale").is_err());
        assert!(step(Never, "stale").is_err());
    }

    #[test_id(txdx4zp)]
    #[test]
    fn a_status_word_reads_back_and_only_ok_and_stale_carry_values() {
        for s in [Never, Good, Stale, Error, Timeout] {
            assert_eq!(FragmentState::of_word(s.word()), Some(s));
        }
        assert_eq!(FragmentState::of_word("weird"), None);
        let with: Vec<_> = [Never, Good, Stale, Error, Timeout]
            .into_iter()
            .filter(|s| s.has_values())
            .collect();
        assert_eq!(with, [Good, Stale]);
    }

    #[test_id(t7k4yzt)]
    #[test]
    fn a_probe_is_named_without_its_cockpit_prefix() {
        assert_eq!(registry_name("cockpit.now"), "now");
        assert_eq!(registry_name("slots"), "slots");
    }

    #[test_id(tel6bs6)]
    #[test]
    fn a_tier_reads_again_at_the_earliest_time_its_values_name_and_otherwise_not_at_all() {
        use cockpit_collect::probes::inputs::DUE;
        let frags = |items: &[(&str, Fragment)]| {
            items
                .iter()
                .map(|(n, f)| (n.to_string(), f.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let quiet = frags(&[
            ("cockpit.now", frag(Good, 1_000, &[("SP_DWARF_N", "2")])),
            ("cockpit.well", frag(Good, 1_000, &[("SP_OPEN", "?")])),
        ]);
        assert_eq!(
            read_again_in_ms(&quiet, 1_100),
            None,
            "a live or unsure answer names no time"
        );
        let named = frags(&[
            (
                "cockpit.ratelim",
                frag(Good, 1_000, &[("SP_RATELIM0_7D_MIN", "1500")]),
            ),
            ("cockpit.core_detail", frag(Good, 1_000, &[(DUE, "1300")])),
        ]);
        assert_eq!(read_again_in_ms(&named, 1_100), Some(200_000));
        assert_eq!(
            read_again_in_ms(&named, 1_400),
            Some(0),
            "a time that passed while the pass ran is read at once"
        );
        let mut failed = named.clone();
        failed.get_mut("cockpit.core_detail").unwrap().status = Error;
        assert_eq!(
            read_again_in_ms(&failed, 1_100),
            Some(400_000),
            "an answer with no values names nothing"
        );
        let mut stale = named.clone();
        stale.get_mut("cockpit.core_detail").unwrap().status = Stale;
        assert_eq!(
            read_again_in_ms(&stale, 1_400),
            Some(100_000),
            "a stale answer's passed time asks for nothing"
        );
        assert_eq!(read_again_in_ms(&BTreeMap::new(), 1_000), None);
    }

    #[test_id(tyf8wnu)]
    #[test]
    fn a_fragment_with_no_values_reads_question_marks_and_the_first_probe_wins_a_shared_key() {
        let s = snap(
            true,
            &[
                ("cockpit.a", frag(Good, 5, &[("K", "first")])),
                ("cockpit.b", frag(Good, 5, &[("K", "second"), ("L", "x")])),
                ("cockpit.c", frag(Timeout, 5, &[("M", "lost")])),
            ],
        );
        let kv = merged(&s, &BTreeMap::new());
        let get = |k: &str| kv.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("K"), Some("first"));
        assert_eq!(get("L"), Some("x"));
        assert_eq!(get("M"), Some("?"));
        assert_eq!(get("_PROBE_STATUS_c"), Some("timeout"));
        assert_eq!(get("SP_PROBE_KILLED_a"), Some("0"));
        assert_eq!(
            get("_PROBE_AT_a"),
            Some("0"),
            "the time comes from the carry"
        );
    }

    #[test_id(t5qld30)]
    #[test]
    fn the_probe_time_is_the_time_the_status_moved_as_the_carry_holds_it() {
        let s = snap(true, &[("cockpit.a", frag(Good, 5, &[]))]);
        let carried = BTreeMap::from([(
            "cockpit.a".to_string(),
            FragmentCarry {
                at: 77,
                status: Good,
                killed: false,
            },
        )]);
        let kv = merged(&s, &carried);
        assert!(kv.contains(&("_PROBE_AT_a".to_string(), "77".to_string())));
    }

    #[test_id(tvcrnv8)]
    #[test]
    fn a_kv_renders_one_unquoted_line_per_key() {
        assert_eq!(render(&kv(&[("A", "1"), ("B", "x y")])), "A=1\nB=x y\n");
    }

    #[test_id(t0e1nmp)]
    #[test]
    fn a_status_carried_moves_with_its_time_and_an_idle_read_changes_nothing() {
        let carry = Carry::default();
        let first = carry_fragments(&carry, &snap(true, &[("p", frag(Good, 40, &[]))]));
        assert_eq!(
            first["p"],
            FragmentCarry {
                at: 40,
                status: Good,
                killed: false
            }
        );
        let held = Carry {
            fragments: first,
            digest: None,
        };
        let idle = carry_fragments(&held, &snap(true, &[("p", frag(Good, 99, &[]))]));
        assert_eq!(idle["p"].at, 40);
        let went = carry_fragments(&held, &snap(true, &[("p", frag(Timeout, 120, &[]))]));
        assert_eq!(went["p"].at, 120);
        assert_eq!(went["p"].status, Timeout);
    }

    #[test_id(tfj1zj6)]
    #[test]
    fn a_move_the_table_lacks_keeps_the_status_carried() {
        let held = Carry {
            fragments: BTreeMap::from([(
                "p".to_string(),
                FragmentCarry {
                    at: 10,
                    status: Stale,
                    killed: false,
                },
            )]),
            digest: None,
        };
        let next = carry_fragments(&held, &snap(true, &[("p", frag(Error, 50, &[]))]));
        assert_eq!(
            next["p"],
            FragmentCarry {
                at: 10,
                status: Stale,
                killed: false
            }
        );
    }
}

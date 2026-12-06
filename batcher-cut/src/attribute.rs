//! The `batcher attribute` verb's outcome: one line on stdout, read back by the scheduler's
//! batcher tasks from the leg's captured output (`unit.ran`'s stdout tail). The verb runs
//! `batcher::drive::attribute_round` on a round whose corpus was red: each red is attributed,
//! its owners ejected (or handed to their menders), and only the owners' suites re-run on the
//! survivors; the line says what is left to land, or why nothing does.

use serde_json::{json, Value};

/// The outcome line starts with this, so other output around it is never mistaken for it.
pub const PREFIX: &str = "attribution\t";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attribution {
    /// The survivors land: their ids and tips in round order, the longest per-red attribution
    /// wall, and whether a mender pass held the round's reds (`settle_mending` answered).
    Land {
        members: Vec<(String, String)>,
        attribution_secs: Option<u64>,
        mended: bool,
        /// The round worktree's HEAD when the attribution ended; empty when the line did not say.
        head: String,
    },
    /// Nothing lands; why.
    Blocked(String),
    /// Every member was ejected: no red stands, and nothing is left to land.
    Emptied(String),
    /// The harness failed (no VM, a dead container): the round was not judged, red or green.
    Fault(String),
    /// The attribution's own reruns faulted: the round is not judged and is left open.
    Faulted(String),
    /// The probe ceiling was reached without naming a member: the red is kept for the next
    /// round to convict, and the round is abandoned.
    Unconverged(String),
    /// A third pass of the round was red on tests that would again go to the flip judgement: the
    /// registry ids the round flipped. No member is charged or suspected.
    FlipLimit(Vec<String>),
    /// A tier red on one runner is green on the host it last ran green on: no member is
    /// charged, and the round certifies again pinned to the host.
    RunnerDifference {
        tests: Vec<String>,
        red_on: String,
        green_on: String,
    },
    /// The round was abandoned while the attribution ran: it is not judged, red or green.
    Abandoned,
}

impl Attribution {
    /// The outcome as the verb prints it: [`PREFIX`] and one JSON object.
    pub fn line(&self) -> String {
        let body = match self {
            Attribution::Land {
                members,
                attribution_secs,
                mended,
                head,
            } => {
                json!({ "end": "land", "members": members, "attribution_secs": attribution_secs, "mended": mended, "head": head })
            }
            Attribution::Blocked(why) => json!({ "end": "blocked", "why": why }),
            Attribution::Emptied(why) => json!({ "end": "emptied", "why": why }),
            Attribution::Fault(why) => json!({ "end": "fault", "why": why }),
            Attribution::Faulted(why) => json!({ "end": "faulted", "why": why }),
            Attribution::Unconverged(why) => json!({ "end": "unconverged", "why": why }),
            Attribution::FlipLimit(tests) => json!({ "end": "flip-limit", "tests": tests }),
            Attribution::RunnerDifference { tests, red_on, green_on } => {
                json!({ "end": "runner-difference", "tests": tests, "red_on": red_on, "green_on": green_on })
            }
            Attribution::Abandoned => json!({ "end": "abandoned" }),
        };
        format!("{PREFIX}{body}")
    }

    /// The last outcome line in `stdout`, or `None` when the verb printed none (it failed before
    /// deciding, or its output was lost).
    pub fn parse(stdout: &str) -> Option<Attribution> {
        let body: Value =
            serde_json::from_str(stdout.lines().rev().find_map(|l| l.strip_prefix(PREFIX))?)
                .ok()?;
        match body.get("end")?.as_str()? {
            "land" => {
                let members = body
                    .get("members")?
                    .as_array()?
                    .iter()
                    .map(|m| {
                        Some((
                            m.get(0)?.as_str()?.to_string(),
                            m.get(1)?.as_str()?.to_string(),
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(Attribution::Land {
                    members,
                    attribution_secs: body.get("attribution_secs").and_then(Value::as_u64),
                    mended: body.get("mended").and_then(Value::as_bool).unwrap_or(false),
                    head: body.get("head").and_then(Value::as_str).unwrap_or("").to_string(),
                })
            }
            "blocked" => Some(Attribution::Blocked(body.get("why")?.as_str()?.to_string())),
            "emptied" => Some(Attribution::Emptied(body.get("why")?.as_str()?.to_string())),
            "fault" => Some(Attribution::Fault(body.get("why")?.as_str()?.to_string())),
            "faulted" => Some(Attribution::Faulted(body.get("why")?.as_str()?.to_string())),
            "unconverged" => Some(Attribution::Unconverged(body.get("why")?.as_str()?.to_string())),
            "flip-limit" => Some(Attribution::FlipLimit(body.get("tests")?.as_array()?.iter().filter_map(|t| t.as_str().map(String::from)).collect())),
            "runner-difference" => Some(Attribution::RunnerDifference {
                tests: body.get("tests")?.as_array()?.iter().filter_map(|t| t.as_str().map(String::from)).collect(),
                red_on: body.get("red_on")?.as_str()?.to_string(),
                green_on: body.get("green_on")?.as_str()?.to_string(),
            }),
            "abandoned" => Some(Attribution::Abandoned),
            _ => None,
        }
    }
}

/// `id:tip,id:tip`, as `--members` takes it.
pub fn parse_members(csv: &str) -> Result<Vec<(String, String)>, String> {
    csv.split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.trim()
                .split_once(':')
                .map(|(i, t)| (i.to_string(), t.to_string()))
                .ok_or_else(|| format!("--members: {s:?} is not id:tip"))
        })
        .collect()
}

/// `--members`'s value for `members`.
pub fn members_arg(members: &[(String, String)]) -> String {
    members
        .iter()
        .map(|(i, t)| format!("{i}:{t}"))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn is_round_vm_fault(err: &str) -> bool {
    err.starts_with("round-vm:") && !err.contains("not a harness fault")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t68u0e5)]
    #[test]
    fn a_runner_difference_outcome_reads_back_with_its_tests_and_both_runners() {
        let seen = Attribution::RunnerDifference { tests: vec!["FAIL a b".into()], red_on: "ec2".into(), green_on: "host".into() };
        assert!(seen.line().contains("\"end\":\"runner-difference\""));
        assert_eq!(Attribution::parse(&seen.line()), Some(seen));
    }

    #[test_id(t9r3dg5)]
    #[test]
    fn sp_56d3l3_an_emptied_outcome_reads_back_as_emptied_not_blocked() {
        let emptied = Attribution::Emptied("unit-tests red ejected every member".into());
        assert_eq!(Attribution::parse(&emptied.line()), Some(emptied));
    }

    #[test_id(turqwo8)]
    #[test]
    fn an_abandoned_outcome_round_trips_and_is_not_blocked() {
        let line = Attribution::Abandoned.line();
        assert_eq!(Attribution::parse(&line), Some(Attribution::Abandoned));
        assert_eq!(line, format!("{PREFIX}{{\"end\":\"abandoned\"}}"));
    }

    #[test_id(twyrhwb)]
    #[test]
    fn a_land_line_round_trips_its_head_and_a_line_without_one_reads_as_empty() {
        let land = Attribution::Land {
            members: vec![("sp-a".into(), "t1".into())],
            attribution_secs: None,
            mended: false,
            head: "h2".into(),
        };
        assert_eq!(Attribution::parse(&land.line()), Some(land));
        let old = format!("{PREFIX}{}", r#"{"end":"land","members":[["sp-a","t1"]],"attribution_secs":null,"mended":false}"#);
        assert_eq!(
            Attribution::parse(&old),
            Some(Attribution::Land {
                members: vec![("sp-a".into(), "t1".into())],
                attribution_secs: None,
                mended: false,
                head: String::new(),
            })
        );
    }

    #[test_id(tmn6s9h)]
    #[test]
    fn a_faulted_outcome_reads_back_as_faulted_not_blocked_or_fault() {
        let faulted = Attribution::Faulted("attribution faulted: its reruns of test-x.sh could not run".into());
        assert_eq!(Attribution::parse(&faulted.line()), Some(faulted));
    }

    #[test_id(t8z7r1z)]
    #[test]
    fn an_outcome_reads_back_from_the_last_line_among_other_output() {
        let land = Attribution::Land {
            members: vec![("sp-a".into(), "t1".into()), ("sp-b".into(), "t2".into())],
            attribution_secs: Some(42),
            mended: true,
            head: "h2".into(),
        };
        let out = format!(
            "batcher spira: red test-x.sh → owner sp-c\n{}\nnoise after\n",
            land.line()
        );
        assert_eq!(Attribution::parse(&out), Some(land));
        let blocked = Attribution::Blocked("unattributed red test-y.sh".into());
        assert_eq!(
            Attribution::parse(&format!(
                "{}\n{}",
                Attribution::Blocked("first".into()).line(),
                blocked.line()
            )),
            Some(blocked),
            "the last line wins"
        );
    }

    #[test_id(t7ggq6a)]
    #[test]
    fn an_unconverged_outcome_round_trips_and_its_line_says_unconverged() {
        let u = Attribution::Unconverged("unit-tests red reproduces but 8 probes named no member (8 red on the failing tests, 0 green, 0 with no verdict)".into());
        assert!(u.line().contains(r#""end":"unconverged""#), "{}", u.line());
        assert_eq!(Attribution::parse(&u.line()), Some(u));
    }

    #[test_id(t7y9yca)]
    #[test]
    fn a_fault_reads_back_as_a_fault_not_a_block() {
        let fault = Attribution::Fault("round-vm: harness fault".into());
        assert_eq!(Attribution::parse(&fault.line()), Some(fault));
    }

    #[test_id(tjpgj4o)]
    #[test]
    fn only_a_round_vm_harness_fault_is_a_fault() {
        assert!(is_round_vm_fault(
            "round-vm: harness fault — the round VM did not come up"
        ));
        assert!(is_round_vm_fault(
            "round-vm: infrastructure fault — the round VM (h) was unreachable"
        ));
        assert!(!is_round_vm_fault(
            "round-vm: suite list mismatch, not a harness fault — x"
        ));
        assert!(!is_round_vm_fault("refresh failed after round-vm refresh"));
    }

    #[test_id(tphsy4q)]
    #[test]
    fn no_line_or_a_malformed_one_is_none() {
        assert_eq!(Attribution::parse("batcher: spira-lc unreachable\n"), None);
        assert_eq!(
            Attribution::parse(&format!("{PREFIX}{{\"end\":\"land\"}}")),
            None,
            "a land with no members is not an outcome"
        );
        assert_eq!(
            Attribution::parse(&format!("{PREFIX}{{\"end\":\"maybe\"}}")),
            None
        );
        assert_eq!(Attribution::parse(&format!("{PREFIX}not json")), None);
    }

    #[test_id(t6l5fgh)]
    #[test]
    fn members_round_trip_and_a_bad_one_refuses() {
        let m = vec![
            ("sp-a".to_string(), "t1".to_string()),
            ("sp-b".to_string(), "t2".to_string()),
        ];
        assert_eq!(parse_members(&members_arg(&m)), Ok(m));
        assert!(parse_members("sp-a").is_err());
        assert_eq!(parse_members(""), Ok(vec![]));
    }
}

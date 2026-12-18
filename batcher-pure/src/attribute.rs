//! The `batcher attribute` verb's outcome: one line on stdout, read back by the scheduler's
//! batcher tasks from the leg's captured output (`unit.ran`'s stdout tail). The verb runs
//! `batcher::drive::attribute_round` on a red round: each red goes to its mender and the answer
//! is executed; the line says what is left to land, or why nothing does.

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
    /// Nothing lands because an eject was refused: the member, the round and the refusal's text.
    /// No suite's red is the cause.
    EjectRefused(String),
    /// Every member was ejected: no red stands, and nothing is left to land.
    Emptied(String),
    /// The harness failed (no VM, a dead container): the round was not judged, red or green.
    Fault(String),
    /// The red was not judged: the round is abandoned and no member is charged.
    Faulted(String),
    /// Every red was judged the machine's by its mender: the round is abandoned, no member is
    /// charged, and none owes a solo trial.
    Environment(String),
    /// The pass the attribution follows faulted in its own setup before any suite or test phase ran:
    /// the `ROUND-FAULT:` line whole. No mender is owed and no member is charged; the round is
    /// certified again.
    SetupFault(String),
    /// A third pass of the round was red on tests that would again go to the flip judgement: the
    /// registry ids the round flipped. No member is charged or suspected.
    FlipLimit(Vec<String>),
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
            Attribution::EjectRefused(why) => json!({ "end": "eject-refused", "why": why }),
            Attribution::Emptied(why) => json!({ "end": "emptied", "why": why }),
            Attribution::Fault(why) => json!({ "end": "fault", "why": why }),
            Attribution::Faulted(why) => json!({ "end": "faulted", "why": why }),
            Attribution::Environment(why) => json!({ "end": "environment", "why": why }),
            Attribution::SetupFault(line) => json!({ "end": "setup-fault", "why": line }),
            Attribution::FlipLimit(tests) => json!({ "end": "flip-limit", "tests": tests }),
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
                    head: body
                        .get("head")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
            }
            "blocked" => Some(Attribution::Blocked(body.get("why")?.as_str()?.to_string())),
            "eject-refused" => Some(Attribution::EjectRefused(
                body.get("why")?.as_str()?.to_string(),
            )),
            "emptied" => Some(Attribution::Emptied(body.get("why")?.as_str()?.to_string())),
            "fault" => Some(Attribution::Fault(body.get("why")?.as_str()?.to_string())),
            "faulted" => Some(Attribution::Faulted(body.get("why")?.as_str()?.to_string())),
            "environment" => Some(Attribution::Environment(
                body.get("why")?.as_str()?.to_string(),
            )),
            "setup-fault" => Some(Attribution::SetupFault(
                body.get("why")?.as_str()?.to_string(),
            )),
            "flip-limit" => Some(Attribution::FlipLimit(
                body.get("tests")?
                    .as_array()?
                    .iter()
                    .filter_map(|t| t.as_str().map(String::from))
                    .collect(),
            )),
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

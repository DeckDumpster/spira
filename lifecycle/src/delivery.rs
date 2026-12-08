//! The delivery machine (design §3.1.2), run as the sub-state of the bead's IN_DELIVERY:
//! `Queued -> Batched -> Exited`. The transition table gives every (state, event) pair an
//! explicit outcome.
//!
//! Every delivery machine ends in exactly one of three exit events back to the bead:
//! `Delivered`, `Returned`, or `Requeued`. Once one fires, the delivery row is `Exited` and
//! has no further transitions — a new delivery is a new row, started fresh by the next
//! `deliver` event on the bead.

use crate::reason::ReturnedReason;
use crate::{Outcome, Refusal, Version};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    Queue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DeliveryState {
    Queued,
    Batched,
    Exited,
}

impl DeliveryState {
    pub fn is_terminal(self) -> bool {
        matches!(self, DeliveryState::Exited)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DeliveryState::Queued => "QUEUED",
            DeliveryState::Batched => "BATCHED",
            DeliveryState::Exited => "EXITED",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "QUEUED" => DeliveryState::Queued,
            "BATCHED" => DeliveryState::Batched,
            "EXITED" => DeliveryState::Exited,
            _ => return None,
        })
    }
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Queue => "queue",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "queue" => Mode::Queue,
            _ => return None,
        })
    }
}

/// The exit this delivery row concluded with, once `Exited`. Read by the cascade that
/// applies the matching event to the bead row in the same transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Exit {
    Delivered,
    Returned,
    Requeued,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeliveryRow {
    pub bead_id: String,
    pub mode: Mode,
    pub state: DeliveryState,
    pub batch_id: Option<String>,
    pub pr: Option<u64>,
    pub merge_sha: Option<String>,
    pub exit: Option<Exit>,
    pub version: Version,
}

impl DeliveryRow {
    pub fn start_queue(bead_id: impl Into<String>) -> Self {
        DeliveryRow {
            bead_id: bead_id.into(),
            mode: Mode::Queue,
            state: DeliveryState::Queued,
            batch_id: None,
            pr: None,
            merge_sha: None,
            exit: None,
            version: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DeliveryEventKind {
    /// The batcher cuts this member into a batch.
    Cut {
        batch_id: String,
    },
    Delivered {
        merge_sha: String,
        proof: String,
    },
    Returned {
        reason: ReturnedReason,
    },
    Requeued {
        tip: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeliveryEvent {
    pub expect: DeliveryState,
    pub version: Version,
    pub kind: DeliveryEventKind,
    pub actor: String,
}

fn illegal(row: &DeliveryRow, kind: &DeliveryEventKind) -> Outcome<DeliveryRow> {
    Outcome::refuse(
        row.clone(),
        Refusal::IllegalTransition {
            state: row.state.as_str().to_string(),
            event: format!("{kind:?}"),
        },
    )
}

fn terminal(row: &DeliveryRow) -> Outcome<DeliveryRow> {
    Outcome::refuse(
        row.clone(),
        Refusal::Terminal {
            state: row.state.as_str().to_string(),
        },
    )
}

/// Apply one event to one delivery row. Exhaustive over `(DeliveryState, DeliveryEventKind)`;
/// no wildcard arm.
pub fn apply(row: &DeliveryRow, ev: &DeliveryEvent) -> Outcome<DeliveryRow> {
    if ev.version != row.version {
        return Outcome::refuse(
            row.clone(),
            Refusal::StaleVersion {
                given: ev.version,
                current: row.version,
            },
        );
    }
    if ev.expect != row.state {
        return Outcome::refuse(
            row.clone(),
            Refusal::ExpectMismatch {
                expected: ev.expect.as_str().to_string(),
                actual: row.state.as_str().to_string(),
            },
        );
    }

    use DeliveryEventKind::*;

    match row.state {
        DeliveryState::Queued => match &ev.kind {
            Cut { batch_id } => {
                let mut new = row.clone();
                new.state = DeliveryState::Batched;
                new.batch_id = Some(batch_id.clone());
                new.version += 1;
                Outcome::applied(new)
            }
            Delivered { .. } | Returned { .. } | Requeued { .. } => illegal(row, &ev.kind),
        },

        DeliveryState::Batched => match &ev.kind {
            Delivered {
                merge_sha,
                proof: _,
            } => {
                let mut new = row.clone();
                new.state = DeliveryState::Exited;
                new.exit = Some(Exit::Delivered);
                new.merge_sha = Some(merge_sha.clone());
                new.version += 1;
                Outcome::applied(new)
            }
            Returned { .. } => {
                let mut new = row.clone();
                new.state = DeliveryState::Exited;
                new.exit = Some(Exit::Returned);
                new.version += 1;
                Outcome::applied(new)
            }
            Requeued { .. } => {
                let mut new = row.clone();
                new.state = DeliveryState::Exited;
                new.exit = Some(Exit::Requeued);
                new.version += 1;
                Outcome::applied(new)
            }
            Cut { .. } => illegal(row, &ev.kind),
        },

        DeliveryState::Exited => match &ev.kind {
            Cut { .. } | Delivered { .. } | Returned { .. } | Requeued { .. } => terminal(row),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds() -> Vec<DeliveryEventKind> {
        vec![
            DeliveryEventKind::Cut {
                batch_id: "b1".into(),
            },
            DeliveryEventKind::Delivered {
                merge_sha: "s".into(),
                proof: "p".into(),
            },
            DeliveryEventKind::Returned {
                reason: ReturnedReason::PushRejected,
            },
            DeliveryEventKind::Requeued { tip: "t".into() },
        ]
    }

    fn ev(expect: DeliveryState, version: Version, kind: DeliveryEventKind) -> DeliveryEvent {
        DeliveryEvent {
            expect,
            version,
            kind,
            actor: "test".into(),
        }
    }

    #[test_id(thtqkvj)]
    #[test]
    fn every_state_event_pair_has_an_explicit_outcome() {
        for &state in &[
            DeliveryState::Queued,
            DeliveryState::Batched,
            DeliveryState::Exited,
        ] {
            for kind in kinds() {
                let mut row = DeliveryRow::start_queue("sp-x");
                row.state = state;
                let out = apply(&row, &ev(state, row.version, kind));
                if out.applied {
                    assert_eq!(out.row.version, row.version + 1);
                } else {
                    assert_eq!(out.row, row);
                }
            }
        }
    }

    #[test_id(t2kgfzu)]
    #[test]
    fn terminal_absorbs_everything() {
        let mut row = DeliveryRow::start_queue("sp-x");
        row.state = DeliveryState::Exited;
        for kind in kinds() {
            let out = apply(&row, &ev(DeliveryState::Exited, 0, kind));
            assert!(!out.applied);
            assert!(matches!(out.refusal, Some(Refusal::Terminal { .. })));
        }
    }

    #[test_id(tkeae34)]
    #[test]
    fn queue_mode_full_cycle() {
        let row = DeliveryRow::start_queue("sp-x");
        let out = apply(
            &row,
            &ev(
                DeliveryState::Queued,
                0,
                DeliveryEventKind::Cut {
                    batch_id: "b1".into(),
                },
            ),
        );
        assert!(out.applied);
        assert_eq!(out.row.state, DeliveryState::Batched);
        assert_eq!(out.row.batch_id.as_deref(), Some("b1"));

        let out2 = apply(
            &out.row,
            &ev(
                DeliveryState::Batched,
                out.row.version,
                DeliveryEventKind::Delivered {
                    merge_sha: "sha1".into(),
                    proof: "ancestry".into(),
                },
            ),
        );
        assert!(out2.applied);
        assert_eq!(out2.row.state, DeliveryState::Exited);
        assert_eq!(out2.row.exit, Some(Exit::Delivered));
    }

    #[test_id(tj86dd3)]
    #[test]
    fn expect_mismatch_never_mutates() {
        let row = DeliveryRow::start_queue("sp-x");
        let out = apply(
            &row,
            &ev(
                DeliveryState::Batched,
                0,
                DeliveryEventKind::Delivered {
                    merge_sha: "s".into(),
                    proof: "p".into(),
                },
            ),
        );
        assert!(!out.applied);
        assert_eq!(out.row, row);
    }
}

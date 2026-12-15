//! The attempt machine: one start of a dwarf session on an executor slot. An attempt is
//! RESERVED before its start is sent, STARTED once the executor answered, RUNNING once the
//! session is known to run (it claimed, or the executor reports it live), CANCELLING while a
//! stop awaits confirmation, and ends in one terminal state, which is the only place its slot
//! is released. A move that repeats one already made is [`repeats`], not a refusal: the caller
//! answers it with the first outcome and writes nothing.

/// The start of the outcome an operator's release records.
const RELEASED: &str = "released by ";

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum AttemptState {
    Reserved,
    Started,
    Running,
    /// A completed result is held until its sync settles: the invocation ended, the session is not
    /// an executor failure, and the slot stays held.
    Pending,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    /// A later attempt took the slot over: nothing of this one is released.
    Superseded,
}

impl AttemptState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            AttemptState::Completed
                | AttemptState::Failed
                | AttemptState::Cancelled
                | AttemptState::Superseded
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AttemptState::Reserved => "RESERVED",
            AttemptState::Started => "STARTED",
            AttemptState::Running => "RUNNING",
            AttemptState::Pending => "PENDING",
            AttemptState::Cancelling => "CANCELLING",
            AttemptState::Completed => "COMPLETED",
            AttemptState::Failed => "FAILED",
            AttemptState::Cancelled => "CANCELLED",
            AttemptState::Superseded => "SUPERSEDED",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "RESERVED" => AttemptState::Reserved,
            "STARTED" => AttemptState::Started,
            "RUNNING" => AttemptState::Running,
            "PENDING" => AttemptState::Pending,
            "CANCELLING" => AttemptState::Cancelling,
            "COMPLETED" => AttemptState::Completed,
            "FAILED" => AttemptState::Failed,
            "CANCELLED" => AttemptState::Cancelled,
            "SUPERSEDED" => AttemptState::Superseded,
            _ => return None,
        })
    }
}

/// A claim's fencing token, ordered: a later claim's is greater.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct FenceToken {
    pub main: u64,
    pub sub: u32,
}

/// Where the registered executor's adapter placed the session, as the adapter reported it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Placement {
    pub allocation: String,
    pub engine: String,
    pub model: String,
}

/// Where a submit ask stands: only a request that finished applied or refused moves it off
/// `Unapplied`; a receipt, a sync or a relay never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AskState {
    Unapplied,
    Applied,
    Refused,
}

/// One `work submit` a session made, kept on its attempt until its request is answered.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ask {
    pub id: String,
    /// The request exactly as the session made it, sent again unchanged.
    pub argv: Vec<String>,
    /// The tip the request names.
    pub tip: Option<String>,
    pub state: AskState,
    /// The `wr-<n>` the service last gave for it.
    pub receipt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AttemptRow {
    pub attempt_id: String,
    pub rune: String,
    pub worker: String,
    /// The executor allocation this attempt holds.
    pub slot: String,
    /// The item the session claimed and the fence of that claim; both set by the Claimed event.
    pub bead: Option<String>,
    pub fence: Option<FenceToken>,
    pub state: AttemptState,
    /// What ended it, once terminal.
    pub outcome: Option<String>,
    /// The registered executor whose adapter places this attempt's session; `None` is `local`.
    #[serde(default)]
    pub executor: Option<String>,
    /// The placement the executor's adapter reported; `None` until it does.
    #[serde(default)]
    pub placement: Option<Placement>,
    /// When a pass first left the attempt unsettled for want of the adapter's confirmation.
    #[serde(default)]
    pub awaiting_since: Option<i64>,
    #[serde(default)]
    pub awaiting_why: Option<String>,
    /// A completed result is owed: the invocation ended with no failure stated, or a submit was asked.
    #[serde(default)]
    pub owed: bool,
    /// The final sync answered synced.
    #[serde(default)]
    pub synced: bool,
    /// The tip the invocation ended at, once Home has learned it; never changes after.
    #[serde(default)]
    pub tip: Option<String>,
    /// The submits the session asked for, oldest first.
    #[serde(default)]
    pub asks: Vec<Ask>,
}

impl AttemptRow {
    /// The latest ask, when it is not yet answered applied or refused.
    pub fn unapplied_ask(&self) -> Option<&Ask> {
        self.asks.last().filter(|a| a.state == AskState::Unapplied)
    }

    pub fn reserve(
        attempt_id: impl Into<String>,
        rune: impl Into<String>,
        worker: impl Into<String>,
        slot: impl Into<String>,
    ) -> Self {
        AttemptRow {
            attempt_id: attempt_id.into(),
            rune: rune.into(),
            worker: worker.into(),
            slot: slot.into(),
            bead: None,
            fence: None,
            state: AttemptState::Reserved,
            outcome: None,
            executor: None,
            placement: None,
            awaiting_since: None,
            awaiting_why: None,
            owed: false,
            synced: false,
            tip: None,
            asks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AttemptEvent {
    /// The executor answered the start.
    Started,
    /// The session is running: the executor reports it live, or it claimed.
    Running,
    /// The session claimed `bead` under `fence`.
    Claimed { bead: String, fence: FenceToken },
    /// A stop is asked for and awaits confirmation.
    Cancel,
    /// The executor confirmed the invocation ended: the only move that releases the slot.
    Settle { to: AttemptState, why: String },
    /// A later attempt now holds the slot.
    Supersede,
    /// The session runs on registered executor `name`; recorded before any adapter verb runs.
    Executor { name: String },
    /// The adapter reports where it placed the session.
    Placement(Placement),
    /// A pass left the attempt unsettled: the adapter has not confirmed the invocation ended.
    Await { at: i64, why: String },
    /// An operator released an attempt awaiting confirmation, settling it `Cancelled`.
    Release { by: String, why: String },
    /// A completed result is owed to this attempt.
    Owed,
    /// The sync answered known invalid output: no completed result is owed.
    Disown,
    /// The invocation ended and the result's sync has not settled: the attempt waits as pending.
    Pend,
    /// Home learned the tip the invocation ended at.
    Tip { tip: String },
    /// The final sync answered synced.
    Synced,
    /// The session asked to submit `argv`; a repeat of the latest unapplied ask is that ask.
    Ask {
        argv: Vec<String>,
        tip: Option<String>,
    },
    /// The service gave `receipt` for ask `ask`.
    Receipt { ask: String, receipt: String },
    /// Ask `ask`'s request finished applied or refused.
    Answer { ask: String, applied: bool },
}

impl AttemptEvent {
    pub fn name(&self) -> &'static str {
        match self {
            AttemptEvent::Started => "Started",
            AttemptEvent::Running => "Running",
            AttemptEvent::Claimed { .. } => "Claimed",
            AttemptEvent::Cancel => "Cancel",
            AttemptEvent::Settle { .. } => "Settle",
            AttemptEvent::Supersede => "Supersede",
            AttemptEvent::Executor { .. } => "Executor",
            AttemptEvent::Placement(_) => "Placement",
            AttemptEvent::Await { .. } => "Await",
            AttemptEvent::Release { .. } => "Release",
            AttemptEvent::Owed => "Owed",
            AttemptEvent::Disown => "Disown",
            AttemptEvent::Pend => "Pend",
            AttemptEvent::Tip { .. } => "Tip",
            AttemptEvent::Synced => "Synced",
            AttemptEvent::Ask { .. } => "Ask",
            AttemptEvent::Receipt { .. } => "Receipt",
            AttemptEvent::Answer { .. } => "Answer",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AttemptRefusal {
    /// The attempt already ended; `state` is where.
    Terminal { state: String },
    /// A claim fence other than the one the attempt is bound to.
    FenceBound { held: FenceToken, given: FenceToken },
    /// A `Settle` into a state that is not terminal.
    NotTerminal { to: String },
    /// An event carrying a fence older than the allocation's current attempt.
    StaleFence {
        given: Option<FenceToken>,
        held_by: Option<String>,
    },
    /// The attempt already records another executor.
    ExecutorBound { held: String },
    /// The attempt already holds another placement.
    PlacementBound { held: Placement },
    /// The attempt records no executor, so no adapter's confirmation is awaited.
    NoExecutor,
    /// A release of an attempt that is not awaiting its executor's confirmation.
    NotAwaiting { state: String },
    /// A completed result is owed to no attempt in this state: it is being cancelled.
    NotOwable { state: String },
    /// The attempt owes no completed result, or its sync already settled: nothing is pending.
    NotPendable,
    /// The attempt already records another tip.
    TipBound { held: String },
    /// The attempt holds no such ask.
    NoAsk { ask: String },
    /// The ask was already answered the other way.
    AskAnswered { ask: String, state: AskState },
}

pub struct Applied {
    pub row: AttemptRow,
    pub refusal: Option<AttemptRefusal>,
}

/// Whether the row is already where `ev` would leave it, so the move is answered and not made.
pub fn repeats(row: &AttemptRow, ev: &AttemptEvent) -> bool {
    match ev {
        AttemptEvent::Started => row.state >= AttemptState::Started,
        AttemptEvent::Running => row.state >= AttemptState::Running,
        AttemptEvent::Claimed { bead, fence } => {
            row.bead.as_deref() == Some(bead) && row.fence == Some(*fence)
        }
        AttemptEvent::Cancel => row.state >= AttemptState::Cancelling,
        AttemptEvent::Settle { .. } | AttemptEvent::Supersede => row.state.is_terminal(),
        AttemptEvent::Executor { name } => {
            !row.state.is_terminal() && row.executor.as_deref() == Some(name)
        }
        AttemptEvent::Placement(p) => !row.state.is_terminal() && row.placement.as_ref() == Some(p),
        AttemptEvent::Await { why, .. } => {
            !row.state.is_terminal()
                && row.awaiting_since.is_some()
                && row.awaiting_why.as_deref() == Some(why)
        }
        AttemptEvent::Release { .. } => {
            row.state == AttemptState::Cancelled
                && row
                    .outcome
                    .as_deref()
                    .is_some_and(|o| o.starts_with(RELEASED))
        }
        AttemptEvent::Owed => row.owed,
        AttemptEvent::Disown => !row.owed && row.unapplied_ask().is_none(),
        AttemptEvent::Pend => row.state == AttemptState::Pending,
        AttemptEvent::Tip { tip } => row.tip.as_deref() == Some(tip),
        AttemptEvent::Synced => row.synced,
        AttemptEvent::Ask { .. } => row.unapplied_ask().is_some(),
        AttemptEvent::Receipt { ask, receipt } => row
            .asks
            .iter()
            .any(|a| a.id == *ask && a.receipt.as_deref() == Some(receipt)),
        AttemptEvent::Answer { ask, applied } => row.asks.iter().any(|a| {
            a.id == *ask
                && a.state
                    == if *applied {
                        AskState::Applied
                    } else {
                        AskState::Refused
                    }
        }),
    }
}

/// Applies `ev`; a refusal leaves the row as it was.
pub fn apply(row: &AttemptRow, ev: &AttemptEvent) -> Result<AttemptRow, AttemptRefusal> {
    let mut next = row.clone();
    match ev {
        AttemptEvent::Settle { to, why } => {
            if !to.is_terminal() || *to == AttemptState::Superseded {
                return Err(AttemptRefusal::NotTerminal {
                    to: to.as_str().into(),
                });
            }
            refuse_terminal(row)?;
            next.state = *to;
            next.outcome = Some(why.clone());
        }
        AttemptEvent::Executor { name } => {
            refuse_terminal(row)?;
            if let Some(held) = &row.executor {
                return Err(AttemptRefusal::ExecutorBound { held: held.clone() });
            }
            next.executor = Some(name.clone());
        }
        AttemptEvent::Placement(p) => {
            refuse_terminal(row)?;
            if let Some(held) = &row.placement {
                return Err(AttemptRefusal::PlacementBound { held: held.clone() });
            }
            next.placement = Some(p.clone());
        }
        AttemptEvent::Await { at, why } => {
            refuse_terminal(row)?;
            if row.executor.is_none() {
                return Err(AttemptRefusal::NoExecutor);
            }
            next.awaiting_since.get_or_insert(*at);
            next.awaiting_why = Some(why.clone());
        }
        AttemptEvent::Release { by, why } => {
            refuse_terminal(row)?;
            let (Some(_), Some(executor)) = (row.awaiting_since, &row.executor) else {
                return Err(AttemptRefusal::NotAwaiting {
                    state: row.state.as_str().into(),
                });
            };
            next.state = AttemptState::Cancelled;
            next.outcome = Some(format!(
                "{RELEASED}{by}: {why}; executor {executor} never confirmed the invocation ended"
            ));
        }
        AttemptEvent::Supersede => {
            refuse_terminal(row)?;
            next.state = AttemptState::Superseded;
            next.outcome = Some("a later attempt holds the slot".into());
        }
        AttemptEvent::Cancel => {
            refuse_terminal(row)?;
            next.state = AttemptState::Cancelling;
        }
        AttemptEvent::Owed => {
            refuse_terminal(row)?;
            if row.state == AttemptState::Cancelling {
                return Err(AttemptRefusal::NotOwable {
                    state: row.state.as_str().into(),
                });
            }
            next.owed = true;
        }
        AttemptEvent::Disown => {
            refuse_terminal(row)?;
            next.owed = false;
            for ask in next
                .asks
                .iter_mut()
                .filter(|a| a.state == AskState::Unapplied)
            {
                ask.state = AskState::Refused;
            }
            if row.state == AttemptState::Pending {
                next.state = AttemptState::Running;
            }
        }
        AttemptEvent::Pend => {
            refuse_terminal(row)?;
            let settled = row.synced && row.unapplied_ask().is_none();
            if !row.owed || settled || row.state == AttemptState::Cancelling {
                return Err(AttemptRefusal::NotPendable);
            }
            next.state = AttemptState::Pending;
        }
        AttemptEvent::Tip { tip } => {
            refuse_terminal(row)?;
            if let Some(held) = &row.tip {
                return Err(AttemptRefusal::TipBound { held: held.clone() });
            }
            next.tip = Some(tip.clone());
        }
        AttemptEvent::Synced => {
            refuse_terminal(row)?;
            next.synced = true;
        }
        AttemptEvent::Ask { argv, tip } => {
            refuse_terminal(row)?;
            next.owed = true;
            next.asks.push(Ask {
                id: format!("ask-{}", row.asks.len() + 1),
                argv: argv.clone(),
                tip: tip.clone(),
                state: AskState::Unapplied,
                receipt: None,
            });
        }
        AttemptEvent::Receipt { ask, receipt } => {
            refuse_terminal(row)?;
            let held = next.asks.iter_mut().find(|a| a.id == *ask);
            let Some(held) = held else {
                return Err(AttemptRefusal::NoAsk { ask: ask.clone() });
            };
            if held.state != AskState::Unapplied {
                return Err(AttemptRefusal::AskAnswered {
                    ask: ask.clone(),
                    state: held.state,
                });
            }
            held.receipt = Some(receipt.clone());
        }
        AttemptEvent::Answer { ask, applied } => {
            refuse_terminal(row)?;
            let held = next.asks.iter_mut().find(|a| a.id == *ask);
            let Some(held) = held else {
                return Err(AttemptRefusal::NoAsk { ask: ask.clone() });
            };
            if held.state != AskState::Unapplied {
                return Err(AttemptRefusal::AskAnswered {
                    ask: ask.clone(),
                    state: held.state,
                });
            }
            held.state = if *applied {
                AskState::Applied
            } else {
                AskState::Refused
            };
        }
        AttemptEvent::Started => {
            refuse_terminal(row)?;
            next.state = AttemptState::Started;
        }
        AttemptEvent::Running => {
            refuse_terminal(row)?;
            next.state = AttemptState::Running;
        }
        AttemptEvent::Claimed { bead, fence } => {
            refuse_terminal(row)?;
            if let Some(held) = row.fence {
                return Err(AttemptRefusal::FenceBound {
                    held,
                    given: *fence,
                });
            }
            next.bead = Some(bead.clone());
            next.fence = Some(*fence);
            next.state = next.state.max(AttemptState::Running);
        }
    }
    Ok(next)
}

fn refuse_terminal(row: &AttemptRow) -> Result<(), AttemptRefusal> {
    if row.state.is_terminal() {
        return Err(AttemptRefusal::Terminal {
            state: row.state.as_str().into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> AttemptRow {
        AttemptRow::reserve("at-1", "builder", "w", "slot")
    }

    fn settle(to: AttemptState) -> AttemptEvent {
        AttemptEvent::Settle {
            to,
            why: "ended".into(),
        }
    }

    #[test_id(twufhp5)]
    #[test]
    fn a_settled_attempt_takes_no_second_terminal_state_and_the_move_is_a_repeat() {
        let done = apply(&row(), &settle(AttemptState::Completed)).unwrap();
        assert!(repeats(&done, &settle(AttemptState::Cancelled)));
        assert_eq!(
            apply(&done, &settle(AttemptState::Cancelled)),
            Err(AttemptRefusal::Terminal {
                state: "COMPLETED".into()
            })
        );
    }

    #[test_id(tdrzcje)]
    #[test]
    fn a_release_of_an_attempt_the_adapter_confirmed_is_refused_not_answered_as_a_repeat() {
        let mut awaiting = AttemptRow::reserve("at-1", "builder", "w", "slot");
        awaiting.executor = Some("far".into());
        let ask = AttemptEvent::Await {
            at: 5,
            why: "running".into(),
        };
        let awaiting = apply(&awaiting, &ask).unwrap();
        let release = AttemptEvent::Release {
            by: "ryan".into(),
            why: "gone".into(),
        };
        let confirmed = apply(&awaiting, &settle(AttemptState::Failed)).unwrap();
        assert!(!repeats(&confirmed, &release));
        assert!(matches!(
            apply(&confirmed, &release),
            Err(AttemptRefusal::Terminal { .. })
        ));
        let released = apply(&awaiting, &release).unwrap();
        assert!(repeats(&released, &release));
        assert_eq!(released.state, AttemptState::Cancelled);
    }

    #[test_id(t6xqgcu)]
    #[test]
    fn an_attempt_takes_one_placement_and_a_repeat_is_answered_not_made() {
        let p = |a: &str| {
            AttemptEvent::Placement(Placement {
                allocation: a.into(),
                engine: "claude".into(),
                model: "m-1".into(),
            })
        };
        let placed = apply(&row(), &p("ws-a")).unwrap();
        assert!(repeats(&placed, &p("ws-a")));
        assert!(!repeats(&placed, &p("ws-b")));
        assert!(matches!(
            apply(&placed, &p("ws-b")),
            Err(AttemptRefusal::PlacementBound { .. })
        ));
        let old: AttemptRow = serde_json::from_value(serde_json::json!({
            "attempt_id": "at-1", "rune": "builder", "worker": "w", "slot": "slot",
            "bead": null, "fence": null, "state": "Reserved", "outcome": null
        }))
        .unwrap();
        assert_eq!(old.placement, None);
        let ended = apply(&placed, &settle(AttemptState::Failed)).unwrap();
        assert!(!repeats(&ended, &p("ws-a")));
    }

    #[test_id(tnv26hl)]
    #[test]
    fn a_claim_binds_one_fence_and_a_second_fence_is_refused() {
        let first = AttemptEvent::Claimed {
            bead: "sp-a".into(),
            fence: FenceToken { main: 5, sub: 0 },
        };
        let bound = apply(&row(), &first).unwrap();
        assert_eq!(bound.state, AttemptState::Running);
        assert!(repeats(&bound, &first));
        let other = AttemptEvent::Claimed {
            bead: "sp-a".into(),
            fence: FenceToken { main: 9, sub: 0 },
        };
        assert!(matches!(
            apply(&bound, &other),
            Err(AttemptRefusal::FenceBound { .. })
        ));
    }

    #[test_id(ti388vr)]
    #[test]
    fn a_settle_into_a_live_or_superseded_state_is_refused() {
        for to in [AttemptState::Running, AttemptState::Superseded] {
            assert!(matches!(
                apply(&row(), &settle(to)),
                Err(AttemptRefusal::NotTerminal { .. })
            ));
        }
    }

    fn owed_and_ended() -> AttemptRow {
        let r = apply(&row(), &AttemptEvent::Executor { name: "far".into() }).unwrap();
        apply(&r, &AttemptEvent::Owed).unwrap()
    }

    #[test_id(t8yb16w)]
    #[test]
    fn an_attempt_with_a_result_owed_and_no_settled_sync_pends_and_a_cancelling_one_never_does() {
        let pending = apply(&owed_and_ended(), &AttemptEvent::Pend).unwrap();
        assert_eq!(pending.state, AttemptState::Pending);
        assert!(repeats(&pending, &AttemptEvent::Pend));
        assert_eq!(
            apply(&row(), &AttemptEvent::Pend),
            Err(AttemptRefusal::NotPendable),
            "nothing is owed"
        );
        let cancelling = apply(&row(), &AttemptEvent::Cancel).unwrap();
        assert!(matches!(
            apply(&cancelling, &AttemptEvent::Owed),
            Err(AttemptRefusal::NotOwable { .. })
        ));
        let synced = apply(&owed_and_ended(), &AttemptEvent::Synced).unwrap();
        assert_eq!(
            apply(&synced, &AttemptEvent::Pend),
            Err(AttemptRefusal::NotPendable)
        );
    }

    #[test_id(tl3ohc2)]
    #[test]
    fn a_pending_attempt_settles_and_cancels_through_the_moves_every_attempt_has() {
        let pending = apply(&owed_and_ended(), &AttemptEvent::Pend).unwrap();
        let done = apply(&pending, &settle(AttemptState::Completed)).unwrap();
        assert!(done.state.is_terminal());
        let cancelling = apply(&pending, &AttemptEvent::Cancel).unwrap();
        assert_eq!(cancelling.state, AttemptState::Cancelling);
        assert!(AttemptState::Pending < AttemptState::Cancelling);
        assert!(!AttemptState::Pending.is_terminal());
    }

    #[test_id(tk9lyqe)]
    #[test]
    fn a_known_invalid_sync_disowns_the_result_so_nothing_stays_pending() {
        let pending = apply(&owed_and_ended(), &AttemptEvent::Pend).unwrap();
        let disowned = apply(&pending, &AttemptEvent::Disown).unwrap();
        assert!(!disowned.owed && disowned.state == AttemptState::Running);
        assert!(repeats(&disowned, &AttemptEvent::Disown));
        assert_eq!(
            apply(&disowned, &AttemptEvent::Pend),
            Err(AttemptRefusal::NotPendable)
        );
    }

    fn ask(argv: &str) -> AttemptEvent {
        AttemptEvent::Ask {
            argv: vec![argv.into()],
            tip: Some("aaa".into()),
        }
    }

    #[test_id(tturu3b)]
    #[test]
    fn a_repeated_ask_is_the_latest_unapplied_one_and_a_refused_ask_is_followed_by_a_new_one() {
        let one = apply(&row(), &ask("submit")).unwrap();
        assert!(one.owed && one.unapplied_ask().unwrap().id == "ask-1");
        assert!(repeats(&one, &ask("submit")));
        let refused = apply(
            &one,
            &AttemptEvent::Answer {
                ask: "ask-1".into(),
                applied: false,
            },
        )
        .unwrap();
        assert!(refused.unapplied_ask().is_none() && !repeats(&refused, &ask("submit")));
        let two = apply(&refused, &ask("submit")).unwrap();
        assert_eq!(two.unapplied_ask().unwrap().id, "ask-2");
        assert_eq!(two.asks.len(), 2);
    }

    #[test_id(t00204j)]
    #[test]
    fn a_receipt_never_answers_an_ask_and_an_answer_is_never_reversed() {
        let one = apply(&row(), &ask("submit")).unwrap();
        let receipt = AttemptEvent::Receipt {
            ask: "ask-1".into(),
            receipt: "wr-3".into(),
        };
        let held = apply(&one, &receipt).unwrap();
        assert!(repeats(&held, &receipt) && held.unapplied_ask().is_some());
        let applied = apply(
            &held,
            &AttemptEvent::Answer {
                ask: "ask-1".into(),
                applied: true,
            },
        )
        .unwrap();
        assert!(matches!(
            apply(
                &applied,
                &AttemptEvent::Answer {
                    ask: "ask-1".into(),
                    applied: false
                }
            ),
            Err(AttemptRefusal::AskAnswered { .. })
        ));
    }

    #[test_id(t3z3j8n)]
    #[test]
    fn a_synced_attempt_pends_only_while_its_latest_ask_is_unapplied() {
        let mut r = apply(&owed_and_ended(), &ask("submit")).unwrap();
        r = apply(&r, &AttemptEvent::Synced).unwrap();
        let pending = apply(&r, &AttemptEvent::Pend).unwrap();
        assert_eq!(pending.state, AttemptState::Pending);
        let done = apply(
            &pending,
            &AttemptEvent::Answer {
                ask: "ask-1".into(),
                applied: true,
            },
        )
        .unwrap();
        assert_eq!(
            apply(&done, &AttemptEvent::Pend),
            Err(AttemptRefusal::NotPendable)
        );
    }

    #[test_id(tnav4je)]
    #[test]
    fn a_known_invalid_sync_closes_each_unapplied_ask_as_refused() {
        let asked = apply(&owed_and_ended(), &ask("submit")).unwrap();
        let disowned = apply(&asked, &AttemptEvent::Disown).unwrap();
        assert_eq!(disowned.asks[0].state, AskState::Refused);
        assert!(disowned.unapplied_ask().is_none() && !disowned.owed);
        assert!(!repeats(&asked, &AttemptEvent::Disown));
        assert!(repeats(&disowned, &AttemptEvent::Disown));
    }

    #[test_id(ts57927)]
    #[test]
    fn an_attempt_with_an_unapplied_ask_pends_until_the_ask_is_applied_or_refused() {
        let asked = apply(&owed_and_ended(), &ask("submit")).unwrap();
        let answer = |applied| AttemptEvent::Answer {
            ask: "ask-1".into(),
            applied,
        };
        assert!(apply(&asked, &AttemptEvent::Pend).is_ok(), "sync unknown");
        let synced = apply(&asked, &AttemptEvent::Synced).unwrap();
        assert!(
            apply(&synced, &AttemptEvent::Pend).is_ok(),
            "synced, unapplied"
        );
        for applied in [true, false] {
            let done = apply(&synced, &answer(applied)).unwrap();
            assert_eq!(
                apply(&done, &AttemptEvent::Pend),
                Err(AttemptRefusal::NotPendable)
            );
        }
    }

    #[test_id(tq59aj9)]
    #[test]
    fn the_tip_is_recorded_once_and_a_different_one_is_refused_never_replaced() {
        let r = apply(&row(), &AttemptEvent::Tip { tip: "aaa".into() }).unwrap();
        let again = AttemptEvent::Tip { tip: "aaa".into() };
        assert!(repeats(&r, &again));
        assert_eq!(
            apply(&r, &AttemptEvent::Tip { tip: "bbb".into() }),
            Err(AttemptRefusal::TipBound { held: "aaa".into() })
        );
    }
}

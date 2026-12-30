//! The list of the day's state changes that `ops-transitions` answers from, so no request reads the
//! audit log. `fold_moves` is its only writer: each applied change of state on a machine the verb
//! names becomes a key of its own, and a key older than a day is deleted by a later fold.

use std::sync::MutexGuard;

use serde_json::{json, Value};
use state_store::{Backend, Compare, Item, Object, Request, Result, Txn};

use super::audits::move_of;
use super::dwell::branch;
use super::idle::{held, Mark};
use super::keys;
use super::landed::Landed;
use super::stays::{Cursor, DAY_S};
use super::store::Store;
use crate::ops::TRANSITION_MACHINES;

/// What one `fold_moves` call did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folded {
    pub revs: usize,
    pub moves: usize,
    pub expired: usize,
    pub committed: bool,
}

/// One kept state change.
#[derive(Clone, Debug, PartialEq)]
pub struct DayMove {
    pub rev: u64,
    /// Its place among the audits of its revision.
    pub nth: u64,
    pub lc_key: String,
    pub event: String,
    pub from_state: String,
    pub to_state: String,
    pub at: i64,
}

impl DayMove {
    fn read(v: &Value) -> Option<DayMove> {
        let s = |k: &str| v[k].as_str().map(str::to_string);
        Some(DayMove {
            rev: v["rev"].as_u64()?,
            nth: v["nth"].as_u64()?,
            lc_key: s("lc_key")?,
            event: s("event")?,
            from_state: s("from_state")?,
            to_state: s("to_state")?,
            at: v["at"].as_i64()?,
        })
    }
}

/// How long a fill's stored position may stand still before it is called stuck.
const STUCK_S: i64 = 300;

/// The furthest stored position a fill has been seen at and since when, with why the last write
/// did not land.
#[derive(Default)]
pub(super) struct Watch {
    at: Option<(u64, i64)>,
    why: Option<String>,
}

impl Watch {
    fn seen(&mut self, rev: u64, now: i64) {
        if self.at.is_none_or(|(best, _)| rev > best) {
            *self = Watch {
                at: Some((rev, now)),
                why: None,
            };
        }
    }
}

const PAGE: usize = 500;
/// The entries one txn writes and deletes: under the store's per-txn ops, with the cursor's.
const TXN_ENTRIES: usize = 120;

/// When an entry written for a change at `at` has aged out of the day.
fn expires_at(at: i64) -> i64 {
    at + DAY_S + 1
}

/// The changes of state one revision holds that the list keeps.
fn kept(item: &Item, floor: i64) -> Vec<(&str, DayMove)> {
    let rev = item.mod_rev.main;
    branch(item)
        .iter()
        .enumerate()
        .filter_map(|(nth, a)| Some((nth, move_of(rev, a)?)))
        .filter(|(_, m)| {
            TRANSITION_MACHINES.contains(&m.machine)
                && m.applied
                && m.from_state != m.to_state
                && m.at >= floor
        })
        .map(|(nth, m)| {
            let kept = DayMove {
                rev,
                nth: nth as u64,
                lc_key: m.lc_key.into(),
                event: m.event.into(),
                from_state: m.from_state.into(),
                to_state: m.to_state.into(),
                at: m.at,
            };
            (m.machine, kept)
        })
        .collect()
}

impl<B: Backend> Store<B> {
    fn moves_cursor(&self) -> Result<Option<(Cursor, Object)>> {
        Ok(self
            .contract()
            .get(keys::MOVES_CURSOR)?
            .and_then(|i| Cursor::read(&i.value.data).map(|c| (c, i.value))))
    }

    fn moves_watch(&self) -> MutexGuard<'_, Watch> {
        held(&self.idle.moves_fill)
    }

    /// Why the fill that `day_moves` reports is stuck, or `None` while it is still advancing.
    pub fn moves_stuck(&self, now: i64) -> Result<Option<String>> {
        let (rev, to) = self
            .moves_cursor()?
            .map_or((0, None), |(c, _)| (c.rev, Some(c.fill_to)));
        let mut watch = self.moves_watch();
        watch.seen(rev, now);
        let still = watch.at.map_or(0, |(_, since)| now - since);
        Ok((still >= STUCK_S).then(|| {
            let of = to.map_or(String::new(), |to| format!(" of {to}"));
            let why = watch.why.as_deref();
            format!(
                "no progress for {still} s at revision {rev}{of}: {}",
                why.unwrap_or("the fold has not written since")
            )
        }))
    }

    /// Folds the state changes of at most `max_revs` revisions past the cursor into the list and
    /// deletes the entries older than a day, in txns guarded by the cursor.
    pub fn fold_moves(&self, now: i64, max_revs: usize) -> Result<Folded> {
        let mut total = Folded::default();
        loop {
            let (chunk, capped) = self
                .fold_moves_chunk(now, max_revs - total.revs)
                .inspect_err(|e| self.moves_watch().why = Some(e.to_string()))?;
            total = Folded {
                revs: total.revs + chunk.revs,
                moves: total.moves + chunk.moves,
                expired: total.expired + chunk.expired,
                committed: total.committed || chunk.committed,
            };
            if !capped || !chunk.committed || total.revs >= max_revs {
                return Ok(total);
            }
        }
    }

    /// One txn of the fold, and whether it stopped short of `max_revs` for want of room.
    fn fold_moves_chunk(&self, now: i64, max_revs: usize) -> Result<(Folded, bool)> {
        let head = self.contract().head()?;
        let floor = now - DAY_S;
        let Some(held) = self.fold_turn(&self.idle.moves, head, now, Self::moves_cursor)? else {
            return Ok((Folded::default(), false));
        };
        let (mut cursor, guard, stored, held_due) = match held {
            Some(m) => (m.cursor, Some(m.guard), m.stored, m.due),
            None => (self.first_fill(floor, head)?, None, 0, Some(i64::MIN)),
        };
        if guard.is_none() || cursor.rev < cursor.fill_to {
            self.moves_watch().seen(stored, now);
        }
        let mut page = self.events_from(cursor.rev + 1, max_revs, head)?;
        // The server was away only if the day begins past both the fill's target and a whole
        // unread page: the list then fills again rather than answer with recent changes missing.
        // One old event proves neither, as the day moves on and events are logged late.
        let behind = page.len() >= max_revs
            && page
                .iter()
                .find_map(|i| branch(i).iter().find_map(|a| a["at"].as_i64()))
                .is_some_and(|at| at < floor)
            && self.first_rev_within(floor, head)?
                > cursor.fill_to.max(cursor.rev + max_revs as u64);
        if guard.is_some() && behind {
            cursor = self.first_fill(floor, head)?;
            page = self.events_from(cursor.rev + 1, max_revs, head)?;
        }
        let mut t = Txn::new().when(Compare::Value(keys::MOVES_CURSOR.into(), guard.clone()));
        let mut done = Folded::default();
        let mut first_new = None::<i64>;
        let mut capped = false;
        let mut last = cursor.rev;
        for item in &page {
            let moves = kept(item, floor);
            if done.moves > 0 && done.moves + moves.len() > TXN_ENTRIES {
                capped = true;
                break;
            }
            done.revs += 1;
            last = item.mod_rev.main;
            for (machine, m) in moves {
                t = t.put(
                    &keys::move_entry(machine, m.at, m.rev, m.nth),
                    Object::new(json!({ "rev": m.rev, "nth": m.nth, "lc_key": m.lc_key,
                        "event": m.event, "from_state": m.from_state, "to_state": m.to_state,
                        "at": m.at })),
                );
                done.moves += 1;
                first_new = Some(first_new.map_or(m.at, |at| at.min(m.at)));
            }
        }
        let mut due = held_due;
        if due.is_some_and(|d| d <= now) {
            let mut room = TXN_ENTRIES.saturating_sub(done.moves);
            let (mut left, mut oldest) = (false, None::<i64>);
            for machine in TRANSITION_MACHINES {
                let held = self.contract().range_at(
                    &keys::moves_of(machine),
                    None,
                    PAGE.min(room + 1),
                    head,
                )?;
                let stale_below = keys::moves_since(machine, floor);
                let stale = held.iter().take_while(|i| i.key < stale_below).count();
                for entry in &held[..stale.min(room)] {
                    t = t.delete(&entry.key);
                    done.expired += 1;
                }
                left |= stale > room;
                if let Some(at) = held
                    .get(stale.min(room))
                    .and_then(|i| i.value.data["at"].as_i64())
                {
                    oldest = Some(oldest.map_or(at, |o| o.min(at)));
                }
                room = room.saturating_sub(stale);
            }
            due = if left {
                Some(now)
            } else {
                oldest.map(expires_at)
            };
        }
        let due = due.into_iter().chain(first_new.map(expires_at)).min();
        cursor.rev = if capped || page.len() >= max_revs {
            last
        } else {
            head
        };
        // Readers see the stored cursor, so the step that finishes a fill has to write it.
        let filling = stored < cursor.fill_to;
        let lags = cursor.rev.saturating_sub(stored) >= max_revs as u64;
        if let Some(guard) = guard.filter(|_| {
            done.moves == 0
                && done.expired == 0
                && !capped
                && page.len() < max_revs
                && !filling
                && !lags
        }) {
            self.idle.moves.keep(Mark {
                cursor,
                guard,
                stored,
                due,
            });
            return Ok((done, false));
        }
        t = t.put(keys::MOVES_CURSOR, Object::new(cursor.stored()));
        let req = Request::new(
            // The head makes each attempt its own: a repeated id is answered from the earlier
            // one and writes nothing.
            &format!("moves-{head}-{stored}-{}", cursor.rev),
            "spira-lc.moves",
            "fold-moves",
        );
        let result = self.contract().txn(&t, &req)?;
        done.committed = result.succeeded;
        if done.committed {
            if cursor.rev >= cursor.fill_to {
                *self.moves_watch() = Watch::default();
            }
            self.fold_committed(&self.idle.moves, result.rev, cursor, due);
        } else {
            self.moves_watch().why =
                Some("the write was refused: the cursor changed under it".into());
        }
        Ok((done, capped))
    }

    /// `machine`'s state changes of the day before `now`, in the order they were made, or that the
    /// list does not yet cover the day.
    pub fn day_moves(&self, machine: &str, now: i64) -> Result<Landed<DayMove>> {
        let Some((cursor, _)) = self.moves_cursor()? else {
            return Ok(Landed::Filling {
                covered_from: None,
                read: None,
            });
        };
        let floor = now - DAY_S;
        if cursor.rev < cursor.fill_to || cursor.filled_from > floor {
            return Ok(Landed::Filling {
                covered_from: Some(cursor.filled_from),
                read: Some((cursor.rev, cursor.fill_to)),
            });
        }
        let head = self.contract().head()?;
        let prefix = keys::moves_of(machine);
        let mut moves = Vec::new();
        // Keys are in time order, so the read starts at the day asked for.
        let mut after = Some(keys::moves_since(machine, floor));
        loop {
            let page = self
                .contract()
                .range_at(&prefix, after.as_deref(), PAGE, head)?;
            moves.extend(page.iter().filter_map(|i| DayMove::read(&i.value.data)));
            if page.len() < PAGE {
                break;
            }
            after = page.last().map(|i| i.key.clone());
        }
        moves.sort_by_key(|m: &DayMove| (m.rev, m.nth));
        Ok(Landed::Ready(moves))
    }
}

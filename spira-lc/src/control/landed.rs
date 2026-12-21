//! The list of the week's landings that `ops_recent` and `ops_landed` answer from, so no request
//! reads the audit log. `fold_landed` is its only writer: each applied move of a bead into LANDED
//! becomes a key `landed/at/<at>/<bead>` naming its repository, and a key older than a week is
//! deleted by the next fold.

use serde_json::json;
use state_store::{Backend, Compare, Object, Request, Result, Txn};

use super::audits::move_of;
use super::dwell::branch;
use super::idle::Mark;
use super::keys;
use super::stays::{Cursor, DAY_S};
use super::store::Store;

/// What one `fold_landed` call did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folded {
    pub revs: usize,
    pub landed: usize,
    pub expired: usize,
    pub committed: bool,
}

/// How long a landing is kept.
pub const KEPT_S: i64 = 7 * DAY_S;

/// What the list answers: the landings of the span asked for, or that it is still filling.
#[derive(Clone, Debug, PartialEq)]
pub enum Landed<T = String> {
    Filling {
        covered_from: Option<i64>,
        read: Option<(u64, u64)>,
    },
    Ready(Vec<T>),
}

/// One kept landing.
#[derive(Clone, Debug, PartialEq)]
pub struct Landing {
    pub id: String,
    pub repo: Option<String>,
    pub at: i64,
}

const PAGE: usize = 500;
/// The entries one fold writes and deletes: under the store's per-txn ops, with the cursor's.
const TXN_ENTRIES: usize = 120;

/// When an entry written for a landing at `at` has aged out of the week.
fn expires_at(at: i64) -> i64 {
    at + KEPT_S + 1
}

impl<B: Backend> Store<B> {
    fn landed_cursor(&self) -> Result<Option<(Cursor, Object)>> {
        Ok(self
            .contract()
            .get(keys::LANDED_CURSOR)?
            .and_then(|i| Cursor::read(&i.value.data).map(|c| (c, i.value))))
    }

    /// Folds the landings of at most `max_revs` revisions past the cursor into the list and
    /// deletes the entries older than a week, in one txn guarded by the cursor.
    pub fn fold_landed(&self, now: i64, max_revs: usize) -> Result<Folded> {
        let head = self.contract().head()?;
        let floor = now - KEPT_S;
        let Some(held) = self.fold_turn(&self.idle.landed, head, now, Self::landed_cursor)? else {
            return Ok(Folded::default());
        };
        let (mut cursor, guard, stored, held_due) = match held {
            Some(m) => (m.cursor, Some(m.guard), m.stored, m.due),
            None => {
                let start = self.first_rev_within(floor, head)?;
                let oldest = self
                    .events_from(0, 1, head)?
                    .first()
                    .map(|i| i.mod_rev.main);
                let filled_from = if oldest.is_none_or(|o| o >= start) {
                    0
                } else {
                    floor
                };
                (
                    Cursor {
                        rev: start.saturating_sub(1),
                        filled_from,
                        fill_to: head,
                        uncovered: None,
                    },
                    None,
                    0,
                    Some(i64::MIN),
                )
            }
        };
        let page = self.events_from(cursor.rev + 1, max_revs, head)?;
        let mut done = Folded {
            revs: page.len(),
            ..Folded::default()
        };
        let mut t = Txn::new().when(Compare::Value(keys::LANDED_CURSOR.into(), guard.clone()));
        let mut first_new = None::<i64>;
        let mut stopped_at = None::<u64>;
        let mut read_to = None::<u64>;
        for item in &page {
            let moves: Vec<_> = branch(item)
                .iter()
                .filter_map(|a| move_of(item.mod_rev.main, a))
                .filter(|m| {
                    m.machine == "bead"
                        && m.applied
                        && m.to_state == "LANDED"
                        && m.from_state != m.to_state
                        && m.at >= floor
                })
                .collect();
            if done.landed > 0 && done.landed + moves.len() > TXN_ENTRIES {
                stopped_at = read_to;
                break;
            }
            read_to = Some(item.mod_rev.main);
            for m in moves {
                let repo = self.record(m.lc_key)?.and_then(|r| r.value.repo);
                t = t.put(
                    &keys::landed_entry(m.at, m.lc_key),
                    Object::new(json!({ "at": m.at, "repo": repo })),
                );
                done.landed += 1;
                first_new = Some(first_new.map_or(m.at, |at| at.min(m.at)));
            }
        }
        let mut due = held_due;
        if due.is_some_and(|d| d <= now) {
            let stale_below = keys::landed_entry(floor, "");
            let held = self
                .contract()
                .range_at(keys::LANDED_AT, None, PAGE, head)?;
            let room = TXN_ENTRIES.saturating_sub(done.landed);
            for stale in held.iter().take_while(|i| i.key < stale_below).take(room) {
                t = t.delete(&stale.key);
                done.expired += 1;
            }
            due = if done.expired == room {
                Some(now)
            } else {
                held.get(done.expired)
                    .and_then(|i| i.value.data["at"].as_i64())
                    .map(expires_at)
            };
        }
        let due = due.into_iter().chain(first_new.map(expires_at)).min();
        cursor.rev = match stopped_at {
            Some(rev) => rev,
            None if page.len() < max_revs => head,
            None => page.last().map_or(head, |i| i.mod_rev.main),
        };
        let filling = cursor.rev < cursor.fill_to;
        let lags = cursor.rev.saturating_sub(stored) >= max_revs as u64;
        if let Some(guard) = guard.clone().filter(|_| {
            done.landed == 0 && done.expired == 0 && page.len() < max_revs && !filling && !lags
        }) {
            self.idle.landed.keep(Mark {
                cursor,
                guard,
                stored,
                due,
            });
            return Ok(done);
        }
        t = t.put(keys::LANDED_CURSOR, Object::new(cursor.stored()));
        let req = Request::new(
            &format!("landed-{}-{}", stored, cursor.rev),
            "spira-lc.landed",
            "fold-landed",
        );
        let result = self.contract().txn(&t, &req)?;
        done.committed = result.succeeded;
        if done.committed {
            self.fold_committed(&self.idle.landed, result.rev, cursor, due);
        }
        Ok(done)
    }

    /// The beads that landed in the day before `now`, or that the list is still filling.
    pub fn landed_ids(&self, now: i64) -> Result<Landed> {
        Ok(match self.landed_within(now, DAY_S)? {
            Landed::Filling { covered_from, read } => Landed::Filling { covered_from, read },
            Landed::Ready(landings) => {
                let ids: std::collections::BTreeSet<String> =
                    landings.into_iter().map(|l| l.id).collect();
                Landed::Ready(ids.into_iter().collect())
            }
        })
    }

    /// The landings of the `span` seconds before `now`, oldest first, or that the list does not
    /// yet cover them.
    pub fn landed_within(&self, now: i64, span: i64) -> Result<Landed<Landing>> {
        let Some((cursor, _)) = self.landed_cursor()? else {
            return Ok(Landed::Filling {
                covered_from: None,
                read: None,
            });
        };
        let floor = now - span;
        if cursor.rev < cursor.fill_to || cursor.filled_from > floor {
            return Ok(Landed::Filling {
                covered_from: Some(cursor.filled_from),
                read: Some((cursor.rev, cursor.fill_to)),
            });
        }
        let head = self.contract().head()?;
        let mut landings = Vec::new();
        // Keys are in time order, so the read starts at the span asked for.
        let mut after = Some(keys::landed_entry(floor, ""));
        loop {
            let page = self
                .contract()
                .range_at(keys::LANDED_AT, after.as_deref(), PAGE, head)?;
            for i in &page {
                let Some(at) = i.value.data["at"].as_i64().filter(|at| *at >= floor) else {
                    continue;
                };
                if let Some((_, id)) = i
                    .key
                    .strip_prefix(keys::LANDED_AT)
                    .and_then(|k| k.split_once('/'))
                {
                    landings.push(Landing {
                        id: id.to_string(),
                        repo: i.value.data["repo"].as_str().map(String::from),
                        at,
                    });
                }
            }
            if page.len() < PAGE {
                break;
            }
            after = page.last().map(|i| i.key.clone());
        }
        Ok(Landed::Ready(landings))
    }
}

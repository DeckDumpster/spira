//! CHECK 7's call planner, pure: slots handed out by rank across every rune, and the refusal
//! ladder of `call_rune`, over one [`CallWorld`] read up front, so the scheduler's
//! `sentinel-call` task decides with no IO. Each call it plans counts as live, so the next
//! sees the slot taken.

use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeMap;

pub fn parse_cache(text: &str) -> Vec<(String, usize)> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.parse().ok()?))
        })
        .collect()
}

/// A ready bead's claim rank (`law-a-beads-priority-is-a-floor`): express, then REWORK, then a repair, then
/// priority. The operator's groups belong to claim ranking alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rank {
    pub express: bool,
    pub rework: bool,
    pub repair: bool,
    pub priority: i64,
}

impl Rank {
    fn key(self) -> (bool, bool, bool, std::cmp::Reverse<i64>) {
        let priority = std::cmp::Reverse(self.priority);
        (self.express, self.rework, self.repair, priority)
    }

    pub fn at_least(self, other: Rank) -> bool {
        self.key() >= other.key()
    }

    fn word(self) -> String {
        let p = format!("P{}", self.priority);
        match (self.express, self.rework, self.repair) {
            (true, ..) => format!("express {p}"),
            (_, true, _) => format!("REWORK {p}"),
            (_, _, true) => format!("repair {p}"),
            _ => p,
        }
    }

    /// `<express><rework><repair>:<priority>`.
    fn parse(token: &str) -> Option<Rank> {
        let (flags, priority) = token.split_once(':')?;
        let flag = |i: usize| flags.get(i..=i).map(|f| f == "1");
        Some(Rank {
            express: flag(0)?,
            rework: flag(1)?,
            repair: flag(2)?,
            priority: priority.parse().ok()?,
        })
    }
}

/// What `bulk-ready-by-rune`'s `<rune> <n> <since> <rank>...` lines say of one rune's waiting work.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// Since when its oldest ready bead has waited, in epoch seconds; `None` when unread.
    pub since: Option<i64>,
    /// Each ready bead's rank, best first; empty when unread.
    pub ranks: Vec<Rank>,
}

/// The waiting work of each rune; a rune whose line carries none is absent.
pub fn parse_waiting(text: &str) -> BTreeMap<String, Waiting> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (name, _, since) = (f.next()?, f.next()?, f.next()?);
            let waiting = Waiting {
                since: since.parse().ok(),
                ranks: f.map(Rank::parse).collect::<Option<_>>().unwrap_or_default(),
            };
            Some((name.to_string(), waiting))
        })
        .collect()
}

pub fn render_cache(counts: &[(String, usize)]) -> String {
    counts.iter().fold(String::new(), |mut s, (f, n)| {
        use std::fmt::Write;
        let _ = writeln!(s, "{f} {n}");
        s
    })
}

/// check7_pool_decision <throttled> <free> <express-ready> -> the task pool CHECK 7 grants
/// this pass (lib.sh:474). An express grant sets the pool to EXACTLY 1, never whatever
/// `free` already held (sp-zcvh1's own fix).
pub fn check7_pool_decision(throttled: bool, free: i64, express_ready: bool) -> i64 {
    if throttled {
        i64::from(express_ready)
    } else {
        free
    }
}

/// ck7_pool <max-dwarves> <task-live> -> the task pool's starting size, floored at 0
/// (lib.sh:517). `None` when no pool is configured — every persona's own concurrency cap
/// applies unchanged, exactly as before this pool existed.
pub fn ck7_pool(max_dwarves: Option<i64>, task_live: i64) -> Option<i64> {
    max_dwarves.map(|m| (m - task_live).max(0))
}

/// ck7_throttled <stamp-exists> <override> -> true when the admission throttle stamp holds
/// the task pool at 0 this pass (lib.sh:526). `SPIRA_QUEUE_THROTTLE_OVERRIDE=off` pins the
/// pass unthrottled regardless of the stamp.
pub fn ck7_throttled(stamp_exists: bool, override_: &str) -> bool {
    stamp_exists && override_ != "off"
}

/// ck7_fill_cap <fill> <pool> <max-live-dwarves> -> true ("stop") once the pool (if bounded)
/// is spent or `fill` has reached the per-persona-per-pass cap (lib.sh:536, default 4 —
/// the caller resolves `SPIRA_MAX_LIVE_DWARVES` with that default before calling this).
pub fn ck7_fill_cap(fill: i64, pool: Option<i64>, max_live_dwarves: i64) -> bool {
    if let Some(p) = pool {
        if p <= 0 {
            return true;
        }
    }
    fill >= max_live_dwarves
}

/// Why a rune whose sign-ins can carry no further session is not called.
pub fn no_room(rune: &str) -> String {
    format!("{rune}: no sign-in can carry a {rune} now — not calling")
}

/// The one class whose limit is `SPIRA_MAX_DWARVES`.
pub const BUILD_DISK: &str = "build-disk";

/// The world gate (`world_gate`): halted and draining both refuse every call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum World {
    #[default]
    Running,
    Halted,
    Draining,
}

/// The account's capacity pause (`dwarf::capacity::pause_state`): unknown refuses, as paused does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Capacity {
    #[default]
    Open,
    Paused,
    Unknown,
}

/// One rune of the roster, as `call_rune` reads it: its `RUNE_*` settings, its live dwarves and
/// the machine's ready count (`None`: the count could not be read, never zero, sp-hh599).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rune {
    pub name: String,
    pub single_flight: bool,
    pub elastic: bool,
    /// The further sessions its sign-ins can carry; `None` when they do not limit it.
    pub room: Option<i64>,
    pub live: i64,
    pub ready: Option<i64>,
    pub waiting: Waiting,
    /// The scarce resource classes this rune uses heavily (`RUNE_USES`).
    pub uses: Vec<String>,
    /// May start over a class limit (`RUNE_REACTIVE=1`, an explicit designation).
    pub reactive: bool,
}

/// One row of `spira-claim urgent`: a P0 or REWORK bead. Only `p0` or `express` hold the reactive runes that use a bound class.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Urgent {
    pub id: String,
    pub p0: bool,
    pub express: bool,
}

/// A live reactive dwarf and the bead it works, with when it started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReactiveDwarf {
    pub rune: String,
    pub bead: String,
    pub started_ms: u64,
}

/// A live dwarf and the bead its pidfile names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveDwarf {
    pub rune: String,
    pub bead: String,
}

/// One standing overload hold: it takes a slot out of the task pool and the fleet ceiling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlotHold {
    pub id: String,
    pub bead: String,
}

/// Everything CHECK 7 reads, read once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallWorld {
    pub world: World,
    /// The release skew refusal (`skew_gate`), when this process is not the current release.
    pub skew: Option<String>,
    /// The default sign-in's pause, which gates every rune absent from `capacity_by_rune`.
    pub capacity: Capacity,
    /// The pause of each rune that signs in from its own Claude config directory; such a rune
    /// is gated by its own entry alone.
    pub capacity_by_rune: BTreeMap<String, Capacity>,
    /// The planned runes, then the reactive runes, each in roster order.
    pub task: Vec<Rune>,
    pub reactive: Vec<Rune>,
    /// Live dwarves of no rune on the roster: they count toward the fleet ceiling only.
    pub other_live: i64,
    /// The limit of each bound resource class; a class absent here is unbound.
    pub limits: BTreeMap<String, i64>,
    pub max_live_dwarves: Option<i64>,
    pub throttled: bool,
    /// `None` when the express check could not be read.
    pub express_ready: Option<bool>,
    /// `None` when the machine could not answer: the reactive runes yield, never "nothing urgent".
    pub urgent: Option<Vec<Urgent>>,
    pub reactive_dwarves: Vec<ReactiveDwarf>,
    pub live_dwarves: Vec<LiveDwarf>,
    /// The overload holds still standing this pass; each removes one slot from the room of every non-reactive rune.
    pub holds: Vec<SlotHold>,
    /// Why `host/pressure` could not be read, while it could not: the holds stand.
    pub band_unread: Option<String>,
    /// Each rune a dwarf refused to start for a cause that stands until its input changes, with
    /// the refusal's full line.
    pub start_refusals: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub rune: String,
    pub require_express: bool,
}

/// Stop the youngest reactive dwarf so a P0 express bead's builder can take its slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preempt {
    pub rune: String,
    pub bead: String,
    pub express: String,
}

/// One bound resource class as this pass left it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bound {
    pub class: String,
    pub limit: i64,
    pub held: i64,
    pub waiting: i64,
    pub over: bool,
}

/// The limit that bound task work this pass: `pool`, `ceiling`, `throttle` or `closed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLimit {
    pub name: String,
    pub limit: i64,
    pub held: i64,
    /// The beads of the dwarves `held` counts; one with no pidfile bead is counted and not named.
    #[serde(default)]
    pub holders: Vec<String>,
}

impl TaskLimit {
    fn room(&self) -> i64 {
        (self.limit - self.held).max(0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallPlan {
    pub calls: Vec<Call>,
    pub preempt: Option<Preempt>,
    /// Why nobody was called, when a gate closed for the whole pass.
    pub refusal: Option<String>,
    /// The task slots this pass found open before its own calls; `None` when no ceiling is configured.
    pub task_room: Option<i64>,
    /// The limit with the least room behind `task_room`; `None` when none is configured.
    pub task_limit: Option<TaskLimit>,
    /// Each class with a limit: its declarers' live count after this pass's calls, and their ready beads left uncalled.
    pub bound: Vec<Bound>,
    /// Each rune that ends the pass with ready work (or an unreadable count) and no call, with the refusal that stopped it.
    pub uncalled: BTreeMap<String, String>,
    /// Sessions a further pass could still start after this pass's calls; `i64::MAX` when nothing bounds task work.
    pub open_room: i64,
    /// The first planned rune, in roster order, that got no call this pass for want of a slot.
    pub slot_refusal: Option<String>,
    /// The pass log, one line per refusal or call, as the binary printed them.
    pub log: Vec<String>,
}

/// The reactive rune whose answer ends a round: the fleet ceiling never holds it.
const MENDER: &str = "mender";

struct Planner<'a> {
    w: &'a CallWorld,
    live: BTreeMap<String, i64>,
    ready: BTreeMap<String, Option<i64>>,
    plan: CallPlan,
    want_slot: BTreeMap<String, String>,
    /// Who took each slot this pass, as a refusal says it.
    winners: Vec<Winner>,
}

struct Winner {
    rune: String,
    said: String,
    ready: i64,
    uses: Vec<String>,
    planned_non_elastic: bool,
    rank_read: bool,
}

/// How a bid's rank was come by, lowest first. An unread rank is never taken for the lowest, save
/// an elastic rune's, which yields; a planned rune whose rank is unread while the urgent read
/// lists a P0 is held to be that P0.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    ElasticUnread,
    Read,
    Unread,
    UrgentUnread,
}

/// A rune's claim on the next slot.
#[derive(Clone, Copy)]
struct Bid<'a> {
    rune: &'a Rune,
    rank: Option<Rank>,
    urgent_p0: bool,
}

impl Bid<'_> {
    fn standing(&self) -> Standing {
        match self.rank {
            Some(_) => Standing::Read,
            None if self.urgent_p0 => Standing::UrgentUnread,
            None if self.rune.elastic => Standing::ElasticUnread,
            None => Standing::Unread,
        }
    }

    /// The least takes the slot: the mender, then standing and rank, then the longer wait (an
    /// unread one is never taken for the newest), then a rune that is not elastic.
    fn order(&self) -> impl Ord {
        (
            self.rune.name != MENDER,
            Reverse(self.standing()),
            self.rank.map(|r| Reverse(r.key())),
            self.rune.waiting.since,
            self.rune.elastic,
        )
    }

    fn said(&self) -> String {
        let rank = self.rank.map_or("rank unread".to_string(), Rank::word);
        match self.rune.waiting.since {
            Some(t) => format!("{rank}, waiting since {t}"),
            None => format!("{rank}, wait unread"),
        }
    }
}

impl Planner<'_> {
    fn rune(&self, f: &str) -> Option<&Rune> {
        self.w
            .task
            .iter()
            .chain(&self.w.reactive)
            .find(|r| r.name == f)
    }

    fn live_of(&self, f: &str) -> i64 {
        self.live.get(f).copied().unwrap_or(0)
    }

    fn live_total(&self) -> i64 {
        self.live.values().sum::<i64>() + self.w.other_live
    }

    fn ready_of(&self, f: &str) -> Option<i64> {
        self.ready.get(f).copied().flatten()
    }

    /// `rune_free`: how many more of this persona may be called now.
    fn free(&self, f: &str, pool: Option<i64>) -> i64 {
        let Some(r) = self.rune(f) else { return 0 };
        let room = if r.elastic {
            self.tightest_room(r)
        } else {
            None
        };
        let bound = [pool, room].into_iter().flatten().min();
        match bound {
            Some(b) if r.elastic => b,
            _ => {
                let own = if r.single_flight {
                    (1 - self.live_of(f)).max(0)
                } else {
                    self.ready_of(f).unwrap_or(0).max(0)
                };
                pool.map_or(own, |p| own.min(p))
            }
        }
    }

    /// Live sessions of every rune that declares class `c`, planned calls included.
    fn held(&self, c: &str) -> i64 {
        self.w
            .task
            .iter()
            .chain(&self.w.reactive)
            .filter(|r| r.uses.iter().any(|u| u == c))
            .map(|r| self.live_of(&r.name))
            .sum()
    }

    fn hold_count(&self) -> i64 {
        i64::try_from(self.w.holds.len()).unwrap_or(i64::MAX)
    }

    /// The limit of class `c` for a non-reactive rune: the pool less the slots overload holds keep empty.
    fn limit_of(&self, c: &str) -> Option<i64> {
        self.w.limits.get(c).map(|l| {
            if c == BUILD_DISK {
                (l - self.hold_count()).max(0)
            } else {
                *l
            }
        })
    }

    /// The reason a refusal gives when overload holds, not the limit alone, caused it.
    fn hold_clause(&self) -> String {
        let ids: Vec<&str> = self.w.holds.iter().map(|h| h.id.as_str()).collect();
        let beads: Vec<&str> = self.w.holds.iter().map(|h| h.bead.as_str()).collect();
        let lifts = match &self.w.band_unread {
            None => "lifts when host/pressure clears".to_string(),
            Some(why) => format!("host/pressure unreadable ({why}), holds stand"),
        };
        format!(
            "overload hold {} (slay of {}) keeps {} slot(s) empty — {lifts}",
            ids.join(" "),
            beads.join(" "),
            self.w.holds.len()
        )
    }

    /// What is left under class `c`'s limit; `None` when the class is unbound.
    fn class_room(&self, c: &str) -> Option<i64> {
        self.limit_of(c).map(|l| (l - self.held(c)).max(0))
    }

    /// The room left in the tightest bound class `r` declares; a reactive rune is never held by one.
    fn tightest_room(&self, r: &Rune) -> Option<i64> {
        if r.reactive {
            return None;
        }
        r.uses.iter().filter_map(|c| self.class_room(c)).min()
    }

    fn bound(&self) -> Vec<Bound> {
        self.w
            .limits
            .iter()
            .map(|(c, limit)| {
                let waiting = self
                    .w
                    .task
                    .iter()
                    .chain(&self.w.reactive)
                    .filter(|r| r.uses.iter().any(|u| u == c))
                    .map(|r| self.ready_of(&r.name).unwrap_or(0))
                    .sum();
                let held = self.held(c);
                Bound {
                    class: c.clone(),
                    limit: *limit,
                    held,
                    waiting,
                    over: held > *limit,
                }
            })
            .collect()
    }

    /// A rune names at most as many beads as it has live units: a dead dwarf's lease can outlive its unit.
    fn holders(&self, counts: impl Fn(&Rune) -> bool) -> Vec<String> {
        self.w
            .task
            .iter()
            .chain(&self.w.reactive)
            .filter(|r| counts(r))
            .flat_map(|r| {
                self.w
                    .live_dwarves
                    .iter()
                    .filter(|d| d.rune == r.name)
                    .take(usize::try_from(self.live_of(&r.name)).unwrap_or(0))
            })
            .map(|d| d.bead.clone())
            .collect()
    }

    /// A limit every live dwarf counts toward.
    fn fleet_limit(&self, name: &str, limit: i64) -> TaskLimit {
        TaskLimit {
            name: name.into(),
            limit,
            held: self.live_total(),
            holders: self.holders(|_| true),
        }
    }

    /// The limit with the least room for task work, counting the calls planned so far.
    fn tightest_task_limit(&self) -> Option<TaskLimit> {
        if self.w.throttled {
            return Some(self.fleet_limit("throttle", 0));
        }
        let pool = self.limit_of(BUILD_DISK).map(|l| TaskLimit {
            name: "pool".into(),
            limit: l,
            held: self.held(BUILD_DISK),
            holders: self.holders(|r| r.uses.iter().any(|u| u == BUILD_DISK)),
        });
        let ceiling = self
            .w
            .max_live_dwarves
            .map(|m| self.fleet_limit("ceiling", (m - self.hold_count()).max(0)));
        // The ceiling wins a tie with room left: it counts every live dwarf, the pool only its class.
        [pool, ceiling]
            .into_iter()
            .flatten()
            .min_by_key(|l| (l.room(), l.room() > 0 && l.name != "ceiling"))
    }

    /// Sessions a further pass could still start after this one's calls: the task slots left, none
    /// while a task rune's waiting work is refused, and the reactive work left waiting and not refused.
    fn open_room(&self) -> i64 {
        let refused = |r: &Rune| self.plan.uncalled.contains_key(&r.name);
        let task = if self.w.task.iter().any(refused) {
            0
        } else {
            self.tightest_task_limit().map_or(i64::MAX, |l| l.room())
        };
        let reactive: i64 = self
            .w
            .reactive
            .iter()
            .filter(|r| !refused(r))
            .map(|r| {
                let waiting = self.ready_of(&r.name).unwrap_or(0);
                if r.single_flight {
                    waiting.min((1 - self.live_of(&r.name)).max(0))
                } else {
                    waiting
                }
            })
            .sum();
        task.saturating_add(reactive)
    }

    fn set_task_limit(&mut self, limit: Option<TaskLimit>) {
        self.plan.task_room = limit.as_ref().map(TaskLimit::room);
        self.plan.task_limit = limit;
    }

    fn log(&mut self, line: String) {
        self.plan.log.push(line);
    }

    fn refuse(&mut self, f: &str, reason: String) {
        self.log(format!("CHECK7 {f}: {reason}"));
        if self.ready_of(f) != Some(0) {
            self.plan.uncalled.insert(f.to_string(), reason);
        }
    }

    /// This pass's own calls of the runes `counts` accepts.
    fn calls_of(&self, counts: impl Fn(&Rune) -> bool) -> i64 {
        let made = self.plan.calls.iter();
        let made = made.filter(|c| self.rune(&c.rune).is_some_and(&counts));
        i64::try_from(made.count()).unwrap_or(i64::MAX)
    }

    fn refuse_for_slot(&mut self, rune: &Rune, reason: String) {
        if !rune.reactive && self.ready_of(&rune.name) != Some(0) {
            self.want_slot.insert(rune.name.clone(), reason.clone());
        }
        self.refuse(&rune.name, reason);
    }

    /// `call_rune` past the pass-wide gates: the fleet ceiling, the elastic
    /// hold, readiness and the persona's own cap. A planned call counts as live at once.
    fn call(&mut self, f: &str, pool: Option<i64>, require_express: bool) -> bool {
        let Some(rune) = self.rune(f).cloned() else {
            return false;
        };
        if let Some(raw_max) = self.w.max_live_dwarves {
            let live_all = self.live_total();
            let max_live = if rune.name == MENDER {
                i64::MAX
            } else if rune.reactive {
                raw_max
            } else {
                (raw_max - self.hold_count()).max(0)
            };
            if live_all >= max_live {
                let why = if live_all < raw_max {
                    format!(
                        "{live_all}/{raw_max} dwarf(s) live across the whole fleet, {}",
                        self.hold_clause()
                    )
                } else {
                    format!(
                        "{live_all}/{raw_max} dwarf(s) live across the whole fleet — not calling"
                    )
                };
                if live_all - self.calls_of(|_| true) >= max_live {
                    self.refuse_for_slot(&rune, why);
                } else {
                    self.refuse_outranked(&rune, why);
                }
                return false;
            }
        }
        let ready = match self.ready.get(f).copied().flatten() {
            None => {
                self.refuse(f, "CLAIM-ERROR: the ready count could not be read — not counted as zero ready, not calling this pass".into());
                return false;
            }
            Some(n) => n,
        };
        if ready == 0 {
            return false;
        }
        if rune.room.is_some_and(|n| self.calls_of(|r| r.name == f) >= n) {
            self.refuse(f, no_room(f));
            return false;
        }
        for c in &rune.uses {
            let Some(limit) = self.w.limits.get(c).copied() else {
                continue;
            };
            let held = self.held(c);
            let bound = if rune.reactive {
                limit
            } else {
                self.limit_of(c).unwrap_or(limit)
            };
            if held < bound {
                continue;
            }
            if !rune.reactive {
                let why = if held < limit {
                    format!("{c} {held} of {limit} held, {}", self.hold_clause())
                } else {
                    format!("{c} {held} of {limit} held — no backfill")
                };
                let own = self.calls_of(|r| r.uses.iter().any(|u| u == c));
                if held - own >= bound {
                    self.refuse_for_slot(&rune, why);
                } else {
                    let won = self.winners.iter().rev().find(|w| w.uses.contains(c));
                    let won = won.map(|w| format!("; {}", w.said));
                    self.refuse(f, why + &won.unwrap_or_default());
                }
                return false;
            }
            self.log(format!(
                "CHECK7 {f}: {c} {held} of {limit} held — reactive, starting over the limit"
            ));
        }
        let free = self.free(f, pool);
        if free == 0 {
            let why = if self.w.throttled && self.w.express_ready.is_none() && !rune.reactive {
                "CLAIM-ERROR: the express check could not be read — throttled, not counted as no express work, not calling this pass".into()
            } else {
                format!("{ready} ready, at concurrency cap")
            };
            self.refuse(f, why);
            return false;
        }
        let restricted = if require_express {
            ", restricted to express"
        } else {
            ""
        };
        let said = self.bid(&rune).said();
        self.log(format!(
            "CHECK7 {f}: {ready} ready, {free} free — calling{restricted} ({said})"
        ));
        self.winners.push(Winner {
            rune: f.to_string(),
            said: format!("{f} won the slot ({said})"),
            ready,
            uses: rune.uses.clone(),
            planned_non_elastic: !rune.reactive && !rune.elastic,
            rank_read: self.bid(&rune).rank.is_some(),
        });
        if let Some(raw_max) = self.w.max_live_dwarves.filter(|_| rune.name == MENDER) {
            let live_all = self.live_total();
            if live_all >= raw_max {
                self.log(format!(
                    "CHECK7 {f}: {live_all}/{raw_max} dwarf(s) live across the whole fleet — started over the fleet ceiling"
                ));
            }
        }
        *self.live.entry(f.to_string()).or_default() += 1;
        self.ready.insert(f.to_string(), Some((ready - 1).max(0)));
        self.plan.calls.push(Call {
            rune: f.to_string(),
            require_express,
        });
        true
    }

    /// The next bead `rune` would be called for.
    fn bid<'r>(&self, rune: &'r Rune) -> Bid<'r> {
        let made = usize::try_from(self.calls_of(|r| r.name == rune.name)).unwrap_or(0);
        let ranks = &rune.waiting.ranks;
        let rank = ranks.get(made).or(ranks.first()).copied();
        let urgent_p0 = !rune.reactive && self.w.urgent.iter().flatten().any(|b| b.p0);
        Bid {
            rune,
            rank,
            urgent_p0,
        }
    }

    /// A refusal for a slot this pass's own calls filled: it names who won it.
    fn refuse_outranked(&mut self, rune: &Rune, full: String) {
        let Some(w) = self.winners.last() else {
            return self.refuse(&rune.name, full);
        };
        if !(rune.elastic && w.planned_non_elastic) {
            let why = format!("{full}; {}", w.said);
            return self.refuse(&rune.name, why);
        }
        let mut why = format!(
            "1 fleet slot remaining, held back — {} has {} ready bead(s)",
            w.rune, w.ready
        );
        if !w.rank_read || self.bid(rune).rank.is_none() {
            why.push_str("; a ready bead's rank could not be read");
        }
        let line = format!("CHECK7 {}: {}", rune.name, w.said);
        self.refuse_for_slot(rune, why);
        self.log(line);
    }

    /// `preempt_for`: the fleet is full and a P0 express bead waits.
    fn preempt_for(&mut self, express: &str) {
        let Some(max_live) = self.w.max_live_dwarves else {
            return;
        };
        let live = self.live_total();
        if live < max_live {
            return;
        }
        let ready_builder = self.w.task.iter().any(|t| {
            t.room != Some(0)
                && self.ready_of(&t.name).is_some_and(|n| n > 0)
                && self.free(&t.name, None) > 0
        });
        if !ready_builder {
            self.log(format!("CHECK7 reactive: express {express} waits but no task persona can take a slot — no reactive dwarf preempted"));
            return;
        }
        let youngest = self
            .w
            .reactive_dwarves
            .iter()
            .filter(|d| !d.bead.starts_with("sweep-") && d.rune != MENDER)
            .max_by_key(|d| d.started_ms)
            .cloned();
        let Some(d) = youngest else {
            self.log(format!("CHECK7 reactive: express {express} waits, {live}/{max_live} live, no reactive dwarf to preempt"));
            return;
        };
        if let Some(n) = self.live.get_mut(&d.rune) {
            *n = (*n - 1).max(0);
        }
        self.plan.preempt = Some(Preempt {
            rune: d.rune,
            bead: d.bead,
            express: express.to_string(),
        });
    }
}

impl CallWorld {
    /// Why `rune` may not be called: a standing start refusal, else for want of capacity or of a
    /// sign-in that can carry it.
    fn call_refusal(&self, rune: &str) -> Option<String> {
        self.start_refusals
            .get(rune)
            .cloned()
            .or_else(|| self.capacity_refusal(rune))
            .or_else(|| {
                self.task
                    .iter()
                    .chain(&self.reactive)
                    .any(|r| r.name == rune && r.room == Some(0))
                    .then(|| no_room(rune))
            })
    }

    /// Why `rune` may not be called for want of capacity: its own account's pause when it signs
    /// in from its own directory, the default sign-in's otherwise. `None` when its account is open.
    fn capacity_refusal(&self, rune: &str) -> Option<String> {
        let own = self.capacity_by_rune.get(rune);
        match (own.copied().unwrap_or(self.capacity), own) {
            (Capacity::Open, _) => None,
            (Capacity::Paused, None) => Some("the account is out of capacity — not calling".to_string()),
            (Capacity::Paused, Some(_)) => Some(format!("{rune}'s own account is out of capacity — not calling {rune}")),
            (Capacity::Unknown, None) => Some("the capacity pause file could not be read — not calling (failing closed)".to_string()),
            (Capacity::Unknown, Some(_)) => Some(format!("{rune}'s own capacity pause file could not be read — not calling {rune} (failing closed)")),
        }
    }
}

/// The restriction and pool the planned runes are called under this pass.
fn task_pool(w: &CallWorld, pool: Option<i64>) -> (bool, Option<i64>) {
    if w.throttled {
        let express = w.express_ready == Some(true);
        (
            express,
            Some(check7_pool_decision(true, pool.unwrap_or(0), express)),
        )
    } else {
        (false, pool)
    }
}

/// Hands the slots out one at a time to the highest bid: a reactive rune bids once a pass, a
/// planned rune until it is refused or reaches the per-pass fill cap.
fn call_in_order(p: &mut Planner, mut bidding: Vec<&Rune>, require_express: bool, pool: Option<i64>) {
    let w = p.w;
    let mut pool = pool;
    while let Some(i) = (0..bidding.len()).min_by_key(|&i| p.bid(bidding[i]).order()) {
        let r = bidding[i];
        let called = if r.reactive {
            p.call(&r.name, None, false)
        } else {
            p.call(&r.name, pool, require_express)
        };
        if called && !r.reactive {
            pool = pool.map(|n| (n - 1).max(0));
            let fill = p.calls_of(|x| x.name == r.name);
            if !ck7_fill_cap(fill, pool, w.max_live_dwarves.unwrap_or(4)) {
                continue;
            }
        }
        bidding.remove(i);
    }
}

/// The calls one CHECK 7 pass makes over `w`, and at most one preemption.
pub fn plan(w: &CallWorld) -> CallPlan {
    let mut p = Planner {
        w,
        live: BTreeMap::new(),
        ready: BTreeMap::new(),
        plan: CallPlan::default(),
        want_slot: BTreeMap::new(),
        winners: vec![],
    };
    for r in w.task.iter().chain(&w.reactive) {
        p.live.insert(r.name.clone(), r.live);
        p.ready.insert(r.name.clone(), r.ready);
    }
    let world_gate = match w.world {
        World::Halted => Some("halted — not calling (world.sh start to lift)".to_string()),
        World::Draining => Some("draining — not calling (world.sh resume to lift)".to_string()),
        World::Running => w
            .skew
            .as_ref()
            .map(|s| format!("RELEASE SKEW — {s}; not spawning successors")),
    };
    let roster: Vec<&Rune> = w.task.iter().chain(&w.reactive).collect();
    let refusals: BTreeMap<&str, String> = roster
        .iter()
        .filter_map(|r| Some((r.name.as_str(), w.call_refusal(&r.name)?)))
        .collect();
    let nobody_callable = if roster.is_empty() {
        w.capacity_refusal("").is_some()
    } else {
        refusals.len() == roster.len()
    };
    let gate = world_gate.or_else(|| {
        let mut whys: Vec<String> = refusals.values().cloned().collect();
        whys.sort();
        whys.dedup();
        if whys.is_empty() {
            whys.extend(w.capacity_refusal(""));
        }
        nobody_callable.then(|| whys.join("; "))
    });
    if let Some(why) = gate {
        p.log(format!("CHECK7: {why}"));
        for r in w.task.iter().chain(&w.reactive) {
            if r.ready != Some(0) {
                p.plan.uncalled.insert(
                    r.name.clone(),
                    refusals
                        .get(r.name.as_str())
                        .cloned()
                        .unwrap_or_else(|| why.clone()),
                );
            }
        }
        p.plan.refusal = Some(why);
        p.set_task_limit(Some(p.fleet_limit("closed", 0)));
        p.plan.bound = p.bound();
        return p.plan;
    }
    for r in &roster {
        if let Some(why) = refusals.get(r.name.as_str()) {
            p.log(format!("CHECK7: {}: {why}", r.name));
            if r.ready != Some(0) {
                p.plan.uncalled.insert(r.name.clone(), why.clone());
            }
        }
    }
    let limit = p.tightest_task_limit();
    p.set_task_limit(limit);
    let mut hold: Option<String> = None;
    if !w.reactive.is_empty() {
        match &w.urgent {
            Some(u) if u.iter().any(|b| b.p0 || b.express) => {
                if let Some(x) = u.iter().find(|b| b.express && b.p0) {
                    p.preempt_for(&x.id);
                }
                let ids: Vec<&str> = u
                    .iter()
                    .filter(|b| b.p0 || b.express)
                    .map(|b| b.id.as_str())
                    .collect();
                hold = Some(format!("urgent bead(s) unclaimed: {}", ids.join(" ")));
            }
            Some(_) => {}
            None => hold = Some("the urgent read did not answer".into()),
        }
    }
    let mut bidding = vec![];
    for r in w
        .reactive
        .iter()
        .chain(&w.task)
        .filter(|r| !refusals.contains_key(r.name.as_str()))
    {
        match &hold {
            Some(why)
                if r.reactive
                    && r.name != MENDER
                    && r.uses.iter().any(|c| w.limits.contains_key(c)) =>
            {
                p.refuse(&r.name, format!("yielding — {why}"));
            }
            _ => bidding.push(r),
        }
    }
    let (require_express, pool) = task_pool(w, None);
    call_in_order(&mut p, bidding, require_express, pool);
    p.plan.bound = p.bound();
    let called: Vec<&str> = p.plan.calls.iter().map(|c| c.rune.as_str()).collect();
    p.plan.uncalled.retain(|r, _| !called.contains(&r.as_str()));
    p.plan.open_room = p.open_room();
    p.plan.slot_refusal = w
        .task
        .iter()
        .filter(|t| p.plan.uncalled.contains_key(&t.name))
        .find_map(|t| Some(format!("{}: {}", t.name, p.want_slot.get(&t.name)?)));
    p.plan
}

//! The control plane's key layout. Later work adds keys only under prefixes of its own.

pub const LIFECYCLE: &str = "lifecycle/";
/// The incoming-hold switch while it is on; absent while off.
pub const INCOMING_SWITCH: &str = "incoming-hold";
/// Each hold the switch placed, `incoming-held/<id>`, until a release settles it.
pub const INCOMING_HELD: &str = "incoming-held/";
/// What a restore left to look up: the repositories whose items' commits are not yet known to be
/// there, and the list still to be sent. Absent in every store but a restored one.
pub const UNEXAMINED: &str = "restore/unexamined";
/// The operator's order of groups, one row while a bias is set.
pub const BIAS_CURRENT: &str = "bias/current";
pub const READINESS: &str = "readiness/";
pub const DELIVERIES: &str = "deliveries/";
/// When each repository's waits last moved, `waits/moved/<repo>`; see `control::waits`.
pub const WAIT_MOVED: &str = "waits/moved/";
/// Each item's last gate that gave way to a host round, `waits/gave-way/<id>`; see `control::gate_wait`.
pub const GAVE_WAY: &str = "waits/gave-way/";
pub const ASKS: &str = "asks/";
/// One empty row per answered ask whose follow-through duty is not yet open: written in the txn
/// that answers it, deleted in the txn that opens the duty.
pub const ASK_DUTY_OWED: &str = "ask-duty-owed/";
/// One empty row per answered ask whose item does not yet hold the answer note: written in the
/// txn that answers it, deleted once the note is on the content plane.
pub const ASK_NOTE_OWED: &str = "ask-note-owed/";
pub const MENDINGS: &str = "mendings/";
/// Each duty, `duties/<id>`; the allocator behind the id is [`DUTY_SEQ`].
pub const DUTIES: &str = "duties/";
pub const DUTY_SEQ: &str = "duties-seq";
/// One empty row per open duty, by id, by item, by owner and by deadline: the open set is read
/// through these and never through every duty ever recorded.
pub const DUTY_OPEN: &str = "duty-open/";
pub const DUTY_BY_ITEM: &str = "duty-by-item/";
pub const DUTY_BY_OWNER: &str = "duty-by-owner/";
pub const DUTY_BY_DEADLINE: &str = "duty-by-deadline/";
/// Each attempt, `attempts/<id>`; the allocator behind the id is [`ATTEMPT_SEQ`]. The attempts not
/// yet terminal also have an empty row under [`ATTEMPT_OPEN`], so reconciliation reads those alone.
pub const ATTEMPTS: &str = "attempts/";
pub const ATTEMPT_SEQ: &str = "attempts-seq";
pub const ATTEMPT_OPEN: &str = "attempt-open/";
/// The executor allocation of each slot, `allocations/<slot>`: the one attempt that holds it.
pub const ALLOCATIONS: &str = "allocations/";
/// What happened to an attempt, `attempt-audit/<id>/<n>`, refusals and releases included.
pub const ATTEMPT_AUDIT: &str = "attempt-audit/";
/// What a session said, `attempt-output/<id>/<n>`, kept under the attempt that said it.
pub const ATTEMPT_OUTPUT: &str = "attempt-output/";
/// Each member branch a mend moved, by bead: what a second mender must build on.
pub const MENDS: &str = "mends/";
/// Each GitHub bead's pending issue closeout, `gh-closeout/<bead>`: written in the txn that
/// moves the bead to LANDED, SUPERSEDED or DROPPED, deleted once the issue is settled.
pub const GH_CLOSEOUTS: &str = "gh-closeout/";
/// Each incident raised and not yet filed, `incidents/<component of the bounded reference>`.
pub const INCIDENTS: &str = "incidents/";
pub const BATCHES: &str = "batches/";
/// Each round's id, naming the repo it was cut in: a round id is unique across repos.
pub const BATCH_IDS: &str = "batch-ids/";
/// Each bead's rounds, `batch-members/<bead>/<round id>`: a range read answers `batches-of`.
pub const BATCH_MEMBERS: &str = "batch-members/";
/// The runtime's journal: `runtime/state/`, `runtime/effect/`, `runtime/resolved/`,
/// `runtime/schedule/`, `runtime/fired/` and `runtime/poison/`, each keyed by its escaped natural key.
pub const RUNTIME: &str = "runtime/";
/// Each topic family ever published on the broker, `topics/<family>`; a family holds `/`.
/// Written by the topic tap alone.
pub const TOPICS: &str = "topics/";
/// The attempt and poison history, `facts/<bead>/<request id>`: facts that change no bead's state.
pub const FACTS: &str = "facts/";
pub const HISTORY: &str = "history/";
/// Each prepared submit's answer, `submit-attempts/<component of the attempt id>`: written in the
/// txn that applies, rejects or refuses the attempt, and read to answer its replay.
pub const SUBMIT_ATTEMPTS: &str = "submit-attempts/";
/// Each recorded `work` request, `work-requests/<id>`: a verb that runs a program, queued for the scheduler.
pub const WORK_REQUESTS: &str = "work-requests/";
/// The allocator behind `work-requests/<id>`: `{n}`, advanced in the txn that records a request.
pub const WORK_REQUEST_SEQ: &str = "work-requests-seq";
/// One empty row per request in a state a runner still owes it, `work-request-index/<state>/<id>`.
pub const WORK_REQUEST_INDEX: &str = "work-request-index/";

/// `work-request-latest/<bead>` names the newest request recorded for a bead, as `{id}`.
pub const WORK_REQUEST_LATEST: &str = "work-request-latest/";

/// `work-request-ask/<attempt>/<ask>` names the one request recorded for a submit ask.
pub const WORK_REQUEST_ASK: &str = "work-request-ask/";
/// Each record's blocker-facing projection, under a prefix of its own so a `lifecycle/` list or
/// watch sees records and nothing else.
pub const GATES: &str = "gates/";
/// The planning watermark: `{seq}`, advanced by `plan stamp` after every planning write.
pub const PLANNING_WATERMARK: &str = "planning/watermark";
/// `{seq}`, advanced with the planning watermark when the write can change what the GitHub intake
/// reads of an item (`spira_store::planning::github_touch`).
pub const GITHUB_REFS_WATERMARK: &str = "github-refs/watermark";
/// The finalizer that keeps a lifecycle record until the planning plane has closed its bead.
pub const PLANNING_CLOSED: &str = "planning-closed";
/// Each watcher's conditions, under its own name: `conditions/<owner>/<key>`.
pub const CONDITIONS: &str = "conditions/";
/// What the scheduler and the round programs read from git, `git-facts/<kind>/…`; see `control::git_facts`.
pub const GIT_FACTS: &str = "git-facts/";
/// Each runtime task's read prefixes, `task-reads/<task>`: a set of the first two segments of every key it read.
pub const TASK_READS: &str = "task-reads/";
/// The import's baseline: every record's stored state at revision `rev`, one past the last
/// dolt event seq. Records the report lists were imported as stored, not replayed.
pub const IMPORT_BASELINE: &str = "import/baseline";

/// Every fact of `bead`, in the order they committed.
pub fn facts_of(bead: &str) -> String {
    format!("{FACTS}{bead}/")
}

pub fn fact(bead: &str, request: &str) -> String {
    format!("{}{request}", facts_of(bead))
}

pub use spira_store::incident::component;

pub fn runtime(table: &str, natural: &[&str]) -> String {
    let parts: Vec<String> = natural.iter().map(|p| component(p)).collect();
    format!("{RUNTIME}{table}/{}", parts.join("/"))
}

pub fn runtime_table(table: &str) -> String {
    format!("{RUNTIME}{table}/")
}

pub fn task_reads(task: &str) -> String {
    format!("{TASK_READS}{}", component(task))
}

pub fn incoming_held(id: &str) -> String {
    format!("{INCOMING_HELD}{id}")
}

pub fn submit_attempt(id: &str) -> String {
    format!("{SUBMIT_ATTEMPTS}{}", component(id))
}

pub fn lifecycle(id: &str) -> String {
    format!("{LIFECYCLE}{id}")
}

/// The record's blocker-facing projection, written in the txn of any transition that moves it.
pub fn gate(id: &str) -> String {
    format!("{GATES}{id}")
}

pub fn readiness(id: &str) -> String {
    format!("{READINESS}{id}")
}

pub fn gave_way(bead: &str) -> String {
    format!("{GAVE_WAY}{}", component(bead))
}

pub fn wait_moved(repo: &str) -> String {
    format!("{WAIT_MOVED}{}", component(repo))
}

pub fn delivery(id: &str) -> String {
    format!("{DELIVERIES}{id}")
}

pub fn ask(id: &str) -> String {
    format!("{ASKS}{id}")
}

pub fn ask_note_owed(id: &str) -> String {
    format!("{ASK_NOTE_OWED}{id}")
}

pub fn ask_duty_owed(id: &str) -> String {
    format!("{ASK_DUTY_OWED}{id}")
}

pub fn attempt(id: &str) -> String {
    format!("{ATTEMPTS}{id}")
}

pub fn allocation(slot: &str) -> String {
    format!("{ALLOCATIONS}{}", component(slot))
}

pub fn attempt_audit(id: &str) -> String {
    format!("{ATTEMPT_AUDIT}{id}/")
}

pub fn attempt_output(id: &str) -> String {
    format!("{ATTEMPT_OUTPUT}{id}/")
}

pub fn duty(id: &str) -> String {
    format!("{DUTIES}{id}")
}

pub fn duty_item(item: &str) -> String {
    format!("{DUTY_BY_ITEM}{}/", component(item))
}

pub fn duty_owner(owner: &str) -> String {
    format!("{DUTY_BY_OWNER}{}/", component(owner))
}

pub fn duty_deadline(deadline: i64, id: &str) -> String {
    format!("{DUTY_BY_DEADLINE}{:020}/{id}", deadline.max(0))
}

pub fn topic(family: &str) -> String {
    format!("{TOPICS}{family}")
}

pub fn conditions(owner: &str) -> String {
    format!("{CONDITIONS}{owner}/")
}

pub fn condition(owner: &str, key: &str) -> String {
    format!("{}{key}", conditions(owner))
}

pub fn work_request(id: &str) -> String {
    format!("{WORK_REQUESTS}{id}")
}

pub fn work_request_ask(attempt: &str, ask: &str) -> String {
    format!("{WORK_REQUEST_ASK}{attempt}/{ask}")
}

pub fn work_request_latest(bead: &str) -> String {
    format!("{WORK_REQUEST_LATEST}{bead}")
}

pub fn work_request_index(state: &str) -> String {
    format!("{WORK_REQUEST_INDEX}{state}/")
}

pub fn gh_closeout(id: &str) -> String {
    format!("{GH_CLOSEOUTS}{id}")
}

pub fn mending(id: &str) -> String {
    format!("{MENDINGS}{id}")
}

/// Every mend recorded on `bead`'s branch, oldest first.
pub fn mends(bead: &str) -> String {
    format!("{MENDS}{bead}/")
}

/// The `n`th member a mend planned at `planned_at` moved: its keys sort in the order mends land.
pub fn mend(bead: &str, planned_at: u64, n: usize) -> String {
    format!("{}{planned_at:020}/{n:04}", mends(bead))
}

pub fn batch(repo: &str, id: &str) -> String {
    format!("{BATCHES}{repo}/{id}")
}

pub fn batch_index(id: &str) -> String {
    format!("{BATCH_IDS}{id}")
}

/// Every membership entry of `bead`; a round id may hold a `/`, a bead id never does.
pub fn batch_members_of(bead: &str) -> String {
    format!("{BATCH_MEMBERS}{bead}/")
}

pub fn batch_member(bead: &str, id: &str) -> String {
    format!("{}{id}", batch_members_of(bead))
}

pub fn batch_progress(repo: &str, id: &str) -> String {
    format!("{}/progress", batch(repo, id))
}

/// The lock resource a claim holds: the lifecycle record it guards, so the contract keeps it
/// at `locks/lifecycle/<id>`.
pub fn claim_resource(id: &str) -> String {
    lifecycle(id)
}

/// Where the contract keeps every claim's lock, so a listing reads them beside the records.
pub fn claim_locks() -> String {
    format!("{}{LIFECYCLE}", state_store::LOCKS_PREFIX)
}

/// The key of a claim's lock; its `create_rev` is the holder's fencing token.
pub fn claim_lock(id: &str) -> String {
    format!("{}{id}", claim_locks())
}

/// The tally of ended stays: `stays/<STATE>/<utc-day>` holds one state's histogram for one day, and
/// `stays/cursor` where `fold_stays` has read to. Written by `fold_stays` alone.
pub const STAYS: &str = "stays/";
pub const STAYS_CURSOR: &str = "stays/cursor";

pub fn stay_day(state: &str, day: i64) -> String {
    format!("{STAYS}{state}/{day:010}")
}

/// The tally of bead edges: `edges/<utc-minute>` holds one minute's counts and newest `at` per
/// edge, and `edges/cursor` where `fold_edges` has read to. Written by `fold_edges` alone.
pub const EDGES: &str = "edges/";
pub const EDGES_CURSOR: &str = "edges/cursor";

pub fn edge_minute(minute: i64) -> String {
    format!("{EDGES}{minute:010}")
}

/// The tally of refused bead events: `refusals/<utc-minute>` holds one minute's groups by who
/// asked, and `refusals/cursor` where `fold_refusals` has read to. Written by `fold_refusals` alone.
pub const REFUSALS: &str = "refusals/";
pub const REFUSALS_CURSOR: &str = "refusals/cursor";

pub fn refusal_minute(minute: i64) -> String {
    format!("{REFUSALS}{minute:010}")
}

/// The day's landings: `landed/at/<at>/<bead>` holds one applied move into LANDED, zero-padded so
/// key order is time order, and `landed/week-cursor` where `fold_landed` has read to. Written by
/// `fold_landed` alone.
pub const LANDED_AT: &str = "landed/at/";
pub const LANDED_CURSOR: &str = "landed/week-cursor";

pub fn landed_entry(at: i64, id: &str) -> String {
    format!("{LANDED_AT}{at:010}/{id}")
}

/// The day's state changes: `moves/<machine>/<at>/<rev>-<nth>` holds one, zero-padded so key order
/// is time order, and `moves/cursor` where `fold_moves` has read to. Written by `fold_moves` alone.
pub const MOVES: &str = "moves/";
pub const MOVES_CURSOR: &str = "moves/cursor";

pub fn moves_of(machine: &str) -> String {
    format!("{MOVES}{machine}/")
}

/// Sorts before every entry of `machine` made at `at` or later.
pub fn moves_since(machine: &str, at: i64) -> String {
    format!("{}{at:010}", moves_of(machine))
}

pub fn move_entry(machine: &str, at: i64, rev: u64, nth: u64) -> String {
    format!("{}/{rev:020}-{nth:04}", moves_since(machine, at))
}

/// The newest applied bead audit into each state,
/// `newest-audit/into/<state>/<inverted at>/<inverted bead>`, so the first key is the largest
/// `(at, bead)`, and `newest-audit/built`, where `fold_newest_audits` has read to.
pub const NEWEST_AUDIT: &str = "newest-audit/into/";
pub const NEWEST_AUDIT_BUILT: &str = "newest-audit/built";

pub fn newest_audits(state: &str) -> String {
    format!("{NEWEST_AUDIT}{state}/")
}

pub fn newest_audit(state: &str, at: i64, id: &str) -> String {
    let newest_first = u64::MAX - u64::try_from(at).unwrap_or(0);
    // Each byte inverted, then a terminator above any of them, so a longer id sorts first.
    let larger_first: String = id.bytes().map(|b| format!("{:02x}", !b)).collect();
    format!("{}{newest_first:020}/{larger_first}~", newest_audits(state))
}

/// Every history entry of `id`: one per txn whose audit names it.
pub fn history(id: &str) -> String {
    format!("{HISTORY}{id}/")
}

/// One txn's entry in `id`'s history; its `mod_rev` is the txn's revision. A request id
/// commits once while its request key lives, and the head the txn was planned at has moved
/// past that commit by the time the id could be reused, so no entry is ever overwritten.
pub fn history_entry(id: &str, planned_at: u64, request: &str) -> String {
    format!("{}{planned_at:020}/{request}", history(id))
}

/// The id a key under `prefix` names, or `None` for a key that is not directly under it.
pub fn id_of<'a>(prefix: &str, key: &'a str) -> Option<&'a str> {
    key.strip_prefix(prefix)
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tza86ut)]
    #[test]
    fn id_of_reads_only_a_direct_child() {
        assert_eq!(id_of(LIFECYCLE, "lifecycle/sp-a"), Some("sp-a"));
        assert_eq!(id_of(BATCHES, "batches/harness/b-1"), None);
        assert_eq!(id_of(LIFECYCLE, "readiness/sp-a"), None);
        assert_eq!(id_of(LIFECYCLE, "lifecycle/"), None);
    }
}

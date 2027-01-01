# spira-claim

`spira-claim` answers the questions that surround a claim: which beads a rune may take, in what order, on
top of which unlanded prerequisites, how many attempts a bead has been charged, and whether it should be
poisoned (held because it keeps failing). It exists so that these decisions are made once, from the
lifecycle rows and the bead event history, by pure functions with a thin reader around them. It makes no
git calls. The `dwarf` runner calls it for ranking and stack proposals, the scheduler's call task for ready
counts, the operator and `spira-lc` for lifting poison, and `spira/lib.sh` for small event and counter
writes. It reads and writes through the `spira-lc` socket and the content door.

## Interface

One program, `spira-claim <verb>`, and a library with the same dispatch (`cli::dispatch`, and
`cli::dispatch_in` for callers that run a verb in-process with their own stdin and environment).

| Verb | Answers or does |
|---|---|
| `rune-ready <rune> [--json [--freshness]] [--express]` | The rune's ready set: ids, or rows with their lifecycle facts. |
| `ready-count <rune>` | How many beads the rune could claim now. |
| `bulk-ready-by-rune` | One line per rune with its ready count, then since when its oldest ready bead has waited and each ready bead's rank, from a single read. |
| `urgent` | Ready beads that are express or priority 0. |
| `rune-exclude <rune>`, `shared-exclude` | The label exclusions a ready query uses. |
| `select --rune <r> --ready <file\|-> --epics <file> [--resumable <file>] [--top-tier\|--count\|--json]` | Ranks a ready set into claim order: express, REWORK, then (under the operator's bias, which the claim view carries) the place of the item's group in it, then priority. A bias that cannot be read refuses the claim. |
| `stack <id>` | Proposes the stack for a claim as JSON, or says why the bead is not claimable. |
| `epics` | The epics and their priority, as `select` reads them. |
| `attempts <id>`, `requeues <id>`, `rejections <id>`, `count-events <id> <kind>` | Folds of the bead's event history. |
| `write-event <id> <kind> [cause]` | Appends one event to the bead's history. |
| `lapse-record`, `bead-metadata`, `thrash-streak-bump`, `counter-label`, `ask-clear` | Small writes the dwarf's teardown makes through `lib.sh`. |
| `reopen <id> --cause <c>`, `release <id>` | Returns a bead to the queue, with or without a recorded cause. |
| `deliberate-causes`, `deliberate-exempt <cause>` | The reopen causes that are deliberate, and whether one is exempt from the reopen census. |
| `republish-dependents --changed <ids>` | Republishes claimability for beads that depend on the changed ones. |
| `unpoison --bead <id>… --cause <text> [--credit <slug>] [--dry-run] [--actor <who>]` | Lifts poison from beads and verifies the result. |
| `deadlocked [--apply] --merge-status <file>` | Lifts poison from beads whose branch already carries landable work. |

Common flags: `--timeout-s` (15). `unpoison` also takes `--poison-at` (default 3).

Exit codes: 0 answered; 1 usage, or a query or write that failed; 2 cannot tell; 3 a refusal (`stack` not
claimable, `rune-ready` with an unusable predicate, `unpoison` of at least one bead failed, `deadlocked`
refused or unverified). A cannot-tell answer has empty stdout. The ready reads are the exception: on
failure they print `0` with a non-zero exit, so a caller must check the code.

Library items other crates use: `accepts`, `bulk_ready_by_rune`, `occupied_worktrees`, `TickView`,
`store::Store`, `verdicts::Kind`, `write_lapse_record`, `READY_ARGS_BASE`.

## State it owns

| Record | Format |
|---|---|
| Bead events `claimed`, `requeued`, `reopened`, `reclaimed`, `poison.cleared` | Event rows on the bead, written through the content door; `requeued` and `reopen` carry a cause. |
| `<run>/poison-lifted/<id>` | A marker that `deadlocked` lifted this bead's poison; its last line is the attempt count at the lift. |
| `<run>/poison-asked/<id>` | The counts at which a poison question was already asked; removed by `unpoison`. |
| `<queue dir>/<repo>/integrations` | Read here, written by landing: which tips are integrated. |

The poison hold itself is a lifecycle hold owned by `spira-lc`; this crate places and releases it.

## How it works

**Event fold.** `events.rs` reduces a bead's history to counts that describe the work and never the
harness. A claim is a `claimed` event or a status change to in-progress. Each return to the queue is
classified by its cause: not a return at all (an incident recurrence, a submitted conversion), a rebase
return (the base moved: a cause naming a conflict, a rebase or staleness), a harness return (the work was
not judged: an eject, a slain or thrashed session, a gate that reached no verdict or found the base red,
`thrash`, anything beginning `unjudged`), a judged failure, or unlisted. A cause is judged when it is on
the fixed list of code faults (`batch-eject`, `queue-eject-local`, `fast-tier-red`, `resubmit-conflict`,
`unit-fail`, `unit-red`) or carries the token `red`. An unlisted cause never charges, so a new harness
fault cannot poison a correct bead.

Attempts are counted by walking the events after the bead's last `poison.cleared` (the floor) in time
order, with a fixed precedence for events in the same second:

- A claim opens an attempt. If one is already open it is charged as claimed again without a close; a second
  claim within 10 seconds of the first is the same claim.
- A close ends the open attempt as succeeded.
- A return with a rebase, harness or unlisted cause ends the open attempt as exempt. With no attempt open
  it forgives nothing, so a return of work already closed cannot erase an earlier failure.
- A judged return leaves the attempt open, so the next claim, or the end of the history, charges it.

Requeues are a separate count and are not floored by `poison.cleared`: every reopen cause row classed as
judged, plus every bare `reopened` event with no cause row in the 120 seconds after it. Reclaims are the
count of `reclaimed` events. A bead with no events, or none after its floor, counts zero.

**Decision.** `decide.rs` turns the counts, the bead's labels, whether it is poisoned and the caller's
record of what it already asked (the stamp) into tokens, each decided independently: `poison` when charged
attempts reach the threshold, the bead is not already poisoned and no lift is recorded at or above this
count; `clear` when a poisoned bead is back under the threshold; `requeue-mail` and `reclaim-mail` when
those counts reach their caps and the mail was not already sent (never `requeue-mail` for a bead labelled
`delivers:action`); and `ask` when the threshold is reached and no question was asked at this count. No
token prints `none`.

**Ranking.** `rank.rs` orders a ready set: express beads first, then beads in REWORK that have a tip and no
hold, then fresh READY beads. Within a tier the bead's own priority decides and is a floor: only among
equal bead priority does the lower epic priority go first, then an epic that is already started. A bead
with a resumable branch goes first among equals, then the oldest, then by id. Only a parent whose type is
epic groups its children; any other parent is no parent. An epic is started when any child's lifecycle row
has left the queue (WORKING or later). `select` does no git: `--top-tier` hands the caller the best tier to
check for resumable branches, and `--resumable <file>` takes the answer back.

**Ready sets.** Every ready read comes from the lifecycle machine's READY and REWORK rows; a machine that
cannot answer is a cannot-tell, never an empty set. For a rune that leases a build directory
(`RUNE_BUILDS=1`, unless it is also `RUNE_REACTIVE=1`, which no ceiling holds back), `rune-ready` and `bulk-ready-by-rune` withhold every bead of a repository whose build
directories are all leased (a bead naming no repository counts as the home repository's), and `urgent`
does the same per rune. Build directories that cannot be counted are an error, not "none is full".
While the pool's service says no base has room, the same three, and `rune-exclude`, also withhold from
every building rune, reactive ones too, each repository with no folder it may take.

**Stack proposal.** A bead whose prerequisites have been certified but not landed can be built on top of
them. `stack <id>` walks the bead's `blocks` edges. Its own row must exist, be READY or REWORK, and carry
no hold other than `wait`. Each blocker must then be satisfied:

| Blocker | Satisfied when |
|---|---|
| A work bead of the same repository with a lifecycle row, not known red, stacking on | CERTIFIED or IN_DELIVERY with no stack conflict (the claim stacks on its tip), or LANDED or DONE. |
| Any other bead with a lifecycle row (another repository, the bead's parent, stacking off) | Its row is terminal. A SUPERSEDED or DROPPED blocker is finished: waiting on it would wait forever. |
| A bead with no lifecycle row | It is not a work bead and its content status is closed, or it is a work bead (rowless work is not live). |
| A bead the store does not know | Never. |

The depth is one more than the deepest stacked blocker, and zero when nothing is stacked; a depth over
the configured maximum is refused, and a maximum of zero makes every dependent wait for LANDED. The answer
is either a map of prerequisite to certified tip with its depth, or one verdict: no row, wrong state, held,
snoozed, blocked by an unsatisfied prerequisite, too deep, unchanged since the last stacked attempt, or
taken over. Incident, pilgrim and Skuld beads never stack. The dwarf sends the proposal with its Claim
event, and the lifecycle machine has the last word.

**Unpoison.** `unpoison.rs` runs the same sequence for every caller. It first checks that the bead exists,
its events are readable, the lifecycle machine answers, and no live session holds it. Then, in order: an
optional credit event recording that the last charge was the harness's fault; the `poison.cleared` floor;
clearing the ask history; releasing the poison hold (retried once); removing a leftover poison label; a
note; closing matching poison asks; and a final `decide` that must no longer say `poison`. Each bead prints
`OK`, `SKIP`, `WOULD` (dry run) or `FAIL`.

The order is the point. The floor is written before the hold is released, so a pass racing the clear sees
the reset count first; releasing the hold alone would leave the count at the threshold and the next pass
would poison the bead again. If the floor cannot be written nothing else is changed. A bead that is not
poisoned and is under the threshold is a `SKIP`. The credit (`--credit <slug>`) is a `requeued` event with
cause `unjudged-<slug>` and is written only after every precondition passed. A failed note or ask close is
a warning; the verification names what still stands: the hold present, the lifecycle row or the events
unreadable, attempts still at the threshold, a `poison` decision, or the ask history still present.

**Deadlocked.** A poisoned bead whose branch already merges cleanly into its landing ref is stuck for no
reason. The caller does the git check and passes the result in `--merge-status`; `deadlocked` re-checks
that each candidate is still poisoned (one that is not is skipped silently), prints `KEEP` with the reason
for one that is not landable, refuses one a live session holds, and otherwise releases the hold: `WOULD`
without `--apply`, `RESTORED` with it. It never floors the attempt count, because the count is the record
of how the bead got here. Instead it writes `<run>/poison-lifted/<id>` with the attempt count at the lift,
which is what keeps the next decision from poisoning the bead again at the same count; a new failure past
that count poisons it again.

## How it fails

| Trigger | Result | Clears with |
|---|---|---|
| No verb, unknown verb, bad argument | `spira-claim: missing verb`, `spira-claim: unknown verb <v>`, or the verb's own message; exit 1 | Correct the call. |
| A read the answer depends on did not come back | `spira-claim: cannot tell: <what>` on stderr, empty stdout, exit 2 | Retry; callers treat this as a claim error, not as zero. |
| `select` with no ready set | `cannot tell: select: no ready set on stdin — pipe the rows of …, or pass --ready F`, exit 2 | Supply the rows. |
| `stack` bead unknown to the store | `cannot tell: <bead>: bd has no record`, exit 2 | Name an existing bead. |
| `stack` on a bead that is not claimable | `{"claimable": false, "reason": "<verdict>"}` on stdout, exit 3 | The blocking condition ending. |
| A failed `ready-count` or `rune-ready` below | stdout is empty, or `{"error":"<cause>"}` with `--json` | Read the exit code first. |
| `rune-ready` for a rune with no key file | `spira-claim: rune_ready: no rune in the runes: <path>`, no number on stdout, exit 2 | Name an existing rune. |
| `rune-ready` rune predicate unusable | `spira-claim: rune_ready: <why>`, no number on stdout, exit 3 | Fix the rune's labels. |
| `rune-ready` or `ready-count` query failed | `spira-claim: rune_ready: …` or `spira-claim: ready_count: …`, no number on stdout, exit 1 | The store answering. |
| `urgent` query failed | `spira-claim: urgent: …`, exit 1 | The store answering. |
| `unpoison` of a bead under a live session | `FAIL <id>: held by <holder> — live work is never touched: …`, exit 3 | That dwarf finishing or being stopped. |
| `unpoison` final check still says poison | `FAIL <id>: did not verify:<reasons> (attempts N, check4=<decision>)`, exit 3 | Read the steps printed; rerun. |
| Write verb with no store configured | `cannot tell: no bead store: spira.db is unset — nothing was written`, exit 2 | Configure the store. |
| `republish-dependents` with no control store | `cannot tell: republish-dependents: SPIRA_LC_STORE_PATH is unset, …`, exit 2 | Set the key. |

## How it is tested

`src/tests.rs` drives the CLI with store reads replaced by files or a fake `Store`. The pure modules have
table tests beside them, and `*_tests.rs` files cover counters, deadlock, reopen and unpoison against
an in-memory world. Integration tests: `tests/bin_is_built.rs` checks the binary exists for callers that
run it, and `tests/no_fork_edges.rs` checks the crate starts no program outside a fixed list. Ranking and
stacking under load are exercised by the simulator. No test runs against a live store.

See also [the group document](../docs/components/dwarves-and-work.md).

# spira-claim

`spira-claim` answers the questions that surround a claim: which beads a rune may take, in what order, on
top of which unlanded prerequisites, how many attempts a bead has been charged, and whether it should be
poisoned (held because it keeps failing). It exists so that these decisions are made once, from the
lifecycle rows and the bead event history, by pure functions with a thin reader around them. It makes no
git calls. The `dwarf` runner calls it for ranking and stack proposals, the scheduler's call task for ready
counts, the groomer and `spira-lc` for lifting poison, and `spira/lib.sh` for small event and counter
writes. It reads and writes through the `spira-lc` socket and the content door.

## Interface

One program, `spira-claim <verb>`, and a library with the same dispatch (`cli::dispatch`, and
`cli::dispatch_in` for callers that run a verb in-process with their own stdin and environment).

| Verb | Answers or does |
|---|---|
| `rune-ready <rune> [--json [--freshness]] [--express]` | The rune's ready set: ids, or rows with their lifecycle facts. |
| `ready-count <rune>` | How many beads the rune could claim now. |
| `bulk-ready-by-rune` | One line per rune with its ready count, from a single read. |
| `urgent` | Ready beads that are express or priority 0. |
| `rune-exclude <rune>`, `shared-exclude`, `ready-args` | The label exclusions and base arguments a ready query uses. |
| `select --rune <r> --ready <file\|-> --epics <file> [--resumable <file>] [--top-tier\|--count\|--json]` | Ranks a ready set into claim order. |
| `stack <id>` | Proposes the stack for a claim as JSON, or says why the bead is not claimable. |
| `epics` | The epics and their priority, as `select` reads them. |
| `attempts <id>`, `requeues <id>`, `counts <id>`, `rejections <id>`, `count-events <id> <kind>` | Folds of the bead's event history. |
| `decide <id>`, `poison-decide` | The poison and mail decision for a bead as tokens. |
| `write-event <id> <kind> [cause]` | Appends one event to the bead's history. |
| `lapse-record`, `bead-metadata`, `thrash-streak-bump`, `counter-label`, `ask-clear` | Small writes the dwarf's teardown makes through `lib.sh`. |
| `reopen <id> --cause <c>`, `release <id>` | Returns a bead to the queue, with or without a recorded cause. |
| `deliberate-causes`, `deliberate-exempt <cause>` | The reopen causes that are deliberate, and whether one is exempt from the reopen census. |
| `republish-dependents --changed <ids>` | Republishes claimability for beads that depend on the changed ones. |
| `unpoison --bead <id>… --cause <text> [--credit <slug>] [--dry-run] [--actor <who>]` | Lifts poison from beads and verifies the result. |
| `deadlocked [--apply] --merge-status <file>` | Lifts poison from beads whose branch already carries landable work. |
| `audit` | Reports beads whose stored counters disagree with their event history. |

Common flags: `--poison-at` (default 3), `--requeue-at` (5), `--reclaim-at` (5), `--timeout-s` (15).
`--db` is accepted and ignored.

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
| `<run>/poison-lifted/<id>` | A marker that `deadlocked` lifted this bead's poison. |
| `<queue dir>/<repo>/integrations` | Read here, written by landing: which tips are integrated. |

The poison hold itself is a lifecycle hold owned by `spira-lc`; this crate places and releases it.

## How it works

**Event fold.** `events.rs` reduces a bead's history to counts. A claim is a `claimed` event or a status
change to in-progress. Each return to the queue is classified by its cause: a rebase return, a harness
return, a judged failure, or unlisted. Only causes on a fixed list of code faults (`batch-eject`,
`queue-eject-local`, `fast-tier-red`, `resubmit-conflict`, `unit-fail`, `unit-red`) charge an attempt.
Causes named `thrash` or beginning `unjudged` are exempt, and a cause not on any list never charges. A
`poison.cleared` event is a floor: only events after it count.

**Decision.** `decide.rs` turns the counts and the bead's current holds into tokens: `poison` when charged
attempts reach the threshold and the bead is not already poisoned, `clear` when a poisoned bead is back
under the threshold, `requeue-mail` and `reclaim-mail` when those counts reach their caps, and `ask` when a
question should be filed. The output also carries a stamp of the counts so a caller can tell whether it has
already acted on this state.

**Ranking.** `rank.rs` orders a ready set: express beads first, then beads in REWORK that have a tip and no
hold, then fresh READY beads. Within a tier the bead's own priority decides, then the priority of its epic
and whether that epic is already started; a bead with a resumable session goes first among equals.

**Stack proposal.** A bead whose prerequisites have been certified but not landed can be built on top of
them. `stack <id>` walks the bead's blockers and returns either a map of prerequisite to certified tip with
its depth, or one verdict: no row, wrong state, held, snoozed, blocked by an uncertified prerequisite, too
deep, unchanged since the last stacked attempt, or taken over. Incident, pilgrim and Skuld beads never
stack. The dwarf sends the proposal with its Claim event, and the lifecycle machine has the last word.

**Unpoison.** `unpoison.rs` runs the same sequence for every caller. It first checks that the bead exists,
its events are readable, the lifecycle machine answers, and no live session holds it. Then, in order: an
optional credit event recording that the last charge was the harness's fault; the `poison.cleared` floor;
clearing the ask history; releasing the poison hold (retried once); removing a leftover poison label; a
note; closing matching poison asks; and a final `decide` that must no longer say `poison`. Each step prints
`OK`, `SKIP`, `WOULD` (dry run) or `FAIL`.

**Deadlocked.** A poisoned bead whose branch already merges cleanly into its landing ref is stuck for no
reason. The groomer does the git check and passes the result in `--merge-status`; `deadlocked` re-checks
that each candidate is still poisoned and lifts it, writing the marker file.

## How it fails

| Trigger | Result | Clears with |
|---|---|---|
| No verb, unknown verb, bad argument | `spira-claim: missing verb`, `spira-claim: unknown verb <v>`, or the verb's own message; exit 1 | Correct the call. |
| A read the answer depends on did not come back | `spira-claim: cannot tell: <what>` on stderr, empty stdout, exit 2 | Retry; callers treat this as a claim error, not as zero. |
| `select` with no ready set | `cannot tell: select: no ready set on stdin — pipe the rows of …, or pass --ready F`, exit 2 | Supply the rows. |
| `stack` bead unknown to the store | `cannot tell: <bead>: bd has no record`, exit 2 | Name an existing bead. |
| `stack` on a bead that is not claimable | `{"claimable": false, "reason": "<verdict>"}` on stdout, exit 3 | The blocking condition ending. |
| `rune-ready` for a rune with no key file | `spira-claim: rune_ready: no rune in the runes: <path>`, stdout `0`, exit 2 | Name an existing rune. |
| `rune-ready` rune predicate unusable | `spira-claim: rune_ready: <why>`, stdout `0`, exit 3 | Fix the rune's labels. |
| `rune-ready` or `ready-count` query failed | `spira-claim: rune_ready: …` or `spira-claim: ready_count: …`, stdout `0`, exit 1 | The store answering; callers must read the exit code, not the `0`. |
| `urgent` query failed | `spira-claim: urgent: …`, exit 1 | The store answering. |
| `unpoison` of a bead under a live session | `FAIL <id>: held by <holder> — live work is never touched: …`, exit 3 | That dwarf finishing or being stopped. |
| `unpoison` final check still says poison | `FAIL <id>: did not verify:<reasons> (attempts N, check4=<decision>)`, exit 3 | Read the steps printed; rerun. |
| Write verb with no store configured | `cannot tell: no bead store: spira.db is unset — nothing was written`, exit 2 | Configure the store. |
| `republish-dependents` with no control store | `cannot tell: republish-dependents: SPIRA_LC_STORE_PATH is unset, …`, exit 2 | Set the key. |

## How it is tested

`src/tests.rs` drives the CLI with store reads replaced by files or a fake `Store`. The pure modules have
table tests beside them, and `*_tests.rs` files cover audit, counters, deadlock, reopen and unpoison against
an in-memory world. Integration tests: `tests/bin_is_built.rs` checks the binary exists for callers that
run it, and `tests/no_fork_edges.rs` checks the crate starts no program outside a fixed list. Ranking and
stacking under load are exercised by the simulator. No test runs against a live store.

See also [the group document](../docs/components/dwarves-and-work.md).

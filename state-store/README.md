# state-store

`state-store` is the contract of the control store: the key-value store that holds the harness's control-plane
state (lifecycle rows, round records, locks, audit events). It exists so that every rule about that state
(revisions, compare-and-set transactions, watches, locks with fencing, finalizers, garbage collection,
idempotent retries, request limits, key lifetimes) is written once, above a small storage trait, and is the same
whatever stores the bytes. `Contract<B>` implements the rules; `Backend` is the trait a storage engine
implements; `MemBackend` is the in-memory reference engine; `conformance` is the specification as executable
scenarios. The crate is a library only. It is called by [`spira-lc`](../spira-lc/README.md), which opens the
contract over [`state-store-sqlite`](../state-store-sqlite/README.md) and serves it, and by crates that build
transactions or size them (`queue`, `batcher-cut`, `release`, `sim`, `spira-runtime`). It calls `runtime` for its
clock port and nothing else. The group is described in [Stores](../docs/components/stores.md).

## Interface

Library entry points:

| Item | What it is |
|---|---|
| `Contract::open(backend, Ports, Config)` | Opens the contract over a backend. `Ports` carries the monotonic and wall clocks; `Config` carries `min_lock_ttl_ms`. |
| `get`, `get_at`, `get_many_at` | Point reads at the head or at an earlier revision. |
| `list`, `list_page` | Every item under one or more prefixes from one snapshot, optionally filtered by a `Selector`; `list_page` returns a `Cursor` for the next page of the same snapshot. |
| `range_at`, `range_in_state`, `range_newest_opened`, `range_by_seq`, `range_kind_since` | Bounded reads through the backend's indexes (key order, `data.state`, `data.opened_at`, `data.seq`, `data.kind` with `data.at`). |
| `create(key, value, req)` | Writes a key that must not exist; an equal existing value is success, a different one is `Conflict`. |
| `txn(&Txn, req)` | A compare-and-set transaction: compares, a then-branch and an else-branch of ops. |
| `delete(key, expect, req)` | Removes a key, optionally only at an expected `mod_rev`. |
| `watch`, `watch_any` | A bounded long-poll for events under one or several prefixes after a revision. |
| `lock`, `renew`, `renew_for`, `release` | A named lock with a time to live, held by a `Fence`. |
| `compact(rev)`, `committed_at(main)`, `request_bytes(txn, req)` | Forget history, read an audited commit's wall time, measure a transaction before sending it. |
| `wake_watchers`, `close_watches` | Wake held watches; end every watch with a progress answer (used at shutdown). |
| `gc::Controller::new(&contract).tick(now)` / `.pass(now)` | One garbage-collection pass. |
| `limits::*` | The request limits and the round sizing derived from them (`MAX_TXN_OPS`, `MAX_CUT_MEMBERS`, `cut_fits`). |
| `wire::*` | The JSON form of calls and answers for a remote client, and the three exit codes. |
| `phases::*` | Thread-local timing of where one request's time went, a per-thread write deadline, and writer-hold labels. |
| `conformance::run_all(&rig)` and one function per scenario | The contract's specification, runnable against any backend. |

The crate reads no configuration keys, publishes no topics and builds no program. The wire verbs are `get`,
`list`, `txn`, `lock`, `renew` and `release`; an answer is an exit code and one JSON object:

| Exit | Body | Meaning |
|---|---|---|
| 0 | `{"ok": …}` | The call applied or the read answered. |
| 3 | `{"error": <Error>}` | The contract looked at the request and refused it. A caller must not retry. |
| 2 | `{"cannot_tell": "…"}` | A backend failure or a passed deadline. A caller may retry. |

## State it owns

The crate writes no files. It defines, and is the only writer of, these reserved key prefixes inside whatever
backend it is opened over:

| Prefix | Contents |
|---|---|
| `events/<main>` | The audit record of one transaction: actor, kind, evidence, request id, whether it was refused, the keys it wrote with their sub-revisions, and the wall time. The revision is zero-padded to 20 digits so key order is revision order. |
| `requests/<id>` | The receipt of one request id: the revision it committed at and whether the then-branch ran. |
| `locks/<resource>` | A lock; its value is `{"ttl_ms": n}` and its `create_rev` is the fencing token. |
| `orphans/<owner>` | A marker that an owner key is gone and other keys may still name it, with a resume cursor. |

Caller writes to these prefixes are refused. In memory the contract keeps each lock's expiry on the monotonic
clock; that table is rebuilt at open.

## How it works

**Values.** Every value is an `Object`: a `metadata` envelope (`finalizers`, `ownerReferences`,
`deletionTimestamp`, `ttl_secs`, `expiresAt`) and free-form `data`. An `Item` is a key, its object, and two
revisions: `mod_rev` (last write) and `create_rev` (first write since the key last did not exist).

**Revisions.** A `Rev` is `(main, sub)`. Each committed transaction takes the next `main`; `sub` is the index
of the key within that transaction's batch. The backend's `head` is the last committed `main`. The contract
computes every revision it stores; the backend only applies a batch as `expect + 1` or answers `Stale`.

**The engine.** Every mutating verb runs the same loop. It reads the head, answers from `requests/<id>` if the
request id already committed, plans against that head, builds the batch, and asks the backend to commit it
guarded by that head. If another commit won (`Stale`), it plans again. A verb is therefore evaluated and applied
at one snapshot. The batch is the resolved ops, then the receipt, then the audit record.

**Transactions.** A `Txn` holds compares (`ModRev`, `CreateRev`, `Value`, `LockCheck`), then-ops and else-ops
(`Put`, `Delete`, and in the then-branch only `LockAcquire` and `LockRenew`). If every compare holds and every
lock the transaction takes is free, the then-branch commits; otherwise the else-branch does, and the audit
record says `refused`. `TxnResult` carries the revision, `succeeded`, `already_applied` and one `Fence` per lock
acquired.

**Idempotency.** A request id that already has a receipt is answered with the original revision and outcome
and writes nothing. This makes a retry after an ambiguous failure safe.

**Audit.** A transaction writes `events/<main>` unless every key it touches is under `telemetry/`. A refused
telemetry-only transaction stores nothing at all.

**Locks and fencing.** `lock(resource, ttl_ms)` creates `locks/<resource>`; the returned `Fence` is the resource
and the key's `create_rev`. A holder adds `Fence::compare()` to a transaction so the write commits only while the
lock is live under that token. A lock past its time to live reads as absent to every compare even before it is
deleted, so a paused holder's write is refused once another holder has taken the lock. Lock liveness is kept on
the monotonic clock in the opening process's memory; reopening restarts every lock at now plus its time to
live, which only lengthens it. A time to live below `min_lock_ttl_ms` is refused.

**Lifetimes.** A put under `telemetry/` or `intents/` must carry `ttl_secs`; a put under `runtime/effect/` or
`runtime/resolved/` may. The contract stamps `expiresAt` (wall clock) into such a value at write time, so a
reopen renews nothing. Any other key carrying `ttl_secs` is refused.

**Finalizers and owners.** Deleting a key that has finalizers sets `deletionTimestamp` instead; the write that
clears the last finalizer removes the key. A key may name owners in `ownerReferences`. When a transaction
deletes a key that others name, or puts a key whose owners are all absent, it also writes `orphans/<owner>`.

**Garbage collection.** One `Controller` pass does three things and reads no more of the key space than they
need: it drains orphan markers, deleting dependents whose owners are all gone (at most 1,024 dependents a pass,
resuming from the marker's cursor); it deletes locks whose time to live has run out; and it deletes keys whose
stored `expiresAt` has passed (at most 1,024 a pass, through the backend's expiry index). Expiry writes no audit
record; orphan collection does. A failed step is recorded and the others still run.

**Watch.** `watch_any(prefixes, from_rev, wait_ms)` reads the backend's log after `from_rev`, whole transactions
at a time, and returns the events under the prefixes with the revision to resume from. With none, it waits on a
condition variable that every commit signals, and after `wait_ms` (at most 30,000) answers `Progress` with the
revision it has seen through.

**History.** A backend keeps only each key's live row durably. `History` is a ring, bounded in bytes, of recent
commits with the previous value of each key they wrote; a read below the head is the live row corrected by the
ring. A revision the ring no longer holds is `TooOld`.

**Limits.** Checked before any write: at most 128 ops per branch including the receipt and audit keys, at most
128 compares, at most 1,572,864 request bytes, and no key twice in a branch. `MAX_CUT_MEMBERS` (30) is the
largest round whose cascade fits one transaction.

## How it fails

| Error | Trigger | What clears it |
|---|---|---|
| `Conflict` | `create` found a different value. | Read the existing item (returned) and decide. |
| `NotFound`, `RevMismatch` | `delete` of an absent key, or at a stale `mod_rev`. | Re-read. |
| `Limit(Ops/Compares/RequestBytes/DuplicateKey)` | A request over a limit. | Split the request. |
| `TtlRequired`, `TtlNotAllowed` | `ttl_secs` missing under a prefix that needs it, or present outside the prefixes that allow it. | Fix the value. |
| `ReservedKey` | A caller op on `events/`, `requests/`, `locks/` or `orphans/`, or a lock op outside a then-branch. | Use the lock verbs. |
| `TooOld { compacted }` | A read or watch below the history floor. | List again and resume from the new revision. |
| `FutureRev` | A read or watch above the head. | Use a revision at or below the head. |
| `Locked`, `LockLost`, `LockTtlBelowMinimum` | The lock is held; the fence expired or was retaken; the time to live is too short. | Wait, re-acquire, or ask for a longer time. |
| `WaitTooLong` | A watch asked to wait more than 30,000 ms. | Ask for less. |
| `Deadline` | The thread's write deadline passed before the commit started; nothing was written. | Retry under the same request id. |
| `Backend(text)` | The storage engine failed. On the wire this is "cannot tell". | Retry under the same request id. |

`wire::decode` turns anything that is not a well-formed answer into `Backend` carrying the text, so an
unreadable reply never passes for an answer.

## How it is tested

Unit tests sit in each module and run on `VirtualClock` with `MemBackend` or small wrapping backends that park,
fail or count calls. The integration test `tests/conformance_mem.rs` runs every conformance scenario as its own
test on `MemBackend` and asserts that the list of scenarios and the list of tests are the same; one scenario
(the request-bytes limit) is excluded there for its run time and runs only against a file-backed store.
`coverage-scope.toml` names the contract functions whose branches the suite must cover. The same scenarios run
against SQLite from [`state-store-sqlite`](../state-store-sqlite/README.md). Not covered here: any real storage
engine, and the socket protocol that carries `wire` values.

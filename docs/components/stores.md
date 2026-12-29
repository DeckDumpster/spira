# Stores

The harness keeps its state in two stores, and this group is everything that defines, reaches, mirrors and
protects them.

The control store holds the control plane: one lifecycle row per bead, batch and round records, asks, locks,
and an audit event for every change. It is a key-value store with revisions, written only through
compare-and-set transactions, held in one SQLite file and served by one process. The planning store holds bead
content (titles, bodies, dependencies) in a Dolt SQL server.

The group does not include the server of the control store. That is [`spira-lc`](../../spira-lc/README.md),
described in [Lifecycle](lifecycle.md). This group supplies what the server is built from and what everything
else uses to talk to it.

## Members

| Crate | What it is | README |
|---|---|---|
| `state-store` | The contract: the rules of the control store, written above a storage trait, with an in-memory engine and the conformance suite. | [state-store](../../state-store/README.md) |
| `state-store-sqlite` | The storage engine: the trait on SQLite, with checkpointing, day files, drains, the outbox, the off-box shipper, restore and the drill. | [state-store-sqlite](../../state-store-sqlite/README.md) |
| `spira-store` | The client: the socket protocol, deadlines and retry rules, typed lifecycle rows, and row writes. | [spira-store](../../spira-store/README.md) |
| `store-view` | The projection: an in-memory copy of the hot records, kept current by watch, that refuses to answer when stale. | [store-view](../../store-view/README.md) |
| `store-persist` | Durability for the planning store when its data directory is in RAM. | [store-persist](../../store-persist/README.md) |
| `loom` | An HTTP endpoint over the stores and the cockpit's snapshots, where the operator also answers questions. | [loom](../../loom/README.md) |
| `edda` | What happened between two points, read from the store, the scheduler, sagas and git, in the order the records give. | [edda](../../edda/README.md) |

## Terms

A few terms are used throughout the group.

| Term | Meaning |
|---|---|
| Revision | A pair `(main, sub)`. Each committed transaction takes the next `main`; `sub` orders the keys inside it. |
| Head | The `main` of the last committed transaction. |
| Transaction | Compares, a then-branch and an else-branch. If every compare holds the then-branch commits, otherwise the else-branch. |
| Request id | A caller-chosen id sent with a write. A second write with the same id is answered with the first one's result and changes nothing. |
| Receipt | The stored record of a request id, under `requests/`. |
| Audit event | The stored record of one transaction, under `events/`: who, what kind, on what evidence, which keys. |
| Fence | The proof of holding a lock: the resource name and a token. A write that carries it commits only while the lock is still held under that token. |
| Refused | The store looked at a request and said no. Exit code 3. Not retried. |
| Cannot tell | The store could not answer, or the answer was lost. Exit code 2. A read may be repeated; a write may be repeated under the same request id. |

## The write path

The path of one write, from a caller to the disk and off the host:

1. A caller, for example the scheduler closing a bead, calls a function in `spira-store`. The client frames the
   request as one JSON line, attaches a request id, and sends it to the store server's Unix socket with a 5 s
   deadline.
2. The server turns the request into a `state-store` transaction and calls `Contract::txn`.
3. The contract reads the head. If the request id already has a receipt it answers from the receipt. Otherwise
   it evaluates the compares at that head, resolves the ops (finalizers, owner references, lock tokens, stored
   expiry), adds the receipt and the audit event, checks the request limits, and asks the backend to commit the
   batch as head plus one.
4. `state-store-sqlite` takes its single writer and checks the head. If another commit won, it answers `Stale`
   and the contract plans again. Otherwise it writes the receipt and the event to the current day files, the
   other keys to the main file, the commit to the outbox, and commits. It wakes the checkpointer and returns.
5. The contract signals every held watch. The server answers the client with exit code 0, 3 or 2.
6. The client returns the answer. On "cannot tell" from a server deadline it sends the same request again under
   the same id.
7. Later, the shipper reads the outbox, stages the commits since the last staged revision as one run, and a
   scheduler task uploads the run to the configured destination. Once uploaded, those commits leave the outbox.

## The read path

Reads take one of three routes, by how often they are made.

| Route | Used for | Cost |
|---|---|---|
| A projection | Reads a long-running process makes continuously: the open batch, rounds, live rows, ready counts. | Memory only, after one load and one held watch call. |
| The socket | Everything else: `show`, `list`, history, statistics. | One request to the server; a read is ended by the server if it holds a store reader past its limit. |
| The program | Verbs the socket does not serve, and direct mode where no server is configured. | One process per call. |

A projection is loaded with two list calls and then follows the store with `watch`: a long-poll that returns
the events after a revision, or a progress revision when nothing happened within the hold. From the events it
updates the batch records it holds and re-reads the rows that changed. Every read from it checks how long ago
the store last confirmed its revision and is refused past the bound, so a process cut off from the store stops
answering instead of answering from old data.

`loom` is the one member that serves people directly. It answers HTTP requests from a projection, from socket
reads bounded by a per-read budget, and from the snapshot files the cockpit's collector writes. Its one write is
the operator's answer to a question, delivered as a mail reply; it writes no store.

## Durability

The control store commits with SQLite's `synchronous=NORMAL`, so the last commits before a power cut may be
lost. Three mechanisms bound the consequences.

- On every open the head jumps by 1,000 and the jump is recorded under a full sync. A revision that was ever
  handed to a client is therefore never issued again for different contents.
- A projection or watcher that resumes from a revision the reopened store no longer has history for is told
  `too_old` and loads again.
- The off-box copy holds every audited commit: a snapshot of the whole store on a schedule and one run per
  shipping tick between snapshots. A restore replays the runs onto a snapshot at their original revisions. The
  drill restores the newest snapshot with the restore an operator runs, replays the runs, independently folds the audited writes onto the
  snapshot, and requires the two results to be equal.

The planning store has its own mechanism. When its data directory is RAM-backed, `store-persist` copies every
database to disk on an interval through the running server, restores the RAM directory from that copy before
the server starts, and makes a final copy after it stops. The guarantee is that every write committed before
the start of a finished pass is on disk.

## Contracts with other groups

What this group needs:

| From | What |
|---|---|
| [Foundations](foundations.md) | The clock, filesystem and stream ports (`runtime`, `ports`), temporary directories for tests (`testkit`), and metric pushes (`spira-otel`). |
| [Configuration and releases](configuration-and-releases.md) | Resolved configuration keys: the socket path, the staleness bound, the retry bound, the planning store's directories, the endpoint's address and budget; and the location of release programs. |
| [Lifecycle](lifecycle.md) | The state machines' types, which `spira-store` parses rows into; and the server itself, which opens the contract over the SQLite backend, runs the garbage-collection controller and constructs the shipper. |
| [Runtime tasks](runtime-tasks.md) | A scheduler task that uploads what the shipper staged, and a watch task that reports when the off-box copy falls behind. |
| [Scripts, units and workflows](scripts-units-and-workflows.md) | The units that start `store-persist` around the planning store's server and that run `loom`. |
| [Cockpit](cockpit.md) | The snapshot files and view functions `loom` draws its overview pages from. |

What this group offers:

| To | What |
|---|---|
| [Lifecycle](lifecycle.md) | `Contract`, `Backend`, `SqliteBackend`, the wire types and exit codes, the request limits, restore, drill and the offline conversions. |
| Every crate that reads or writes harness state | `LcClient` and the typed row functions in `spira-store`. The rule for callers: treat exit 3 as final, treat exit 2 as unknown, and never read "cannot tell" as "no row". |
| [Runtime](runtime.md), [Cockpit](cockpit.md), [Rounds and landing](rounds-and-landing.md) | `store_view::Projection` for hot reads, with the revision of each answer. |
| [Rounds and landing](rounds-and-landing.md) | `limits::MAX_CUT_MEMBERS` and `cut_fits`: the largest round whose records fit one transaction. |
| [Simulator](simulator.md) | `MemBackend` and the contract on a virtual clock, so a replay runs the real store rules. |
| Operators | The pages of `loom`; `store-persist age` as a check of the planning store's durable copy. See [Operating](../operating.md). |

## Invariants the group holds

- One process opens the control store's file at a time; a second opener is refused.
- A transaction is evaluated and applied at one head, or not applied.
- Every write that is not telemetry leaves an audit event at its revision.
- A repeated request id never applies twice.
- A read never returns data older than its stated bound without saying so: store reads are at a named
  revision, projection reads are refused when stale, and web pages mark stale snapshots.
- Uploads to the off-box destination only add objects under fixed names; nothing there is listed, read or
  deleted by the harness.

# lifecycle

`lifecycle` is a library of pure state machines. It decides what state a bead (a work item), a delivery (one
attempt to land a bead's branch), a batch (the record of a round, the gate run made over several beads before
landing), an ask (a question put to the operator) and a mending (the repair of one failed suite in a round) may
move to, and why a move is refused. It does no I/O: it has no store, no clock, no process and no configuration.
Callers hand it a row and an event and get back the next row. `spira-lc` is the program that applies its answers
to the store; about fifteen other crates link it to read rows, name states and build events.

## Interface

The crate builds no program. Its dependencies are `serde` and `serde_json` only.

| Module | What other crates use |
|---|---|
| `lib.rs` | `Version` (a `u64` compare-and-swap token), `Outcome<Row>` (`applied`, `row`, `refusal`), `Refusal` (every reason a transition can be refused) |
| `bead` | `LifecycleRow`, `BeadState`, `BeadEvent`, `BeadEventKind`, `HoldKind`, `BreakGlass`, `apply`, `legal_edges`, `event_names`, the stack helpers `stale_stack_entries`, `submit_refusal_for_stale_stack`, `claim_refusal_for_stale_stack` |
| `reason` | The closed vocabularies `ReturnedReason`, `GateRedReason`, `DropReason`, `HoldCause` |
| `delivery` | `DeliveryRow`, `Mode`, `DeliveryState`, `DeliveryEvent`, `apply` |
| `batch` | `BatchRow`, `BatchState`, `BatchEvent`, `apply`, `PASS_RUNNING_EXIT` |
| `ask` | `AskRow`, `AskState`, `AskEvent`, `apply` |
| `mending` | `MendingRow`, `MendingState`, `apply`, `assess`, `hand_fix_refusal`, `required_checks`, `may_settle_unpicked`, `MEND_CAP_PER_BEAD` |
| `provenance` | `parse_close_reason`, `refuse_external`, `trace`: rules for beads that came from an external issue |
| `replay` | `fold_bead`, `fold_batch`: rebuild a row from its event log |

Every event has the same envelope: `expect` (the state the sender believes the row is in), `version` (the row
version the sender read), `actor` (one word naming the sender) and `kind` (the event, with its fields). Rows and
events serialise as JSON; state names are upper-case words (`READY`, `IN_DELIVERY`), reason vocabularies are
kebab-case words. An unknown word fails deserialisation; the enums are closed.

The crate reads no config keys, publishes no topics, and no unit starts it.

## State it owns

None. The rows it defines are stored by `spira-lc`; see [spira-lc](../spira-lc/README.md).

## How it works

Each machine is one function, `apply(row, event) -> Outcome`. An applied event returns the new row with its
version raised by one. A refused event returns the row unchanged together with a `Refusal`. Nothing else
happens: a refusal never changes a row, and the same row and event always give the same outcome. Because of
that, folding a row's whole event log, refusals included, reproduces the row (`replay`).

Two checks run before any machine looks at the event kind: a `version` that is not the row's is `StaleVersion`,
and an `expect` that is not the row's state is `ExpectMismatch`. A sender therefore reads the row, builds the
event from what it read, and loses cleanly if another writer moved the row first.

The bead machine governs work beads only: the tasks, bugs and features a dwarf claims and a round lands. A bead
that is not work (an insight, an intake mirror of an external issue, an epic, a hold bead) has no lifecycle row,
and its state is the planning store's `status`, read through `spira_config::nonwork` with the kind named at the
call site. An ask is not a bead either: it has its own machine here, so no list or claim over the bead machine
can return one, and the decision bead that carries its text takes its planning status from the ask record.

The full transition tables, with who sends each event, are in the group document,
[Lifecycle](../docs/components/lifecycle.md). The rest of this section is what the tables do not show.

### The bead machine

A bead's row is in one of eleven states. `OPEN` is a record that is not yet claimable (a container, or a bead
whose filing has not finished). `READY`, `WORKING`, `SUBMITTED`, `CERTIFIED`, `IN_DELIVERY` and `REWORK` are the
live states. `LANDED`, `SUPERSEDED`, `DROPPED` and `DONE` are terminal. `LifecycleRow::filed` starts a row at
`READY`, version 0.

Terms the row uses:

- The **tip** is the 40-character lowercase hex commit a bead was submitted at. A tip that is not that shape is
  refused as `MalformedTip`.
- The **gate key** is the identity of the gate verdict that certified the tip. It is set on `GatePass` and
  cleared whenever the tip changes.
- A **hold** stops a bead being claimed. There are four kinds: `poison` (it failed too often), `ask` (a question
  is open), `wait` (it waits on something else) and `manual` (the operator held it). A manual hold must carry a
  reason that is not empty, not a bare bead id and not a snooze marker; otherwise the refusal is
  `ManualHoldReason`.
- The **stack** is the map from each unlanded prerequisite bead to the tip this bead was built on, and the
  **stack depth** is how many such layers lie under it. A claim deeper than the caller's limit is
  `DepthExceeded`.
- The **ejected red tip** is a tip a round threw out as the cause of a failure. The same tip cannot be submitted
  or delivered again (`EjectedRedTip`).
- **Break-glass** is a triple of reason, evidence and evidence tip that an operator must supply to override a
  safeguard. A missing part is `BreakGlassIncomplete`, naming it.
- A **takeover** reserves a bead for one named owner; an undirected claim on it is `TakenOver`.

Invariants that `apply` holds after every applied event:

- Entering `WORKING` counts a session, resets the dwarf phase to `claimed` and records which state the claim
  came from, so that a release or a dead holder returns the bead to that state (`READY` or `REWORK`).
- Entering `REWORK` clears the holder, persona and lease.
- Entering a terminal state clears the holder, every hold, the manual-hold record and any takeover.
- A terminal row refuses everything with `Terminal`, with three exceptions: the actor `delivered-correction` may
  move `DROPPED` to `DONE`; a complete `Reverted` (break-glass evidence on the revert commit) returns `LANDED`
  to `REWORK` at the re-application tip, barred as an ejected red tip; and a complete `Unlanded` returns to
  `READY` a `LANDED` row whose landing was a content proof with no tip of its own.
- While an ask hold stands, the events that would end the bead (`Done`, `ContentOnBase`, `Supersede`, `Drop`) and
  a plain `Unhold` of the ask are refused as `AwaitingReply`. Only `Reply` or `AskWithdrawn` lifts an ask hold.
- A bead delivered straight from `SUBMITTED` carries the reason `delivered-from-submitted`, or
  `delivered-certifies-nothing` if it was marked `gate-certifies-nothing`. Either way it is a provisional member
  of its round, and if requeued it returns to `SUBMITTED`, not `CERTIFIED`. A `delivered-certifies-nothing`
  member requeued at its own tip returns marked `gate-certifies-nothing` again, so a later batch admits it
  without a new gate run.

### The delivery machine

A delivery row records one attempt to land a bead in a round. It starts at `QUEUED`, is cut into a batch
(`BATCHED`) and ends at `EXITED` with an exit of delivered, returned or requeued.

### The batch machine

A batch row follows a round: `OPEN` while members are added, `CI_RUNNING` while a pass runs (first the `build`
phase, then `suites`), `GREEN` when a pass succeeds, `REBUILDING` when the base moved under it, and
`ATTRIBUTING` while a failed pass is examined. A pass is one numbered run of the gate over the batch;
events for an older pass than the row's are `LateBoundary`. A batch built on top of another, unfinished batch
starts as `STAGED` and is promoted or discarded. Terminal states are `LANDED`, `SETTLED`, `ABANDONED` and
`DISCARDED`.

### The ask and mending machines

An ask is `OPEN` until it is `ANSWERED`, `DEFAULT_TAKEN` or `WITHDRAWN`; every closing event needs a non-empty
actor and a quote of the words that closed it.

A mending row exists per batch, pass and suite, keyed `batch#pass#suite`. It is `WAITING` until a mender picks
it up with a deadline, then `MENDING` until it settles as `MENDED`, `ENVIRONMENT`, `FLAKY`, `UNSURE` or
`RETURNED`. Past its deadline a `MENDING` row takes only `Expire`. The deadline does not run while a compile
does: `CompileStarted` and `CompileEnded` name the reporting process, overlapping compiles count once, a
stretch runs outside the deadline for at most the bound its last start carried, and `deadline_at` is the
deadline as it stands. A `CompileStarted` that carries a `check` (a whole-crate `work test`) is held to the
check's own bound for its tests as well, and its `CompileEnded` with `green` records the run in the row's
`checked`. `Await` and `Resume` are decoded from history and never applied.
`assess` decides whether a mend is taken: it refuses one whose required checks are
not recorded green, and names what is reported when the fix touches fence code, changes a test's expectation
or edits a file outside the members' diffs. One bead may be mended at most `MEND_CAP_PER_BEAD` (2) times.

### Provenance

`provenance` covers beads filed from an external issue. Such a bead may be dropped only with a close reason that
names an outcome (`duplicate-of <id>`, `already-fixed-by <commit>`, `moot: ...`, `won't-fix by <who>`), and
`trace` follows its supersede chain (at most 16 links) to say whether the original request is pending, settled
or broken.

## How it fails

The crate has no error type besides `Refusal`. Each variant names the rule that stopped the event:

| Refusal | Trigger | What clears it |
|---|---|---|
| `StaleVersion`, `ExpectMismatch` | The row moved since the sender read it | Read again and resend |
| `IllegalTransition` | The event has no edge from this state | Nothing; the event does not apply |
| `Terminal` | The row is in a terminal state | Nothing |
| `MalformedTip`, `TipMismatch`, `StaleTip` | The tip is not 40 hex characters, or is not the row's tip | Send the right tip |
| `LandingStands` | `Unlanded` of a landing that carried a change of its own, or has no content proof | `queue revert` |
| `RedWithdrawn` | A gate red from a run that started no later than the `Absolve` of a red at this tip | Only a new gate run records a red there |
| `EjectedRedTip` | The tip was ejected from a round as red | Submit a different tip, or `Absolve` with break-glass |
| `DepthExceeded`, `StackStale`, `StackUnchanged` | The stack is too deep, is built on a tip that moved, or is the same stack that just failed | Rebase onto the current prerequisites |
| `AwaitingReply` | An ask hold stands | `Reply` or `AskWithdrawn` |
| `ManualHoldReason`, `NotManuallyHeld`, `BreakGlassIncomplete` | An operator override is missing its reason, its hold or part of its evidence | Supply it |
| `NotHolder`, `TakenOver` | The sender is not the row's holder, or the bead is reserved | Only the holder or owner may send it |
| `PassRunning`, `LateBoundary` | A batch event arrived while a pass runs, or for an older pass | Wait for the pass; drop the late event |
| `DeadlinePassed`, `MendRefused`, `MendCap` | A mending settled late, failed `assess`, or its bead was already mended twice | Return the suite to the round |

## How it is tested

Unit tests sit in each module. The bead, delivery, batch, ask and mending tests enumerate every state and event
pair and assert the outcome, so a new state or event without a decision fails to compile or fails a test.
`legal_edges` is checked against the same table, and rows and events are round-tripped through JSON. `replay`
has a test that a log with refusals folds to the same row. One integration test, `tests/delivery_properties.rs`,
uses `proptest` to show that only a `QUEUED` row can be cut into a batch. `coverage-scope.toml` names
`primary_transition` in `src/batch.rs` for coverage.

There are no fakes because there is nothing to fake. What the crate cannot test is whether callers send the
right events; that is covered in `spira-lc` and in the simulator.

# Lifecycle

The lifecycle group answers one question for the rest of the harness: what state is this piece of work in, and
what may happen to it next. It has three members. `lifecycle` is a library of pure state machines for a bead (a
work item), a delivery (one attempt to land a bead's branch), a batch (the record of a round, the gate run made
over several beads before landing), an ask (a question for the operator) and a mending (the repair of one failed
suite). `spira-lc` is the one program that applies those machines to a store, and the service every other
component calls. `lifecycle-guard` is a static analyser that refuses code which reads or writes lifecycle by any
other path.

The design rests on three rules. A transition is decided by a pure function, so the same row and event always
give the same answer. Every write is a compare-and-swap on the row's version, so two writers cannot both win.
And there is one writer process, so nothing else needs to be trusted to follow the first two rules.

## Members

| Crate | What it is | Document |
|---|---|---|
| `lifecycle` | The state machines, refusals and reason vocabularies; no I/O | [lifecycle](../../lifecycle/README.md) |
| `spira-lc` | The client and service that own the control store and apply events | [spira-lc](../../spira-lc/README.md) |
| `lifecycle-guard` | The analyser run in the gate that refuses other paths to lifecycle | [lifecycle-guard](../../lifecycle-guard/README.md) |
| `nonwork-pure` | Which store status a bead that is not a work bead has: the kinds, filters and predicates. | — |

## The main flow

1. **Filing.** The `bead` program writes a bead's content to the planning store and calls
   `spira-lc create-bead`. The row is born `OPEN`, which cannot be claimed; once the bead's edges are
   written, `spira-lc promote-filed` moves it to `READY`. `create-bead --ready` creates the row in `READY`
   directly, for a caller whose bead is already filed whole, and `--submitted-tip` creates it `SUBMITTED`.
2. **Claim.** The `dwarf` program (which runs a dwarf, a worker session) asks `spira-claim stack` for the stack
   it may build on and sends a raw `Claim` event with `spira-lc event bead`. The service takes the claim lock
   and applies the event in one transaction; the row is `WORKING` with a holder, a persona and a lease. `dwarf`
   then sends `renew`, `phase` and `disposition` as the session runs.
3. **Submit.** The dwarf runs `work submit`. `spira-lc` records the request, the scheduler runs it with
   `spira-lc work-exec`, and the row moves to `SUBMITTED` at the branch's tip commit.
4. **Certify.** The `gate` program judges the tip and calls `spira-lc certify`. A pass moves the row to
   `CERTIFIED`; a red verdict moves it to `REWORK`, from which it is claimed again.
5. **Round.** The `queue` program calls `spira-lc cut`, which in one transaction creates the batch row and, for
   each member, a delivery row, and moves each member to `IN_DELIVERY`. As the round runs, `queue` sends one
   batch event per boundary of each pass.
6. **Landing.** `queue` lands a green batch with `spira-lc land`: in one transaction the batch reaches `LANDED`
   and every member's delivery and bead row with it. For a failed batch `queue` calls `eject-member` for the
   culprit and `abandon-batch` for the rest, or hands a failed suite to the `mender` program through a mending
   row.
7. **Closing.** `spira-lc reconcile-content` writes the bead's status in the planning store from the row, so
   the two agree.

At every step the caller reads the row, sends an event naming the state and version it read, and gets one of
four exit codes: 0 applied, 1 no row, 2 cannot tell, 3 refused.

`lifecycle-guard` stands outside this flow. It runs over the source tree in the gate, so a change that would add
a second path to lifecycle is refused before it can land.

## How to read the tables

The machine itself checks who the sender is in only a few places, each marked "machine-checked". Everywhere
else the last column names the programs that send the event today and the `spira-lc` verb they use. "Raw"
means the program builds the event itself and sends it with `spira-lc event <machine> <key>`. An event marked
"no sender" is accepted by the machine but nothing in the tree sends it.

## The bead machine

States: `OPEN`, `READY`, `WORKING`, `SUBMITTED`, `CERTIFIED`, `IN_DELIVERY`, `REWORK`; terminal `LANDED`,
`SUPERSEDED`, `DROPPED`, `DONE`.

| From | Event | To | Who sends it |
|---|---|---|---|
| `OPEN` | `Promote` | `READY` | `bead` and `spira-runtime`, verb `promote-filed`. |
| `READY`, `REWORK` | `Claim` | `WORKING` | `dwarf`, raw, through the shell function `lc_claim_bead` in `spira/lib.sh`; `queue`, raw, when it moves a tip on a `REWORK` row; `spira-lc certify ... queue-submit`, which claims an unheld `READY` or `REWORK` row to walk it to the tip (never back to the ejected red tip). Refused for a stack that is too deep, a reserved bead, or (from `REWORK`) the same stack that just failed. |
| `READY`, `WORKING` | `Done` | `DONE` | `work done` by the holder; `spira-lc close`. Refused while an ask hold stands. |
| `READY`, `REWORK` | `Resubmit` | `SUBMITTED` | `queue`, verb `retip`, with break-glass; from `REWORK` a manual hold is required |
| `WORKING` | `Submit` | `SUBMITTED` | `work submit` by the holder; `queue`, raw, when it moves a tip. Refused for an ejected red tip. |
| `WORKING` | `Release` | The state it was claimed from | `dwarf` and `spira/lib.sh`, verb `unclaim`; `spira-lc reopen`; `spira-lc release` |
| `WORKING`, `SUBMITTED` | `HolderDead` | Claimed-from state; `SUBMITTED` stays | `spira-runtime` sentinel task, raw; `slay` (the operator's tool), verb `holder-dead`. |
| `WORKING` | `Renew`, `Phase` | `WORKING` | `dwarf`, verbs `renew` and `phase`. Machine-checked: the actor must be the holder. |
| `WORKING` | `Disposition` | `WORKING` | `dwarf` and `slay`, verb `disposition` |
| `SUBMITTED` | `GatePass` | `CERTIFIED` | `gate`, `queue`, `landing-pass` and `release`, verb `certify ... pass`; `batcher-cut`, raw. The tip must match. |
| `SUBMITTED`, `CERTIFIED` | `GateRed` | `REWORK` | `gate` and `queue`, verb `certify ... red`; raw from `dwarf` (a failed verdict), `queue` (a rebase conflict), `batcher-cut` and the `spira-runtime` sift task |
| `IN_DELIVERY` | `GateRed` | `IN_DELIVERY` | The same senders; the reason marks the member for ejection |
| `SUBMITTED` | `Reopened` | `REWORK` | `spira-lc reopen`. The cause given becomes the row's reason; the tip is barred only for a cause that names a red on the tree |
| `SUBMITTED` | `GateInfra`, `GateNothing` | `SUBMITTED` | Verb `certify ... infra` and `certify ... nothing`, same callers as `certify` |
| `SUBMITTED` | `Submit` | `SUBMITTED` | `landing-pass`, verb `resubmit-submitted`; `queue`, raw |
| `CERTIFIED` | `Submit` with a new tip | `SUBMITTED` | `landing-pass` and `spira/lib.sh`, verb `resubmit`; `queue`, raw. The certification is void. |
| `SUBMITTED`, `CERTIFIED` | `Deliver` | `IN_DELIVERY` | `spira-lc cut` and `stage` for each member (called by `queue`); `spira-lc reopen` on a `CERTIFIED` row, which follows it with `Returned`. From `SUBMITTED` the member is provisional. |
| `SUBMITTED`, `CERTIFIED` | `Restack` | `SUBMITTED` | `queue`, raw, after rebasing a bead onto a moved prerequisite |
| `WORKING` | `StackOn` | `WORKING` | `work stack-on`, after the builder merged a submitted sibling's tip into its branch. Records the whole stack and its depth; refused above the depth cap. Only an entry the call adds or changes has its prerequisite's state, repository, red tip and current tip checked, so a recorded prerequisite that has since landed is carried; every entry needs a lifecycle row and counts toward the cap. |
| `WORKING` | `Unstack` | `WORKING` | `work submit`, ahead of `Submit`, for the prerequisites whose recorded tip the submitted tip does not hold. Removal only. |
| `WORKING` | `Rejected` | `REWORK` | `spira-lc reject-attempt`, fenced on the claim: the candidate tip is barred, the check and its diagnostics stay on the row, the claim lock is released in the same txn. |
| `SUBMITTED`, `CERTIFIED` | `BaseWithdrawn` | `REWORK` | `spira-lc`, after an event withdrew the tip a row's stack names (a gate red, a new tip, a drop). The reason reads `base_withdrawn: <prereq> <tip>`. |
| `SUBMITTED`, `CERTIFIED` | `Sifted` | Unchanged | `spira-runtime` sift task and `batcher-cut`, raw |
| `IN_DELIVERY` | `Delivered` | `LANDED` | `spira-lc land`, for each member still in the batch (called by `queue`) |
| `WORKING`, `REWORK` | `Delivered` | `LANDED` | `spira-lc land`, for a member still in the batch whose bead left delivery (called by `queue`) |
| `IN_DELIVERY` | `Returned` | `REWORK` | `spira-lc eject-member` and `abandon-batch` (called by `queue`); raw from `queue` and `batcher-cut`; `spira-lc reopen` |
| `IN_DELIVERY` | `Requeued` | `CERTIFIED`, `SUBMITTED` or `REWORK` | `spira-lc abandon-batch` and `requeue-orphans` (called by `queue`); raw from `queue` for a stranded member. `CERTIFIED` only with a gate key and the same tip; `REWORK` if the tip is the ejected red tip. |
| `REWORK` | `Absolve` | `SUBMITTED` | `queue`, verb `absolve`, with break-glass, only for the ejected red tip |
| Any live state | `ContentOnBase` | `LANDED` | `hel`, `landing-pass` and the `spira-runtime` hel task through `spira_store::lifecycle_row::content_on_base_on`; raw from `queue` and `batcher-cut`; `spira-lc close-on-land` (called by `hel`, `landing-pass`, `spira/lib.sh`) |
| Any live state | `Supersede` | `SUPERSEDED` | `groomer` and `spira-runtime`, verb `supersede`; `work superseded-by`; `spira-lc close --superseded-by` |
| Any live state | `Drop` | `DROPPED` | `bead`, verb `drop-bead`; `slay`, verb `drop`; `spira-lc close` and `drop-orphans` |
| Any live state | `Hold` | Unchanged | `dwarf` (poison) and `spira-claim`, verb `hold`; `work blocked` (ask) and `work superseded-by` (manual); `reconciler`, raw |
| Any live state | `Unhold` | Unchanged | `dwarf`, `spira-runtime`, `landing-pass`, `groomer` and `batcher-cut`, verb `unhold`; raw from `queue`, `spira-claim` and `reconciler`. Never lifts an ask hold. |
| Any live state | `Reply` | Unchanged | `mail` and the cockpit, verbs `reply` and `close-ask`; `reconciler`, raw |
| Any live state | `AskWithdrawn` | Unchanged | `mail`, the cockpit and `spira-runtime` tasks, verb `withdraw-ask`; `spira-runtime` sentinel task, raw; `spira-lc close` |
| Any live state | `Express`, `Unexpress` | Unchanged | `Express`: `spira_store::lifecycle_row::set_express_on`, verb `express`. `Unexpress`: raw only; no caller |
| `READY`, `REWORK`, `WORKING` | `Takeover` | Unchanged | `dwarf direct`, verb `takeover` |
| `READY`, `REWORK`, `WORKING` | `TakeoverEnd` | Unchanged | `dwarf direct`, verb `takeover-end`; `spira-runtime` sentinel task, raw. Machine-checked: the owner must match. |
| `DROPPED` | `Done` | `DONE` | Machine-checked: actor `delivered-correction` only |
| `LANDED` | `Reverted` | `REWORK` | `queue`, verb `revert`, with break-glass; the tip is the re-application commit and is recorded as the ejected red tip |
| `LANDED` | `Unlanded` | `READY` | An operator, verb `unland`, with break-glass; the evidence tip is the landing-ref commit the deliverable is absent at. Only a landing with no full-sha tip whose reason is a `ContentOnBase` proof; any other is `LandingStands`, whose exit is `queue revert`. Clears the landing reason and reopens the planning bead. |

Every pair not listed is refused: `IllegalTransition` from a live state, `Terminal` from a terminal one. The terminal states
have three exits: `DROPPED` to `DONE`, `LANDED` to `REWORK` by `Reverted`, and `LANDED` to `READY` by `Unlanded`.

## The delivery machine

Every row is a round's: its mode is `queue`.

| From | Event | To | Who sends it |
|---|---|---|---|
| none | row created | `QUEUED` | `spira-lc cut` and `stage`, for each member with no delivery or one that had `EXITED` |
| `QUEUED` | `Cut` | `BATCHED` | The same verbs, in the same transaction |
| `BATCHED` | `Delivered` | `EXITED` (delivered) | `spira-lc land`; `queue`, raw |
| `BATCHED` | `Returned` | `EXITED` (returned) | `spira-lc eject-member` and `abandon-batch` |
| `BATCHED` | `Requeued` | `EXITED` (requeued) | `spira-lc abandon-batch` and `requeue-orphans` |

## The batch machine

All batch events from `queue` carry the actor `queue`. "Raw" here is `spira-lc event batch`.

| From | Event | To | Who sends it |
|---|---|---|---|
| none | row created | `OPEN` | `queue`, verb `cut` |
| none | row created | `STAGED` | `queue`, verb `stage`, for a batch built on an unfinished one |
| `STAGED` | `Promote` | `OPEN` | `queue`, verb `promote` |
| `STAGED` | `Discard` | `DISCARDED` | `queue`, raw, when the parent fails |
| `OPEN` | `MemberAdded` | `OPEN` | `spira-lc cut` and `stage`, once per member. |
| `OPEN`, `ATTRIBUTING`, `REBUILDING`, `GREEN` | `PassStarted` | `CI_RUNNING` (build) | `queue`, raw; the pass number rises by one |
| `CI_RUNNING` | `SuitesStarted` | `CI_RUNNING` (suites) | `queue`, raw |
| `CI_RUNNING` | `Failed` | `CI_RUNNING` | `queue`, raw, once per failed suite |
| `CI_RUNNING` | `PassGreen` | `GREEN` | `queue`, raw |
| `CI_RUNNING` | `PassRed`, `PassIncomplete` | `ATTRIBUTING` | `queue`, raw |
| `OPEN` | `CiStarted` | `CI_RUNNING` (build) | `queue`, raw, for a round whose run is a forge pull request |
| `CI_RUNNING` | `Green` | `GREEN` | `queue`, raw, on the same path |
| `GREEN` | `FastForward` | `LANDED` | `queue`, verb `land` |
| `GREEN` | `BaseMoved` | `REBUILDING` | `queue`, raw |
| `OPEN`, `GREEN`, `ATTRIBUTING`, and `CI_RUNNING` of a forge-run batch | `Eject` | `OPEN` from `GREEN`; otherwise unchanged | `queue`, verb `eject-member` |
| `CI_RUNNING` of a locally run pass | `Eject` with `known_red` | `OPEN` | `queue round eject --red` by `concierge` or `operator`, verb `eject-member --known-red` |
| `ATTRIBUTING` | `PassRebuilt` | `OPEN` | `queue`, raw, after rebuilding the head without the culprit |
| `ATTRIBUTING` | `Settle` | `SETTLED` | Raw only; no caller |
| Any live state except `STAGED` | `Abandon` | `ABANDONED` | `queue`, verbs `abandon-batch` and `requeue-orphans` |

An `Eject` while a locally run pass is in progress is refused as `PassRunning`, except the `known_red` eject the queue sends for a red already known at the member's tip: it stops the pass and returns the round to `OPEN`, where the next `PassStarted` is accepted and events of the stopped pass are refused. The eject leaves the round's tree as it was and records that it is owed a rebuild; the round's next `queue round certify` rebuilds it on the recorded base from the members that remain (the ejected member, and any member stacked on it, are gone from it), once the stopped pass no longer uses it, and starts the pass on that tree. Remaining members that do not merge without the ejected one end the round with a cause that names them and the conflict. The departure record the eject leaves for a driver of the stopped pass is dropped when the next pass starts, whether or not anything read it. Certify and `pass-start` still refuse a tree that holds an ejected member (`--no-rebuild`). Events for a pass older than the
row's are refused as `LateBoundary`.

## The ask and mending machines

| Machine | From | Event | To | Who sends it |
|---|---|---|---|---|
| Ask | `OPEN` | `Answer` | `ANSWERED` | `mail` and the cockpit, verb `close-ask --exit answered` |
| Ask | `OPEN` | `TakeDefault` | `DEFAULT_TAKEN` | The same callers, `--exit default` |
| Ask | `OPEN` | `Withdraw` | `WITHDRAWN` | The same callers, `--exit withdrawn` |
| Mending | `WAITING` | `Pickup` | `MENDING` | `mender`, verb `mending pickup` |
| Mending | `WAITING` | A settling event | The settled state | `queue`, verbs `mending event` and `mending mend`. Machine-checked: actors `concierge` and `operator` only. |
| Mending | `MENDING` | `TriageEnded`, `Diagnosis`, `Probe`, `TestOutside` | `MENDING` | `mender`, verb `mending event` |
| Mending | `MENDING` | `Environment`, `Flaky`, `Unsure`, `Unreached`, `Return` | The state of the same name (`RETURNED` for `Return`) | `mender`, verb `mending event`; refused after the deadline |
| Mending | `MENDING` | `Mended` | `MENDED` | `mender` and `queue`, verb `mending mend`, which runs `assess` first. A mend of a fence, a test expectation or code outside every member's diff is kept as the row's `report`, and `spira-lc` sends the Concierge one note of it |
| Mending | `MENDING` | `CompileStarted`, `CompileEnded` | `MENDING`; the deadline moves later by the compile's time | `work test` in a mender's session, verb `mending compile`; the sweep thread ends the compile of a process that has gone |
| Mending | `MENDING` | `Expire` | `RETURNED` | The sweep thread in `spira-lc serve`; `queue`, verb `mending close-ended`; the step that returns a row also ends the item `mending bind` bound to it |

## Contracts with other groups

| Group | What lifecycle needs from it | What lifecycle offers it |
|---|---|---|
| [Stores](stores.md) | The `state-store` contract and its SQLite backend for the control store; the Dolt SQL server for bead content | The key layout in `spira_lc::keys`; the only writer of the control store and of each bead's planning status |
| [Configuration and releases](configuration-and-releases.md) | Every key through `spira-config`, including the socket path and store path | `check-config`; the non-work bead rules the guard points callers to |
| [Runtime](runtime.md) and [Runtime tasks](runtime-tasks.md) | The scheduler runs recorded work requests (`work-exec`), uploads staged backups (`lc.ship`), and its sentinel task returns dead holders' beads | The journal verbs the scheduler keeps its own state in; `watch` as a change feed |
| [Dwarves and work](dwarves-and-work.md) | The `work` client binds the bead id and the persona; `dwarf` makes and renews claims | The `work` verbs and their persona table; `claimable`; `renew`, `phase`, `disposition`, `takeover` |
| [Gates and tests](gates-and-tests.md) | The gate runs `lifecycle-guard --gate .` and reports verdicts | `certify`; the guard's refusal message |
| [Rounds and landing](rounds-and-landing.md) | `queue` sends every batch event; `landing-pass` and `hel` supply git proof of landings | `cut`, `stage`, `promote`, `land`, `eject-member`, `abandon-batch`, `requeue-orphans`, `rc`, the mending verbs, `close-on-land` |
| [Detection and repair](detection-and-repair.md) | Alert rules read the store metrics and watchers the conditions; the reconciler runs the guard as a fence | `condition`, `incidents`, `stats`, the `ops-*` read models, the reconcile verbs |
| [Messaging and law](messaging-and-law.md) | The broker for retained topics; `mail` carries an ask to the operator and closes it | Topics `bead/<id>/state`, `bead/<id>/sessions`, `incident/<ref>`, `ask/<id>`; the ask records |
| [Cockpit](cockpit.md) | Nothing | `ops-view`, `ops-bead`, `ops-graph`, `ops-transitions`, `ops-refusals`; `reply` and `close-ask` |
| [Intake](intake.md) | Close reasons that name an outcome for externally filed beads | `gh-closeout`, and `lifecycle::provenance::trace` to follow a request through supersedes |
| [Simulator](simulator.md) | Nothing | The same machines move the loop world's in-memory rows; `event_names` describes the graph; `spira_lc::goodput` counts landings |

Two contracts hold across all of them. A caller treats exit 2 as "state unknown" and never as "no": it retries
or stops, but does not act as if the event was refused. And no caller reads the planning store's status to
decide lifecycle; it asks `spira-lc show`, `list` or `state`, which is the rule `lifecycle-guard` enforces.

# groomer

`groomer` holds the graph-hygiene operations: the small, checked edits that keep the bead graph claimable.
A grooming session (the groomer persona) decides that a bead should be split, superseded, closed,
relabelled or released from poison; this program is how it makes that edit, with the rules attached. It
exists so that a model session never edits the graph with free-form store commands. The session reaches it
as `work groom <verb>`, which the broker runs. The crate is also a library: the scheduler's trigger tasks
use `groomer::trigger` to file the periodic persona beads, and a groom pass ends by publishing the supply
section. It writes through the content door and `spira-lc`, and delegates poison bookkeeping to
`spira-claim`.

## Interface

One program, `groomer <verb>`.

| Verb | What it does |
|---|---|
| `split-piece <original-id> [create args…]` | Files one piece of a split as a child, on its own branch, labelled for the persona that builds it. |
| `supersede <id> --with <successor>` | Marks a bead superseded by another and closes it. |
| `close <id> --evidence <text>` | Closes a bead whose premise is gone. Evidence is required. |
| `correct-lane <id> --lane <lane>` | Corrects a bead's lane by setting its `lane=<lane>` state. |
| `depends-on-fix <bug-id> --fix <id> --evidence <text>` | Links a bug to the in-flight fix and orders them. |
| `unpoison <id> --cause <c> --evidence <text>` | Lifts poison when the charge was the harness's fault; credits the attempt. |
| `triage-poison <id> --verdict work-fault\|drop --evidence <text>` | Settles a poison charge the work caused. |
| `deadlocked [--apply]` | Lifts poison from beads whose branch is already landable. |
| `section` | Publishes the supply section at the end of a groom pass. |
| `unwanted …` | Always refused. |
| `__litter` | Reads a bead as JSON on stdin and prints whether it has any content. |

Exit codes: 0 success, 1 usage or a missing argument, 2 refused by policy. `unpoison` and `deadlocked`
return `spira-claim`'s code.

Library: `trigger::file(&LcClient, &Filing)`, `section::publish`, `litter::judge_text`. Config keys:
`SPIRA_GROOM_GATE_LABEL`, `SPIRA_DB`, `SPIRA_RUNTIME_TRIGGER_GROOM_SECS`, `SPIRA_METRICS_ENDPOINT`;
`SPIRA_HOME` locates `lib.sh` for the verbs that need the repository map.

## State it owns

The supply section of the desired-state document (owner `groomer`): how many beads were filed in the last
day, how many of those are landable, the share dropped, and how many READY beads are claimable. Nothing on
disk.

## How it works

**Single-bead edits** (`cmds.rs`). Each verb reads the bead, checks its rule, and makes the write through
the `Bd` port. `split-piece` creates the child under the original, then undoes what a child inherits and
should not keep: the parent's `branch:` label, any `delivers:` claim, and the parent's lane labels. The
piece ends labelled for the persona that will build it, and is refused if the groomer's own lane predicate
would select it. `supersede` and `close` refuse a bead carrying the gate label, because a placeholder gate
has no work of its own and only the dependent it blocks can say it is done; an empty or unreadable gate
label also refuses. A bead whose lifecycle row is already terminal takes no further write.

**Poison triage.** Poison has two exits. `unpoison` is for a charge the harness caused: it runs
`spira-claim unpoison --credit <cause>`, which records the credit, the floor and the release and verifies
them. `triage-poison` is for a charge the work caused: `drop` closes the bead, and `work-fault` lifts the
hold so that the named fix is the next claim, without crediting the attempts.

**Deadlocked.** `deadlocked.rs` does the git half that `spira-claim` will not: for each poisoned candidate
it resolves the repository and landing ref and asks whether `spira/<id>` names the bead and merges cleanly.
It filters to poisoned beads first (the lifecycle row's poison hold, never a label) so git runs over a
handful, then hands the results to `spira-claim deadlocked`, which re-checks and writes. A candidate is
not landable, and is reported with its reason, when its repository is not in the repository map, the
branch does not exist, the repository cannot say what it lands on, no commit on the branch names the bead,
or the branch does not merge cleanly into the landing ref (judged with `merge-tree`, touching no working
tree).

**Unwanted.** Closing a bead as unwanted changes what the backlog says is desired. That is a policy
decision reserved to the operator, so `unwanted` exits 2 unconditionally.

**Triggers.** `trigger::file` files one scheduled persona bead. A persona bead goes through
`bead file --for <persona>` so the filing contract applies, and extra labels are added afterwards; any
other bead is created through the content door and then given its lifecycle row. The error text names the
repair command when the second write fails.

**Supply section.** `section::publish` reads lifecycle rows that entered READY or DROPPED in the last 24
hours and the claimable READY count, computes the reading, and writes the section compared on the
revision it read. The section declares no action. Because rows record only a bead's current state, a bead
that became READY and left within the day is not seen, so the landable figure is a lower bound.

## How it fails

| Trigger | Printed | Exit | Clears with |
|---|---|---|---|
| Missing id | `groomer: <verb>: bead id required` (`original bead id`, `bug id` for those verbs) | 1 | Correct the call. |
| Unknown option, flag without a value | `groomer: <verb>: unknown option: <a>`, `groomer: <flag> requires a value` | 1 | Correct the call. |
| `supersede` without a successor | `groomer: supersede: --with <successor> required` | 1 | Name the successor. |
| `close` without evidence | `groomer: close: --evidence <text> is required`, then two lines pointing at the escalation path | 1 | Supply `--evidence`. |
| `correct-lane` without a lane | `groomer: correct-lane: --lane <lane> required` | 1 | Name the lane. |
| `depends-on-fix` on a missing or closed fix | `depends-on-fix: fix bead <id> does not exist`, or `… is already closed — cannot depend on a closed bead` | 1 | Name an open fix. |
| `triage-poison` with another verdict | `triage-poison: --verdict must be work-fault or drop (got <v>)` | 1 | Use a listed verdict. |
| `triage-poison` on an unpoisoned bead | `triage-poison: <id> holds no poison on its lifecycle row — nothing to triage` | 1 | Nothing to do. |
| `unpoison` without a cause | `groomer: unpoison: --cause <c> is required (e.g. pre-session-death, branch-collision, …)` | 1 | Name the cause. |
| `unpoison` cannot start `spira-claim` | `groomer: unpoison: could not run spira-claim: …` | 1 | Install the release's `bin/`. |
| Bead carries the gate label | `groomer: <id> carries <label>: a placeholder gate blocks a dependent and is never closed or merged by groom` | 2 | Close the dependent instead. |
| Gate label empty | `groomer: SPIRA_GROOM_GATE_LABEL is empty; cannot tell a placeholder gate from other beads` | 2 | Set the key. |
| Split piece would land in the groomer's own lane | `groomer: split-piece: a piece labelled <labels> would be claimed by the groomer, not built`, then `groomer: name the persona that builds it with -l` | 2 | Name the building persona's label. |
| `unwanted` | `groomer: REFUSED — closing a bead as unwanted is a policy decision, not a hygiene operation.` and the mail command to escalate with | 2 | Ask the operator. |
| `lib.sh` not found | `groomer: cannot find lib.sh (set SPIRA_HOME)` | 1 | Set `SPIRA_HOME`. |
| Trigger filed but labels or row not written | `<id> filed but … ; repair: spira-lc create-bead <id> --ready` | error to the task | Run the named repair. |
| Section unreadable, moved under the write, or refused | `groomer: section get <name>: exit <n>: …`, `<name> is unreadable: …`, or `publish <name>: exit <n>: …` | 1 | The next groom pass. |

## How it is tested

Unit tests run every verb against a recording fake of the `Bd` and `Seam` ports, so argument construction
and each refusal are checked with no store. `litter` and the section's status core are pure and
table-tested; `coverage-scope.toml` names the `section.rs` functions whose branches must all be taken.
`trigger` is tested with a scripted transport. `tests/no_fork_edges.rs` fixes which programs the crate may
start. Not covered: `deadlocked` against a real repository.

See also [the group document](../docs/components/dwarves-and-work.md).

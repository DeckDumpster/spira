# Dwarves and work

This group covers the path a piece of work takes from being written down to being handed over for
certification, and the sessions that carry it. A **bead** is a work item. A **dwarf** is one worker
session: a process that claims a bead, runs a model against it, and accounts for the result. A **rune** is
a persona: a key file that says which beads the persona takes and how its session is configured, and a
prompt template. The crates here file beads under a contract, decide which rune should be started and
which bead it should take, run the session with a fenced environment and one client program, give that
session feedback, and supply the specialised personas that tend the graph itself.

## The main flow

1. **Filing.** Someone (the operator's session, a scheduler trigger, intake, or a dwarf through
   `work file-followup`) asks [`bead`](../../bead/README.md) to file a bead. `bead file --for <persona>`
   reads the persona's rune for its lane labels, applies the filing contract (repository, lane admission,
   identity and statute guards, and a build spec where the persona requires one), and then writes in this order: the content row
   in the planning store; a lifecycle row in the control store (`spira-lc create-bead`), which is born
   `OPEN` and cannot be claimed; the bead's `blocks` edges; and `spira-lc promote-filed`, which moves the
   row to `READY`. A row left `OPEN` by a failed edge or promote is promoted later by the scheduler's
   `bead-sweep` task. With `--submitted --tip <sha>` the row is born `SUBMITTED` and is never promoted.
   The other path is `spira-lc create-bead --ready`, which creates the row in `READY` directly; it is used by callers
   whose bead is already filed whole (`queue`, a directly started dwarf, the store's own settler) and as
   the repair when `bead file` could not create the row.

   A request for a builder is filed for Skuld first. Skuld adds a cover sheet to the same item (expected,
   done when, limits, what it waits for, priority) without rewriting the request, and the item then goes to
   the builders. Skuld can instead ask a question or retire it.

2. **Deciding to call.** On each pass the scheduler's call task takes a snapshot of the world and hands it
   to the planner in [`sentinel`](../../sentinel/README.md). The planner refuses the whole pass when the
   world is halted or draining, on release skew, or when the account capacity pause is set. Otherwise it
   lists the runes to start, using ready counts from [`spira-claim`](../../spira-claim/README.md). The task
   starts each as a transient unit named `spira-dwarf-<rune>-<time>` running `dwarf <rune>`; the name
   prefix is how live dwarves are counted per rune. A ready count that could not be read is unknown,
   never zero, and no dwarf is called on it.

3. **Claiming.** [`dwarf`](../../dwarf/README.md) checks its own reasons to decline, then asks
   `spira-claim` for the rune's ready set in claim order and, for each candidate, a stack proposal. It
   sends a Claim event to the lifecycle machine, which is a compare-and-set: one dwarf wins a bead. The
   winner reads the bead's content and runs its post-claim checks.

4. **Preparing.** The dwarf creates or reuses the worktree `<run>/worktree/<bead>` on branch
   `spira/<bead>`, rebases prior work, arms the git hooks, and renders the brief: a system prompt made of
   the statutes in force plus the rune's persona text, and a task that states the bead.

5. **The session.** The dwarf starts the agent with an allow-listed environment. The session's `PATH`
   reaches the stores through exactly one program, [`work`](../../work/README.md), bound to the bead by
   `SPIRA_WORK_BEAD_ID`. What the agent writes is read through an adapter into a
   [saga](../../saga/README.md), the record that everything about the session is read from. Each `work` verb is one request over the `spira-lc` socket; the broker there
   decides whether this persona may run it. Hooks run around every tool call (see below), and for runes
   that ask for it [`habits`](../../habits/README.md) reports findings on the lines just edited.

6. **Handing over.** The session runs `work submit`. `work` runs the repository's checks and its local
   fences and sends the request; the lifecycle machine moves the bead to SUBMITTED. When the session ends,
   the dwarf verifies what happened from facts (the row, the branch, the worktree), runs the fast tier on a
   submitted branch, and either hands the bead to certification or returns it with a digest of the red.

7. **Accounting.** The dwarf's teardown picks one disposition and records whether the attempt is charged.
   `spira-claim` folds those events into attempt counts; when charged attempts reach the threshold the
   bead is poisoned, and the groomer or the operator must lift it with a stated cause.

Around this flow, the tending personas work on the graph rather than on code. The grooming session edits
beads through [`groomer`](../../groomer/README.md). A mender session judges a red round through
[`mender`](../../mender/README.md). A pilgrim session walks a shipped feature, signed in by
[`pilgrim-login`](../../pilgrim-login/README.md), with the walk's state kept by
[`pilgrimage`](../../pilgrimage/README.md).

## Members

| Crate | What it is | Document |
|---|---|---|
| `dwarf` | The runner for one worker session: decline, claim, worktree, brief, session, verdict, teardown. | [README](../../dwarf/README.md) |
| `work` | The one client a dwarf's session uses to read, annotate and submit its bead. | [README](../../work/README.md) |
| `spira-claim` | Ready sets, claim order, stack proposals, attempt counts and poison decisions. | [README](../../spira-claim/README.md) |
| `sentinel` | Library of the call planner and the periodic graph and fleet checks. | [README](../../sentinel/README.md) |
| `bead` | The filing tool and the write guards of the filing contract. | [README](../../bead/README.md) |
| `habits` | In-session feedback on edited lines, run as an agent hook. | [README](../../habits/README.md) |
| `groomer` | Checked graph edits for the grooming persona; trigger filing; the supply section. | [README](../../groomer/README.md) |
| `mender` | Evidence and outcomes for judging one failing suite of a round. | [README](../../mender/README.md) |
| `pilgrimage` | The state machine of a feature walk. | [README](../../pilgrimage/README.md) |
| `pilgrim-login` | Headless sign-in of a pilgrim session to an MCP server. | [README](../../pilgrim-login/README.md) |
| `saga` | The record of one session: its entries, their version and the strict reading of them. | — |
| `saga-contract` | What a session and Spira may say to each other, and the checker that judges a saga against it. | — |
| `saga-claude` | The Claude Code adapter's reader: turns that agent's output into the saga. | — |
| `saga-adapter` | The program a release ships to run a session's agent and print its saga. | — |
| `saga-acp` | Spira's Agent Client Protocol client: permission requests judged by the fences, mail, the saga. | [dwarf](../../dwarf/README.md) |
| `duty` | What an agent owes: the duty rows and their verbs. | — |
| `bias-pure` | Which group of the operator's bias an item falls in, for the claim order. | — |
| `examples` | A registered executor built only from the release packages. | [README](../../examples/linux-executor/README.md) |

## Runes

A rune named `<name>` is two files in `spira/runes/`: `<name>.rune`, shell-style `RUNE_*` assignments, and
`<name>.md`, the prompt template. `dwarf` reads the key file through its bash seam and the template through
`brief.rs`. Every lane label is prefixed with the installation's scope label, and `dwarf` refuses a rune
whose predicate is empty or unscoped. The model is not taken from the rune at launch: it is
`persona.<name>.model` in the config document.

Terms used in the table: a **reactive** rune is started in response to an event and is called outside the
task pool; a **single-flight** rune has at most one live dwarf; an **elastic** rune scales up to the fleet
maximum; **replace** means the rune's text replaces the agent's system prompt instead of being appended.
Only a rune marked **enforced** has a call outside its list that writes or acts refused; every other session skips permissions.

| Rune | Lane label key | Scheduling | Lease | Session | Role, as its key file describes it |
|---|---|---|---|---|---|
| `builder` | `SPIRA_PLAN_LABEL` | task pool, elastic | 90 min | append; static prompt; builds; habits | Claims ready plan beads and implements them. |
| `batcher` | `SPIRA_BATCH_JUDGEMENT_LABEL` | task pool, single-flight | 90 min | append | Settles a round red that needs judgement. |
| `spike` | `SPIRA_SPIKE_LABEL` | task pool | 60 min | append; web tools | Researches one question. |
| `groomer` | `SPIRA_GROOMER_LABEL` | reactive, single-flight | 10 min | replace | Splits, merges, closes and relabels beads. |
| `czar` | `SPIRA_CZAR_LABEL` | reactive, single-flight | 10 min, 480 s cap | replace | Handles queue-state escalations. |
| `ops` | `SPIRA_INCIDENT_LABEL` | reactive | 10 min, 480 s cap | replace; also loads `sop-` memories | Claims incidents; runs the beadless sweep. |
| `mender` | `SPIRA_MENDER_LABEL` | reactive | 10 min, deadline plus 120 s | append | Judges one failing suite of a round pass. |
| `mimir` | `SPIRA_MIMIR_LABEL` | reactive, single-flight | 70 min, 3600 s cap | replace | Reads the failure distribution and cuts work from it. |
| `pilgrim` | `SPIRA_PILGRIM_LABEL` | reactive, single-flight | 70 min, 4200 s cap | replace; walks the real system; follow-ups filed for `builder` | Walks a shipped feature as a customer and files defects. |
| `root-cause` | `SPIRA_ROOT_CAUSE_LABEL` | reactive | 35 min, 3600 s cap | replace; enforced read-only tool list; `spira-lc`, `queue`, `batcher` and `release` on its PATH | Finds one production fault's cause and leaves it as a note. |
| `skuld` | `SPIRA_SKULD_LABEL` | reactive | 45 min | replace; enforced tool list | Fills in a request's cover sheet once; the same item then goes to a builder. |
| `warden` | `SPIRA_WARDEN_LABEL` | reactive, single-flight | 35 min, 1800 s cap | replace | Judges whether landed work is in force. |
| `concierge` | none | not called (`RUNE_CALL=operator`) | none | the operator's own session | Claims nothing. |

One template has no key file and is therefore never started by `dwarf`: `reviewer.md`, compiled into `work` for `work review`.

## Hooks inside a session

`dwarf` registers hooks in the agent's settings JSON; the worktree's git hooks are armed by
`spira/worktree-hooks.sh`. Agent hooks answer with JSON and exit 0, so a broken hook cannot stop a session.

| Hook | When | Effect |
|---|---|---|
| `spira/hooks/dwarf-fence.sh` | before every tool call | Blocks commands that operate the queue, the stores or their credentials from inside a dwarf. |
| `spira/hooks/dwarf-amend-block.sh` | before every tool call | Blocks everything except `work ack` while a live amendment is pending. |
| `spira/hooks/statute-check-hook.sh` | before every tool call; with `--compacted`, after a compaction | Runs the statute check on the proposed action; after a compaction, forgets which statutes the session was shown. |
| `spira/script-running-guard.sh` | before every tool call | Refuses an in-place write to a script that is running. |
| `dwarf search-fence` | before every tool call | Refuses a recursive search of the run directory. |
| `dwarf bash-stdin` | before shell calls | Wraps a heredoc-bearing command in a brace group reading `/dev/null`, so a stray read gets end of file and no builtin is added for the client to refuse. A `dontAsk` session is left alone: its allow list would refuse the wrapped command. |
| `dwarf --bound-run` | around shell calls | The session's shell prefix: ends a command, with every process it started, at its time limit or once it has been still for the silence bound. See dwarf/README.md. |
| `spira/hooks/dwarf-mail-deliver.sh` | after every tool call | Moves new mail for the dwarf into the session as added context. |
| `habits` | after edits; at stop | Reports findings on changed lines (runes with `RUNE_HABITS=1`). |
| `spira/hooks/commit-msg` | git commit | Refuses a message citing a bead id the store does not hold. |
| `spira/hooks/pre-commit` | git commit | Applies the exclusion list, the cheap lint rules and the branch guard. |
| `spira/hooks/reference-transaction` | git ref update | Refuses deleting a bead branch outside the landing path. |

Two hooks in `spira/hooks/` belong to the operator's sessions, not to dwarves. `session.sh` is a
session-start hook that the `release` crate writes into the operator's agent settings at activation; it
prints a summary. `concierge-raw-pr-fence.sh` is registered
by `spira/concierge.sh` for the Concierge session, on shell calls, together with `statute-check-hook.sh`;
it refuses opening a pull request by hand against a repository the harness lands for.

No systemd unit template registers a hook or starts any program of this group: dwarves are transient units
created by the scheduler, and the tree carries no agent settings file of its own.

## Contracts with other groups

**Needs from [lifecycle](lifecycle.md) and [stores](stores.md).** Every state change is an event on the
lifecycle machine reached through `spira-lc`: claim, renew, release, hold, submit, the mending row. Bead
content is read and written only through its content door. The broker inside `spira-lc` holds the
per-persona allow rows that decide which `work` verbs a session may run. This group never opens a database
connection of its own.

**Needs from [configuration and releases](configuration-and-releases.md).** The resolved config document
(persona models, lane labels, the repository map, caps), the release layout (`<release>/bin`,
`<release>/model-bin`, `<release>/spira`), and the build-directory leases.

**Needs from [runtime](runtime.md) and [runtime tasks](runtime-tasks.md).** The scheduler owns the
cadence. Its tasks read the snapshot the planner needs, start `dwarf` units, run the sentinel checks, file
the trigger beads through `groomer::trigger`.

**Offers to [rounds and landing](rounds-and-landing.md) and [gates and tests](gates-and-tests.md).** A
SUBMITTED bead with a branch `spira/<bead>` whose tip passed the repository's checks and the fast tier.
In return, a red round or gate sends the bead back with a cause, which `spira-claim` classifies as charged
or not, and which the next brief shows the dwarf first.

**Offers to [detection and repair](detection-and-repair.md).** The ledger `<run>/dwarf-ledger.log`, the
saga `<run>/<bead>.saga` and the raw log `<run>/<bead>.log`, the identity files and the retained `session/<bead>/…` topics are what the
detectors and reapers read to tell a live dwarf from a dead one. `dwarf stop` and `dwarf direct` are the
verbs they and the operator call.

**Offers to [messaging and law](messaging-and-law.md).** Each dwarf has a mailbox for the length of its
session; questions leave through `work blocked` and `work ask`; statutes arrive in the brief and are
checked by hook and by `work statute-check`.

**Offers to the [cockpit](cockpit.md) and the [simulator](simulator.md).** The capacity pause and the saga
readers are read by the status displays. The simulator runs the same
planner.

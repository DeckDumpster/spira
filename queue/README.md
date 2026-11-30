# queue

`queue` is the merge queue: the one program that decides whether a submitted branch may reach a repository's
landing ref, and that performs the landing. A dwarf finishes a bead on a branch named `spira/<bead-id>`; the
queue gates that branch, records it as certified, groups certified branches into a round (a batch of branches
merged into one tree and tested together), judges the round, and lands it. It exists so that nothing reaches
the landing ref without a verdict on the exact tree that lands. The scheduler's tasks in
[`spira-runtime`](../spira-runtime/README.md), [`batcher-cut`](../batcher-cut/README.md),
[`landing-pass`](../landing-pass/README.md) and the operator call it; it calls git, the gate
([`gate`](../gate/README.md)), [`round-vm`](../round-vm/README.md), [`forge`](../forge/README.md),
[`hel`](../hel/README.md), [`rebase-stale`](../rebase-stale/README.md), the release tools and `spira-lc`, the
door onto the lifecycle store. The group document is
[rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The crate builds two programs. `queue` carries every verb. `queue-helpers` carries three plumbing verbs
(`certified-list`, `sort-rows`, `git-push`) that shell shims call; they live in a separate program so a test
that puts a stub named `queue` on `PATH` cannot swallow them.

Every verb's behaviour depends on the repository's land mode, the word in the repository registry that says
how work reaches the landing ref. `LandMode::parse` in `src/model.rs` reads it:

| Word | Variant | Meaning to the queue |
|---|---|---|
| empty, `push` | `Push` | `submit` rebases the branch and pushes it onto the landing ref itself |
| `pr` | `Pr` | `submit` gates and certifies; a pull request per branch lands it |
| `hold` | `Hold` | `submit` gates and certifies; nothing lands until an operator acts |
| `queue`, `queue.forge` | `Queue` | rounds are batch pull requests judged by the forge's CI |
| `queue.local` | `QueueLocal` | rounds are judged on this machine and fast-forward the local landing ref |

Any other word parses to nothing and the verb refuses. `config_word` writes `Queue` back as `queue.forge`.
`queue` and `queue.forge` are one mode under two spellings; the registry reader in `spira-config`
(`Registry::land`) answers `queue` for both.

Verbs for submitting and for single beads:

| Verb | What it does |
|---|---|
| `submit <branch> [<repo>]` | lint, gate and certify one branch; in `push` mode also land it |
| `eject <id> [--reason T] [--suites csv] [--red] [--harness-fault] [--dry-run]` | take a bead out of the open round |
| `resubmit <id> --tip SHA --by concierge --reason T` | put a returned bead's new tip back in the pool |
| `rework <id>`, `absolve <id>` | send a certified bead back to its dwarf; clear a red mark |
| `regate --bead <id>` | gate a certified tip again |
| `claim --reason T [--force]`, `release` | take and give back the operator's claim on the queue |
| `hand-land <id> --tip SHA --by WHO --reason T --evidence F --evidence-tip SHA --round wait\|subvert` | land one bead by hand with recorded evidence |
| `forced-suites [--clear]` | suites every later round must run |
| `protect`, `check-config`, `stats`, `backfill-carriers [--apply]` | branch protection, config check, counters, a repair |

Verbs for the queue as a whole:

| Verb | What it does |
|---|---|
| `step <repo>` or `step --all` | one pass: judge what is open, then publish for a `queue.local` repository |
| `verdict <repo>` | judge the open forge batch from its pull request and CI |
| `flush` | the operator's request for a cut now |
| `batch open`, `batch sweep`, `batch show` | open, tidy and print a forge batch |
| `land-local --head SHA --members ids` | fast-forward the local landing ref to a certified head |
| `publish`, `publish-settle` | open and settle the pull request that carries local landings to the forge |
| `to-forge`, `to-local`, `mode-switch <repo> <mode>` | move a repository between the two queued modes |
| `rollback-local` | move the local landing ref back to the published one |
| `rebase-waiting` | rebase certified beads left behind by a landing |
| `settle-landed` | mark beads whose tips are already on the landing ref |

The `round` verbs drive one round. Each takes the batch id.

| Verb | What it does |
|---|---|
| `round open --by WHO --members id:tip,... [--name N] [--worktree DIR]` | open a round on a merged tree |
| `round certify <batch> --by WHO [--attest HEAD --ran N] [--rehead HEAD] [--place host]` | run one pass and judge it |
| `round eject <batch> <id> --by WHO --reason T [--suites csv] [--red] [--harness-fault] [--no-rebuild] [--with ids]` | remove a member |
| `round land <batch> --by WHO` | land a green round |
| `round abandon <batch> --by WHO --reason T [--cause word]` | end a round without landing |
| `round pass-start`, `suites-started`, `failed --suite S`, `pass-verdict --verdict green\|red\|incomplete` | record a pass's boundaries |
| `round mended`, `return`, `environment`, `flaky`, `unsure`, `triage-ended`, `await-ask <batch> <failure>` | record what a mender concluded about one failure |
| `round stage`, `stage-test`, `promote`, `discard` | prepare the next round behind the running one |
| `round stop --by --reason --until`, `round start`, `round status`, `round sweep-locks` | hold, resume, print, tidy |

Exit codes:

| Code | Meaning |
|---|---|
| 0 | done |
| 1 | refused or failed; the reason is on stderr |
| 2 | usage |
| 4 | `round certify` could not judge the pass (a harness fault, not a red) |
| 75 | the round's machine was lost under the pass; run the pass again |
| 77 | the machine came up and the round script produced no output |
| 79 | a pass is already running on this batch |

Configuration comes from `spira-config`. The keys that shape behaviour are `SPIRA_QUEUE_DIR`,
`SPIRA_QUEUE_ROUNDS_MAX` (rounds open at once), `SPIRA_QUEUE_TEXT_ONLY`, `SPIRA_ROUND_CERTIFY_WALL_SECS`,
`SPIRA_ROUND_LEASE_TTL_SECS`, `SPIRA_QUEUE_LOCK_WAIT`, `SPIRA_QUEUE_LOCK_STARVE_MAX`, `SPIRA_QUEUE_CI_MAXSEC`,
`SPIRA_QUEUE_CI_IDLE_SEC`, `SPIRA_QUEUE_INFRA_RETRIES`, `SPIRA_QUEUE_CAPACITY_BACKOFF_MIN` and `_MAX`,
`SPIRA_GATE_TIMEOUT`, `SPIRA_GATE_LOCK_WAIT`, `SPIRA_PREFLIGHT_WALL_SECS`, `SPIRA_PUBLISH_RED_PRIORITY`,
`SPIRA_PUBLISH_RED_ESCALATE_AFTER`, `SPIRA_PUBLISH_SETTLE_DEFER_MAX`, `SPIRA_PUBLISH_NO_RUN_SECS`,
`SPIRA_FORGE`, `SPIRA_REPO_MAP`, `SPIRA_BATCHER_ENABLE`, and the git identity `SPIRA_GIT_NAME` and
`SPIRA_GIT_EMAIL`. The environment variable `SPIRA_QUEUE_ACTOR` names the caller in records.

The queue publishes one retained topic per round, `round/<repo>/<batch>`, carrying the round's latest event.

## State it owns

The round itself is a record in the control store at `batches/<repo>/<id>`, written only through `spira-lc`.
The lifecycle machine owns the record's state; the queue owns a `round` map inside it (head, base, parent
round, members, worktree, actor, time opened) and, for a forge batch, a `forge.phase` of `opening`, `open`
or `armed`.

| Path | What it is |
|---|---|
| `locks/round/<repo>/<batch>` in the control store | the lease of whoever is driving the round |
| `<queue_dir>/<repo>/lock` | a file lock every writer for the repository takes |
| `<queue_dir>/<repo>/open`, `publish`, `round`, `round.<batch>`, `round-seq` | `key=value` files for the open forge batch, the publish pull request and round sequence numbers |
| `<run>/landing.log` | one line per event (`QUEUE CAUGHT`, `GATE_COST`, `ROUND-<KIND>`), rotated to `.N` |
| `<run>/rounds/<batch>.results/` | what the last pass left: one `<suite>.result` per suite and step, phase records, the deny-list snapshot |
| `<run>/rounds/<batch>.result` | how the round ended: `<UTC time> <cause> <detail>` |
| `<run>/rounds/<batch>.event` | the last event published on the round's topic |

The queue also writes the certificate for a green round through the `gate` crate: a record keyed by
repository and tree that says this exact tree passed.

## How it works

### Submitting

`submit` resolves the repository and its land mode. In the queued modes it accepts only a `spira/` branch. It
runs the lint check first, so a tip that fails lint is refused with file and line before any gate time is
spent. A `queue.local` tip that changes only text files named by `SPIRA_QUEUE_TEXT_ONLY`, and that
fast-forwards the landing ref, lands on the lint alone. Every other tip runs the gate. A green gate in the
`queue`, `queue.local`, `pr` and `hold` modes records the tip as certified in the control store and stops
there. In `push` mode the queue rebases the branch onto the landing ref, pushes it there, records the
delivery and closes the bead.

### A round

A round is opened on a worktree that already holds its members merged, in order, onto the landing ref.
`round open` checks each member and prints one `refused=<id> kind=<kind> why=<text>` line for each it will
not take. The kinds name the reason: the bead has no row, is in the wrong state, is held, sits at a tip that
was ejected red, is blocked by another bead, moved its tip since it was certified, is already in another
round, or lacks the test image its tip needs. Members of two open rounds are always disjoint. A round may be
stacked: its base is either the landing ref or the head of a round still being certified. The count of open
rounds is bounded by `SPIRA_QUEUE_ROUNDS_MAX`. On success the verb prints `batch=`, `head=`, `members=` and
`base=`.

The record then moves through the lifecycle's batch machine. The queue never writes a state; it sends an
event and the machine accepts or refuses it.

| State | Meaning |
|---|---|
| `STAGED` | prepared behind a running round; not yet a round |
| `OPEN` | open, no pass running |
| `CI_RUNNING` | a pass is running, in phase `build` and then `suites` |
| `GREEN` | the last pass was green on the current head |
| `LANDING`, `DEPLOYING` | the landing ref is moving; the release is being activated |
| `ATTRIBUTING` | the last pass was red or had no verdict; the cause is being found |
| `REBUILDING` | the base moved under a green round; the tree is being rebuilt |
| `LANDED`, `SETTLED`, `ABANDONED`, `DISCARDED` | ended |

`round certify` runs one pass. It checks the caller holds the round's lease, takes the per-batch certify
lock, snapshots the deny list (tests excused from this pass) and runs `round-vm run` on the round's tree
under the wall clock `SPIRA_ROUND_CERTIFY_WALL_SECS`. A repository that is not the harness is judged by its
own CI entry point in its own image instead of the harness corpus. When the run returns, certify reads the
results directory. The first word of each `<suite>.result` decides:

| Word | Counts as |
|---|---|
| `ok`, `skip`, `disabled`, `skip-req`, `quarantined-red` | passing |
| `red`, `timeout`, `unreached`, `deferred`, `fault` | blocking |

The steps that precede the suites (`workspace-build`, `spira-lint`, each `fence-<name>`, the unit and
integration test phases) leave results of the same shape. A pass ends with one of three verdicts:

| Verdict | When | Effect on the round |
|---|---|---|
| `green` | every result passes | `GREEN`; the certificate for the head's tree is written first |
| `red` | at least one result is blocking and the run itself was sound | `ATTRIBUTING` |
| `incomplete` | the run produced no usable verdict (machine lost, wall clock, no output) | `ATTRIBUTING`, with no member blamed |

A pass with no verdict is retried within limits: a lost machine reruns the pass, no output reruns it once
and pages on the second, an over-cap pass is certified once more and then reported as a capacity fault with
the round left open. A member aboard several consecutive faulted passes is ejected. If the landing ref moved
during the pass, the tree is rebuilt once and judged again.

### Ejecting and attributing

A red round is not sent back whole. The caller, normally `batcher-cut`, finds which member owns each red and
calls `round eject` for it with the suites that implicate it. `--red` marks the bead's tip as red so no
later round takes that same tip; `--harness-fault` says the member is not to blame. The eject rebuilds the
round's tree without the member unless `--no-rebuild` is given. The mender verbs record what a mender, a
dwarf assigned to one failure, concluded: mended, returned to a member, an environment fault, a flaky test,
or unsure.

### Landing

`round land` requires a certificate for exactly the head's tree. If the landing ref moved since the pass, it
merges again and the round must be certified again. Otherwise it fast-forwards the local landing ref to the
head. For the harness repository it then builds a release from the binaries the round itself built
(`release build --bin-dir`), verifies it and activates it; the tested artifacts are the deployed ones. It
records each member as delivered, mails the landing, starts `rebase-waiting` in the background and has `hel`
remove the landed branches.

For a `queue.forge` repository the landing is the merge of the batch pull request. `verdict` reconciles the
record with the forge: a merged pull request lands the batch, a closed one abandons it, pending CI waits, a
capacity or provisioning fault backs off and reruns within `SPIRA_QUEUE_INFRA_RETRIES`, and a red goes to
attribution.

### Publishing local landings

A `queue.local` repository's landing ref runs ahead of the forge. `publish` opens a pull request from a
`spira/publish/*` branch that carries the local landings; `publish-settle` follows it to merged. A red
publish files one fix-forward bead rather than rolling anything back. `rollback-local` exists for the case
where the local ref must return to the published one.

### Invariants

- Every write for a repository happens under `<queue_dir>/<repo>/lock`.
- A tree lands only with a certificate for that tree.
- The mode switches refuse while any bead is in delivery.
- `hand-land` requires evidence for the exact tip and says whether it waits for the open round or voids it.

## How it fails

Messages are prefixed `queue.sh <verb>:`; the prefix is the program's message style, not a script.

| What you see | Cause | What clears it |
|---|---|---|
| exit 1, `refused=<id> kind=...` | a member cannot join the round | fix the named cause, or open without it |
| exit 1 naming the lock holder | the repository lock stayed taken past `SPIRA_QUEUE_LOCK_WAIT` | wait, or find the holder |
| exit 79 | a pass is already running on the batch | wait for it; `round status` shows it |
| exit 4 | the pass had a build or infrastructure fault | read `<run>/rounds/<batch>.results/`; certify again |
| exit 75 or 77 | the round's machine died or said nothing | certify again; a second 77 pages |
| `round land` refused, no certificate | the head's tree was never judged green | certify the head |
| a lifecycle refusal (`StaleVersion`, `IllegalTransition`, `Terminal`) | the record moved under the caller | read `round status` and act on the state it shows |
| a key named as unresolved | a config key has no value | set it; the verb refuses rather than guess |
| `spira-lc` unreachable | the lifecycle store is down | the verb exits non-zero naming the write it could not make |

A late boundary event for a pass already judged is treated as done, not as an error.

## How it is tested

`src/tests.rs` and the files under `src/tests/` are contract tests: each drives a verb through `Ports`, a
set of traits for git, the lifecycle store, scripts, the forge, config and the clock, with a recording fake
for each. They assert on the calls made and the lines printed. `coverage-scope.toml` names the functions the
coverage report holds to account. `src/testutil.rs` provides scratch directories. The real git and real
forge are not exercised here; those paths are covered by the integration and round tiers described in
[gates and tests](../docs/components/gates-and-tests.md).

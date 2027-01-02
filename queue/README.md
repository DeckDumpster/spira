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
| `eject <id> [--reason T] [--suites csv] [--red] [--harness-fault] [--conflict] [--dry-run]` | take a bead out of the open round |
| `resubmit <id> --tip SHA --by concierge --reason T` | put a returned bead's new tip back in the pool |
| `rework <id>`, `absolve <id>` | send a certified bead back to its dwarf; clear a red mark |
| `regate --bead <id> --by batcher\|concierge\|operator --reason T` | clear the branch's gate back-off, so the next landing pass gates it again |
| `claim --reason T [--force]`, `release` | mark the open forge batch as owned by `concierge` for a hand edit, and restore its previous owner |
| `hand-land <id> --tip SHA --by WHO --reason T --evidence F --evidence-tip SHA --round wait\|subvert [--evidence-full-suite] [--worktree DIR] [--dry-run]` | land one bead by hand with recorded evidence |
| `revert <id> --by batcher\|concierge\|operator --reason T --round wait\|subvert [--tip SHA] [--dry-run]` | undo a LANDED item's landing (revert commit landed and its release activated, reusing the release whose tree it restores) and send the item to REWORK on a branch that re-applies its change |
| `forced-suites [--clear]` | suites every later round must run |
| `protect` | set branch protection, requiring the `gate` check, on a `queue.forge` repository's base branch and leave the receipt `<run>/queue-protected-<repo>` |
| `check-config`, `stats`, `backfill-carriers [--apply]` | config check, counters, a repair |

`stats` reads the counts the acts keep in the control store's `queue-stats/totals` record (a failed `submit` gate, a passing one's gate seconds, an opened batch's members, local verdict and gate seconds), never `landing.log`, and counts only what was recorded since the record began. It prints five lines: `caught`, `escaped`, `batches` with its member
count, `local_red_rate` and `cost` (average gate seconds per branch).

An option is accepted as `--k v` or `--k=v`. Free text and member lists may be given as `--reason-file F`
and `--members-file F`, where `-` means stdin; these are the forms that keep a payload out of the argument
list.

Verbs for the queue as a whole:

| Verb | What it does |
|---|---|
| `step <repo>` or `step --all` | one pass: judge what is open, then publish for a `queue.local` repository |
| `verdict <repo>` | judge the open forge batch from its pull request and CI |
| `flush` | the operator's request for a cut now, for a `queue.forge` repository; prints that the operator cuts rounds and does nothing when `SPIRA_BATCHER_ENABLE=0` |
| `batch open` (alias `open-batch`), `batch sweep`, `batch show` | open, tidy and print a forge batch |
| `abandon --reason T [--dry-run]` | close the open forge batch without landing it and return its members to the pool |
| `land-local --head SHA --members id:tip,... [--worktree DIR]` | fast-forward the local landing ref to a certified head |
| `publish`, `publish-settle` | open and settle the pull request that carries local landings to the forge |
| `to-forge`, `to-local`, `mode-switch <repo> <mode>` | move a repository between the two queued modes |
| `rollback-local` | move the local landing ref back to the head the previous round landed, and re-activate that round's release |
| `activate-landed` | activate the landing ref's release when the one in force is behind it; a landing's activation and the deploy-fault retry end with it |
| `rebase-waiting` | rebase certified beads left behind by a landing |
| `settle-landed` | mark beads whose tips are already on the landing ref |

The `round` verbs drive one round. Each takes the batch id.

| Verb | What it does |
|---|---|
| `round open --by WHO --members id:tip,... [--name N] [--worktree DIR] [--carried DEP --evidence T]...` | open a round on a merged tree |
| `round certify <batch> --by WHO [--attest HEAD --ran N] [--rehead HEAD] [--place host]` | run one pass and judge it |
| `round eject <batch> <id> --by WHO --reason T [--suites csv] [--red] [--harness-fault] [--no-rebuild] [--with ids]` | remove a member |
| `round land <batch> --by WHO` | land a green round |
| `round abandon <batch> --by WHO --reason T [--cause word]` | end a round without landing |
| `round pass-start`, `suites-started`, `failed --suite S`, `pass-verdict --verdict green\|red\|incomplete` | record a pass's boundaries |
| `round mended`, `return`, `environment`, `flaky`, `unsure`, `unreached`, `triage-ended <batch> <failure>` | record what a mender concluded about one failure |
| `round stage`, `stage-test`, `promote`, `discard` | prepare the next round behind the running one |
| `round stop --by --reason --until`, `round start`, `round status`, `round sweep-locks` | hold, resume, print, tidy |

A `certify-<batch>.lock` that no process holds is removed once its batch has ended or the
lifecycle has no record of it, by every `round` verb that takes the queue lock (queue.local repos)
and by `round sweep-locks`.

Exit codes:

| Code | Meaning |
|---|---|
| 0 | done |
| 1 | refused or failed; the reason is on stderr |
| 2 | usage: a missing required argument or an unknown option |
| 3 | `land-local`: the landing is recorded but its release was not activated; or it refused because a round is open, with nothing changed |
| 4 | `round certify` could not judge the pass (a harness fault, not a red) |
| 6 | another queue operation held the repository's lock past the wait; try again |
| 7 | `round land`: the round is stacked on a round that has not landed; it waits |
| 8 | `round land`: the round's base cannot become the landing ref; cut it again |
| 75 | the round's machine was lost under the pass; run the pass again |
| 77 | the machine came up and the round script produced no output |
| 79 | a pass is already running on this batch |
| 81 | `round certify`: a mender of the last pass's red is still working on the same member tips; no pass was started |

Configuration comes from `spira-config`. The keys that shape behaviour are `SPIRA_QUEUE_DIR`,
`SPIRA_QUEUE_ROUNDS_MAX` (rounds open at once), `SPIRA_QUEUE_TEXT_ONLY`, `SPIRA_ROUND_CERTIFY_WALL_SECS`,
`SPIRA_ROUND_LEASE_TTL_SECS`, `SPIRA_QUEUE_LOCK_WAIT`, `SPIRA_QUEUE_LOCK_STARVE_MAX`, `SPIRA_QUEUE_CI_MAXSEC`,
`SPIRA_QUEUE_CI_IDLE_SEC`, `SPIRA_QUEUE_INFRA_RETRIES`, `SPIRA_QUEUE_CAPACITY_BACKOFF_MIN` and `_MAX`,
`SPIRA_GATE_TIMEOUT`, `SPIRA_GATE_LOCK_WAIT`, `SPIRA_PREFLIGHT_WALL_SECS`, `SPIRA_PUBLISH_RED_PRIORITY`,
`SPIRA_PUBLISH_RED_ESCALATE_AFTER`, `SPIRA_PUBLISH_SETTLE_DEFER_MAX`, `SPIRA_PUBLISH_NO_RUN_SECS`,
`SPIRA_FORGE`, `SPIRA_REPO_MAP`, `SPIRA_BATCHER_ENABLE`, and the git identity `SPIRA_GIT_NAME` and
`SPIRA_GIT_EMAIL`.

`submit` is the exception to the table: when the gate fails it returns the gate's own exit code, so 75 (no
verdict) and 76 (the base itself fails) reach the caller. A refusal with exit 1 has changed nothing unless
its message says otherwise.

Environment variables read directly:

| Variable | Effect |
|---|---|
| `SPIRA_QUEUE_ACTOR` | names the caller in records |
| `SPIRA_QUEUE_LOCK_HELD=1` | `land-local`, `publish` and `rollback-local` skip taking the queue lock because the caller holds it |
| `SPIRA_QUEUE_OWNER_OVERRIDE=1` | lets an actor other than `concierge` act on a batch `concierge` has claimed |
| `SPIRA_LAND_UNGATED`, `SPIRA_LAND_UNGATED_BY`, `SPIRA_LAND_UNGATED_EVIDENCE` | the break-glass landing described under "Landing" |
| `SPIRA_VERDICTS` | where tree certificates are kept; `<run>/verdicts` by default |

The queue publishes one retained topic per round, `round/<repo>/<batch>`, carrying the round's latest event.

## State it owns

The round itself is a record in the control store at `batches/<repo>/<id>`, written only through `spira-lc`.
The lifecycle machine owns the record's state; the queue owns a `round` map inside it (head, base, parent
round, members, worktree, actor, time opened) and, for a forge batch, a `forge.phase` of `opening`, `open`
or `armed`. A batch whose base branch requires no status check is never armed: `batch open` prints the
forge's `unprotected:` line, succeeds and leaves it `open`, and the verdict lands it by fast-forward once its
own CI run on the sealed head is green.

| Path | What it is |
|---|---|
| `locks/round/<repo>/<batch>` in the control store | the lease of whoever is driving the round |
| `<queue_dir>/<repo>/lock` | a file lock every writer for the repository takes |
| `<queue_dir>/<repo>/step.lock` | a file lock that admits one `step` per repository; it is not the queue lock, which the verdict takes itself inside the step |
| `<queue_dir>/<repo>/open`, `publish`, `round`, `round.<batch>`, `round-seq` | `key=value` files for the open forge batch, the publish pull request and round sequence numbers |
| `<queue_dir>/<repo>/closed-pr<n>-<stamp>` | an abandoned forge batch's record, kept with the reason and actor appended |
| `<queue_dir>/<repo>/published/<remote>-<branch>-<from>-<to>` | the record of a direct publication settled: `repo=`, `remote=`, `branch=`, `from=`, `to=`; whether a publication is settled is read from it and from the remote, never from `landing.log` |
| `<queue_dir>/<repo>/publish-red` | `head=`, `fix_forward=` and `suites=` for the head whose publish went red, so the same head is not published again unchanged |
| `<queue_dir>/<repo>/lock-skips`, `capacity-backoff`, `publish-fault-retries`, `deploy-fault` | counters and markers: verdict passes skipped for a busy lock, the wait after a capacity fault, reruns of a faulted publish run, a landing whose release was not activated |
| `<queue_dir>/<repo>/cut-hold` | placed by `hand-land` while it runs; the batcher's cut honours it |
| `refs/archive/rounds/<n>` in the repository | the head round `n` landed, written by `land-local`; `rollback-local` reads round `n-1` |
| `refs/archive/<branch>` in the repository | the local landing branch as it stood when `to-forge` deleted it |
| `<run>/queue-protected-<repo>` | the receipt of `protect`: the base branch name |
| the repository variable `SPIRA_TEST_DENY_LIST` on the forge | the deny-list snapshot a repository's CI reads, written before a batch or publish head is pushed |
| `<run>/landing.log` | one line per event, rotated to `.N`: `QUEUE CAUGHT`, `GATE_COST`, `ROUND-<KIND>`, `LANDED`, `UNGATED`, `HAND-LAND`, `ABANDON`, `REGATE`, `REBASE-WAITING`, and the `PUBLISH` family (`PUBLISH`, `PUBLISH_PUSH`, `PUBLISH_GREEN`, `PUBLISH_RED`, `PUBLISH_WAIT`, `PUBLISH_OVERRIDE`) |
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
fast-forwards the landing ref, lands on the lint alone. A `queue.forge` tip that changes only such files is
certified by its lint, with no gate, and lands in a batch PR. Every other tip runs the gate. A green gate in the
`queue`, `queue.local`, `pr` and `hold` modes records the tip as certified in the control store and stops
there. In `push` mode the queue rebases the branch onto the landing ref, pushes it there, records the
delivery and closes the bead.

A forge batch opens without the local pre-flight gate when a member certifies nothing, or when every member
is text certified by its lint; the PR body names them, and the PR's CI is their check.

### A round

A round is opened on a worktree that already holds its members merged, in order, onto the landing ref.
`round open` checks each member and prints one `refused=<id> kind=<kind> why=<text>` line for each it will
not take. The kinds name the reason: the bead has no row, is in the wrong state, is held, sits at a tip that
was ejected red, is blocked by another bead, moved its tip since it was certified, is already in another
round, needs a test image nothing holds (asked of the round's assembled head, so of its members together; the
line then also carries `image=<tag> rev=<head> of=<ids>`), or is `SUBMITTED` and changes a path its gate owns (kind
`gate-unjudged`; the exit is its gate passing at that tip, which the landing pass queues). `round stage` prints the same
line for that kind. A path is owned when it is registered with `spira-config repo own` or named by an `own` line of the
landing ref's `gate.steps`; a `CERTIFIED` member is admitted as before, and when what is owned or the diff cannot be
read the `SUBMITTED` member is not admitted. Members of two open rounds are always disjoint. A round may be
stacked: its base is either the landing ref or the head of a round still being certified. The count of open
rounds is bounded by `SPIRA_QUEUE_ROUNDS_MAX`. `round open` opens nothing while nothing could drive the round:
the world stopped outside cutover mode, the repository's rounds stopped, or its cuts held. On success the verb prints `batch=`, `head=`, `members=` and
`base=`.

The record then moves through the lifecycle's batch machine. The queue never writes a state; it sends an
event and the machine accepts or refuses it.

| State | Meaning |
|---|---|
| `STAGED` | prepared behind a running round; not yet a round |
| `OPEN` | open, no pass running |
| `CI_RUNNING` | a pass is running, in phase `build` and then `suites` |
| `GREEN` | the last pass was green on the current head |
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
once, an over-cap pass is certified once more and then reported as a capacity fault with the round left
open. A member aboard several consecutive passes that ran tests and still faulted is ejected. A pass in which
no test ran ejects only a member the failure itself names: a step input it changes, a setting it adds, the
image or `ci_entry` it changes, or a file of its own that does not compile. The same machine fault twice in a
row, in any rounds, stops the repository's rounds and tells the operator once; `queue round start` lifts the
stop. If the landing ref moved during the pass, the tree is rebuilt once and judged again.

### A round of a repository with a check policy

A `queue.local` repository with a check policy (`spira-config repo policy`) is certified by its operator's
**round checks**, never by the tree. `round certify` runs each registered round check once on the round's
head, on a round VM (`round-vm run --policy-run`), whatever `.spira/testenv.toml` the tree declares or omits.
Each check leaves its own result and output (`check.<name>.result`, `check.<name>.out`); a red names the
registered check, and `round eject --suites` accepts that name. The ejected member's next gate runs the gate
checks only: a round check is never forced into a gate. A fixture that is missing or of another digest, or a
policy that cannot be read, is a pass with no verdict that names the cause: no check starts and no member is
counted or ejected. So is a refusal where the checks run (`fixtures.refused`, or `isolation.refused` from a
policy's offline profile; see `round-vm`'s README). Over-cap, lost-VM and deny-list handling are those of a `ci_entry` round.

A green pass records in the tree certificate the round identity (`policy=`), each fixture's name and digest
(`fixture=`), the checks that ran (`suites=`, `name@digest` each), and the head and tree. The identity is the
one read when the pass started. Every place that accepts round evidence requires a recorded pass of all the
registered round checks for that exact tree under the identity in force: `round land`, `land-local`,
`hand-land`, `round certify --attest` (`--ran N` alone is refused, naming `round certify <batch>`),
`round certify` on a round that is already green, and `round stage-test` / `promote` (a staged pass runs the
round checks and is attested only if its identity is still in force; otherwise the promoted round gets a
pass of its own). A new commit with the same tree keeps its evidence. A green round whose identity is no
longer in force is refused at landing, naming what changed; `round certify` then runs the current round
checks on it (the lifecycle accepts `PassStarted` from `GREEN`), and the batcher does this without a person.
`SPIRA_LAND_UNGATED` still lands and is recorded as ungated; a change wholly on the text-only list still
lands on its lint. A repository with no policy is unchanged.

### Ejecting and attributing

A red round is not sent back whole. The caller, normally `batcher-cut`, finds which member owns each red and
calls `round eject` for it with the suites that implicate it. `--red` marks the bead's tip as red so no
later round takes that same tip; `--harness-fault` says the member is not to blame. The recorded cause is
explicit and never inferred from the reason text: `eject-red` when `--red` is given or `--suites` names any
suite, `eject` otherwise, and `--harness-fault` makes it `eject` whatever else is given.
Where a mender's row returned the member, its note also lists the mender's commits past the ejected tip.

`--conflict` is the reconciler's withdrawal of a certified bead that no batch or round holds and whose tip
does not merge onto the landing ref. It first records a send-back at that tip naming the landing-ref commit
and the conflicting paths, then records the uncharged cause `batch-conflict`. A row that is not `CERTIFIED`,
a tip that merges, or a send-back that cannot be recorded changes nothing. It refuses `--red`, `--suites` and
`--harness-fault`.

The top-level `eject` acts on the open forge batch: it returns the member to rework, requeues the
survivors, closes the batch pull request and mails. Given a bead that is in no batch but is `SUBMITTED` or
`CERTIFIED`, it withdraws that bead from the pool. Given a member of an open local round, it refuses and
prints the `round eject` command to use. Any other bead is refused with the batch's members named.
`--dry-run` prints the plan and checks only that the bead resolves. `abandon` requires a reason, cancels
the batch branch's runs, closes the pull request with a comment, requeues every member not already returned
to rework, and keeps the record as `closed-pr<n>-<stamp>`. The eject rebuilds the
round's tree without the member unless `--no-rebuild` is given. The mender verbs record what a mender, a
dwarf assigned to one failure, concluded: mended, returned to a member, an environment fault, a flaky test,
or unsure.

### Landing

`round land` requires a certificate for exactly the head's tree. If the landing ref moved since the pass, it
merges again and the round must be certified again. Otherwise it fast-forwards the local landing ref to the
head. For the harness repository it then builds a release from the binaries the round itself built
(`release build --bin-dir`), verifies it and activates it; the tested artifacts are the deployed ones. It
records each member as delivered, mails the landing, starts `rebase-waiting` in the background and has `hel`
remove the landed branches. A landing of the harness repository also starts `gate prebuild` in a unit of its
own (its output is `<run>/gate-prebuild.log`), so the gates that follow start from a build of what landed:
the host round's own build when it kept one, else one the prebuild compiles after logging why.

With `spira.home_repo_ships_release` `false` (the Home repository's runtime is managed apart) a landing of the Home repository builds, verifies and activates no release: it needs no `--worktree` binaries, `releases/current` is left as it was, and a text-only tip lands by lint as in any other repository. Its boundary sync is skipped when the landed tree has no `spira/boundary.sh`; a tree that has one runs it, and a non-zero exit is reported. `queue rollback-local` then moves the ref back and needs no release of that head. The key is read only where a Home repository is landed; a missing key refuses the landing, naming it.

`land-local` is the step underneath, and the only writer of a local landing ref. It checks, in order, with
every refusal leaving nothing changed:

1. The repository is `queue.local` and its landing ref is a local branch, not a remote-tracking one.
2. No round is open. With one open it exits 3 and names `hand-land`, because moving the ref under a round
   voids it.
3. The landing ref is an ancestor of the head. A forge branch that has moved away from the landing ref
   raises an alarm here, read from the cached remote-tracking ref, and never refuses.
4. A certificate exists for the head's tree. A certificate is matched by repository and tree alone and
   carries no expiry, since a tree is immutable. Only a round's green or a lint-only certificate counts. A
   gate pass does not certify a landing: the gate runs a budgeted selection, not the full corpus. A
   certificate for another tree, such as a member's own tree before it was merged, counts for nothing. Where the
   repository's check policy sets `text_lands_by_lint = false`, a lint-only certificate counts for nothing
   either, here or at publication, and `submit` and `round open` never land a text-only tip by lint.
5. With `--worktree`, the worktree's `HEAD` has the head's tree and its `target/release` holds at least one
   executable.
6. For the harness repository while a release is in force (`<releases>/current` exists), the release can be
   made. Its binaries are the round worktree's, or, for a head whose diff from the release in force is
   text only, the `bin/` of that release. The release is built and verified before the ref moves, so a
   release that cannot verify never lands. The `release` program used is the one in the round's own
   binaries, so a change to how releases are built can deploy itself; a binaries directory without one is
   a refusal. With no release in force the release step is skipped with a line saying so, and any other
   repository has no release step at all.

It then moves the ref with a compare-and-swap against the base it read, adds one to `round-seq`, writes
`refs/archive/rounds/<n>`, and for each member records the landing, closes its forge issue and closes the
bead. Only after the landing is recorded does it drop the queue lock and activate the release. Activation
may retire config keys the running release's tools need, so nothing that needs config follows it. A failed
activation reverts nothing: the ref is the record of what landed, `current` stays where it was, the mail
says so and the exit is 3.

One activation runs at a time. A landing that finds another running waits for it, and skips its own only
when the landing ref has moved: forward, so a newer release carries it, or back, by `rollback-local`.
When an activation ends and the release in force is behind the landing ref, `activate-landed` activates
the tip's release, unless that release's activation has already failed.

The certificate check has one way round it. `SPIRA_LAND_UNGATED=<reason>` lands a tree with no certificate
when `SPIRA_LAND_UNGATED_BY` is `concierge` or `operator` and `SPIRA_LAND_UNGATED_EVIDENCE` is a commit in
the head's own history. A missing or failing part refuses. The override is recorded on stderr, in a
`QUEUE UNGATED` line in `landing.log`, on each member's record and in the landing mail.

`rollback-local` undoes the last local landing. It needs `round-seq` of at least 2, the archived head of
the previous round, a release in force and the previous round's release still present. It verifies and
activates that release as it stands, never rebuilding it, and then moves the ref back with a
compare-and-swap. Bead state is not touched.

### Landing by hand

`hand-land` is the one way a person lands out of turn. It prints each open round (phase, members, passes
so far), whether the tip contains the landing ref, the config keys the tip adds or retires, and one line on
the consequence; `--dry-run` stops there. `--evidence-tip` must equal `--tip`, and the tip must contain the
landing ref. For the harness repository without `--worktree` it then builds the release from the tip,
unless the tip's diff from the release in force is declared text, which takes that release's binaries. The
build runs before the cut is held, so a slow or failed build stalls no cut and voids no round. It then
places the cut hold so no new round is cut, and deals with an open round as told:
`--round wait` polls until the round lands or ends, and gives up with nothing landed if it is still open at
the bound; `--round subvert` abandons it and its members return as they were. It then lands through
`land-local`, activates, and reads through the new release. If that read or the activation fails it re-activates the
previous release and prints the `rollback-local` command, leaving the ref moved. A
full-suite pass is recorded for the tip only when `--evidence-full-suite` says the evidence was the whole
suite, or a round was green for that tree; without one, `publish` refuses the head. One `QUEUE HAND-LAND`
line goes to `landing.log`.

### After a landing

`rebase-waiting` runs detached once a landing is recorded. It takes every bead of the repository that is
`SUBMITTED` or `CERTIFIED`, or in `REWORK` because its tip did not merge, and whose `spira/<id>` branch
exists. A bead stacked on another waiting bead is skipped. Each is handed to `rebase-stale`:

| `rebase-stale` exit | Effect |
|---|---|
| 0, the row already at the branch tip | nothing; outcome `current` |
| 0, a new tip | the row's tip is moved in place and the bead keeps its place; a `REWORK` row is claimed and submitted again |
| 1 | a real conflict: the row is marked gate-red `no-rebase` and a comment names the conflicting paths |
| anything else | logged; nothing moved |

Each bead gets one `QUEUE REBASE-WAITING` line. The verb exits 0 unless `spira-lc` cannot be reached.

For a `queue.forge` repository the landing is the merge of the batch pull request. `verdict` reconciles the
record with the forge: a merged pull request lands the batch, a closed one abandons it, pending CI waits, a
capacity or provisioning fault backs off and reruns within `SPIRA_QUEUE_INFRA_RETRIES`, and a red goes to
attribution.

### Judging a forge batch

`verdict <repo>` runs one pass, and `step` runs the same pass in process and ignores its status. For a
`queue.forge` repository the pass waits up to `SPIRA_QUEUE_LOCK_WAIT` for the queue lock. Each pass that
does not get it adds one to `lock-skips`, and the pass that reaches `SPIRA_QUEUE_LOCK_STARVE_MAX` prints a
lock starvation line in place of the plain busy line; both exit 0. A batch that `concierge` has claimed is
left alone whole. The pass then reads `forge check-status` for the batch's pull request; a failed call or
an empty answer is `pending`, and `provision_fault` is treated as `harness_fault`.

| Status | What the pass does |
|---|---|
| `pending` | waits while the run is younger than `SPIRA_QUEUE_CI_MAXSEC`, or older but active within `SPIRA_QUEUE_CI_IDLE_SEC`; a run past both is cancelled and retried on the next pass; a run whose age cannot be read is waited on |
| `harness_fault` with a `capacity:` line | closes the batch, requeues the members and holds the repository for a growing wait between `SPIRA_QUEUE_CAPACITY_BACKOFF_MIN` and `_MAX` |
| `harness_fault` with a `missing-workflow:` line | mails the repository and workflow name once per head and leaves the batch open: no rerun, close or requeue |
| `harness_fault` otherwise | reruns the workflow and adds one to the record's `retries` while it is below `SPIRA_QUEUE_INFRA_RETRIES`; then closes the pull request, requeues the members and mails the operator |
| `green` with no `head-sha:` line, or one that is not the sealed head | treated as a harness fault: the result cannot be tied to the batch, so the pull request is closed and the members requeued |
| `green`, base unmoved | fast-forwards the base branch to the head, records each member landed and closes it, removes the record and the batch branch, and removes stale `spira/queue/*` refs already on the base |
| `green`, base moved | rebuilds the batch on the new base (the same merges in order), force-pushes it and reseals `head`, `members` and `base` with `retries=0`, so CI runs again. If a member's tip is already in the new base or the merge conflicts, the batch is closed: such members are recorded landed, the rest requeued |
| `red` | see below |
| anything else | `unknown check status`, exit 1 |

A red that already carries `mender=` (the mender beads filed for its red suites) on the record is left alone while any of those beads is non-terminal, and answers "mender already called (<ids>)". Once they are all terminal the pass closes the PR, cancels its runs, abandons the batch on spira-lc and drops the record. The members the menders' rows of that batch returned, by word or at the deadline, go to REWORK whether or not their branch moved, with the mender's diagnosis, the ids of its commits past the red tip (read from the member's branch and the mender's own, where a refused `mender move` leaves them) and the failure lines as a note; their red tip stays barred until it changes or `queue absolve` withdraws the red. Each other member's `spira/<id>` branch is read against its recorded tip: a moved branch requeues the member SUBMITTED at the branch head (the old tip's bar stays, the new tip is not barred) and brings a member worktree no session holds to that head; every unmoved one (flaky, unreached, nobody named) is requeued at its tip with its `red-tips` bar lifted, so none is left barred with no builder to give it a new tip. No member goes to REWORK without a mender's return. One line per member names what was done and the mender bead id. A red with a `step-log-unread:` line is not judged: the record keeps `log_unread`, the time of the first such pass, and each pass reads the run again until the log is read (which clears it, as any other answer does) or `SPIRA_QUEUE_CI_IDLE_SEC` has passed. A red judged after that bound as a setup red says in its abandon notice since when the log was unread. A `queue.local` publish red that names no suite or test waits the same way, on the publish record. A red that names no suite and whose
failed step or log is the CI infrastructure's own is never pinned on a member. A red that names suites or
tests is first matched against the members' own diffs: each pytest `FAILED <file>::<test>` line, from the
log tail or the failure excerpt, ejects every member that changed `<file>`, with those lines on its bead, and
requeues the others. A plain `cargo test` red is known by the test's name (with the test binary ahead of it
when cargo names one, as for nextest) and attributed to every member that changed the `.rs` file defining that
test, found from the test's name and, where the log gives it, its test binary — never from the file and line
in a panic message — with that test's own lines on the ejected bead; when more than one file could define the
test, nobody is sent back for it and it goes to the mender. A cargo test binary that dies without a list of
failures is a test red known by the binary cargo names: it gets no flip rerun, sends nobody back (even when a
panic line names a member's file), and goes to the mender. A nextest red names no file and is not attributed.
When no member changed a named file,
the red bars each member's tip and each red suite gets the Failed event and a mender bead, as a `queue.local`
round's red does, whatever the number of members; the bead ids are written to the record as `mender=`. The
mender is given the run's failed steps with their output, or why a log was not read, and the tests the run
named; `rerun` there runs nothing. A red
whose mender bead cannot be filed exits 1 and is raised again next pass. A setup red's abandon mail and pull-request comment carry the failure excerpt. Where the forge answers no
failing lines for a publish red, its fix-forward bead carries the `FAILED` lines. Those lines are cut one by
one and in total, because each of these travels as a single argument.

Before either, a red that names only tests (pytest, nextest, or plain `cargo test`), in the log tail or the failure excerpt, gets one discriminating rerun up to the flip cap (several named tests together when all failing tests in every failed job are named; above the cap, or when a test binary dies without listing its failures, there is no second run and the red is judged at once). The pass writes
`flip_rerun=<run>`, `flip_tests=<csv>` and `flip_first=<the first run's lines>` to the record and only then
asks the forge for `workflow-rerun --flip`. The keys are written first so a pass that dies between the two
leaves a later red read as the second one; the other order could land a flaky test with no record of it.
If the rerun does not start the keys are dropped and the red is attributed or judged. A red on the rerun strikes
`flip_tests`: red on both runs is a defect, not a flip. A green on the rerun owes each test
still in `flip_tests` its fix bead (the open one, else a new one) before the batch lands; a filing that fails ends the pass with exit 1 and the
record open. A rebuild on a moved base drops all three keys, because the new head's run is a new one.

A file named `attributing-<pr>` in the repository's queue directory is never skipped silently: each is
named on stderr and the pass exits 1 until it is settled by hand.

### The deny-list variable

A repository's CI may read the list of excused tests from the repository variable `SPIRA_TEST_DENY_LIST`.
The queue decides a repository reads it when a `.yml` or `.yaml` file under `.github/` in the head holds
`vars.SPIRA_TEST_DENY_LIST` on a line that is not a comment. No config names such repositories, so the
batch that introduces the reader is already served. Before such a head is pushed, by `batch open`, by the
rebuild of a batch on a moved base and by `publish`, the queue sets the variable to the deny list as of now
through `forge variable-set`. If git cannot say whether the head reads it, the list cannot be read, or the
forge does not write it, the queue names the cause and pushes nothing. A push that fails after the write
leaves the newer snapshot in the variable.

The variable is one value shared by every run of the repository, so a run is not pinned to the snapshot of
its own cut. That is safe for the open batch, because a repository has one open batch and only its own
rebuild writes again. Any other run of the repository may see a later snapshot than the one it started
beside. The queue reads no verdict from an ended batch's run.

### Staged rounds

A `queue.local` round's suites run for minutes, during which the next round can already be assembled.
`round stage` does that behind the open round. The staged record is `STAGED` and parented to the open
round, and no bead moves, so a discarded stage returns nothing. There is one stage per repository.

| Verb | Behaviour |
|---|---|
| `round stage` | needs an open round; admits members as `round open` does, counting the open round's members as ahead and skipping them; merges onto the open round's head and runs the gate's fences on the result |
| `round stage-test` | refused until the round ahead is green; runs the corpus on the staged head under its own deny-list snapshot (no snapshot: no VM, exit as a fault), its lint told the members of the staged and the parent round, and records the tested tree on a green |
| `round promote` | refused while a round is open. If the round ahead did not land, a member is not admissible or does not merge, the stage is discarded with the reason and the verb exits 1. Otherwise the members are merged onto the landing ref again if it moved, and `spira-lc promote` turns the record `OPEN` and delivers the members in one transaction. Its last stdout line is one JSON object `{batch, head, members, attested}`; `attested` is true when the promoted head's tree is the tree the staged pass judged green |
| `round discard --reason` | ends the stage by hand |

`round open` and `round stage` both refuse, as `not-in-force`, a member whose blocker changes a path the
gate definition on the landing ref declares its own while the running release does not carry that blocker.
What cannot be read refuses too, as `in-force-unread`.

With `spira.home_repo_ships_release` `false` the rule holds back no member for a Home repository: the runtime is not built from that repository's landings, so no ancestry against the release is read.

A `LANDED` blocker with no full-sha tip is judged from the commit its landing proof names on the landing
ref: carried when the release contains it, else `not-in-force` until a release that does is active. A row
that names no such commit refuses until a caller claims the release carries it, with
`--carried DEP --evidence T` on `round open` or `round stage`; the round record keeps `carried.DEP` with
who claimed it and the evidence. Each such blocker also holds one condition on `watch/in-force/DEP`,
raised once and cleared when its row can be judged or leaves `LANDED`.

### Publishing local landings

A `queue.local` repository's landing ref runs ahead of the forge. `publish` opens a pull request from a
`spira/publish/*` branch that carries the local landings. The commits have already landed locally, so CI
on that pull request is a confirmation and not the gate. A red publish files one fix-forward bead rather
than rolling anything back.

`publish` refuses or stops in these cases, in order:

| Case | Answer |
|---|---|
| the repository is declared unpublished, or its `publish` lane is stopped | says so, exit 0 |
| a `publish` record exists | refused: settle the open pull request first |
| the forge branch is not an ancestor of the landing ref, or that cannot be checked | refused: something else moved the forge |
| the forge branch equals the landing ref | "nothing to publish", exit 0 |
| `publish-red` names this head and its fix-forward bead is still live | waits, exit 0; a head that moved, or a closed fix-forward bead, clears the marker |
| no bead landed in the range | refused |
| no full-suite pass is recorded for the head | refused, unless overridden with a reason, which is logged as `QUEUE PUBLISH_OVERRIDE` |

The members of a publish are derived from the range itself: every `spira: land <id>` commit between the
forge branch and the landing ref is a member, as is a bead landed by `hand-land`, which makes no land
commit, when the store records it landed at a tip in the range. The lifecycle row is consulted only for a
member's tip. Membership therefore survives any pruning of other records.

The deny-list variable is written before the push. A repository whose publish mode is `push` has no pull
request: it is published as a plan (the repository, the remote and branch, the remote revision it was
decided from, and the landed head) by one path that `queue publish` and the `publish` task's
`publish.push_forge` request share. Under the queue lock it writes the remote only while the repository
still publishes by `push` to that remote and branch, the landing ref is still at the head, nothing holds
the publication, the range landed a bead, and the head has its evidence (a full-suite pass, a logged
override for `queue publish`, or a lint-only certificate on every landing since a commit with a pass or
since the remote revision, unless the policy lets nothing land by lint). The expected revision must be an ancestor of the head. The update is made
conditionally: it takes effect only if the branch is still at the expected revision, and a plan that has
gone stale writes nothing. A publication is settled when the remote branch is read holding the head, so an
update whose reply was lost is settled by reading the remote, without a second update. Settling writes a
record under `<queue_dir>/<repo>/published/` (repository, remote, branch, from, to) and one
`QUEUE PUBLISH_PUSH` line, once. Otherwise the head
is pushed to `spira/publish/<stamp>`, the pull request is created with the member list as its body, and
the `publish` record is written.

The open publish pull request is settled by the verdict pass that `step` runs, under the queue lock without
waiting for it:

| What the pass finds | Effect |
|---|---|
| the pull request is closed or merged | the record is retired and the forge branch left alone; a closed pull request is never green, whatever its CI says |
| green | the recorded head is pushed to the forge branch as a plain fast-forward, the pull request is closed and the record removed (`QUEUE PUBLISH_GREEN`). A refused push keeps the record and mails |
| red naming suites or tests | the lock is dropped; one fix-forward bug bead is filed naming the red suites and members; the pull request is closed, the record removed and `publish-red` written (`QUEUE PUBLISH_RED`). No member is reopened |
| red naming nothing, or a harness fault | the run is rerun within `SPIRA_QUEUE_INFRA_RETRIES`, then waited on |
| a record missing `pr`, `branch`, `remote`, `forge_branch` or `head` | left for a person, exit 1 |
| anything else | waits |

`publish-settle` handles a publish pull request that would otherwise stand still, and then publishes. It
supersedes a pull request whose head is red or untested once the landing ref has moved past it, starts CI
on one that never got a run within `SPIRA_PUBLISH_NO_RUN_SECS`, reruns an untested run once and raises an
alarm on the second, and retires a record whose pull request is gone. It defers to a round pass that holds
the hypervisor, for at most `SPIRA_PUBLISH_SETTLE_DEFER_MAX` passes.

### Switching modes

`to-forge` and `to-local` move a repository between the queued modes without losing or duplicating a
commit. Both hold the queue lock for the whole move, refuse when the config document and the legacy
repository map already disagree about the repository, and refuse while the repository has work in delivery:
an open batch record, or a lifecycle row in delivery whose tip is a commit of this repository. A lifecycle
read that fails refuses like a positive answer.

`to-forge` runs a final `publish`, waits for that pull request to settle green (a red or a timeout
refuses), fetches and requires the forge branch to equal the local landing ref, writes mode `queue.forge`
with the remote-tracking base, reads the row back to verify, archives the local branch at
`refs/archive/<branch>` and deletes it. `to-local` requires that no local landing branch exists and that any
archived one is an ancestor of the forge tip, creates the local branch at the forge tip, and writes mode
`queue.local`. The row is written to the config document first and then to the legacy map while that file
exists; if the second write fails the first is restored. `mode-switch` settles whatever forge batch the
repository has and then runs the transition that owns the target mode.

### Invariants

- Every write for a repository happens under `<queue_dir>/<repo>/lock`, an exclusive file lock that
  `batcher-cut` takes too. A verb waits up to `SPIRA_QUEUE_LOCK_WAIT` for it and then exits 6 naming the
  recorded holder.
- A tree lands only with a certificate for that tree.
- A landing ref moves by compare-and-swap against the value that was read, never by a plain write.
- Record files (`publish`, `round-seq`, `publish-red`) are written to a temporary file and renamed, so a
  reader never sees half a record.
- A verb that will write to the lifecycle store probes `spira-lc` first. An unreachable store is a refusal
  before anything changes; a read that fails where the answer gates an action is never read as an empty
  answer.
- Every identifier that reaches another program's arguments (bead id, branch, ref, commit, repository
  name, pull request number, path) is checked against a fixed grammar in `src/ident.rs` first: at most 255
  bytes, no leading `-`, a fixed character set. One that fails is refused. Free text travels on stdin, or
  is flattened to one line of at most 200 bytes.
- A batch that `concierge` has claimed is refused to every other actor: `eject`, `abandon` and the verdict
  pass leave it alone unless `SPIRA_QUEUE_OWNER_OVERRIDE=1`; the one exception is a batch whose PR has merged
  or closed, which the verdict pass settles (lands or abandons) whoever claimed it.
- The mode switches refuse while any bead is in delivery.
- `hand-land` requires evidence for the exact tip and says whether it waits for the open round or voids it.

## How it fails

Messages are prefixed `queue <verb>:`; the prefix is the program's message style.

| What you see | Cause | What clears it |
|---|---|---|
| exit 1, `refused=<id> kind=...` | a member cannot join the round | fix the named cause, or open without it |
| exit 6 naming the lock holder | the repository lock stayed taken past `SPIRA_QUEUE_LOCK_WAIT` | try again, or find the holder |
| `submit` exits with the gate's code, after `failed the gate (FAIL\|NO_VERDICT\|BASE_FAIL)` and the gate's output | the gate was red (any code), gave no verdict (75) or found the base itself failing (76) | fix the branch; for 75 and 76 submit again once the cause is gone |
| `land-local` exits 3, `a round is open ... landing now voids it` | a direct landing under an open round | `hand-land <bead> --round wait\|subvert` |
| `land-local: no round GREEN for <head>'s tree` | no certificate that counts for the tree | cut a round; or the logged `SPIRA_LAND_UNGATED` override |
| `land-local: ... does not fast-forward from <base>` or `moved concurrently` | the head does not contain the landing ref, or the ref moved between the read and the swap | rebuild the head on the current ref |
| `land-local` exits 3 after `landed` lines | the landing is recorded and the release was not activated; `current` is unchanged | fix the release fault and activate, or `rollback-local` |
| `rollback-local: no release <sha>` or `round-seq is <n>` | the previous round's release was pruned, or there is no previous round | nothing to roll back to; fix forward |
| `publish: a publish PR is already open` | the last publish has not settled | let `step` settle it |
| `publish: ... is not an ancestor of ...` | something other than the queue moved the forge branch | reconcile the two branches by hand |
| `publish: refusing to open a publish PR for <head>` | no full-suite pass is recorded for the head | a green round on that tree, or `hand-land --evidence-full-suite` |
| `<repo> has work in delivery` from `to-forge` or `to-local` | an open batch, or a bead in delivery | let it land or abandon it first |
| `already disagree about <repo>` | the config document and the legacy repository map differ | reconcile them by hand |
| `this batch is claimed by concierge` | another actor touched a claimed batch whose PR is still open (a merged or closed PR is settled by the verdict pass regardless) | `release`, or `SPIRA_QUEUE_OWNER_OVERRIDE=1` |
| `verdict <repo>: malformed batch record`, `unknown check status`, an `attributing-<pr>` file named | the pass cannot act on what it read | exit 1; settle by hand (`abandon`) |
| exit 79 | a pass is already running on the batch | wait for it; `round status` shows it |
| exit 4 | the pass had a build or infrastructure fault | read `<run>/rounds/<batch>.results/`; certify again |
| exit 75 or 77 | the round's machine died or said nothing | certify again; a second 77 pages |
| exit 81 | a mender of the last pass is still working on these tips | wait for its outcome; the batcher attributes the round |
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

# Intake

Intake is the set of ways work enters the bead graph without the operator typing it. There are three sources:
issues on a public GitHub tracker, findings written by product hosts, and language runtimes that leave
upstream support. Each source has a library crate
that holds the rules, and a task in `spira-runtime` that runs those rules on a schedule. The group has one job
in common: turn an outside fact into at most one bead, and never the same fact into two.

All three share a shape. A task ticks on a fixed cadence and asks for one read-only probe, which gathers
everything the decision needs into a snapshot. A pure `decide` function turns the snapshot and the task's
carried state into a list of effects, each with an idempotency key. Effects that write go to the lifecycle
store, the forge, the operator's mailbox or a product host. What the task must remember between ticks (which
issue numbers are settled, which bead is open for which site) is carried as a state event on the task's own
stream. The runtime machinery behind this is described in [runtime.md](runtime.md) and
[runtime-tasks.md](runtime-tasks.md).

## Members

| Crate | What it holds | Document |
|---|---|---|
| `gh-intake` | Author triage for GitHub issues, the bead text, and the write-back that comments on and closes an issue when its work settles. | [README](../../gh-intake/README.md) |
| `filings-collect` | Reading product hosts' filing outboxes over ssh, one bead per host and class, acknowledgement after apply. | [README](../../filings-collect/README.md) |
| `drafts` | An item's notes with their writers, and what intake trusts of an issue. | — |
| `worker-github` | Makes the scheduler's GitHub and web reads and closes out issues. | [README](../../worker-github/README.md) |

## Tasks

The tasks that drive them:

| Task | Cadence | Library | Carried state |
|---|---|---|---|
| `intake.gh` | an issue delivery, and the changes below; no period | `gh_intake::logic`, `model`, `real` | `seen`, `filing`, `digested`, `refused`, `open`, `awaiting`, `last_ok_hour` |
| `intake.gh_closeout` | `SPIRA_RUNTIME_GH_CLOSEOUT_SECS` (default 120) | `gh_intake::closeout` | None |
| `intake.filings` | `SPIRA_RUNTIME_INTAKE_FILINGS_SECS` (default 600) | `filings_collect` | `beads`, `applied`, `alarmed` |
| `watch.runtime` | A change under `lifecycle/` or to a land ref, the day a pinned line ends, and a 6 hour poll of the upstream tables | the `watch.runtime` decider | `ledger`: (repository, runtime) to bead id; `upgrades`: (repository, kind) to the open upgrade job and the next deadline |

Each task runs in the mode its `task.toml` declares, and `SPIRA_TASK_MODE_OVERRIDES` can set one to `observe` or `act`. In `observe` a task runs its probe and
records the writes it would have made without making them.

## GitHub issues: from tracker to bead

**Targets.** The probe `intake.gh.observe` lists the repositories to read: the explicit slug in
`SPIRA_GH_INTAKE_REPO`, paired with `SPIRA_GH_INTAKE_BEAD_REPO`, and every registered repository whose checkout
has a GitHub remote. If the world is halted (the file `<run>/world.halted` exists) the probe returns an empty
snapshot and the tick does nothing.

**Wakes.** Besides a delivery: `github-refs/watermark`, which moves with the planning watermark when a
write changes an item's GitHub reference, or the labels or settling of an item that carries one;
`gh-closeout/`; `world/state`; the repository map and the config files; `<run>/intake-gh-started`, written
when the observe's program starts with nothing read; a due the task armed; and a filing refusal newly held; an operator's look.
A lifecycle change, a lease renewal among them, is not one. No turn lists the store's items.

**Read.** For each target the probe fetches every open issue through `gh_intake::logic::fetch_open_issues`,
using a forge App token minted once per probe by `broker token`. It then gathers, inside the probe, every
answer the decision will need, so that `decide` makes no calls:

- for each issue not yet settled, the store's beads for its two references (`github:<slug>#<n>` and
  `github-untrusted:<slug>#<n>`), one point lookup each through the store's `content ref` verb;
- for each such issue, the trust answer: whether the author has access, or who applied `spira:accept` and
  whether that login has access, and whether a login's organisation membership is hidden;
- for each reopened issue whose beads are all terminal (the decider reads their lifecycle rows
  as a declared fact, whose ids it carries from the turn that first saw the reopen, and hands to the
  probe, which finds the settled ones), the reopen event,
  the reopen actor's access and the comments since the close;
- for each issue that was open last tick and is missing now, how it closed (at most 30 lookups per probe, and
  none started more than 45 s after the first). One not settled is told with its reason.

**Author triage.** The rule is the library's. An author is trusted by GitHub's own association (`OWNER`,
`MEMBER`, `COLLABORATOR`), or by
current write access. An untrusted author's issue is admitted only if a login with write access applied the
label `spira:accept`. Every check fails closed: an error is "no access".

**Decide.** `decide` walks each target's issues in number order:

| Situation | Effect | State change |
|---|---|---|
| First read of a slug, `existing-issues = "from-now"` | None | Every open number joins `seen`: the backlog is never filed. |
| First read of a slug, `existing-issues = "file"` | The rows below, in the same pass | As the rows below. |
| First read of a slug, no choice recorded | None; a condition names `spira-config repo set <bead repo> existing-issues <file\|from-now>` | Nothing is carried for the slug until a choice exists. Only a registration made before `repo add` recorded `file` by default reaches this. |
| A bead already carries the reference | `intake.gh.note_seen` once | The number joins `seen`. |
| Trusted | `intake.gh.file_work`; `intake.gh.close_promoted` if an untrusted record exists | The number waits in `filing`. |
| Untrusted, no record yet | `intake.gh.file_untrusted`, and one `intake.gh.digest` per slug | The number waits in `filing` and `digested`. |
| Untrusted, record exists | None | The number joins `seen`. |
| Reopened, a bead not terminal | None | Unchanged. |
| Reopened after every bead settled, actor has access | `intake.gh.file_work` naming the earlier beads | The number waits in `filing`. |
| A login's membership is hidden | `intake.gh.unverifiable`, once per login per pass | None. |

**Deduplication.** Three layers keep one issue from becoming two beads. The carried `seen` set stops a settled
number from being examined again. The effect key is the external reference itself (for a reopen,
`<reference>@<newest earlier bead>`), so the runtime does not run the same filing twice. And the runner looks
the reference up in the store immediately before creating, refusing if a bead already holds it that the filing
does not name. An effect's success settles nothing: a number moves from `filing` to `seen` only when a later
probe finds its reference in the store. Until then the filing is asked for again each tick, with no second
digest.

**Filed bead.** A work bead carries the scope label, Skuld's label (`SPIRA_SKULD_LABEL`) and
`repo:<bead repo>`, at priority `SPIRA_GH_INTAKE_PRIORITY`. Its body is the issue as its author
wrote it. Skuld adds a cover sheet and the same bead goes to a builder; when it lands the issue closes. An untrusted record carries only
`gh-untrusted` at priority 4, so no dwarf claims it.

**Conditions.** A refusal that stays true is retained as a condition rather than repeated: an unresolvable
bead repository (only that target is passed over) on `watch/intake.gh/<repo>`, a rate limit that has lasted more than 3 hours and work beads
lacking the scope label on `watch/intake.gh/all`, a slug waiting on its `existing-issues` choice, and a
refused or failed filing on `watch/intake.gh/<bead repo>` until the store shows the reference or the issue is
no longer open. A filing the store's content door refuses is a successful effect whose answer says
`refused`, so it does not fail the pass; any other filing error fails the effect.

**A list behind its delivery.** A delivery that an issue was opened, closed, reopened, deleted or
transferred stays unsettled until the list of open issues agrees with it. The read is retried on the
dues of a failed read, and a condition on `watch/intake.gh/<bead repo>` names the issue once they are
spent. See [the decider](../../deciders/intake-gh/README.md#what-settles-an-issue-delivery).

**Issue transitions.** Separately from filing, each good read moves the slug's carried `open` set to the page
just read. An issue entering the set is published as `OPEN` or `REOPENED`, and one leaving it as `CLOSED` with
its reason, closing commit and pull request, on the retained topic `issue/<bead repo>/<number>`. The effect is
`intake.gh.publish`.

**Backfill.** `gh-intake backfill --repo <name>` files a registered repository's open issues at once, without
waiting for `intake.gh` to wake. It skips the `existing-issues` choice, any recorded baseline and the carried
state, and writes none of them. It does not skip the trust rules or the store lookup: an untrusted author's
issue is only reported, and an issue whose `github:` reference a bead holds is left alone, reopened or not.
See [the verb](../../gh-intake/README.md#backfill).

## GitHub issues: from settled bead back to tracker

The lifecycle store records a pending closeout when a bead with a `github:` reference reaches `LANDED`,
`SUPERSEDED` or `DROPPED`. The `intake.gh_closeout` decider is handed those rows (`gh-closeout pending`) as a
declared fact, and `intake.gh_closeout.observe` answers whether the world is halted. When rows are pending and
the world is not halted, `intake.gh_closeout.drain` runs `gh_intake::closeout::drain`, keyed by the pending
rows and their attempts, so one set of rows drains once.

The drain comments the outcome on the issue through the `gh` CLI and closes the issue when the last item on it
has settled with an outcome that resolves the reporter's problem. It asks the operator, once per issue, when a
bead ended with nothing public to say. A failed GitHub call leaves the row for the next tick, and marker files
under `<run>` keep a retry from commenting twice. `queue` also runs `gh-intake closeout` directly for a bead it
has just landed; the markers make the two paths agree.

## Filings from product hosts

`intake.filings.observe` lists `<home>/filings/outbox` on every host in `SPIRA_FILINGS_HOSTS` over ssh, reads
and parses each filing not already applied. A carried bead is open when the store's live list, a declared
fact of the `intake.filings` decider, holds it.

Each filing then moves through three states, `seen`, `applied`, `acked`:

1. `intake.filings.append` adds the filing to the open bead for its host and class, or `intake.filings.file`
   files a new bead when there is none. The filing is in flight until the apply answers; a success adds its
   key to the carried `applied` set, and a failure alarms and leaves it to be applied on a later tick.
2. On a later tick the filing is still in the outbox and already in `applied`, so the only effect is
   `intake.filings.ack`, which moves the file to `acked/` on the host.
3. Once the file is gone from the outbox, its key leaves `applied`.

A filing in `applied` is never applied again, whatever happens to the acknowledgement. An acknowledgement is
asked for once, and again only after it failed. When two filings of one class arrive together and no bead is
open, the second waits a tick, so one class never gets two beads. A filing that cannot be parsed raises one
condition on `watch/intake.filings/<host>`, held while the file stays in the outbox. An unreadable outbox leaves the
carry as it was and is read again at the next wake.

## Runtimes out of support

`watch.runtime.observe` reads, for every registered repository with a path and a base ref, the eight pin
files at the base ref and the files naming each pin. It also fetches the upstream support documents for Rust,
Node and Python. The `watch.runtime` decider, called with the store's live beads as a declared read, runs
`runtime_watch::pass` over that snapshot, judging end of life at the turn's time, and requests one
`watch.runtime.file_bump` per stale repository and runtime that has no live bump, at most 10 per turn.

A live bump is the ledgered bead if it is among the store's live beads, otherwise any live bead of the
repository whose title names the runtime and a bump word. The ledger gains the new bead's id when the filing succeeds.
Each tick also pushes two metrics, and appends one line per case it could not check to
`<run>/runtime-watch.log`, because "cannot check" must not read as "supported".

## Contracts with other groups

What intake needs:

| From | What |
|---|---|
| [Runtime](runtime.md) | Scheduling of ticks, single-flight probes, idempotent effects, carried state events, and the `observe` and `act` modes. |
| [Stores](stores.md) | The lifecycle store's verbs: `content ref`, `content create`, `content note`, `content update`, `content show`, `content dep`, `content label`, `show`, `list --live`, `work - file`, and `gh-closeout pending`, `done`, `asked`, `failed`. The store also enqueues the pending closeout in the transaction that makes a bead terminal. |
| [Dwarves and work](dwarves-and-work.md) | `bead::door` for filing and amending work beads under the filing contract, and the label partitions a dwarf's claim predicate reads. |
| [Configuration and releases](configuration-and-releases.md) | The repo map (checkout path and base ref per registered repository), the config keys named above, and the release path that `gh-intake` and `broker` are found on. |
| [Messaging and law](messaging-and-law.md) | The `mail` library for operator notes and questions, the forge credential behind `broker token`, and the publisher for retained topics. |

What intake offers:

| To | What |
|---|---|
| Dwarves | Work beads: requests from issues, to which Skuld adds a cover sheet, builder beads from filings, and bump beads labelled `runtime-bump`. |
| The operator | A digest note per repository of new untrusted issues, a note per unverifiable login, and a question when an issue's work ended with nothing public to say. |
| Subscribers | Retained topics `issue/<bead repo>/<number>` for issue transitions, and conditions under `watch/intake.gh/` and `watch/intake.filings/`. |
| The public tracker | One comment per settled item and a close when the last item resolves the issue. No bead text is sent. |
| Monitoring | The metrics `spira_runtime_watch_cannot_check` and `spira_runtime_bumps_filed`, and `<run>/runtime-watch.log`. |

One boundary is deliberate. Work from outside enters only through someone GitHub's own access control
recognises, or through hosts and registries the operator configured. Text from an untrusted author reaches the
graph only as an inert record, fenced as data, until a login with write access accepts it.

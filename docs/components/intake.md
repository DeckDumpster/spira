# Intake

Intake is the set of ways work enters the bead graph without the operator typing it. There are four sources:
issues on a public GitHub tracker, new releases of a shared crate that consuming sites depend on, findings
written by product hosts, and language runtimes that leave upstream support. Each source has a library crate
that holds the rules, and a task in `spira-runtime` that runs those rules on a schedule. The group has one job
in common: turn an outside fact into at most one bead, and never the same fact into two.

All four share a shape. A task ticks on a fixed cadence and asks for one read-only probe, which gathers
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
| `kit-bump` | Registry and manifest parsers, a semver check, and the filing and amending of one bump bead per consuming site. | [README](../../kit-bump/README.md) |
| `filings-collect` | Reading product hosts' filing outboxes over ssh, one bead per host and class, acknowledgement after apply. | [README](../../filings-collect/README.md) |
| `runtime-watch` | Pin readers for Rust, Node and Python, upstream support parsers, one bump bead per repository and runtime. | [README](../../runtime-watch/README.md) |

The tasks that drive them:

| Task | Cadence | Library | Carried state |
|---|---|---|---|
| `intake.gh` | `SPIRA_RUNTIME_INTAKE_GH_SECS` (default 900) | `gh_intake::logic`, `model`, `real` | `seen`, `filing`, `digested`, `refused`, `open`, `last_ok_hour` |
| `intake.gh_closeout` | `SPIRA_RUNTIME_GH_CLOSEOUT_SECS` (default 120) | `gh_intake::closeout` | None |
| `intake.kit_bump` | `SPIRA_RUNTIME_INTAKE_KIT_BUMP_SECS` (default 600) | `kit_bump` | `bumps`: site to (bead id, target) |
| `intake.filings` | `SPIRA_RUNTIME_INTAKE_FILINGS_SECS` (default 600) | `filings_collect` | `beads`, `applied`, `alarmed` |
| `watch.runtime` | Fixed, 6 hours | `runtime_watch` | `ledger`: (repository, runtime) to bead id |

Each task can be set to `observe` or `act` in `SPIRA_TASK_MODES`. In `observe` a task runs its probe and
records the writes it would have made without making them.

## GitHub issues: from tracker to bead

**Targets.** The probe `intake.gh.observe` lists the repositories to read: the explicit slug in
`SPIRA_GH_INTAKE_REPO`, paired with `SPIRA_GH_INTAKE_BEAD_REPO`, and every registered repository whose checkout
has a GitHub remote. If the world is halted (the file `<run>/world.halted` exists) the probe returns an empty
snapshot and the tick does nothing.

**Read.** For each target the probe fetches every open issue through `gh_intake::logic::fetch_open_issues`,
using a forge App token minted once per probe by `broker token`. It then gathers, inside the probe, every
answer the decision will need, so that `decide` makes no calls:

- for each issue not yet settled, the store's beads for its two references (`github:<slug>#<n>` and
  `github-untrusted:<slug>#<n>`), one point lookup each through the store's `content ref` verb;
- for each such issue, the trust answer: whether the author has access, or who applied `spira:accept` and
  whether that login has access, and whether a login's organisation membership is hidden;
- for each reopened issue with beads, each bead's lifecycle row, and once all are terminal the reopen event,
  the reopen actor's access and the comments since the close;
- for each issue that was open last tick and is missing now, how it closed (at most 30 lookups per probe, and
  none started more than 45 s after the first).

**Author triage.** The rule is the library's. An author is trusted by GitHub's own association (`OWNER`,
`MEMBER`, `COLLABORATOR`), as the repository's own workflow bot on an issue labelled `spira:acceptance`, or by
current write access. An untrusted author's issue is admitted only if a login with write access applied the
label `spira:accept`. Every check fails closed: an error is "no access".

**Decide.** `decide` walks each target's issues in number order:

| Situation | Effect | State change |
|---|---|---|
| First read of a slug, `existing-issues = "from-now"` | None | Every open number joins `seen`: the backlog is never filed. |
| First read of a slug, `existing-issues = "file"` | The rows below, in the same pass | As the rows below. |
| First read of a slug, no choice recorded | None; a condition names `spira-config repo set <bead repo> existing-issues <file\|from-now>` | Nothing is carried for the slug until a choice exists. |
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

**Filed bead.** A work bead carries the scope label, the drafting label (`SPIRA_SKULD_LABEL`) and
`repo:<bead repo>`, at priority `SPIRA_GH_INTAKE_PRIORITY`. It is a request: a drafting dwarf reads the issue
text, which is fenced as untrusted data, and drafts the builder items. An untrusted record carries only
`gh-untrusted` at priority 4, so no dwarf claims it.

**Conditions.** A refusal that stays true is retained as a condition rather than repeated: an unresolvable
bead repository on `watch/intake.gh/<repo>`, a rate limit that has lasted more than 3 hours and work beads
lacking the scope label on `watch/intake.gh/all`, a slug waiting on its `existing-issues` choice, and a
refused or failed filing on `watch/intake.gh/<bead repo>` until the store shows the reference or the issue is
no longer open. A filing the store's content door refuses is a successful effect whose answer says
`refused`, so it does not fail the pass; any other filing error fails the effect.

**Issue transitions.** Separately from filing, each good read moves the slug's carried `open` set to the page
just read. An issue entering the set is published as `OPEN` or `REOPENED`, and one leaving it as `CLOSED` with
its reason, closing commit and pull request, on the retained topic `issue/<bead repo>/<number>`. The effect is
`intake.gh.publish`.

## GitHub issues: from settled bead back to tracker

The lifecycle store records a pending closeout when a bead with a `github:` reference reaches `LANDED`,
`SUPERSEDED` or `DROPPED`. `intake.gh_closeout.observe` counts the pending rows. When there are any and the
world is not halted, `intake.gh_closeout.drain` runs `gh_intake::closeout::drain`, keyed by the tick's period
so one period drains once.

The drain comments the outcome on the issue through the `gh` CLI and closes the issue when the last item on it
has settled with an outcome that resolves the reporter's problem. It asks the operator, once per issue, when a
bead ended with nothing public to say. A failed GitHub call leaves the row for the next tick, and marker files
under `<run>` keep a retry from commenting twice. `queue` also runs `gh-intake closeout` directly for a bead it
has just landed; the markers make the two paths agree.

## Kit releases

`intake.kit_bump.observe` reads three things: the newest release of `SPIRA_KIT_CRATE` in the sparse index at
`SPIRA_KIT_REGISTRY`; for each site in `SPIRA_KIT_SITES`, the requirement and locked version at the site's
base ref; and, for each carried bump, whether its bead is still open. An empty registry key means the kit is
not configured and the tick does nothing.

`decide` then judges each site against the release:

| Site | Effect |
|---|---|
| Locked at or past the release | None. |
| Open bump already targets the release | None. |
| Open bump targets an older release | `intake.kit_bump.amend`: the bead's description is replaced and its carried target moves. |
| No open bump | `intake.kit_bump.file`: a lockfile update if the requirement admits the release, a breaking upgrade if not. |

Deduplication rests on the carried `bumps` map and the effect key `<site>/<release>`. A site enters the map
when the filing answers its bead id, and leaves it when the store shows that bead closed. A site the probe
could not read, or a requirement outside the grammar, acts on nothing that tick.

## Filings from product hosts

`intake.filings.observe` lists `<home>/filings/outbox` on every host in `SPIRA_FILINGS_HOSTS` over ssh, reads
and parses each filing not already applied, and asks the store whether each carried bead is still open.

Each filing then moves through three states, `seen`, `applied`, `acked`:

1. `intake.filings.append` adds the filing to the open bead for its host and class, or `intake.filings.file`
   files a new bead when there is none. The filing's key joins the carried `applied` set in the decision
   that requests the apply.
2. On a later tick the filing is still in the outbox and already in `applied`, so the only effect is
   `intake.filings.ack`, which moves the file to `acked/` on the host.
3. Once the file is gone from the outbox, its key leaves `applied`.

A filing in `applied` is never applied again, whatever happens to the acknowledgement. An acknowledgement is
asked for once, and again only after it failed. When two filings of one class arrive together and no bead is
open, the second waits a tick, so one class never gets two beads. A filing that cannot be parsed raises one
condition on `watch/intake.filings/<host>`, held while the file stays in the outbox. An unreadable outbox is
retried silently and named only in the tick's event.

## Runtimes out of support

`watch.runtime.observe` reads, for every registered repository with a path and a base ref, the eight pin
files at the base ref, the files naming each pin, and the live bump bead for each runtime. It also fetches the
upstream support documents for Rust, Node and Python. `decide` runs `runtime_watch::pass` over that snapshot
and requests one `watch.runtime.file_bump` per stale repository and runtime that has no live bump, at most 10
per tick.

A live bump is the ledgered bead if the store shows it not terminal, otherwise any live bead of the repository
whose title names the runtime and a bump word. The ledger gains the new bead's id when the filing succeeds.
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
| Dwarves | Work beads: drafting requests from issues, builder beads from filings, bump beads labelled `kit-bump` and `runtime-bump`. Each carries a `## Build` section or is a request to draft one. |
| The operator | A digest note per repository of new untrusted issues, a note per unverifiable login, and a question when an issue's work ended with nothing public to say. |
| Subscribers | Retained topics `issue/<bead repo>/<number>` for issue transitions, and conditions under `watch/intake.gh/` and `watch/intake.filings/`. |
| The public tracker | One comment per settled item and a close when the last item resolves the issue. No bead text is sent. |
| Monitoring | The metrics `spira_runtime_watch_cannot_check` and `spira_runtime_bumps_filed`, and `<run>/runtime-watch.log`. |

One boundary is deliberate. Work from outside enters only through someone GitHub's own access control
recognises, or through hosts and registries the operator configured. Text from an untrusted author reaches the
graph only as an inert record, fenced as data, until a login with write access accepts it.

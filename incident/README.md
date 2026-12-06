# incident

`incident` is the one way a detector turns a finding into something a person or a persona will work on. A
detector that filed beads itself would file one per pass; a detector that mailed would be forgotten. This
crate gives every finding a reference, and keeps one open bead per reference however often it is raised: a
repeat becomes a recurrence note, a recent closure is reopened, and a filing that cannot reach the bead
store is kept on a row and retried. It also owns the lighter sink, the retained alarm topic, the pass that
pages the operator when the goodput loop has no lever left, and the rule by which an incident closes
itself. Detectors link the library (`refusal-watch`, `watchtower`, `gate`, `landing-pass`,
`spira-lc`, the scheduler); the `incident` program gives the same verbs to shells and to the Ops persona
through the `work` tool.

## Interface

Program `incident`:

| Verb | Purpose |
|---|---|
| `file <title> [-\|<file>]` | Raise an incident; the body comes from stdin or a file. Prints the bead it filed or bumped, or null when nothing was filed. |
| `systemd <unit>` | Raise an incident for a failed unit, with the unit manager's report as the body. |
| `alarm <title>` | Hold a retained alarm topic for the reference (body on stdin). Prints `noted` or `deduped`. |
| `alarm --clear <reference>` | Clear the topic and forget the alarm. Prints `cleared`. |
| `retry [<reference>]` | Make unfiled intake rows eligible now. Prints `retried <n>`. |
| `list` | Print open incidents and unfiled intake rows. |
| `settle` | Close incidents whose fixes have landed and whose detector is quiet. |
| `collapse <dup> --of <keep>` | Mark one incident a duplicate of another. |
| `supersede-red <repo> <landing-sha> <round>` | Close that repository's open round-red incidents not re-filed since the landing, as `already-fixed-by <landing-sha>` naming the round and its green suites. |
| `alarms-pass [--no-fallback]` | One pass of the alarms owner. |
| `floor-cleared` | Exit 0 once the goodput rate is back at its floor. |
| `page --no-fallback --probe <mailbox> [--interval S]` | Send a probe through the primary delivery path alone, once or every S seconds. |
| `page --probe-health [--max-age S]` | Whether a probe succeeded within S seconds (default 7200). |

Exit codes: 0 success; 1 failure, and also an unknown verb (which prints the verb list); 2 a known verb
with wrong arguments, the release's tool path unavailable, or the bead store port not constructible.

Per-call inputs are environment variables, so any caller can supply them; library callers set the same
fields on `intake::Env`:

| Variable | Meaning |
|---|---|
| `SPIRA_INCIDENT_REF` | The reference to deduplicate on. Default: `incident:` plus the title, with characters outside letters, digits, `.`, `_` and `-` replaced and cut at 60. |
| `SPIRA_INCIDENT_CAUSE` | A one-line cause, recorded on reopen and recurrence. |
| `SPIRA_INCIDENT_TYPE`, `SPIRA_INCIDENT_PRIORITY`, `SPIRA_INCIDENT_LABELS` | The bead's type, priority (default 3) and labels. |
| `SPIRA_INCIDENT_REPO`, `SPIRA_INCIDENT_ACTOR` | The repository the finding is about, and who raised it. |
| `SPIRA_INCIDENT_EXPRESS` | Ask for the express lane. |
| `SPIRA_FENRIR_EXEMPT` | Exempt this reference from recurrence escalation. |
| `SPIRA_INCIDENT_DEDUP_LOOKBACK` | Days after a bead was handed on within which a repeat still counts as the same incident (default 7). |
| `SPIRA_INCIDENT_UNIT`, `SPIRA_INCIDENT_PATH` | Where the finding came from, recorded as the bead's provenance. The unit defaults to the caller's own unit, read from its control group. |
| `SPIRA_INCIDENT_DELIVERS` | Which `delivers:` label an incident-lane bead gets: `note` asks for `delivers:note:<ledger>`, where the ledger is `SPIRA_SOP_LEDGER` (default `<run>/sop/applied.jsonl`); unset or `action` gives `delivers:action`. |

Config keys: `SPIRA_DB`, `SPIRA_RUN`, `SPIRA_INCIDENT_LABEL`, `SPIRA_INCIDENT_DRAIN_BATCH`,
`SPIRA_WATCHER_INTERVAL_S`, `SPIRA_HOME_REPO`, `SPIRA_REPO_MAP`, `SPIRA_PLAN_LABEL`,
`SPIRA_RECONCILER_DEADMAN_SECS`, `SPIRA_RECONCILER_HEARTBEAT_URL`.

Scheduler tasks that call the library: `incident.file` (on changes under `incidents/`), `incident.settle`,
`incident.alarms` and `incident.probe`.

Topics: `alarm/<reference>`, retained, value `{text, since, at}`.

## State it owns

| Where | Contents |
|---|---|
| Control-store keys under `incidents/` | One intake row per reference: state `pending`, `filing`, `refused` or `unread`, the payload, the event count with first and last times, a claim with expiry, and the retry time. |
| `<run>/incident-alarms.tsv` | One row per standing alarm: reference, when last announced, since when, and its text. |
| `<run>/alarms-pages.tsv` | Pages sent, per section and condition, kept seven days. |
| `<run>/alarms-floor.tsv` | The standing floor ask. |
| Alarm-attempt rows in the time series | Every attempt to reach someone, with its outcome; a failed one keeps the message. |
| The `Alarms` section in the store | Published by `alarms-pass`: delivery health, dead-man and heartbeat readings. |
| Bead labels | `ref:<hash of the reference>`, `duplicate-of:<id>`, `settle-fired:<fix set>`, `delivers:action` or `delivers:note:<ledger>`. |

## How it works

### Raising

`raise_and_file` does three things in order. It writes the payload onto the reference's intake row in the
control store. It claims the row for ten minutes. It files. `file_pending`, run by the `incident.file`
task, later files whatever was left: rows still pending, rows whose claim lapsed, rows refused when the
repository's lanes have since changed, and unread rows whose retry time has come. It takes at most
`SPIRA_INCIDENT_DRAIN_BATCH` rows per pass, oldest first. Retry delay doubles from one minute up to one
hour. A row raised several times before it is filed produces one bead whose body says how many events
there were and over what period.

A raise keeps the newest payload and adds to the event count; it does not change the row's state, so a
repeat of a refused finding adds no filing attempt. The body is capped at 16 KiB, with a line saying how
many bytes were raised. The payload carries the labels its raiser set, and every later filing of the row
uses those, never the labels of the process that retries it, so a finding raised for the plan lane still
goes there when another process files it. A filed row is deleted, unless a newer event arrived while the
row was claimed: then it is pending again and files as a recurrence. No file is written at any step, so a
system with no findings does no work.

An incident-lane bead is given a `delivers:` label when it is created. `delivers:note:<ledger>` is written
only when the ledger lies under the run directory and its directory can be created; otherwise the label
falls back to `delivers:action`. A plan-lane bead takes no such label, because its commit delivers it.

`file_one` decides what a raise becomes. If the finding's text names a configuration key the active
release has retired, it is a symptom of an activation in progress and nothing is filed (`Skew`). Otherwise
it scans for a bead with this reference in four passes: unfinished beads by `ref:` label, unfinished beads
by their recorded reference, then beads handed on within the lookback window the same two ways.

| Found | Result |
|---|---|
| An unfinished bead, or a closed one with no close time | Bump its recurrence count and add a note. The payload is appended only when it differs from the last one. |
| A bead closed within the lookback | Reopen it with a cause (derived from how soon after closing it recurred) and a note. |
| A bead whose lifecycle row is terminal | File a new bead whose body opens by citing the predecessor, and link the two with a non-blocking relation, unless a live successor already exists, which is bumped instead. The closed bead is left untouched: a terminal row cannot move, so reopening it would pile notes under a bead nobody can work. A failed link is logged and the filing stands. |
| Nothing | File a new bead. |

The outcome is `Filed`, `Skew`, `Unread` (a scan pass could not read; the row is retried), `Refused`, or
`LaneRefused` (the target repository does not admit the lane). `route` picks where the bead goes: a mapped
product repository's own round-red reference, or a caller asking for the plan lane on such a repository,
goes to that repository's plan lane; everything else goes to the incident lane on the home repository.
When a reference's recurrence count reaches the threshold (`SPIRA_FENRIR_AT`, default 5), the bead is given
the label `fenrir` and one question is mailed to the operator: it names the bead and its recurrence count,
carries the latest payload, and asks whether to mute the alert or keep paging, with muting as the default.
`fenrir` is a label only; no rune or persona has that name. Nothing is escalated when the raiser exempted
the reference, when the count could not be read, or when the label is already there, so the question is
asked once per bead.

### Alarms

`alarm` is for a condition that is true now and needs no work item. Under the incident lock it decides
whether an announcement is due: a new reference is, and a standing one is again after a day. It publishes
the retained value either way, with the text and `since` frozen at first sight, and records a due
announcement in the alarm-attempt series. A newly noted alarm files its owning incident only when that
reference already has a bead that nobody is working; a reference with no bead or an open one stays a topic
only.

### Settling

`settle` lets incidents close themselves. For each open incident with fix dependencies it follows each fix
through at most three supersessions, requires every fix landed or dropped, and asks the incident's
detector for a reading:

| Detector | Result |
|---|---|
| Quiet, and each landing is in the active release | `Closed`, with the landings and the time as evidence. |
| No probe can be re-run, and a fix landed | `Closed` on the landing itself. |
| Firing | `Persists`: the incident is labelled `settle-fired:<fix set>` and noted, once per fix set; after that it is `Waiting`. |
| A fix not landed, or landed but not in the active release | `Waiting`. |
| Anything unreadable | `Skipped`, with the reason. |

The detector is the unit manager's state for the unit a reference names: a reference `incident:<unit>`
whose unit name ends in `.service`, `.timer`, `.socket` or `.scope` is firing while that unit is failed and
quiet otherwise. Every other reference has no probe. A fix counts as landed in state `LANDED` or `DONE`; a
fix that was ejected or reopened is not landed, and the incident waits. While a fix is unlanded, its
blocking edge also keeps the incident from being claimed.

`supersede-red` handles round-red incidents another way: after a green landing on a repository, each of
its open round-red incidents whose last filing (creation or recurrence stamp; a claim or note is not one) is not later than the landing is closed, and is snoozed out of the claim offer first so a refused close leaves it unoffered.

### The alarms pass

`alarms_pass::run` is the owner of the `Alarms` section in the goodput loop. From one section snapshot it:
applies any retry-delivery intent addressed to it; computes the dead-man over the goodput pass; builds
page candidates from the pass record (a gap with no lever, or with every action exhausted), from
conditions marked page-on-raise, and from a stale dead-man; pages them; keeps one standing ask open while
the goodput rate is under its floor; pings the off-host heartbeat URL under a five-second deadline, only
while the dead-man is fresh; and publishes the section.

`page::decide` sends a page-on-raise condition once per raise. For the others it sends when a condition
has no page inside the last day, stays quiet when identity and evidence are unchanged, and otherwise adds
a note to the open ask.

`deliver` tries the primary path, the mail library in-process, and on failure the fallback, which writes
the message directly into the mailbox directory. Every attempt is recorded. `--no-fallback` and the probe
use the primary path alone, so `incident.probe` proves it works.

## How it fails

| Trigger | Result |
|---|---|
| `SPIRA_DB` not set | `incident: refusing to file — SPIRA_DB is not set ...`, exit 1. |
| Control store unreachable when raising | The raise returns `<reference> was not raised: the control store: <error>`; `incident file` exits 1. Nothing is kept anywhere: the detector must raise again. |
| Row raised but the claim fails | `<reference> was raised and not filed by this call: <error>`; the row stays pending for `file_pending`. |
| A dedup scan pass, or the bead store, cannot be read | `Unread`: `<reference> was not filed; its row is unread: dedup could not read (...)`. The row is retried on the doubling schedule. An unreadable scan is never taken as nothing found. |
| The target repository does not admit the lane | The row is `refused` with the reason and is retried only when that repository's lanes change. |
| The title contains a delete from the store's schema-migrations table | `create FAILED for <reference> — contains a schema_migrations DELETE — stays unfiled`; the row is `refused`. |
| The plan lane is wanted and `SPIRA_PLAN_LABEL` is not set | `SPIRA_PLAN_LABEL is not set — <reference> stays unfiled`; the row is `refused`. |
| The filing's end cannot be recorded on its row | Logged; the row is filed again after the claim lapses, which deduplicates onto the bead just filed. |
| Broker does not take an alarm that is due | `incident: alarm/<reference> not published: <error>`, exit 1. The state file is not updated, so the next raise is due again, and a failed attempt is recorded with the message. |
| Broker does not take a re-publish that is not due | A line on stderr; exit 0. |
| The incident lock is not obtained in time | `another intake held the lock`, exit 1, and a failed attempt recorded. |
| Broker does not take a clear | `alarm --clear: alarm/<reference> not cleared: <error>`, exit 1; the alarm stays listed for another try. |
| Primary page delivery fails | The fallback writes the mailbox file; both attempts are recorded. With `--no-fallback` the error is returned. |
| Both delivery paths fail | The error names both; the failed attempt keeps the message, and the `Alarms` section counts it as undelivered for a later retry intent. |
| Section snapshot unreadable, or the pass record does not decode | `alarms-pass` fails with that error and publishes nothing. |
| Observability plane halted, or the goodput task not armed | The dead-man is `Waiting`, not stale: no page. |
| `settle` cannot list its candidates | Exit 1. A skipped incident is not a failure. |
| `floor-cleared` cannot read the section | An error, which a moot check reads as still standing. |

## How it is tested

Unit tests sit beside the code and run against the in-memory ports in `fake.rs` (bead store, intake rows,
mailer, fixed clock).

- `run` (44): a first filing creates a bead and a second is a recurrence, also from another repository or
  with other labels; unchanged recurrences leave one counter line and the payload note is written once; an
  unreachable store or lifecycle machine leaves the reference unfiled; both reference fallbacks; a
  recurrence inside the lookback reopens and one outside files anew; a recurrence of a landed incident
  files a fresh bead citing its predecessor, and one across a supersession to a live bead files nothing;
  an alarm with no bead history stays a topic only; the Fenrir threshold escalates exactly once and an
  exempt reference is never labelled; routing of declared and undeclared repositories; the `delivers:`
  label modes; a finding about a retired key files nothing; and `collapse`.
- `intake` (27): default priority; ten raises of a refused reference being one row; a refused row waiting
  on its repository's lanes; an unreadable store retried on the doubling delay and filed once; a lapsed
  claim filed and a live one left; a raise the store cannot take refused and filing nothing; batches filed
  oldest first with the remainder reported; a capped long payload; two filers of one reference serialised
  into one creation and one recurrence; and the routing cases for product and harness references.
- `decide` (29), `real` (17), `settle` (14), `settle_real` (7), `page` (6: one page per condition per
  window, a changed one as a note, a raise paging once), `alarm` (4), `supersede` (3), `alarms_pass` (2),
  `main` (2).

Integration tests need the `integration` feature. `tests/alarm_topics.rs` uses a test broker: a standing
alarm is one retained value until cleared, a clear the broker never took keeps its entry, a condition
raised ten times is noted once, only the raise that notes a condition asks the store for its owner, and
the program says `noted`, then `deduped`, and fails when the broker takes nothing. `tests/no_fork_edges.rs`
scans the source for unmarked launches of harness programs. The `incident-stub-bd` program is a stand-in
bead store for other crates' tests. Delivery to a real mailbox, the off-host heartbeat and the whole
alarms pass against a live store are not exercised here; the tasks are tested in
`spira-runtime/tests/it/` (`task_b_incident_alarms.rs`, `task_b_incident_settle.rs`,
`task_e_incident_probe.rs`, `task_f_incident_file.rs`).

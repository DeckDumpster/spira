# incident

`incident` is the one way a detector turns a finding into something a person or a persona will work on. A
detector that filed beads itself would file one per pass; a detector that mailed would be forgotten. This
crate gives every finding a reference. A finding that would land in the home repository's incident lane
is an operational event and files no bead: it is held as one retained alarm topic until the condition ends.
Any other finding keeps one open bead per reference however often it is raised: a repeat becomes a
recurrence note and a recent closure is reopened. A filing that cannot reach its store is kept on a row and
retried. The crate also owns the pass that pages on a raised condition and the rule by which a held alarm
ends. Detectors link the library (`watchtower`, `gate`, `landing-pass`,
`spira-lc`, the scheduler); the `incident` program gives the same verbs to shells and to personas
through the `work` tool.

## Interface

Program `incident`:

| Verb | Purpose |
|---|---|
| `file <title> [-\|<file>]` | Raise an incident; the body comes from stdin or a file. Prints `{"id":...}` for the bead filed or bumped, `{"id":null,"held":"alarm/<reference>"}` for a held alarm, and a null id alone when nothing was done. |
| `systemd <unit>` | Raise an incident for a failed unit, with the unit manager's report as the body. |
| `alarm <title>` | Hold a retained alarm topic for the reference (body on stdin). Prints `noted` or `deduped`. |
| `alarm --clear <reference>` | Clear the topic and forget the alarm. Prints `cleared`. |
| `clear-retired` | Clear every held alarm on the running release's retired list, `spira/retired-alarms`, and the topics, conditions and run files the deleted `spira-heimdall` left. `release activate` and `release rollback` run it. One the broker refuses keeps its row for the next activation. |
| `retry [<reference>]` | Make unfiled intake rows eligible now. Prints `retried <n>`. |
| `grafana-alarms` | Serve Grafana's webhook: each firing rule is held on `alarm/grafana/<rule uid>`. Runs until stopped. |
| `list` | Print open incidents and unfiled intake rows. |
| `collapse <dup> --of <keep>` | Mark one incident a duplicate of another. |
| `supersede-red <repo> <landing-sha> <round>` | Clear the repository's held round-red alarms not raised since the landing, and close its unclaimed, non-flaky open round-red incidents not re-filed since then, as `already-fixed-by <landing-sha>` naming the round and its green suites. |
| `alarms-pass [--no-fallback]` | One pass of the alarms owner. |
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
| `SPIRA_FENRIR_AT` | The recurrence count at which the operator is asked once (default 5). |
| `SPIRA_INCIDENT_DEDUP_LOOKBACK` | Days after a bead was handed on within which a repeat still counts as the same incident (default 7). |
| `SPIRA_INCIDENT_UNIT`, `SPIRA_INCIDENT_PATH` | Where the finding came from, recorded as the bead's provenance. The unit defaults to the caller's own unit, read from its control group. |
| `SPIRA_INCIDENT_DELIVERS` | Which `delivers:` label an incident-lane bead gets: `note` asks for `delivers:note:<ledger>`, where the ledger is `SPIRA_SOP_LEDGER` (default `<run>/sop/applied.jsonl`); unset or `action` gives `delivers:action`. |

Config keys: `SPIRA_DB`, `SPIRA_RUN`, `SPIRA_INCIDENT_LABEL`, `SPIRA_INCIDENT_DRAIN_BATCH`,
`SPIRA_WATCHER_INTERVAL_S`, `SPIRA_HOME_REPO`, `SPIRA_REPO_MAP`, `SPIRA_PLAN_LABEL`, `SPIRA_SKULD_LABEL`.

Scheduler tasks that call the library: `incident.file` (on changes under `incidents/`), `incident.alarms`
and `incident.probe`.

Topics: `alarm/<reference>`, retained, value `{text, since, at}`.

`alarm/grafana/<rule uid>`, retained and cleared when the rule resolves, value `{text, title, summary,
state, since, at, runbook}`; `runbook` is the SOP slug the rule's annotation names (`sop show <runbook>`), `state` is `firing`, `since` is when the rule began firing. A rule firing for several
label sets holds one value whose `summary` joins each set's, and is cleared when the last one resolves. A
summary is frozen when its set is first seen, so a repeat changes nothing.
A held rule is also cleared, with its entry in `grafana-alarms.json`, once Grafana's rule list (read at start
and each minute) omits it or shows it evaluated and not firing; Grafana unreachable or not yet evaluated keeps it.

`grafana-alarms` listens on `SPIRA_METRICS_ALARM_ADDR` (`auto:PORT` or `ip:port`, never a wildcard) and
takes only posts carrying the bearer token in `<SPIRA_METRICS_DATA>/grafana-alarm.credential`, which
`metrics-stack.sh` creates. `spira-metrics-alarms.service` runs it. With an `auto` address,
`metrics-stack.sh grafana` posts an empty notification from a container on the stack's network to the
receiver's address and then to the backend's name for the host (`host.containers.internal`,
`host.docker.internal`), and gives Grafana the first the receiver takes: a container network may hold the
host's address as its own. When neither is taken Grafana does not start. A literal `ip:port` is not tried
at start. A provisioned rule names itself in its
`spira_rule` label. It answers 503 when the broker does not take a value, so Grafana sends it again, and
drops a request not done within 3 s. With an `auto` address it exits when the host's address moves; its
restart rebinds, and Grafana's unit is `PartOf` it, so both re-read the address. `grafana-alarms address`
prints what `SPIRA_METRICS_ALARM_ADDR` resolves to.

A Grafana that is down, or whose posts fail, is told on `watch/alarm-delivery/all` by
`watch.alarm_delivery`, whose notice passes through neither Grafana nor this receiver. Once Grafana
answers, it posts an empty notification each minute, whatever form the address takes
(`metrics-stack.sh probe`).

## State it owns

| Where | Contents |
|---|---|
| Control-store keys under `incidents/` | One intake row per reference: state `pending`, `filing`, `refused` or `unread`, the payload, the event count with first and last times, a claim with expiry, and the retry time. |
| `<run>/incident-alarms.tsv` | One row per standing alarm: reference, when last announced, since when, its text, the recurrence count, when last raised, whether the operator was asked, and what ends it. |
| `<run>/grafana-alarms.json` | Each firing Grafana rule and its label sets, said again when the receiver reconnects. |
| `<run>/alarms-pages.tsv` | Pages sent, per section and condition, kept seven days. |
| Alarm-attempt rows in the time series | Every attempt to reach someone, with its outcome; a failed one keeps the message. |
| The `Alarms` section in the store | Published by `alarms-pass`: delivery health. |
| Bead labels | `ref:<hash of the reference>`, `duplicate-of:<id>`, `delivers:action` or `delivers:note:<ledger>`. |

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

An incident-lane bead is given a `delivers:` label when it is created, unless it carries `SPIRA_SKULD_LABEL`:
that one is builder work once it has its cover sheet, so its commit delivers it. `delivers:note:<ledger>` is written
only when the ledger lies under the run directory and its directory can be created; otherwise the label
falls back to `delivers:action`. A plan-lane bead takes no such label, because its commit delivers it.

A finding whose route is the home repository's incident lane, and whose labels include
`SPIRA_INCIDENT_LABEL`, is held instead: the alarm is raised or counted under the incident lock, the row is
done, and no bead store is read. Its page, at the threshold below, names the title, the reference, the
recurrence count, how long it has stood, the unit it came from when known, and the latest evidence.

`file_one` decides what any other raise becomes. If the finding's text names a configuration key the active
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
goes to that repository's plan lane; everything else goes to the incident lane on the home repository. A
finding carrying another persona's labels is filed as a bead there.
When a reference's recurrence count reaches the threshold (`SPIRA_FENRIR_AT`, default 5), the bead is given
the label `fenrir` and one question is mailed to the operator: it names the bead and its recurrence count,
carries the latest payload, and asks whether to mute the alert or keep paging, with muting as the default.
`fenrir` is a label only; no rune or persona has that name. Nothing is escalated when the raiser exempted
the reference, when the count could not be read, or when the label is already there, so the question is
asked once per bead.

### Alarms

`alarm` is for a condition that is true now and needs no work item. Under the incident lock it counts the
raise and decides whether an announcement is due: a new reference is, and a standing one is again after a
day. It publishes the retained value either way, with the text and `since` frozen at first sight, and records
a due announcement in the alarm-attempt series. No bead is filed. A reference reaching the threshold is put
to the operator once, unless exempt.

### Ending a held alarm

Whoever saw the condition end clears `alarm/<reference>`: the watcher whose stall ended, the landing pass
whose verdict arrived, and, for round-red references, a later green landing. A reference naming a unit ends
when that unit's latest run succeeded after the alarm was raised. A finding nothing can re-probe ends once a
full reminder interval (a day) passes without a recurrence. The failed-unit sweep reads the last two and
clears them.

`supersede-red` also closes beads: after a green landing on a repository, each of its open round-red
incidents whose last filing (creation or recurrence stamp; a claim or note is not one) is not later than the
landing is closed, and is snoozed out of the claim offer first so a refused close leaves it unoffered —
except any round-red item whose mender judged it flaky (which stays open across green rounds until finished
or closed; a filing that carries the verdict, first or repeat, labels the item `mender-flaky`) or that a builder currently holds (`WORKING`, left untouched with neither a drop nor a hold; once
its claim is gone, a later green round treats it like any other item).

### The alarms pass

`alarms_pass::run` is the owner of the `Alarms` section. From one section snapshot it: pages conditions marked page-on-raise, once per raise; and publishes the section.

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
| Both delivery paths fail | The error names both; the failed attempt keeps the message, and the `Alarms` section counts it as undelivered. |
| Section snapshot unreadable | `alarms-pass` fails with that error and publishes nothing. |

## How it is tested

Unit tests sit beside the code and run against the in-memory ports in `fake.rs` (bead store, intake rows,
mailer, fixed clock).

- `run` (41): a first filing creates a bead and a second is a recurrence, also from another repository or
  with other labels; unchanged recurrences leave one counter line and the payload note is written once; an
  unreachable store or lifecycle machine leaves the reference unfiled; both reference fallbacks; a
  recurrence inside the lookback reopens and one outside files anew; a recurrence of a landed incident
  files a fresh bead citing its predecessor, and one across a supersession to a live bead files nothing;
  the Fenrir threshold pages a held alarm exactly once and never an exempt one; routing of declared and undeclared repositories; the `delivers:`
  label modes; a finding about a retired key files nothing; and `collapse`.
- `intake` (26): default priority; ten raises of a refused reference being one row; a refused row waiting
  on its repository's lanes; an unreadable store retried on the doubling delay and filed once; a lapsed
  claim filed and a live one left; a raise the store cannot take refused and filing nothing; batches filed
  oldest first with the remainder reported; a capped long payload; two filers of one reference serialised
  into one creation and one recurrence; and the routing cases for product and harness references.
- `decide` (29), `real` (17), `supersede` (9), `page` (5: one page per raise, and a kept row still
  quieting it), `alarm` (5), `recovery` (3: what ends a held alarm), `main` (2), `alarms_pass` (1).

Integration tests need the `integration` feature. `tests/alarm_topics.rs` uses a test broker: a standing
alarm is one retained value until cleared, a clear the broker never took keeps its entry, a condition
raised ten times is noted once, the program says `noted`, then `deduped`, and fails when the broker takes
nothing, and an incident-lane finding from the program holds an alarm and creates no bead. The `incident-stub-bd` program is a stand-in
bead store for other crates' tests. Delivery to a real mailbox, the off-host heartbeat and the whole
alarms pass against a live store are not exercised here; the tasks are tested in
`spira-runtime/tests/it/` and `deciders/`, and `deciders/incident-probe/`.

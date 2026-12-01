# watchd

`watchd` is how a session reads the logs that matter without tailing them forever, and how unread lines
turn into a question for the operator. A manifest names a set of watchers, each a log some other component
writes. `watchd` keeps a read cursor per watcher, lets exactly one reader follow each, filters for lines
worth acting on, and, when actionable lines sit unread too long or a monitored unit stops, mails the
operator once. The program serves sessions and hooks; the scheduler's `inbox.notify` task
(`spira-runtime/src/tasks/e/inbox_notify.rs`) runs the same notify logic from the library.

## Interface

Program `watchd`. With no verb it runs `status`.

| Verb | Purpose |
|---|---|
| `manifest` | Print the resolved manifest, one watcher per line. |
| `keys` | Print the placeholder names a manifest may use. |
| `status` | A table, one row per watcher: unit state, health, unread count, last event, log path. Starts nothing and mails nothing. |
| `peek [name] [--all] [--limit N]` | Print unread lines without marking them read. |
| `drain [name] [--all]` | Print unread lines and advance the cursor. |
| `tail <name> [--all] [--takeover] [--from-start]` | Follow one watcher as its only reader. |
| `tailers` | List which process holds each watcher's reader lock. |
| `notify` | Escalate unread backlog, stopped units and mail-delivery faults. |
| `condition <notify\|notify-health>` | Whether that escalation still stands. |
| `health-ids <file>` | Whether a watcher's state file names ids of this store's prefix. |
| `prune` | Remove lock, cursor and pending files of watchers no longer in the manifest. Logs are never removed. |
| `check-config` | Validate the configuration keys the program reads. |

Without `--all`, read verbs print only lines matching the `SPIRA_ACTIONABLE` expression.

| Verb | Exit codes |
|---|---|
| any | 2 for an unknown verb or option (usage on stderr), or when the release's tool path cannot be set up; 1 when the context or manifest cannot be loaded |
| `drain`, `peek`, `tail` | 2 for an unknown watcher, an optional watcher that is off, a bad `--limit`, or an unusable filter |
| `tail` | 3 when another reader holds the watcher; 1 when the lock file cannot be opened; 0 when stopped by a signal |
| `notify` | 0 nothing has waited long enough; 1 something was found; 3 the check could not be completed |
| `condition` | 0 the escalation stands; 10 it has ended; 2 an unknown name |
| `health-ids` | 0 found; 1 the file is missing or names no such id; 2 the prefix cannot be determined |

The manifest is the file named by `SPIRA_WATCHERS` plus every `*.watchers` file, in name order, in the
directory named by `SPIRA_WATCHERS_OVERLAY`, when that directory exists. Both are parsed by one rule. Each
row is `name|kind|target[|health]`; blank lines and lines starting `#` are skipped. A name is letters,
digits, `_` and `-`. A name prefixed `?` is optional: if a placeholder in its target is empty the watcher
is off instead of an error. An off watcher stays in the manifest, so `status` lists it under
`NOT INSTALLED` with the key that is not set, where a dropped row would say nothing.

When `SPIRA_WATCHERS` names the active release's own copy (`<releases>/current/spira/watchers`), the
manifest is read from the release this `watchd` runs from. The two are the same file once a release is
active; while a candidate release is being verified they differ, and the candidate must be judged against
its own rows. Any other path is read as configured.

| Kind | Meaning |
|---|---|
| `log` | Something else writes the file at `target`, an absolute path; `watchd` only reads it. |
| `extern` | An existing unit named by `target` is monitored; its events are read from `<run>/watchd/<name>.log`. |

`target` and `health` may contain `@KEY@` placeholders from a fixed list: `SPIRA_HOME`, `SPIRA_REPO`,
`SPIRA_RUN`, `SPIRA_COCKPIT`, `SPIRA_DB`, `SPIRA_WORKSPACES`, `SPIRA_TOWN`, `SPIRA_WIKI`, `SPIRA_VIEW`,
`SPIRA_VIEW_SESSION`. The shipped manifest, `spira/watchers`, has only `log` rows.

Other config keys: `SPIRA_ACTIONABLE`, `SPIRA_NOTIFY_AGE`, `SPIRA_HEALTH_TIMEOUT`, `SPIRA_INSTANCE`,
`SPIRA_ID_PREFIX`, `SPIRA_RELEASE`, `SPIRA_RELEASES`, `SPIRA_TOML`, `SPIRA_SYSTEMCTL`, `SPIRA_NOW`.

## State it owns

Under `<run>/watchd/`:

| File | Format |
|---|---|
| `<name>.cursor` | The number of lines of the log already read. |
| `<name>.tail.lock` | Held with a kernel `flock` by the one reader; its content is the holder's pid. |
| `<name>.pending` | The line number of the first unread actionable line and when it was first seen. |
| `<name>.unhealthy` | When the watcher's unit was first seen degraded. |
| `<name>.sop-runs` | One line per procedure tool run for this watcher: time, procedure slug, incident fingerprint. Entries older than the notify window are dropped on the next read. |
| `notify.escalated`, `notify-health.escalated` | A fingerprint of the evidence last asked about, one per kind of ask. |
| `<name>.log` | For `extern` watchers, the captured events. |

Under `<run>/mail-health/`: one file per mailbox, holding what the mail-health check last mailed.

## How it works

Reading is by exact line range. A read counts the log's lines, takes the range from the cursor to that
count, prints the matching lines and, for `drain`, stores the count as the new cursor. Reading an exact
range, not a tail, means lines appended during the read are left for the next one. `peek` uses the same
range and stores nothing. `--limit N` on `peek` prints the newest N and says how many it withheld; `tail`
refuses `--limit`, because marking withheld lines read would lose them. A cursor beyond the end of the log
is clamped to the end and a missing or unparsable one reads from the start.

`tail` takes the watcher's lock, writes its pid into it, and polls the file every 200 ms, advancing the
cursor as lines arrive; a log that shrank is read again from its start. `--from-start` replays from line 0 unfiltered and leaves the cursor alone.
`--takeover` sends the holder a TERM signal and waits up to ten seconds for the lock.

`notify` has three parts.

1. Backlog. For each watcher with unread actionable lines it finds the oldest: by the timestamp in the
   line's leading `[...]` if it has one, otherwise by when `.pending` first recorded that line. Once that
   age reaches `SPIRA_NOTIFY_AGE` the watcher is due. All due watchers go into one ask, with at most 12
   lines of evidence each.
2. Unit health, for rows that have a unit. A unit that is not active, or whose `health` assertion fails,
   is degraded. The assertion is a shell command run under `SPIRA_HEALTH_TIMEOUT`: exit 0 is healthy, any
   other exit or a timeout is degraded with the first line of its stderr, and an empty assertion asserts
   nothing. A unit degraded for `SPIRA_NOTIFY_AGE` goes into a second ask. While the world is halted, an
   inactive unit is not counted.
3. Mail health (`mail_health::check`): the age of the oldest unread message in each registered mailbox,
   and whether the operator's reply path works.

Before a watcher is added to an ask, `sop_run::attempt` looks for a standard operating procedure that
matches the evidence and names a tool. It runs the tool at most twice per incident
within the notify window, records the result and tells the Concierge. A tool that passed, with the
Concierge told, means the watcher is handled and left out of the ask; anything else adds a line saying what
was tried.

The tool runs only when exactly one matching procedure declares a `RUN` line; several such matches run
none of them. The `bead=`, `batch=` and `repo=` tokens in the evidence fill the tool's argument fields,
and a field the evidence lacks means the tool is not run. The tool is taken from the active release's
program directory and runs in its own transient unit under the procedure's deadline. The result is
recorded as an application of the procedure (`pass` or `fail`) against the evidence's bead, or against a
pass id built from the watcher's name when it names none. The Concierge gets a `note` for a pass and an
`alert` for a failure, each with the last twelve lines of the tool's output. A passing tool does not mark
the lines read, so a condition that persists comes back; the cap of two runs is what ends that loop, and
the third pass escalates. Matching procedures that declare no tool are named in the ask as runbooks.

`status` shows, per watcher, the unit state, a health word, the unread count, the age of the log's last
write and the log path. For a row with a unit that is not active the health word is `HALTED` while the
world is halted and `DEGRADED` otherwise; for the rest it is the result of the health assertion. Degraded
watchers are listed again with their reasons under `DEGRADED`.

An ask is a mail to the operator. Its evidence is fingerprinted (FNV-1a), and the stamp is written only
after the mail was accepted, so unchanged evidence is asked once and a failed send is asked again. When
nothing is due the stamp is removed, which is what `condition` reads.

## How it fails

| Trigger | Result |
|---|---|
| Any malformed manifest row: too few fields, a bad or duplicate name, an unknown kind, no target, a relative `log` target, an unknown placeholder, or an empty placeholder on a row that is not optional | Each fault is printed as `watchd: <file>:<line>: ...`, then `the watcher manifest is malformed — refusing to answer for any of it`; exit 1. No verb runs on a partly read manifest. |
| No watcher defined in either file | `watchd: no watchers are defined in ...`, exit 1. |
| `SPIRA_ACTIONABLE` empty or not a valid pattern | Refused: an empty pattern would match every line. Exit 2 for read verbs; `notify` exits 3. |
| `SPIRA_NOTIFY_AGE` not a whole number | `notify` prints the error and exits 3. |
| A watcher's log does not exist | It counts as zero lines: nothing unread. `tail` says it is waiting and waits. |
| A second `tail` on a held watcher | The refusal names the holder's pid and `--takeover`; exit 3. With `--takeover`, a holder still present after ten seconds is also exit 3. |
| The cursor cannot be written | Ignored; the same lines are read again next time. |
| The mail for an ask is refused | `watchd: the escalation path refused the ask (...); not stamped, the next pass asks again`. The pass still exits 1. |
| Mail health cannot check | `watchd: mail-health could not check`, exit 3. |
| A matched procedure's tool is unavailable, fails or times out | The watcher is escalated with a line naming the tool and its outcome. |

## How it is tested

Unit tests sit in every module. The larger sets: `manifest` (20: each refusal, optional rows,
placeholder expansion, health text containing pipes), `notify` (14: a fresh backlog not escalating before
the age, a timestamped backlog aged by its own clock, an unchanged backlog not asked twice, a refused ask
not stamped, a stopped unit asked about, a halted world, the two asks from two stamps, and a matching
procedure run in place of an ask, failing, and stopping at its third pass) against the `Fake`
implementation of `Ops`, which records mail and scripts unit states; `mail_health` (11); `sop_run` (10);
`commands` (9); `cursor` (8: clamping and parsing); `tail` (8: complete lines shown and a partial one left,
a truncated file re-read from the start, a second reader refused, in a
`testkit` temp directory); `fs_ops` (7); `lock` (4: a held lock refuses a second reader, the holder is
recorded).

Integration tests need the `integration` feature. `tests/release_manifest.rs` checks which manifest file a
release reads. `tests/no_fork_edges.rs` scans the source for unmarked launches of harness programs.
`tests/concierge_hooks.rs` and `tests/concierge_launcher.rs` do not test this crate's code: they run the
Concierge session's hook and launcher scripts under `spira/`. The `tail` loop's signal handling and
takeover, and delivery to a real mailbox, are not tested.

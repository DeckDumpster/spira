# spira-lc

`spira-lc` is the one program allowed to move lifecycle state. The state machines in the `lifecycle` crate say
which moves are legal; this program holds the store those rows live in, applies each event in one transaction,
and keeps an audit entry for every attempt. It is both a command-line client and a long-running service: in a
running harness every invocation is a thin client that sends its arguments over a Unix socket to
`spira-lc serve`, which is the only process that opens the store. Scripts, the scheduler (`spira-runtime`), the
round driver, the gate, the cockpit and the dwarf-facing `work` client all reach lifecycle state through it.
Beneath it are two stores: the control store (a key-value store with revisions, on SQLite, through the
`state-store` contract) and the planning store (a Dolt SQL server holding each bead's content: title, text,
labels, dependencies).

## Interface

### Programs and units

The crate builds the program `spira-lc` and a library `spira_lc` (the modules `keys`, `sections`, `rc`,
`goodput` and `effect_ledger`, used by the simulator and the scheduler).

| Unit | What it runs |
|---|---|
| `systemd/lc-serve.service` | `spira-lc serve <socket>` as the operator, a user unit of type `notify`; skipped while the control store file does not exist |
| `systemd/spira-lc.service` | `spira-lc serve` as its own system user, for installs that split privileges |
| `systemd/dolt-store-gc.service` | `spira-lc admin-store-gc` |
| `systemd/lc-backup-drill.service` | The restore drill, through `spira/lc-backup.sh` |

### Exit codes

Every verb uses the same four codes, and callers branch on them.

| Code | Meaning |
|---|---|
| 0 | Applied, or the answer is on standard output |
| 1 | No such row |
| 2 | Cannot tell: the store did not answer, the deadline passed, or the command was malformed. Nothing is known about the state. |
| 3 | Refused: the state machine or a guard said no. Standard error names the refusal. |

A few verbs give code 1 a narrower meaning, or never use some codes:

| Verb | Codes |
|---|---|
| `held <id> <kind>` | 0 held, 1 not held (also for no row or an unknown kind), 2 cannot tell |
| `holds <id>` | Prints one kind per line; a bead with no row prints nothing and exits 0 |
| `renew <id> <holder> <lease-until>` | 0 renewed; 1 the row is not `WORKING` under that holder, or there is no row; 3 lost a race, or the deadline does not advance |
| `unclaim <id> <actor>` | 0 released, or the row is not `WORKING` so there is no claim to release; 1 another holder has it, or no such row. The planning store is not written. |
| `deliver ...` | 0 applied; 1 skipped because the bead has no delivery row or the delivery is in the wrong state, with a log line on standard output saying which |
| `certify`, `resubmit` | 0 applied, or the verdict is already recorded; 2 cannot tell; 3 refused, or skipped because the row is in a state the verdict does not apply to |
| `close-epic <id> <reason>` | 0 closed; 3 the bead is not an epic, or a child is not terminal. An epic has no lifecycle row, so only the planning store is written. |
| `content-landed`, `close-on-land` | 0 or 1 as an answer for the first; always 0 for the second |
| `bd-supersede <id> <successor>`, `bd-note <id> <text>` | Write the planning store only; 3 for a self-supersede, a malformed id or an empty note, refused before any write |

There is no off mode: every verb reaches the state machine. `spira-config` reads the `lifecycle_enforce` key
and `SPIRA_LIFECYCLE_ENFORCE` only to refuse a value that says off, naming where it was read; a value that says
on is a warning to remove it.

### Verb families

Primitive verbs read or write one row. Everything else is built from them.

| Family | Verbs | What they do |
|---|---|---|
| Primitive | `show <id>`, `list`, `history <key> [--machine bead\|delivery\|batch]`, `event <machine> <key> --expect S --version N --actor A --kind <json>` | Read a row, list rows, read a row's transitions, apply one event. A bare `list` is refused; ask for `--live`, `--state`, `--ids` or a cursor with `--after ID --limit N`. Filters: `--delivery`, `--repo`, `--hold`, `--bare`. |
| Bead creation | `create-bead <id> [--repo R] [--ready]`, `promote-filed`, `set-repo`, `set-claim-inputs`, `set-carrier`, `dep-add`, `dep-remove`, `delete-bead-row`, `drop-row` | Create the row for a new bead, promote it from `OPEN` to `READY` once filing is complete, and keep the fields the claim decision reads |
| Caller verbs | `hold`, `unhold`, `reply`, `withdraw-ask`, `release`, `holder-dead`, `drop`, `content-on-base`, `supersede`, `deliver`, `certify`, `resubmit`, `resubmit-submitted`, `retip`, `absolve`, `renew`, `phase`, `disposition`, `express`, `takeover`, `takeover-end` | Each reads the row with `show`, then sends one `event` under the state and version it read |
| Caller reads | `state`, `holds`, `held`, `list-held`, `list-state` | One-word and one-line answers for scripts |
| Composed | `close`, `close-epic`, `reopen`, `unland`, `drop-bead`, `unclaim`, `bd-supersede`, `bd-note`, `close-on-land` | Do a lifecycle move and the matching planning-store write in the right order |
| Reconcilers | `reconcile-closed`, `reconcile-asks`, `reconcile-epics`, `reconcile-content`, `requeue-orphans`, `drop-orphans`, `sync-claim-inputs`, `backfill-repo`, `backfill-claim-inputs`, `backfill-history-audits` | Bring one record into line with another; most are dry runs unless given `--apply` |
| Asks | `create-ask`, `show-ask`, `list-asks`, `close-ask --exit answered\|default\|withdrawn --quote Q --actor A [--channel C] [--account T]`, `class-ask <id> --class <json> --actor A` (how an answer is classed: law, a one-off, or a miss), `list-ask-duties-owed`, `open-ask-duty <id>`, `note-ask-answer <id>`, `list-ask-notes-owed`, `settle-ask-note <id>` | The ask records, the follow-through duty each answer is owed, and the note of it on the item it names |
| Duties | `create-duty --owner O --deadline EPOCH --text T [--item I] [--when C]`, `show-duty ID`, `list-duties [--owner O] [--item I] [--state S] [--overdue] [--limit N] [--after ID]`, `change-duty ID [--deadline EPOCH] [--when C] [--text T] [--chat-answer W --account A]`, `close-duty ID --exit done|withdrawn --text T [--chat-answer W]`, `mark-duty ID --as due|overdue`, `duty-deadlines [--through EPOCH] [--limit N]` | What an agent owes; the `duty` tool is their client, and the scheduler's `duties` row sets the two marks |
| Rounds | `cut`, `stage`, `promote`, `land`, `abandon-batch`, `eject-member`, `show-batch`, `batches-of`, `batch-progress`, `rc get\|list\|txn\|lock\|renew\|release` | The batch and delivery rows of a round, and the round driver's own records |
| Mending | `mending pickup\|bind\|event\|mend\|carry\|tips\|sweep\|close-ended\|list`, `mend-watch` | The mending rows |
| Readiness and claims | `claimable`, `publish-readiness`, `mark-rejudge` | What may be claimed now |
| Bias | `bias set <rule>... --actor A`, `show`, `groups`, `clear --actor A` | The operator's order of groups (`issues:<repo>`, `request:<id>`, `epic:<id>`, `label:<label>`), one row; `set` refuses a malformed rule by name; `claimable` carries it, so a claim ranks fresh work by its group's place in it; `groups` counts what each group matches, what is claimable and the longest wait, and names the group the next claim goes to; `bias` (see [spira-world](../spira-world/README.md)) is its caller |
| Incoming hold | `incoming-hold set --owner O --why T --review-by ISO`, `show`, `off`, `lift <id> --actor A` | The switch under which every row born `READY` or `SUBMITTED`, or promoted, is written already held; `world hold-incoming` and `release-incoming` are its callers |
| Conditions and incidents | `condition set\|clear\|ack\|silence\|drop\|list` (each names `--owner`), `incidents raise\|claim\|record\|retry\|list`, `gh-closeout pending\|show\|done\|asked\|failed` | Standing conditions each watcher keeps, incidents awaiting filing, the closing of external issues |
| Desired state | `section get\|list\|snapshot\|apply-spec\|publish-status`, `lock show\|acquire\|renew\|release`, `publish-section lifecycle` | Spec and status sections and locks; JSON answers |
| Content door | `content list\|show\|search\|dep ...\|label ...\|comments ...\|note\|close\|update\|create\|set-state\|kv ...\|remember\|forget\|recall ...`, `plan items\|edges\|children\|inflow\|repo-labels\|watermark\|stamp\|schema` | Reads and an allow-listed set of narrow writes on the planning store, as SQL |
| Work layer | `work <bead> <verb> ...`, `work-request`, `work-exec <id>`, `work-run` | What a dwarf may do, checked against its persona |
| Runtime records | `journal turn\|state\|open-effects\|due\|done\|has-done\|poison\|poisoned\|sweep`, `fact add\|list`, `git-fact put\|get`, `unpublished <repo>`, `watch <prefix> --from-rev N [--wait-ms M]`, `event-seq`, `topics` | The scheduler's journal, per-bead facts, cached git answers, and a change feed |
| Read models | `ops-view <view>`, `ops-refusals`, `ops-transitions`, `ops-bead`, `ops-graph`, `audits`, `dwell`, `stats`, `store-usage`, `ship-status`, `writer-grants`, `plane-bead`, `plane-ejected`, `plane-gate-red`, `planning-watermark`, `skew-check`, `plane-watermarks` | Answers for the cockpit and for watchers |
| Local checks | `check-config`, `cite-check`, `content-landed <repo> <branch> <base>`, `deadline-check`, `deadline lower`, `events` (one event stream's records from VictoriaLogs; `-h`) | Run in the calling process; no store write |
| Administration | `admin-create-store`, `admin-create-beads`, `admin-close-root`, `admin-provision-reader`, `admin-provision-writer`, `admin-ensure-indexes`, `admin-ship-drain`, `admin-store-gc`, `admin-history`, `admin-store-compact`, `admin-restore`, `admin-drill`, `admin-dolt-ship`, `admin-dolt-assemble`, `admin-archive-put`, `admin-backup-times` | Create, maintain, back up and restore the stores; never forwarded to the service |

An unknown verb exits 2 and prints the usage line, which lists every verb with its arguments.

### The work layer

`work <bead> <verb>` is the only way a dwarf touches a bead. The `work` client program binds the bead id and
appends the caller's persona as a trailing `--actor`; the service checks the verb against one table (`ALLOW` in
`work.rs`) that maps each operation to the personas allowed to run it. An operation absent from the table is
refused for everyone.

| Kind | Verbs |
|---|---|
| Bound to the called bead, any persona | `show`, `note`, `submit`, `done`, `blocked`, `file-followup`, `split`, `superseded-by`, `ack`, `logs`, `cite-check` |
| Reads and the operator mailbox, any persona | `ask`, `read`, `list`, `search`, `open-items` |
| Writes to other beads, named personas only | `note-on`, `file` |
| Brokered tools, named personas only | `sop`, `mender`, each with a fixed list of subcommands |

### What an edit records, and the history that left the store

An edit's event holds the columns it changed, before and after, and nothing else of the item. A long text is
held as its change: `notes_added` for a note (the notes before are the notes after less that text), and for a
description the replaced span, as `description_at` (in characters) with `description_cut` in `old_value` and
`description_added` in `new_value`.

`admin-history move` writes every event value over 200 characters to `$SPIRA_ARCHIVE/bead-history` (`--dir`
overrides), reads each file back, uploads it under `archive/` when `SPIRA_LC_BACKUP_URL` names a destination
(an S3 one needs the backup's credentials in the environment), and only then cuts it from the store. The cut
selects the store's database itself, as the live connection selects none. A run that stops partway is finished
by the next; it can be run again at any time, and a run with nothing left cuts 0. `admin-history show <bead-id>`
prints a bead's events with their full values.

### Configuration

Keys are read through `spira-config`. The ones that shape behaviour:

| Key | Use |
|---|---|
| `SPIRA_LC_SOCKET` | The service socket. Non-empty: clients use the service only. Empty: direct mode (see below). |
| `SPIRA_LC_STORE_PATH` | The control store file; must lie inside the instance's workspaces |
| `SPIRA_LC_REQUEST_DEADLINE_MS` | Default deadline of a served request, 1 to 3000 ms |
| `SPIRA_LC_ANSWER_MS`, `SPIRA_LC_WAITING_VERBS` | The answer-time limit, and the verbs exempt from it because they wait by design |
| `SPIRA_LC_MAX_READ_MS`, `SPIRA_LC_LOCK_TTL_MIN_MS`, `SPIRA_LC_HISTORY_RING_BYTES`, `SPIRA_LC_WAL_LINE_BYTES` | Store limits: longest read, shortest lock lease, history size, write-ahead-log size that raises an alarm |
| `SPIRA_LC_ASKERS` | Whether a request's `because` is kept on the changes it makes and its reply names them (`revs`, `seen`). Off: neither is done; nothing else changes |
| `SPIRA_LC_REQUEST_LEDGER_SECS` | How long a write's recorded answer is kept for a resend |
| `SPIRA_SLOW_QUERY_MS`, `SPIRA_SLOW_QUERY_LOG` | Threshold and file of the slow-query log |
| `SPIRA_LEASE_URL`, `SPIRA_LEASE_KEY_FILE` | The active-installation lease and its credential (`src/lease/`); empty URL: none. See [operating](../docs/operating.md#the-active-installation-lease) |
| `SPIRA_LC_BACKUP_URL`, `SPIRA_LC_SHIP_DIR`, `SPIRA_LC_SHIP_SECS`, `SPIRA_LC_SHIP_SNAPSHOT_SECS`, `SPIRA_LC_SHIP_MAX_AGE_SECS` | Off-box shipping of the control store |
| `SPIRA_BEADS_SQL_HOST`, `_PORT`, `_USER`, `_PASSWORD_FILE`, `_WRITER_PASSWORD_FILE`, `SPIRA_DB` | The planning store's SQL server and the reader and writer accounts |
| `SPIRA_VICTORIALOGS_URL`, `SPIRA_METRICS_ENDPOINT`, `SPIRA_OTEL_COLLECTOR_ENDPOINT` | Where transitions, counters and request spans are sent |
| `SPIRA_STACK_MAX_DEPTH`, `SPIRA_PLANE_SKEW_MAX`, `SPIRA_ASK_LABEL`, `SPIRA_INCIDENT_LABEL`, `SPIRA_REPO_MAP`, `SPIRA_HOME_REPO`, `SPIRA_ID_PREFIX` | Claim depth limit, skew guard limit, label names, repository names, bead id prefix |

### Topics

The service publishes four families of retained MQTT topics from the control store and republishes them on
every connect: `bead/<id>/state`, `bead/<id>/sessions`, `incident/<ref>` and `ask/<id>`. `republish-state <id>`
publishes one record's `bead/<id>/state` again, ended or not, and writes nothing. Each entry into `REWORK`,
a second red on a `REWORK` row included, is also published once on `rework/<repo>/<item>` (`unknown` with no
repository), not retained and never republished, as `{from, event, reason, actor, tip, at}`. It also subscribes to
every topic and records the last message per family under `topics/<family>`, which the `topics` verb reads.

`topics [--limit N] [--after <family>]` prints `{"topics": [...], "next": <family or null>}` in family order.
The default page is 2000 records and the largest 10000; `next` is the `--after` of the following page. A record
holds `family`, `retained` (the last publish's retain flag), `mixed` (both flag values have been seen),
`first_seen` and `last_seen` in milliseconds, and `publishers` and `resident`: the names senders stamp as the
MQTT 5 user properties `spira-publisher` and `spira-resident`, at most 16 of each. Only the tap writes these
records, and no verb creates, changes or deletes one. The tap writes at most once every 5 seconds, and rewrites
a record only when something other than `last_seen` changed or `last_seen` is an hour newer than the stored
one, so a listed `last_seen` can trail the last publish by up to an hour. A publish made while the tap is not
subscribed is not recorded.

Once the socket is bound the service publishes `serve/spira-lc`, retained, as `{release, at}`: the release it
runs from and when it started. It is said again at each reconnect to the broker, so a broker that was down at
the start is still told. A failed publish is logged and the service serves regardless.

## State it owns

`spira-lc serve` is the only writer of the control store file at `SPIRA_LC_STORE_PATH`. Values are JSON; each
key has a revision, and a write names the revision it expects.

| Key prefix | Holds |
|---|---|
| `lifecycle/<id>` | The bead row |
| `bias/current` | The operator's order of groups, while one is set |
| `incoming-hold`, `incoming-held/<id>` | The incoming-hold switch while it is on, and each hold it placed until a release settles it (see [spira-world](../spira-world/README.md)) |
| `locks/lifecycle/<id>` | The claim lock. The lock's creation revision is the claim's fencing token, and the row's `lease_until` is read from the lock. |
| `deliveries/<id>`, `batches/<repo>/<id>` (and `/progress`), `batch-ids/<id>`, `batch-members/<bead>/<round>` | Delivery and batch rows and their indexes |
| `asks/<id>`, `mendings/<batch#pass#suite>`, `mends/<bead>/...` | Ask and mending rows |
| `gates/<id>`, `readiness/<id>` | The gate verdict per bead and the published claim decision. A `stopped`, `occupied` or run-out `snoozed` decision never refuses a claim: each ends with no change in the store, and the claim view reads it afresh |
| `events/<rev>` | The audit log: one entry per attempted transition, refusals included |
| `history/<id>/...`, `facts/<bead>/<request>` | Per-bead history entries and facts (attempts, poison, kept logs) |
| `stays/`, `edges/`, `refusals/`, `landed/at/` (each with a cursor) | Tallies folded from the audit log, which answer the `ops-*` views without reading the log |
| `conditions/<owner>/<key>`, `incidents/...`, `gh-closeout/<bead>` | Watcher conditions, incidents, external-issue closings |
| `runtime/...` | The scheduler's journal: state, effects, schedule, done and poison marks |
| `work-requests/<id>` and its index | Recorded work verbs waiting for the scheduler to run them |
| `git-facts/<kind>/...`, `topics/<family>`, `planning/watermark`, `planning-closed` | Cached git answers, the topic tap, and the planning store's high-water mark |

It also writes: the socket; `<run>/lifecycle-cert.log`, one line per
`certify`; the slow-query log; and the shipping directory (`SPIRA_LC_SHIP_DIR`, default `<run>/lc-ship`), where
snapshots and revision-log runs are staged for upload. In the planning store it is the only writer of each
bead's `status` column (`reconcile_content.rs`), derived from the lifecycle row.

## How it works

### Client and service

`main.rs` first handles the verbs that must run in the calling process: `serve`, the administration verbs, the
local checks, and the two caller verbs that need the caller's git checkout (`deliver` and `content-on-base`
gather their proof from git, then send plain events). Everything else goes to `client::try_socket`.

When `SPIRA_LC_SOCKET` is set the client sends the request to the service and has no fallback: a service that is
down is exit 2 with a message naming the socket. When the key is empty the program runs in direct mode and
dispatches in its own process, opening the store itself; test fixtures use this. A configuration that cannot be
read is exit 2.

The wire format is one JSON line in (the argument vector, optionally with a byte count followed by that many
bytes of standard input, a request id and the caller's task name), and one JSON line out carrying the exit code
and the lengths of the standard output and standard error that follow. A body may be at most 16 MiB. The client
waits 5 seconds for an ordinary verb and 12 for the reconciling sweeps.

### The service

`spira-lc serve [<socket>]` opens the control store once, binds the socket with mode
0660 (removing a stale file first), tells systemd it is ready, and serves until `SIGTERM`, after which it drains
running requests for up to 60 seconds and removes the socket.

Each connection gets a thread; the kernel's word on the peer (process id and user id) is read from the socket
and names the caller in logs and spans. A `work` request's persona is the `--actor` the client sends.

Background threads do the rest: a sweep every 5 seconds (alarms, mending expiry, folding the audit log into the
tallies 1000 revisions at a tick), a settler that makes follow-on writes a request owes, a mirror of planning
reads, a committer for content writes, the snapshot and shipping threads, a metrics push every 60 seconds, store
garbage collection, and the MQTT bridge and tap.

The service starts no child process for a request. A work verb that needs to run a program (a brokered tool, or
`submit`, which runs proofs) is recorded as a work request and answered with `queued <id>`; the scheduler takes
it, runs `spira-lc work-exec <id>` under a time bound, and records the exit code and output, which the client
waits for.

### Holding its code in memory

Before it reports ready, `spira-lc serve` raises its soft `RLIMIT_MEMLOCK` to the hard one and locks its code with `mlock2(MLOCK_ONFAULT)`: the program's executable mappings, its read-only mappings, then the loaded shared libraries' executable and read-only mappings, each in address order, until the limit. A page already resident is held at once, any other when first used; no page is read ahead. Its `code` start line carries `code.bytes`, `code.held_bytes` (`VmLck` after the step), `code.held_through` and, when short, `code.held_short_by` (`RLIMIT_MEMLOCK hard=<bytes>`); a failed call is `code.hold_error`. A shortfall never stops the start.

Under the host's limit the first `code.held_bytes` of code, in that order, is held. Without a higher limit the rest is not guaranteed: it can still be evicted and read back from disk. The setting is `LimitMEMLOCK` of the user manager (`user@.service`); no unit here sets it.

### Applying an event

`event` loads the row, calls the machine's `apply`, and commits the new row together with its audit entry in
one transaction that compares the row's store revision. A refusal is also committed, as an audit entry only. A
lost compare is reported as refused ("lost the race to another writer"); the caller reads again.

A caller verb is the same thing with the bookkeeping done: `with_row` reads the row, the verb builds the event
kind from its arguments, and the event goes in under the state and version just read. The actor must be one
word of at most 128 characters; each verb has a default (`sentinel` for holds and releases, `lifecycle-cert`
for `certify`, `operator` for `supersede`, `hel` for `content-on-base`).

### Holds, asks and replies

`hold <id> <poison|ask|wait|manual> [cause] [actor] [--reason R] [--review-by ISO] [--purpose sequence|verify]`
adds a hold. A manual hold must state its purpose and a reason. A wait hold may carry a snooze time.
`unhold <id> <kind>` removes one, and needs `--reason`, `--evidence` and `--evidence-tip` where the machine
demands break-glass.

An ask hold is different: it cannot be removed with `unhold`. An ask is a record of its own (`create-ask`),
tied to the bead it blocks. `close-ask` closes the record and lifts the ask hold on the bead in the same
transaction. An answer also owes the Concierge a duty to check its follow-through: the same transaction records
it as owed, `close-ask` opens it next, and the `duties` task redrives `open-ask-duty` until it exists.
`reply <id> <message-id>` and `withdraw-ask` do the same from the bead's side. `reconcile-asks`
repairs any bead whose ask closed without its hold lifting.

### Certification and delivery

`certify <id> <tip> <pass|red|infra|nothing> [detail]` records a gate verdict. `pass` moves `SUBMITTED` to
`CERTIFIED` with the detail as the gate key and is idempotent on a row already certified at that tip; `red`
sends the bead to `REWORK` with a reason from the closed gate-red vocabulary; `infra` and `nothing` record that
the gate could not judge. `resubmit`, `retip` and `absolve` are the ways a tip is replaced or a red verdict
overridden. `retip` moves only the lifecycle row's recorded tip, not the `spira/<id>` branch ref; `queue resubmit`
moves both. `absolve` refuses unless `<evidence-tip>` equals `<tip>`, the item's exact red tip.

A verdict is recorded only on a row that is `SUBMITTED` at the judged tip, so `certify` first moves the row
towards that where an event can. A `CERTIFIED` row at another tip is sent `Submit` for the judged tip, which
voids the old certification. A `WORKING` or `REWORK` row is left alone and the verdict is skipped (exit 3): the
bead has moved on from the tip that was judged. The one exception is a `pass` whose detail is `queue-submit`,
which may also claim an unheld `READY` or `REWORK` row (never back to a `REWORK` row's ejected red tip), submit a
`WORKING` row and move a `SUBMITTED` row to the judged tip.
A `red` on an `IN_DELIVERY` row is applied and marks the member for ejection. `infra` and `nothing` for a tip
the row does not hold are skipped as stale.

`unpublished <repo>` answers from the record the scheduler last stored with `git-fact put unpublished`; the
service runs no git for it. It prints `forge_tip`, `landing_tip`, `count` and `oldest_arrival`, adds `stale` and
`forge_tip_age_secs` when the record is a minute old or more, and prints `{"declared_unpublished":true}` for a
repository declared to publish nowhere. A repository with no record is exit 2, never a count of zero.

`deliver` has the forms `pr-merged` and `push-delivered`. A bead with no delivery row gets `ContentOnBase`
from `pr-merged` (with proof) and from `push-delivered` (a `CERTIFIED` bead). A bead with a delivery row is in
a round: both send nothing and name its delivery state. The round verbs move delivery rows in bulk, each as
one store transaction that compares every key it read.

`cut <batch-id> --repo R --head H --base B --members id:tip,... --actor A [--parent P] [--round <json>]` first
admits the members: each must have a bead row in `SUBMITTED` or `CERTIFIED` at exactly the named tip, be named
once, and have no delivery that is still `BATCHED` elsewhere or past cutting. It also requires that no batch of
that id exists in any repository. Then, in one transaction, it writes:

- the batch record, born `OPEN` with head, base, optional parent and the member list, and one `MemberAdded`
  audit entry per member;
- the batch-id index and one membership index entry per member;
- for each member, `Deliver` on the bead row (so it is `IN_DELIVERY`), a delivery row started at `QUEUED` (a new
  one, or a fresh one over a row that had `EXITED`), and `Cut` on that delivery row (so it is `BATCHED`);
- an audit entry for every one of those steps.

If any member is not admitted the whole verb is refused and nothing is written. An unexpected refusal of a step
inside the plan is exit 2.

`land <batch-id> --expect S --version V --actor A --sha SHA` applies `FastForward` to the batch row. If the
batch machine refuses, only the refusal's audit entry is written. Otherwise the same transaction also applies,
for every member whose delivery row is still `BATCHED` in this batch, `Delivered` on the delivery row and
`Delivered` on the bead row, both carrying the landed commit and the proof `queue-fast-forward:<member tip>`.
Members that already left the batch are skipped. From `GREEN` the batch ends `LANDED` and each member's bead row
`LANDED`.

`abandon-batch` and `eject-member` work the same way: one batch event plus `Returned` or `Requeued` on each
affected delivery and bead row, so members go back to `CERTIFIED`, `SUBMITTED` or `REWORK` as the bead machine
decides.

### Landed state

A bead is `LANDED` only on proof. `close-on-land <id> [sha]` acts on rows in `SUBMITTED`, `CERTIFIED`,
`IN_DELIVERY` or `LANDED`, sends
`ContentOnBase` with the proof, and removes the bead's branch; it always exits 0. `content-landed` answers
whether a branch's content is already on the base (0 yes, 1 no). The `landed/at/` tally lists the last week's landings by time, each with its repository; `ops-view ops_recent` answers the day's from it and `ops-view ops_landed` the week's.

`ops-transitions` answers from the `moves/` tally, the last day's state changes of each machine it names, so it reads only the changes it prints. A tally that has not yet read the day says it is filling and exits 2. One whose stored position has not advanced for 5 minutes says instead that it is stuck, and why. It starts over only when the server has been away longer than a day.

### Closing and reopening

`close <id> --reason R [--superseded-by ID]` writes the row's terminal event first and the planning store
second, so the store never says closed while the row is live. `reopen <id>` is the mirror: the row takes the
transition its state implies (`SUBMITTED` goes red, `IN_DELIVERY` is returned, `WORKING` is released) and only
then is the store reopened. `drop-bead` refuses while an open bead depends on the target, takes it out of every
unfinished batch, then closes it as `DROPPED`.

### Deadlines and the request ledger

Every served request has a deadline: the configured default, `watch`'s own wait plus 1500 ms, 10 seconds for
sweeps and `work` (`reconcile-content --since-seq` is no sweep: it reads at most 500 events under the default, and
prints `more-events: true` when that leaves it short of the head), and 305 seconds for work verbs that broker a tool. A watch's wait is counted from receipt, so
one taken up late holds only for what is left, and its client waits 2 s past the cut. At the deadline the client gets exit 2
with a deadline message. The worker thread is not killed; it runs on, and the store refuses any write begun
after the deadline, so a late request cannot change state after its caller was told "cannot tell".

A write that carries a request id is answered once. If the same id arrives again within
`SPIRA_LC_REQUEST_LEDGER_SECS`, the recorded answer is returned and nothing is applied twice. Reads are not
recorded.

### Latency accounting

`slow.rs` measures the wall time of every served request and every planning-store query. Each is counted under
its verb, its caller and its task. The caller is found from the peer process: the `spira-lc` client names
nobody, so its `SPIRA_CALLER` variable or its parent process stands in, skipping wrappers and bare
interpreters. Counters are pushed as metrics each minute and returned as JSON by `stats`.

Anything at or over `SPIRA_SLOW_QUERY_MS` is appended to the slow-query log as
`<epoch>\t<verb>\t<caller>\t<millis>\t<shape>`. For a query the shape is the SQL with literals replaced by `?`;
for other events it is a marker: `REQUEST`, `REQUEST-CUT` (the deadline cut it), `WRITER-HOLD` (the store's
writer was held that long), `WAL-RESET-ENDED` and `WAL-OVER-LINE`. A `REQUEST` or `REQUEST-CUT` line goes on
with `waited_ms=`, how much of its time passed before its work began; a re-send answered by an earlier send's
work carries none. A `REQUEST-CUT` line's verb ends `@<name>`: the store phase open at the cut
(`writer_wait`, `commit`, `read`, …), or else, for an `event`, the step of the write then running. A `work` request's lines carry its lane
verb (`work:done`) while it stays counted under `work`; its span names the lane in `spira.subverb`, leaving
`rpc.method` as `work`. A verb whose calls go over
`SPIRA_LC_ANSWER_MS` within a five-minute window logs one line when it goes over and one when it comes back.
`deadline lower` reduces the configured request deadline only if no call in the log window took longer than the
new value.

### Backup and shipping

The service does not upload. A snapshot thread and a shipper thread stage the control store into the shipping
directory: periodic full snapshots and, between them, runs of the revision log. The scheduler's `lc.ship` task
uploads what is staged to `SPIRA_LC_BACKUP_URL`. With that key empty nothing is staged. A gauge reports the age
of the oldest unshipped revision.
`ship-status` never waits on the shipper thread: each tick publishes what it saw, and a publication older than
`SPIRA_LC_SHIP_MAX_AGE_SECS` (or two ticks, if longer) is answered as cannot tell.

`admin-restore --from D --out P` rebuilds a store from a directory holding `snapshot/`, `sum/` and `revlog/`,
taking its newest snapshot and checking it against its sum; `--latest F` restores the latest snapshot's object
and `--snapshot F --revlog D` names the snapshot instead. Each
refuses a gap, a damaged run or an existing output. `admin-drill` restores the uploaded copies into a scratch
directory and compares the result with a fold of the same log. `admin-dolt-ship` and `admin-dolt-assemble` do
the equivalent for the planning store's backup directory (`admin-dolt-assemble --from D --db NAME` reads a
downloaded copy; `lc-backup.sh restore` runs it), `admin-archive-put` uploads one file once, and
`admin-ship-drain` uploads what the shipper has staged, for an installation whose scheduler is halted.
`admin-backup-times` pushes what `lc-backup.sh`'s stamp files say to the metrics store.

`admin-create-beads --prefix P --host H --port N --database D` creates the planning store on a SQL server from
the checked-in schema: the database, its tables and views, the `issue_prefix` setting and one commit, and then
`<SPIRA_DB>/.beads/metadata.json`, written last so that its presence means the store is whole. A database that
already holds the whole store under that prefix is success and is not touched, except that a missing
`metadata.json` is written. A database that holds only part of a store, holds another prefix, or a
`metadata.json` that names another database is refused (exit 3) and nothing is overwritten. Before it creates
anything the verb prints a line on standard error naming the database, so a caller knows that a failure after
that line may have left a partial database of this run's own making.

### The planning store

`db.rs` and `wire.rs` are a small client for the SQL server's wire protocol with a 12-second socket limit and a
10-second query deadline. Reads use a read-only account. Writes go through the content door (`content.rs`),
which accepts only the command shapes in its allow-list and turns each into one transaction under a separate
writer account. The skew guard (`skew.rs`) protects the repair sweeps. Every planning write stamps a sequence number, the
planning watermark, in both stores; a sweep such as `drop-orphans` runs only while the two copies agree to
within `SPIRA_PLANE_SKEW_MAX`, so that a store restored from an older backup is not "repaired" against a newer
one.

## How it fails

| What the caller sees | Trigger | What clears it |
|---|---|---|
| Exit 2, "store not running", naming the socket | The service is down and `SPIRA_LC_SOCKET` is set | Start `lc-serve.service`; there is no fallback |
| Exit 2 at `serve` start | The control store file is missing or outside the instance's workspaces, a required key is unset, or the store is already open elsewhere | `admin-create-store`, fix the key, or stop the other opener |
| Exit 2 with the deadline message | The request outlived its deadline | Retry. A write with a request id is safe to resend. Repeats show in the slow-query log as `REQUEST-CUT`. |
| Exit 3, `refused: <Refusal>` | The state machine refused the event | See the refusal table in [lifecycle](../lifecycle/README.md) |
| Exit 3, "lost the race to another writer" | The row changed between read and write | Read again and resend |
| Exit 3 on a bare `list` | It would read every row | Use `--live`, `--state`, `--ids` or `--after ID --limit N` |
| Exit 3 on `dep-add` or `dep-remove` typed by hand | These are internal verbs | Use the bead tool's dependency command |
| Exit 3 on a `work` verb | The persona is not allowed the operation | Run it as a persona the allow table names |
| Exit 3 on a claim: "judged not claimable", "another claim's lock is live", "the holder's claim lock has lapsed" | The readiness record, a live lock, or a lapsed lease | Wait for the holder to finish, or for the scheduler's sentinel task to send `HolderDead` for a dead holder |
| Exit 3 on `close`, `drop` | An ask hold stands, an open bead depends on it, or an externally filed bead has no named outcome | Answer the ask, close the dependents, or give a recognised close reason |
| Content write refused naming a key | No writer account is provisioned | `admin-provision-writer` |
| "the row is handed back but the store reopen failed" | The lifecycle half of `reopen` succeeded and the planning-store half did not | `reconcile-content` brings the store into line |

A request cut at its deadline leaves a log line when the worker finally finishes. A planning-store outage makes
content verbs answer exit 2 while lifecycle verbs keep working, since they need only the control store.

## How it is tested

Unit tests are in every module. The caller and composed verbs run against an in-memory world (`world.rs`) that
implements the three traits the verbs are written against (`Machine` for the primitives, `Bd` for planning
reads, `Content` for content writes), so their ordering and refusals are tested without a store. Store code
runs against the in-memory backend of `state-store` and a counting backend that asserts how many transactions a
verb makes. The serve path has tests for the wire format, deadlines and the request ledger. A golden replay keeps the store-backed rows equal to a fold
of the machine. Log shipping and metrics use the fakes in `spira-otel`.

The larger modules keep their tests in a `tests/` directory beside the module (`sections/tests/`,
`serve/tests/`, `control/store/rounds/tests/`), with a shared rig at the root of that directory and one file
per feature. A new feature adds a file and its `mod` line, so two features landing together do not edit the
same test file.

Integration tests (feature `integration`) spawn the real binary: every store verb against a real control store
file, resident memory after a burst of connections, compaction after
a stop, the MQTT bridge and tap, content writes against a real Dolt server, writer retry, the backup drill
script against stubs, and a 20-day comparison of landings with git history that runs only in rounds.

Not covered by this crate's own tests: the units' start and stop ordering, and the upload half of shipping,
which belongs to the scheduler's task.

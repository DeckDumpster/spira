# loom

`loom` is the harness's web endpoint: an HTTP server that shows where work stands (beads by state,
rounds, stuck beads, dwarves, systemd units) as HTML pages and JSON. It exists so that the state of the
harness can be read from a browser without a terminal, at a cost bounded by time and not by the number of
viewers. It writes nothing to any store; its one write is what the operator says on a question, a mail reply
(see "Answering a question" and "Asking back"). It reads the control store through
[`spira-store`](../spira-store/README.md) and [`store-view`](../store-view/README.md), the cockpit's snapshot
files through `cockpit-ops`, the scheduler's status over its socket, systemd through `systemctl` and the
`runtime` bus connection, the declared unit set through `spira-desired-state`, and the metrics and log stores
through `tsd` and `spira-otel`. It is started by `spira-loom.service`. The group is described in
[Stores](../docs/components/stores.md).

## Interface

The program is `loom`. With `--print-config` it prints the configuration it resolved and exits; otherwise it
serves. The unit `spira-loom.service` runs `spira/loom.sh`, which loads the harness configuration and executes
`loom` from `PATH`; the unit is ordered after the store server, restarts always, and logs to `<run>/loom.log`.

| Exit | Meaning |
|---|---|
| 0 | `--print-config` printed, or the server stopped itself because its configuration changed. |
| 1 | The configuration does not resolve, the async runtime could not start, or serving failed. |
| 2 | The listen address could not be bound. |

Every route but `POST /beads/<id>/answer` is a `GET`, and every response carries `Cache-Control: no-store`. "Cockpit document" below means
the lifecycle snapshot the scheduler keeps under `$XDG_RUNTIME_DIR`; `cockpit/snapshot` is the collector's
`KEY='VALUE'` snapshot, retained on the broker.

Every HTML page, including one that only says why there is nothing to show, carries the same tab bar (`shell::SECTIONS`), with the number of questions open (`?` when it cannot be read). A question's page keeps a link back to `/waiting` stuck to the top, and once answered says how many questions are left.

| Route | Serves | Data from |
|---|---|---|
| `/` | The overview: a folded repositories group (open totals on its header; a row per repository with work, the idle ones behind one row), the state pipeline, live rounds with one progress bar each, dwarves, and folded sections below. With `?repo=<name>` the page is narrowed to that repository. With `?fragment` it returns the same content as JSON for in-place refresh. | The cockpit document; the progress retained on the `round/` topics; `cockpit/snapshot` and the scheduler's status for work in flight; the held units reading. |
| `/stuck`, `/api/stuck` | One row per bead that moved in the last 24 h or is past its state's 95th-percentile dwell, a bar per state, stuck rows first. A read that fails is named with its error and the rest is shown; 503 only when all three fail. | Store reads `ops-transitions`, `ops-view ops_dwell`, `ops-view ops_dwell_p95`. |
| `/beads/<id>` | One bead's timeline and the rounds it was in; for an id that is an ask, the question: its text with commands in copy blocks, what has been said on it, and the answer and ask-back forms or how it closed. | Store read `ops-bead <id>`; the cockpit document for rounds; for an ask, `show-ask <id>`, the program calls `spira-lc content show|comments <id> --json`, and the question's mail. |
| `POST /beads/<id>/answer` | Sends the operator's answer, or his question back. | The same. |
| `/waiting` | "Waiting on you": the rows the ops pane heads WAITING ON YOU, oldest first, with each recommendation and held item, and whether he asked something back. Every page's tab bar and top bar link to it with the count. | The cockpit document; the mail boxes for recommendations. |
| `/rounds` | Rounds of the harness repository in the last 24 h, then the batches of the other repositories: each one's open batch and its five newest closed ones. | `list --batches --window 86400` (projection, else store); for other repositories, the directories under `<run>/queue/`, the projection's open and ended batch views, `closed-pr*` archive files and `local-verdict` in the repository's queue directory. |
| `/rounds/spira/<id>` | One round: members, passes, the suite table of each pass, and the tail of the selected pass log (`?log=<name>`, default newest). | `list --batches --batch <id>`; pass logs under `<run>/vm-results/`. |
| `/rounds/spira/<id>/log` | The tail of one pass log as plain text (last 120 lines within 48 KiB). | The same. |
| `/api/rounds/spira/<id>` | The round and its parsed pass logs as JSON. | The same. |
| `/rounds/<batch>` | The last 256 KiB of a round's log; refreshes every 5 s while the round runs. | The cockpit document names the log file. |
| `/rounds/<repo>/<batch>` | One batch of another repository: members, the local check's verdict, and the continuous-integration run with its jobs, failing step and first error lines. Falls back to the round as the cockpit document has it. | The projection; `broker read run-jobs <repo>/<run>` as a child process; the cockpit document. |
| `/factory` | A static page (`src/factory.html`) that draws the factory floor from the API below. | Compiled in. |
| `/api/factory` | The factory floor: every state of the bead, batch, ask and mending machines as a belt, the legal moves as edges, stations, queues with their configured limits, and sensors. | See "The factory floor" below. |
| `/units`, `/api/units` | Every systemd user unit, folded into families, with a verdict, a strip of recent runs, success rates over 24 h and 7 days, durations and schedule. | `systemctl --user`, the declared unit set, a week of `unit-run-dbus` rows from the metrics store. |
| `/dwarves`, `/api/dwarves` | The dwarves running now: persona, model, bead, phase, turns, lease, recent activity. | `cockpit/snapshot`; store read `list --state WORKING` for phases. |
| `/goodput`, `/api/goodput` | The ops summary line and its section rows. | `cockpit/snapshot`. |
| `/api/ops` | The collector's `SP_*` keys with ages, loop times, halt and drain state, and whether the sentinel timer is active. | `cockpit/snapshot`; the scheduler's status; `<run>/world.halted` and `<run>/world.draining`; the user manager; the cockpit document for the claim keys. |
| `/api/lifecycle` | The lifecycle view, its age, a stale flag, and work in flight. | The cockpit document; `cockpit/snapshot`; the scheduler's status. |
| `/api/states` | Every lifecycle state with its count, edges with hourly rates, and beads. | The cockpit document. |
| `/shots/<bead>/<tip>/<file>.png` | A screenshot recorded for a bead at a commit. | `<run>/shots/<bead>/<tip>/<file>`. |

| Config key | Meaning |
|---|---|
| `SPIRA_LOOM_ADDR` | Listen address; the default is `127.0.0.1:8788`. Answers are taken only while it is loopback. |
| `SPIRA_OPERATOR_LOGIN` | The tailnet login an answer is taken from; empty (the default) takes none. |
| `SPIRA_MAIL`, `SPIRA_MAIL_MUTE`, `SPIRA_OPERATOR_ACTOR` | The mail root, whether delivered mail is already seen, and the name an answer is sent under. |
| `SPIRA_LOOM_BUDGET_MS` | The deadline on one store read or one child process behind a request. |
| `SPIRA_LOOM_CACHE_S` | How long a built answer is held (default 15). |
| `SPIRA_RUN`, `SPIRA_RUNTIME_SOCKET`, `SPIRA_PATH` | The run directory, the scheduler's socket, the path child processes run with. |
| `SPIRA_METRICS_ENDPOINT` | The metrics store; optional. |
| `SPIRA_VICTORIALOGS_URL` | The log store; required. |
| The factory limit keys (`factory::LIMIT_KEYS`) | Eleven keys, such as `SPIRA_MAX_LIVE_DWARVES` and `SPIRA_CERTIFY_PAR`, read fresh on each factory build and shown as queue limits. |
| `SPIRA_LOOM_TICK` | Seconds between checks for a configuration change; below 1 counts as 1. |
| `SPIRA_LC_BIN`, `SPIRA_BROKER`, `SPIRA_UNITS_INSTALL`, `SPIRA_SYSTEMCTL` | Environment overrides: the programs it runs. |

`XDG_RUNTIME_DIR` must be set. Each request is pushed to the metrics store as one run of component `loom`
whose operation is the first path segment; the push happens after the response.

## State it owns

None of its own on disk; an answer is a message in the maildirs `mail` owns. `families.conf` is a source file compiled into the units page: one rule per line (`session`,
`named` or `system`, a glob where `*` is anything and `#` one digit, and a family label). In memory `loom`
holds:

| Held | For how long |
|---|---|
| Each `list --batches` answer, by its arguments | `SPIRA_LOOM_CACHE_S`; after a failed refresh the last good answer is served with the error. |
| The built factory floor | `SPIRA_LOOM_CACHE_S`; a failed build is not held. |
| The `/api/ops` snapshot | 5 s. |
| The units reading | Until the user manager signals a unit change (see below). |
| A week of unit executions | Topped up from the metrics store; rows older than a week are cut. |
| Continuous-integration detail, per batch | 60 s. |
| Parsed pass logs, per file | Until the file's size or modification time changes. |
| One `store_view::Projection` | The life of the process. |

## How it works

**Answering a question.** The answer is the reply mail already carries: a message with `In-Reply-To` naming
the question's mail, delivered to the asker's mailbox with `X-Spira-Channel: loom`. The `mail.answers` task
closes the ask, lifts the item's hold and records his words with channel `loom`; `loom` closes nothing
itself. "Take the recommendation" sends the ask's recorded default (the newest revision's, else the
question's). A question whose text has lines numbered from 1 gets a field per number, sent as one numbered
answer after any empty ones are named. The reply's Message-ID is derived from the ask, so a second send
delivers nothing, unless
the first was given up on with the question still open. The page shows which steps of applying it have
failed, from the reply ledger.

**Asking back.** A question can be asked back on without closing it. "Ask back" mails his words to whoever
asked, or to the Concierge (see "Asking back" in [mail](../mail/README.md)); the question stays open and
keeps its hold. The page shows what is said on it in order, a reply's `X-Spira-Default` replaces the
recommendation, and until a reply arrives the list, the page and the ops pane say "you asked something
back". While it waits, the page reloads itself unless something is being typed. An empty message or a
failed send shows the error and keeps the text. The same words sent twice before anyone replies are one
message.

**Who may answer.** The same rules cover answering and asking back. `tailscale serve` publishes `loom` to the tailnet and names the signed-in user in
`Tailscale-User-Login`. An answer is taken only when that equals `SPIRA_OPERATOR_LOGIN`, the listener is
loopback, and the request did not come from another site's page (`Sec-Fetch-Site`, else `Origin` against
`Host`). A refusal says why and writes nothing. A dwarf's tool hook refuses it an HTTP client that sends the
header or names the answer route's URL. This is not proof against another process on the machine, which can send the
header; each answer is recorded with its words and channel. Reading needs no login.

**Bounded cost.** Three rules bound what a request can cost. Every store read and every child process has the
budget as a deadline; a child is killed at the deadline. Built answers are held for a time and shared by all
viewers, so ten open tabs cost one build. Nothing runs when nobody is looking, except the projection's watch
and the unit-change follower.

**Store reads.** On first use `loom` builds one projection, loads it, and starts a thread that keeps it
current by watch. `list` reads that the projection can answer are answered by it; a stale projection is that
read's error and is not replaced by a store call. Other reads go to the store server through `LcClient`,
bounded by the budget. One verb, `content`, is not served on the socket, so `loom` runs the `spira-lc` program
for it.

**Snapshot pages.** The overview, `/api/states`, the dwarves and the goodput line are drawn by `cockpit-ops`
functions from the snapshots the cockpit already writes, so the web page and the terminal pane show the same
thing. The top bar of every page shows the release, the world, the dwarf count and the snapshot's age; a
snapshot older than 60 s is labelled stale. HTML pages reload themselves on a meta refresh of 15 to 60 s.

**Units.** A take lists unit files and their properties with three `systemctl --user` calls, reads the
declared unit set (the desired-state composite's units, else `units-install --list-enable`, held once read),
and tops up the execution history from the metrics store in pieces of one day. Unit names are folded into
families by `families.conf`, else by template name. Each row gets a verdict: failing, late, never ran, fixed
and awaiting a run, running, healthy, disabled, or one-off. A timer-driven unit is late when its last success
is older than three of its usual intervals, where the interval is the median gap of at least three runs.

A take stands until the user manager signals a change; `loom` follows those signals on its bus connection.
While it cannot follow them, the page says so and a take stands for the cache time only. Two seconds after a
take the history is read once more, because a run is stored only after the signal that announced it. The
overview never waits for a take: it shows the held reading with its age and starts at most one refresh behind
it.

**The factory floor.** One build makes these reads at once: the four machines' graphs (`ops-graph`), the bead
and batch transitions (`ops-transitions`), `list --live`, `list --batches`, `list-asks`, `mending list --live`
and `stats` from the store; the release records under `<run>/release/`; 24 h of transition counts from the log
store; the `admission` and `cert-pass` rows from the metrics store; and one observation by the
page's own wait code (`src/waits.rs`). Belts and edges come from the machines' graphs, so a state added to a
machine appears without a change here. The tables in `src/factory.rs` hold names only (stations, components,
queues, known blind spots); every number is read. A read that failed is named in the answer's errors and its
numbers are null; only a failed graph read fails the build.

**Other repositories' batches.** The list never starts a child process. The detail page asks the `broker` for
the run's jobs, waits at most 250 ms, and answers with what it holds: fresh detail, held detail marked as
refreshing or stale, "loading", or "unavailable" with the error. The fetch continues in the background.

**Configuration changes.** `loom` pins its configuration at start. Every tick it checks the modification time
and size of the configuration file (the last layer of `SPIRA_TOML`); when the file moved it resolves the
configuration again, and if the result differs from what it pinned, or no longer resolves, it shuts down
cleanly and systemd restarts it.

**Marked child processes.** A source test scans the crate for places that run another harness program and
requires each to carry a `FORK-EDGE:` reason within two lines, so a hot read cannot become a process launch
unnoticed.

## How it fails

| What is seen | Trigger | What clears it |
|---|---|---|
| `loom: SPIRA_VICTORIALOGS_URL is unset; refusing to start …` | The log store is not configured. | Set the key. |
| `loom: XDG_RUNTIME_DIR is unset; refusing to start …` | No user runtime directory. | Run under the user manager. |
| `loom: cannot listen on <addr>: …`, exit 2 | The address is in use or invalid. | Free or change `SPIRA_LOOM_ADDR`. |
| `loom: config changed (old → new) — exiting for restart` | The configuration file changed a pinned value. | Expected; the unit restarts it. |
| HTTP 503 `<what> unavailable: … — is the scheduler running?`, refreshing every 10 s | The cockpit document cannot be read. | Start the scheduler. |
| HTTP 503 with `spira-lc <verb> over its N ms budget` or `… exited N: …` | A store read ran over budget or failed. | The store recovers, or raise the budget. |
| `round records unavailable: …` on `/rounds` | The round list could not be read and none is held; the other repositories' batches are still shown. | The store recovers. |
| `cannot tell` beside a repository on `/rounds` | The projection could not vouch for that repository's batches. | The projection is confirmed again. |
| A stale label in the top bar or beside a list | A snapshot older than 60 s, or a failed refresh serving the last good answer. | The collector or the store recovers. |
| `not following unit changes (…)` on `/units` | The bus connection was lost or never opened. | Restart `loom`; meanwhile units are retaken every cache period. |
| `unit-run: metrics-store-no-series: …` on `/units` | The metrics store holds no execution row for the week. An empty window is reported as an error, not as all clear. | The unit-run recorder writes again. |
| HTTP 400 `not a bead id` / `not a round id` | An id with characters outside letters, digits, `-`, `.` (and `_` for rounds). | Correct the id. |
| HTTP 404 `no such bead` / `no such round` / `no such pass log` | Nothing by that name. | Use an id from a list page. |
| `loom: store views not loaded at boot: …` in the log | The store was not answering at first use. | The watch thread loads when the store returns. |

## How it is tested

Unit tests in `src/asks.rs` and `src/lib.rs` cover answering against a temporary maildir: the reply `mail.answers` reads,
the refusals, a second send, numbered parts, asking back and the question page. The rest were deleted to be rewritten
beside logic in crates with few dependencies. `tests/no_fork_edges.rs` is the source scan for unmarked child processes, with a planted site as its positive
control. Not covered: a real
systemd manager, a real metrics or log store, a real `broker`, and the pages in a browser.

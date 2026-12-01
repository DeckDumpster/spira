# Cockpit

The cockpit is everything the operator looks at and types into. The harness runs without anyone watching, so
its state has to be put somewhere a person can read at a glance, and the questions it raises have to wait
somewhere that does not scroll away. This group holds those surfaces: a tmux layout with a session pane, a
mail pane and an ops pane; the collector and the ops document that feed the panes; the status line under
each client session; the tools that answer or close a question; and two review flows (code review draws and
design review) that go through an external web reader.

Three terms are used throughout. The Concierge is the operator's long-lived agent session: a client
started with a composed brief, the one session the operator talks to. An ask is a question or decision the
harness is waiting on the operator for; it is a bead, it is mailed to the operator, and it places an ask hold
on the work bead it concerns so that work does not proceed until it is answered. The Margin reader is an
external web application in which the operator reads documents and comments on line ranges.

## The layout

There are two tmux servers. The layout server (tmux's default socket) holds the sessions the operator
attaches to. The Concierge runs on a separate socket, so rebuilding or killing the layout never ends the
Concierge's session.

`cockpit.sh` is the one command the operator runs to get a cockpit. It checks whether the layout is intact
(every session in `COCKPIT_SESSIONS` exists, the `cockpit` session exists, and the first session's first
window carries the tagged dashboard panes). If intact, it starts the Concierge if needed
(`concierge.sh start`), runs `layout ensure`, makes sure the session pane is attached to the Concierge, and
attaches. If not, it runs `rebuild`, which builds everything from an empty server and verifies each
property. `cockpit.sh status` only reports; `cockpit.sh resume` also lifts a reboot drain.

The window `rebuild` produces has three panes, and these are the only programs the layout starts:

| Pane | Position | Runs | Started by |
|---|---|---|---|
| Session pane | Top-left | `concierge.sh here`: a nested tmux client attached to the Concierge's server | `rebuild`, `layout up`, or `cockpit.sh` when the pane is found detached |
| Mail pane | Bottom-left, optional | The `COCKPIT_MAIL` command, when its program is installed | `layout up`; respawned by `layout ensure` |
| Ops pane | Full-height right column | `lc-view tui 15` | `layout up`; respawned by `layout ensure` |

Two other terminal programs in this group are built and shipped but started by nothing: `panel` (a list of
asks, insights, notifications and alerts with one-key acts) and `health` (a text rendering of
`<run>/cockpit.env`). Neither occupies a pane. Each runs only when someone starts it by hand.

Dashboard panes are found by a tmux pane option, `@cockpit`, set to `health` (the ops pane) or `mail`, never
by index. A separate `cockpit` session links the first windows of the `brain` and `hunk` sessions so one
attached client can switch between the Concierge and the diff reviewer; `cockpit/remote/cockpit-remote`
builds that session and `cockpit/remote/cockpit` dials it from another machine over SSH.

Healing is done by `layout ensure`, run as `cockpit-ensure.service`. The scheduler's `cockpit.ensure` task
decides when. Once a minute it reads, without starting a program: the tmux server processes, their direct
children and the tmux clients (pid and start time, from `/proc`); whether `<run>/cockpit.down` exists; the
modification times of `<release>/bin/lc-view` and `<release>/bin/layout`; and the six configuration values
for pane sizes, the mail command, mouse, clipboard and the idle-client limit. It starts the unit on its
first tick, when that observation differs from the one the last start ran against, or when the last start
is older than the idle-client limit. So a killed pane, a new client, a new release or a changed setting
each cause one pass, and a failed pass is not repeated until something observed moves.

A pass over a healthy layout is one tmux read and no writes. `layout down` leaves the marker so a
deliberately removed dashboard is not rebuilt. `layout ensure` also installs tmux hooks that touch
`<run>/cockpit.moved` whenever a session closes or is renamed, a window is unlinked, an option is set or a
window's layout changes; that stamp is read by the `reconciler` crate's cockpit check, not by
`cockpit.ensure`.

## The Concierge session

`concierge.sh` owns the Concierge's lifetime. `start` composes the brief: the Concierge rune (the persona
prompt) with its placeholders filled, followed by the statute book in force. It refuses to start on a
missing rune, an empty statute book or an unfilled placeholder. It then writes a launcher script and starts
the client inside a tmux session on the concierge socket, as a transient systemd unit so it outlives the
caller. A previous session is resumed when its recorded id and transcript are still present.

`start` is careful about a second holder of the same session, because two clients on one transcript corrupt
it:

| Situation | Exit |
|---|---|
| Already running | 0 |
| The recorded session is held by a client with no terminal, and recovery was not requested | 3 |
| The session is held elsewhere on a terminal, or another process holds its remote-control name | 4 |
| Resume failed although the transcript is intact | 5 |
| Any other failure to start | 1 |

`concierge.sh wake "<text>"` types a line into the Concierge's prompt. It looks at the pane twice, a moment
apart, and exits 75 without typing when the input line is not empty or the cursor moved, so it never
interleaves with the operator's typing. `status`, `attach`, `here`, `brief` and `stop` do what they say. The
scheduler's `concierge.ensure` task starts `concierge.service` (`concierge.sh start`) when the session is
gone or one of its inputs changed.

Signals reach the Concierge as broker topics, each published by the component that owns the fact, and
arrive in the session as channel events from the [`spira-sub`](../../spira-sub/README.md) plugin; no file
or pane carries them. The session-start hook (`spira/hooks/session.sh`) tells a Concierge session which
filters to hold: `watch/#`, `ask/#`, `mail/concierge/#`, `alarm/#`, `round/#`, `session/+/age/#` and
`test/+/red` delivered at once, and `pr/#` and `issue/#` in ten-minute batches.

## What feeds the panes

Nothing a pane runs gathers data. All reading happens inside the scheduler, on three cadences:

1. Every 5 seconds, 60 seconds and 600 seconds a tier task calls `cockpit_collect::tiers::observe` with that
   tier's probes. A probe reads one aspect of the system and returns `KEY=value` pairs. Each runs under its
   own timeout. A probe that fails or overruns has two possible answers. If it has answered before in this
   process, its fragment is `stale` and carries its last good values with the time they were read. If it
   has never answered, its fragment is `error` or `timeout` and carries no values, except the keys
   `probes::unread_keys` names for it (the `drift` probe's two), which are published as `?`.
2. The task's publish effect calls `tiers::publish`, which writes the tier's keys and merges all tiers into
   `<run>/cockpit.env`, the snapshot other readers parse: the web dashboard (`loom`), the `watchtower`
   sweep, the status line and `lcgather`.
3. In the same 5-second and 60-second tiers, `cockpit_ops::lcgather` reads the control store (lifecycle
   rows, the round in flight, the asks) and the live dwarves, and writes the ops document, `snapshot.json`,
   in the runtime directory.
4. `lc-view` in the ops pane repaints when that file is replaced. It derives a `View` from the document and
   draws it as a foldable tree. `loom` draws the same `View` as a web page.

A reader always knows how old its data is: the document is touched on every pass even when unchanged, and
the pane marks it stale after five minutes without a touch. A value that could not be read is shown as `?`,
never as zero.

## The status line

Each client session shows a one-line status under its prompt. The client runs `ctx-meter line` on every
refresh, so that command starts nothing and measures nothing. It records that the session exists, then
prints a status file the scheduler prepared: context size against three thresholds, growth per turn, the
archivist's progress, the account's rate-limit windows, and a short segment summarising what the harness
has in flight. The scheduler's `ctx.status` source rewrites a session's status file when its transcript
record or archivist state changes, and the collector refreshes the in-flight segment on every publish. If
the status file is more than 60 seconds old the line says so instead of showing old figures.

## Answering and closing asks

An ask reaches the operator as mail and as a row in the ops pane's `decide` section. There are three ways it
is ended from the cockpit as it runs:

| Path | Tool | Effect |
|---|---|---|
| The operator answers by mail | The mail client; `aerc/accept-default.sh` replies with the ask's stated default in one key | The reply lifts the hold |
| The Concierge relays an answer given in conversation | `reply <bead> "<text>"` | Comment on the bead, threaded mail answer, hold lifted, a live dwarf on the bead is told |
| The ask no longer applies | `resolve <bead> "<reason>"` | The ask bead is closed with its evidence and its hold withdrawn. Refused for a work bead |

The `panel` program can also close an ask as the operator and lift its hold, when someone runs it.

The scheduler closes asks on its own in two cases, reusing the `resolve` library: an ask whose stated
clearing condition has become true (`asks.moot`), and an ask carrying a verification command that now passes
(`asks.verify`).

## Reviews through the Margin reader

Two programs put text in front of the operator in the reader and track what comes back. Both go through
`margin-client`, the only code that knows the reader's routes.

`cr` reviews standing code. It draws a unit (a module, a trait with its implementors, a boundary between
crates, a script with its program, or a persona's hooks), weighted towards unreviewed, depended-on and
recently changed code and rotated across kinds. The Concierge writes its own reading, `cr seal` posts the
unit's files with that reading held back, the operator comments and publishes, and `cr` records the
findings and a coverage ledger.

`design-review` posts one wiki page as a document and posts each later revision as a new version of it, so
comment threads survive edits.

## Members

| Crate or script | What it is | Document |
|---|---|---|
| `cockpit-ops` | The layout (`layout`, `rebuild`), the ops pane (`lc-view`), the ops document's reads, `reply` / `resolve`, and the unstarted `health` renderer | [cockpit/ops/README.md](../../cockpit/ops/README.md) |
| `panel` | A terminal list of asks, insights, notifications and alerts with one-key acts. Started by nothing; no pane shows it | [cockpit/panel/README.md](../../cockpit/panel/README.md) |
| `cockpit-collect` | The probes and the tier machinery that produce `cockpit.env` | [cockpit-collect/README.md](../../cockpit-collect/README.md) |
| `ctx-meter` | The status line and the context and rate-limit figures behind it | [ctx-meter/README.md](../../ctx-meter/README.md) |
| `cr` | Code review draws, from pick to findings | [cr/README.md](../../cr/README.md) |
| `margin-client` | The client library for the Margin reader | [margin-client/README.md](../../margin-client/README.md) |
| `design-review` | Posting a design page to the reader and versioning it | [design-review/README.md](../../design-review/README.md) |
| `cockpit.sh` | The operator's entry point: attach, heal or rebuild | This document |
| `concierge.sh` | Start, resume, attach to, wake and stop the Concierge session | This document |
| `cockpit/tmux-env.sh` | Removes a client session's identity variables from a tmux server's environment | This document |
| `cockpit/remote/` | The `cockpit` session that links the Concierge and the diff reviewer, and the dialer for it | This document |
| `cockpit/panel-run.sh` | Launcher that gives `panel` its environment. Called by nothing | [cockpit/panel/README.md](../../cockpit/panel/README.md) |
| `cockpit/verify-asks.sh`, `cockpit/moot-sweep.sh`, `cockpit/db.sh` | Shell forms of the two ask sweeps and their shared database helper. Called by nothing; the scheduler tasks do this work | This document |
| `aerc/` | Example mail client configuration and the accept-default key | This document |

Units: `systemd/cockpit-ensure.service` (oneshot, `layout ensure`) and `systemd/concierge.service` (oneshot,
`concierge.sh start`). Neither has a timer; each is started by a scheduler task.

## Contracts with other groups

| Other group | Contract |
|---|---|
| [Runtime](runtime.md) and [runtime tasks](runtime-tasks.md) | The scheduler is the only process that gathers. It runs the three `cockpit-tier-*` tasks, writes `cockpit.env` and the ops document through this group's libraries, keeps status files current (`ctx.status`), and starts the two units (`cockpit.ensure`, `concierge.ensure`). The `reconciler` crate reads `<run>/cockpit.moved` and the installed tmux hooks in its cockpit check. `SPIRA_RUNTIME_COCKPIT_TIER_WRITE` turns the writing off on a scheduler that must not write. With no scheduler, panes show stale or missing data and say so |
| [Stores](stores.md) | Every bead and lifecycle read or write goes through `spira-store`: over the store's socket where a verb is served, through the `spira-lc` program otherwise. Subprocess sites are marked `FORK-EDGE:` and each crate's `no_fork_edges` test refuses an unmarked one. In the other direction, `loom` renders the ops document and `cockpit.env` as web pages using `cockpit_ops::lcview`, `lctui`, `sections` and `health` |
| [Lifecycle](lifecycle.md) | An ask hold is lifecycle state. `reply`, `resolve` and `panel` lift it only through lifecycle verbs (`reply`, `close-ask`, `withdraw-ask`), never by editing a row |
| [Messaging and law](messaging-and-law.md) | Asks are found and answered as mail carrying `X-Spira-Work-Bead`, `X-Spira-Kind` and `X-Spira-Default` headers. The Concierge's brief embeds the statute book, and `panel` enacts statutes through `rule.sh` |
| [Detection and repair](detection-and-repair.md) | `rebuild` prints `watchd status`. `watchtower` parses `cockpit.env` with `cockpit_ops::health`. When run, `panel` lists the watchdog's conditions and may acknowledge or silence them, never close them |
| [Dwarves and work](dwarves-and-work.md) | The collector's probes read live dwarves and slots. `reply` tells a live dwarf holding the bead about the answer. The archivist reads `ctx-meter env` |
| [Configuration and releases](configuration-and-releases.md) | Every key is resolved through `spira-config`. Pane commands and units run binaries from `<release>/bin`, and `layout ensure` refuses to run from anywhere else. `release session-hook install` registers `ctx-meter line` as the client's status-line command, and `concierge.sh start` runs it first |
| [Simulator](simulator.md) | The simulator calls `lcgather::publish_once` to produce an ops document for a simulated world |
| The Margin reader (external) | Reached only through `margin-client`, with a base URL and a token file that have no defaults |

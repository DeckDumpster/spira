# Cockpit

The cockpit is everything the operator looks at and types into. The harness runs without anyone watching, so
its state has to be put somewhere a person can read at a glance, and the questions it raises have to wait
somewhere that does not scroll away. This group holds those surfaces: a tmux layout with a session pane and
an ops pane; the collector and the ops document that feed the panes; the tools that answer or close a
question; and two review flows: code review draws, which go through an external web reader, and design
review, in a claude.ai doc.

Three terms are used throughout. The Concierge is the operator's long-lived agent session: a client
started with a composed brief, the one session the operator talks to. An ask is a question or decision the
harness is waiting on the operator for; it is a bead, it is mailed to the operator, and it places an ask hold
on the work bead it concerns so that work does not proceed until it is answered. The Margin reader is an
external web application in which the operator reviews whole code and comments on line ranges; nothing else is
posted there.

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

The window `rebuild` produces has two panes, and these are the only programs the layout starts:

| Pane | Position | Runs | Started by |
|---|---|---|---|
| Session pane | Left column | `concierge.sh here`: a nested tmux client attached to the Concierge's server | `rebuild`, `layout up`, or `cockpit.sh` when the pane is found detached |
| Ops pane | Full-height right column | `lc-view tui 15` | `layout up`; respawned by `layout ensure` |

One other terminal program in this group is built and shipped but started by nothing: `health` (a text
rendering of the cockpit snapshot). It occupies no pane and runs only when someone starts it by hand.

Dashboard panes are found by a tmux pane option, `@cockpit`, set to `health` (the ops pane), never
by index. A separate `cockpit` session holds a linked copy of `brain`'s first window, and is what the
operator attaches to; `rebuild` creates it.

Healing is done by `layout ensure`, run as `cockpit-ensure.service`. The scheduler's `cockpit.ensure` task
decides when. On a look it reads, without starting a program: the tmux socket's identity; the
modification time of `<run>/cockpit.moved`; whether `<run>/cockpit.down` exists; the modification times of
`<release>/bin/lc-view` and `<release>/bin/layout`; and the four configuration values for the ops pane
width, mouse, clipboard and the idle-client limit. It starts the unit on its first tick, and afterwards
only when that observation differs from the one the last start ran against. So a killed pane, a new
client, a new release or a changed setting each cause one pass, and a failed pass is not repeated until
something observed moves.

A pass over a healthy layout is one tmux read and no writes. `layout down` leaves the marker so a
deliberately removed dashboard is not rebuilt. `layout ensure` also installs tmux hooks that touch
`<run>/cockpit.moved` whenever a session closes or is renamed, a window is unlinked, an option is set, a
window's layout changes, a pane's process ends or a client attaches or detaches (`client-attached` is the
session hook that also resizes, so it carries the touch too). That stamp and the tmux socket's identity
(inode and change time, none when a connect is refused) are what `cockpit.ensure` reads; it does not
read `/proc`. Nothing rebuilds a missing tmux server or session unasked: the operator runs `cockpit.sh`
or `rebuild`.

## The Concierge session

`concierge.sh`, a shim over the [`concierge`](../../concierge/README.md) program, owns the Concierge's
lifetime. `start` composes the brief: the Concierge rune (the persona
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
interleaves with the operator's typing. The faint example the client shows on an empty line does not count
as text. `stop` returns once the client has ended. `status`, `attach`, `here` and `brief` do what they say. The
scheduler's `concierge.ensure` task starts `concierge.service` (`concierge.sh start`) when the session is
gone or one of its inputs changed.

Signals reach the Concierge as broker topics, each published by the component that owns the fact, and
arrive in the session as channel events from the [`spira-sub`](../../spira-sub/README.md) plugin; no file
or pane carries them. The session-start hook (`spira/hooks/session.sh`) tells a Concierge session which
filters to hold: `watch/#`, `ask/#`, `mail/concierge/#`, `alarm/#`, `round/#`, `session/+/age/#`,
`test/+/red`, `duty/concierge/#`, `review/#`, `rework/#` and `release-run/#` delivered at once, and `pr/#` and `issue/#` in
ten-minute batches.

## What feeds the panes

Nothing a pane runs gathers data. All reading happens inside the `cockpit-snapshot` program, on three cadences. A probe
computes only keys a reader uses: the ops pane, a Loom page, the watchtower sweep, or a
program that parses the snapshot.

1. Every 5 seconds, 60 seconds and 600 seconds a tier of `cockpit-snapshot` calls `cockpit_collect::tiers::observe` with that
   tier's probes. A probe reads one aspect of the system and returns `KEY=value` pairs. Each runs under its
   own timeout. A probe that fails or overruns has two possible answers. If it has answered before in this
   process, its fragment is `stale` and carries its last good values with the time they were read. If it
   has never answered, its fragment is `error` or `timeout` and carries no values.
2. The tier's publish calls `tiers::publish`, which writes the tier's keys and merges all tiers into
   the snapshot published retained on `cockpit/snapshot`, which other readers take from the broker: the web
   dashboard (`loom`), the `watchtower` sweep, `doctor`, `ready.sh` and `lcgather`.
3. In the same 5-second and 60-second tiers, `cockpit_ops::lcgather` reads the control store (lifecycle
   rows, the round in flight, the asks) and the live dwarves, and writes the ops document, `snapshot.json`,
   in the runtime directory, with the working beads' log tails beside it in `tails.json`.
4. `lc-view` in the ops pane repaints when either file is replaced. It derives a `View` from the document and
   draws it as a foldable tree. `loom` draws the same `View` as a web page.
   `health once [rows [cols]]` prints that same tree once, at the size asked, from the same document and
   the pane's saved fold state.

A PROGRAMS line names each program that is stopped: a source or worker the scheduler hosts, and the
broker's own unit, asked of the unit manager. Loom's overview draws the same lines.

The pane's last section, COST, is what the units that ended in the last hour used: processor time and disk
bytes for Spira's own, sessions, tests and builds, as total/per bead being worked, or totals alone when none is.
`unit-run` reads each unit's counters once, as it ends, and publishes the sums retained on `cost/units`.
A service still running is not in them. The request's live count of file and folder operations is not delivered: no counter a unit ends with gives
them, so they show `?`.

A reader always knows how old its data is: each file is written only when what it shows changes (a heartbeat
or a repeated rate-limit reading is written only before the copy on file would mislead), and one
gone unwritten is as old as the scheduler says its writer is overdue. The pane says so after five minutes. A
value that could not be read is shown as `?`, never as zero.

## Answering and closing asks

An ask reaches the operator as mail and as a row in the ops pane's `decide` section. The same section
lists, first, each worktree a reaper refused because it has no bead row and no holder record; the row goes
when the tree is held, dropped (`hel hand-tree hold|drop <name>`) or gone. There are two ways it
is answered or closed from the cockpit as it runs. The operator answers the Concierge in the session pane;
the mail is read with `mail read operator` or any Maildir client on `<mail>/operator`:

| Path | Tool | Effect |
|---|---|---|
| The Concierge relays the operator's answer, or the ask's stated default | `reply <bead> "<text>"` | Comment on the bead, threaded mail answer, hold lifted, a live dwarf on the bead is told |
| The ask no longer applies | `resolve <bead> "<reason>"` | The ask bead is closed with its evidence and its hold withdrawn. Refused for a work bead |

With no one acting, an open ask is withdrawn once its work item is landed, superseded or dropped
(`content.close`), and an ask carrying a verification command that now passes is closed (`asks.verify`).

## Reviews

Two programs put text in front of the operator and track what comes back: `cr` for code, in the Margin
reader, and `design-review` for designs, in a claude.ai doc. The Margin reader is for whole-code reviews and
nothing else; `cr` reaches it through `margin-client`, the only code that knows its routes. Each
review's life is said on the retained topic `review/<id>` (`<id>` is `cr`'s review number or
`design-review`'s page key): opened, each comment, the end of the operator's pass, and the verdict. The
Margin source publishes the operator's Margin comments. A doc's comments reach nothing on their own, so the
Concierge reads them at the verdict, and `design-review verdict` refuses a review whose last comment read
is not the one the store records.

`cr` reviews standing code. It draws a unit (a module, a trait with its implementors, a boundary between
crates, a script with its program, or a persona's hooks), weighted towards unreviewed, depended-on and
recently changed code and rotated across kinds. The Concierge writes its own reading, `cr seal` posts the
unit's files with that reading held back, the operator comments and publishes, and `cr` records the
findings and a coverage ledger.

`design-review` opens one wiki page for review in a claude.ai doc.

## Members

| Crate or script | What it is | Document |
|---|---|---|
| `cockpit` | The crate `cockpit/ops` (`cockpit-ops`). The layout (`layout`, `rebuild`), the ops pane (`lc-view`), the ops document's reads, `reply` / `resolve`, and the unstarted `health` renderer; plus the tmux scripts | [cockpit/ops/README.md](../../cockpit/ops/README.md) |
| `cockpit-collect` | The probes and the tier machinery that produce the cockpit snapshot | [cockpit-collect/README.md](../../cockpit-collect/README.md) |
| `concierge` | The program behind `concierge.sh`: starts, rotates, wakes and stops the Concierge session | [concierge/README.md](../../concierge/README.md) |
| `ctx-meter` | Duration and clock-time formats, write-by-rename and the client's project-directory name | [ctx-meter/README.md](../../ctx-meter/README.md) |
| `cr` | Code review draws, from pick to findings | [cr/README.md](../../cr/README.md) |
| `margin-client` | The client library for the Margin reader | [margin-client/README.md](../../margin-client/README.md) |
| `design-review` | Opening a design page for review in a claude.ai doc | [design-review/README.md](../../design-review/README.md) |
| `worker-surfaces` | Runs the scheduler's effects for the operator's surfaces: reviews, mail wakes, cockpit and Concierge reads. | [README](../../worker-surfaces/README.md) |

Units: `systemd/cockpit-ensure.service` (oneshot, `layout ensure`) and `systemd/concierge.service` (oneshot,
`concierge.sh start`). Neither has a timer; each is started by a scheduler task.

## Scripts

| Script | What it is | Document |
|---|---|---|
| `cockpit.sh` | The operator's entry point: attach, heal or rebuild | This document |
| `concierge.sh` | Start, resume, attach to, wake and stop the Concierge session | This document |
| `cockpit/tmux-env.sh` | Removes a client session's identity variables from a tmux server's environment | This document |

## Contracts with other groups

| Other group | Contract |
|---|---|
| [Runtime](runtime.md) and [runtime tasks](runtime-tasks.md) | The `cockpit-snapshot` program (unit `spira-cockpit-snapshot`) is the only process that gathers: it publishes `cockpit/snapshot`, writes the ops document and the `slots` rows through this group's libraries, and keeps the pulse the readers of its liveness ask. The scheduler starts the two units (`cockpit.ensure`, `concierge.ensure`). `cockpit.ensure` reads `<run>/cockpit.moved` and the tmux socket. `SPIRA_RUNTIME_COCKPIT_TIER_WRITE` turns the writing off on an instance that must not write. With no `cockpit-snapshot`, panes show stale or missing data and say so |
| [Stores](stores.md) | Every bead and lifecycle read or write goes through `spira-store`: over the store's socket where a verb is served, through the `spira-lc` program otherwise. Subprocess sites are marked `FORK-EDGE:` and each crate's `no_fork_edges` test refuses an unmarked one. In the other direction, `loom` renders the ops document and the cockpit snapshot as web pages using `cockpit_ops::lcview`, `lctui`, `sections` and `health` |
| [Lifecycle](lifecycle.md) | An ask hold is lifecycle state. `reply` and `resolve` lift it only through lifecycle verbs (`reply`, `close-ask`, `withdraw-ask`), never by editing a row |
| [Messaging and law](messaging-and-law.md) | Asks are found and answered as mail carrying `X-Spira-Work-Bead`, `X-Spira-Kind` and `X-Spira-Default` headers. The Concierge's brief embeds the statute book |
| [Detection and repair](detection-and-repair.md) | `rebuild` prints `watchd status`. `watchtower` parses the cockpit snapshot with `cockpit_ops::health`. |
| [Dwarves and work](dwarves-and-work.md) | The collector's probes read live dwarves and slots. `reply` tells a live dwarf holding the bead about the answer. |
| [Configuration and releases](configuration-and-releases.md) | Every key is resolved through `spira-config`. Pane commands and units run binaries from `<release>/bin`, and `layout ensure` refuses to run from anywhere else. `concierge.sh start` runs `release session-hook install` first |
| [Simulator](simulator.md) | The loop world reads the operations pane's queue section |
| The Margin reader (external) | Reached only through `margin-client`, with a base URL and a token file that have no defaults |

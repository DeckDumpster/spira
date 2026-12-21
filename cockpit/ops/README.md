# cockpit-ops

`cockpit-ops` is the operator's on-screen surface. The cockpit is a tmux layout: one window with the
operator's session pane filling the left column and a full-height ops pane down the right.
This crate builds that layout from nothing, heals it while it runs, draws the ops pane, and provides the
two tools an agent uses to answer or close a bead an operator is waiting on. It is called by the root
`cockpit.sh` script, by the `cockpit-ensure.service` unit, and by tmux itself (the ops pane's command). Its
library is linked by `spira-runtime` (which runs the reads behind the ops pane and uses the resolve logic),
by `loom` (which draws the same view as a web page), by `watchtower` and by the simulator. It calls tmux,
the lifecycle store (`spira-store`), the `mail` library, and `ctx-meter`.

## Interface

Six programs are built from one library (`cockpit_ops`).

| Program | Verbs | What it does |
|---|---|---|
| `layout` | `up [--window <target>]`, `down`, `status`, `ensure` | Creates, removes, reports or heals the dashboard panes of a window |
| `rebuild` | (none), `probe`, `--force`, `-h` | Builds the whole cockpit from an empty or dead tmux server |
| `lc-view` | `tui [secs]`, `once` | The ops pane: draws the scheduler's lifecycle document |
| `reply` | `<bead-id> "<text>" [--default "<new default>"]` | Records an answer in a bead's comment thread and lifts its ask hold |
| `resolve` | `<bead-id> "<reason>"`, or `--ask <ask-id> --chat-answer "<words>" --account "<what you did>"` | Closes an ask bead with its evidence, or as the operator's answer from chat, and lifts the hold it placed |
| `health` | `once [rows [cols]]` | Prints the ops pane's tree once, from the scheduler's lifecycle document and the pane's saved fold state. Nothing in the harness starts it |

`reply` and `resolve` read their text from standard input when it is given as `-` (in the chat form, one of the words and the account).

`layout up`, `down` and `status` act on one window. Without `--window` it is the window of the pane the
command runs in (`TMUX_PANE`), else the window of the first pane whose current command is `claude`, else
`cockpit:2`. `ensure` takes no window: it visits every window that carries a cockpit.

`health once` prints one frame for a pane of `rows` by `cols`; 0 or an omitted value means the real size, read from the terminal
of standard output, input or error, then from `LINES` and `COLUMNS`, then 24 by 80. It draws what `lc-view once` draws, with the saved
fold state under `<run>/lcview/ui.json` when it resolves.

`lc-view` modes: `tui` is the interactive pane (default repaint every 15 seconds); `once` prints one frame.

Keys in `lc-view tui`:

| Key | Effect |
|---|---|
| `j` `k`, arrows | Move the selection |
| `Tab`, `Shift-Tab` | Jump to the next or previous top-level section |
| `l`, right | Open the selected node, or step into it when it is already showing |
| `h`, left | Collapse the selected node, or move to its parent |
| `Enter`, space | Cycle the node through AUTO, OPEN and COLLAPSED |
| `a` | Reset the selected node to AUTO |
| `A` | Reset every node |
| `PageUp`, `PageDown`, mouse wheel | Scroll |
| left click | Select the row, cycling it if it has children |
| `Enter`, space or a click on a repository row | Narrow the whole pane to that repository |
| `f` | Return the pane to all repositories |
| `q` | Quit |

Library entry points used by other crates:

| Module | Used by | For |
|---|---|---|
| `lcgather` (`gather_fast`, `gather_slow`, `write_document`, `publish_once`) | `spira-runtime` | Reading and writing the ops document |
| `narrow` (`view_of`, `elsewhere`) | `loom` | The view narrowed to one repository |
| `lcview` (`Snapshot`, `View`, `view`, `read_document`, `read_fresh_claim`, `claim_keys`) | `loom`, `spira-runtime` | The document's shape and everything derived from it |
| `lctui` (`tree`, `layout`) and `sections` | `loom` | The navigable tree and the registry of its sections |
| `layout::Conf` | `spira-runtime` (`cockpit.ensure`) | The cockpit's configuration, as `layout` resolves it |
| `resolve` (`work_beads`) | `spira-runtime` | The work beads an ask names |
| `lcio` (`answer`, `client`) | `spira-runtime` | Reads from the store over its socket |
| `health::{ages, goodput, inflight, model}` | `loom`, `watchtower` | Parsing and ageing the cockpit snapshot |

Configuration keys read:

| Key | Read by | Meaning |
|---|---|---|
| `SPIRA_RELEASE` | all | The release every pane's `PATH` is built from; `layout` refuses without it |
| `SPIRA_RUN` | all | The run directory for markers, logs and the pane's view state |
| `COCKPIT_CWD` | `layout`, `rebuild` | Working directory of new sessions and panes |
| `COCKPIT_RIGHT_PCT` | `layout` | Width of the ops pane, in percent |
| `COCKPIT_CLIENT_IDLE_SECS` | `layout` | Seconds after which an idle tmux client is detached; 0 disables it |
| `COCKPIT_MOUSE`, `COCKPIT_CLIPBOARD` | `layout` | Whether `ensure` turns tmux `mouse` and `set-clipboard` on |
| `COCKPIT_SESSIONS` | `rebuild` | The sessions `rebuild` creates; the first one holds the dashboards |
| `COCKPIT_DB`, `SPIRA_DB` | `reply`, `resolve` | The beads database; must hold a `.beads` directory |
| `SPIRA_MAIL` | `reply` | The mail root searched for the open ask |
| `XDG_RUNTIME_DIR` | `lc-view` | The runtime directory holding the ops document |

Environment-only seams: `TMUX_BIN` (the tmux program), `LAYOUT_BIN`, `WATCHD_BIN`, `COCKPIT_CONCIERGE` (the
path of `concierge.sh`), `CONCIERGE_SOCKET` (default `concierge`), and `SPIRA_DEV_RENDERER`.

What runs where. The layout starts exactly one dashboard program, `lc-view tui 15` in the ops pane; the
session pane runs `concierge.sh here`. No pane, unit or
script starts the `health` program; it prints the ops pane's tree and can be run by hand, and
its library modules are what other crates use.

Units and callers: `cockpit.sh` runs `rebuild` and `layout ensure`. `systemd/cockpit-ensure.service` runs
`layout ensure` as a oneshot, and the scheduler's `cockpit.ensure` task starts that unit. On a look
(the first after a two-minute boot delay, then when a watched input changes or its unit ends, at least a
minute apart) the task reads, without starting a program:

| Observed | Source |
|---|---|
| The tmux server socket: inode and change time, none when a connect is refused | `<TMUX_TMPDIR or /tmp>/tmux-<uid>/default` |
| The change stamp's modification time | `<run>/cockpit.moved` |
| Whether the down marker exists | `<run>/cockpit.down` |
| The modification times of two binaries | `<release>/bin/lc-view` and `<release>/bin/layout` |
| Four configuration values | `COCKPIT_RIGHT_PCT`, `COCKPIT_MOUSE`, `COCKPIT_CLIPBOARD`, `COCKPIT_CLIENT_IDLE_SECS` |

It starts the unit on its first tick, and afterwards only when that observation differs from the one the
last start ran against; elapsed time starts nothing. A failed run is not retried until an observed input
moves. The task reads no `/proc`; a change that ends
no process reaches it through the stamp.

## State it owns

| Path | Writer | Format |
|---|---|---|
| tmux pane option `@cockpit` | `layout` | `health` or `mail`: the role of a dashboard pane. The session pane carries none |
| tmux window option `@cockpit_up` | `layout up` / `down` | `1` while a window holds a cockpit |
| `<run>/cockpit.down` | `layout down` | A timestamp line; its presence says the dashboards were removed on purpose |
| `<run>/cockpit-heal.log` | `layout ensure` | One timestamped line per repair |
| `<run>/.cockpit-heal-stamp` | `layout ensure` | Empty; its modification time rate-limits rebuild attempts |
| `<run>/cockpit.moved` | tmux hooks installed by `layout ensure` | Empty; touched whenever the tmux layout changes. Read by `cockpit.ensure` |
| `<run>/lcview/ui.json` | `lc-view tui` | The operator's folds, selection, scroll and chosen repository, written by rename |
| `$XDG_RUNTIME_DIR/spira-cockpit/snapshot.json` | `lcgather::write_document`, called inside the scheduler | The ops document: one JSON `Snapshot`, its log tails left empty |
| `$XDG_RUNTIME_DIR/spira-cockpit/tails.json` | `lcgather::write_document` | The log tails of working beads, by bead id; `read_document` puts them in the `Snapshot` |

`reply` and `resolve` own no files; they write comments, mail and lifecycle events through other crates.

## How it works

### The layout

A dashboard pane is identified by its `@cockpit` tag, never by its index, because tmux renumbers panes when
one dies. The tag is derived from what the pane is running: `pane_role` reads the pane's process and its
direct children from `/proc` and matches the executable name by position in argv (`lc-view` or `health` for
the ops pane). A substring of the whole
command line is never used, so a session whose prompt merely mentions a dashboard program is not taken for
one. The command tmux recorded when the pane was created is not used either: it survives a respawn, so a
pane whose program was swapped would keep its old role. The session pane is the first untagged pane.

`layout up` requires the target session to exist. It re-derives every tag, reopens the session pane with
`concierge.sh here` if none is left, kills every tagged pane, then splits the ops pane off the whole window
(so it gets the full height); the session pane keeps the whole left column. Every pane command carries a prefix
that sets `SPIRA_RELEASE`, `PATH` and `XDG_RUNTIME_DIR`, because a tmux pane inherits the server's
environment, not the caller's. It then marks the window `@cockpit_up`, installs resize hooks that keep the
ops pane at `COCKPIT_RIGHT_PCT`, and applies the mouse and clipboard options. The ops pane is never
narrower than 45 columns, or half the window when the window is narrower than that allows.

`layout down` kills the tagged panes and writes `cockpit.down`. The marker matters because "no dashboard
panes" is also what a crash leaves behind; `ensure` rebuilds from nothing only when the marker is absent.

`layout ensure` is the healing pass. It refuses to run unless it is the binary installed at
`<release>/bin/layout`, so a copy built elsewhere never adopts the operator's live panes. It makes one tmux
invocation that returns every pane with its tags and geometry, the clients, the server's global environment
and the global hooks. From that single read it:

1. removes the client-session identity variables from the server's environment and pins the configuration
   path there if missing (`tmux_env`), so a new pane does not believe it is a child of another session;
2. installs the change hooks (`spira_config::cockpit_hooks`) that touch `cockpit.moved`;
3. detaches clients idle longer than `COCKPIT_CLIENT_IDLE_SECS`;
4. writes only the options that differ from the configured mouse, clipboard and window-size settings;
5. judges each cockpit window with `window_is_healthy`: tags match what runs, one ops pane at full height, a
   session pane, an active pane, and an ops pane started no earlier than the modification time of `<release>/bin/lc-view`,
   the binary it runs.

A healthy window gets no further tmux call beyond its resize hooks. A pane still tagged `mail`, from a
cockpit built before the mail pane left, is killed, and the session pane takes its rows. An unhealthy window is repaired pane by
pane: duplicate ops panes closed, a missing ops pane cut back in, a short ops pane rebuilt at full
height, a stale one respawned. If the session pane itself is gone, `ensure` runs `up`, at most once per
cooldown. If no cockpit window exists anywhere and there is no down marker, it runs `rebuild`, also once
per cooldown. `ensure` prints nothing when nothing was wrong and always exits 0.

### Rebuild

`rebuild` assembles a cockpit from an empty server, in an order that matters:

1. Server. `tmux list-sessions` classifies the server as up, absent, unusable (socket path too long) or
   wedged (holds its socket but does not answer). A wedged server's process is found by the inode of its
   listening socket in `/proc/net/unix`, never by pattern-matching command lines. It is killed (TERM, then
   KILL) only when it has no live descendants, or with `--force`. An orphaned socket file is removed.
2. Sessions. Each name in `COCKPIT_SESSIONS` is created if missing, and the server environment is scrubbed.
3. Dashboards. `layout up --window brain:0` is run as a child process.
4. Session pane. If the untagged pane is neither running a client with an appended system prompt nor
   attached to the concierge socket, it is respawned with `concierge.sh here`.
5. Linking. The `cockpit` session is created holding a linked window of `brain:0`; one that already holds
   it is left alone, so attached clients stay. `layout ensure` unlinks from `cockpit` any window it borrows
   from a session other than `brain`.
6. Verify. Each property is checked and printed as `ok` or `FAIL`: the server answers, every session
   exists, the session and ops panes exist, `cockpit` links `brain:0`, the ops pane
   has rendered at least one non-blank line (polled up to 60 seconds), and the session pane is composed.
7. Watchers. `watchd status` is printed.

`rebuild probe` reports the same facts and changes nothing.

### The ops pane

`capacity` is the builder's sign-ins as the collector published them: one row each, under its kind when there
is more than one, with a header that carries the counts and the tightest sign-in. It folds like any section
and stays under the banner while the rest scrolls.

The pane gathers nothing. The scheduler runs two groups of reads in its own process, through
`lcgather::Env`: a fast group (lifecycle rows, rounds, asks, live dwarves, VM runs, log tails, configuration)
and a slow group (the state machine's edges and dwell times, and 24-hour counts).
The fast group also names the registered repositories and reads the last week's landings (`ops-view ops_landed`). Each group keeps its last
answer in a `Held`, so a source that fails shows its last good value with the error named.
`write_document` merges the two and writes `snapshot.json` only when what it shows differs from the last
write apart from clock fields. The log tails go to `tails.json`, so a dwarf's growing log rewrites only that
small file. The document's age is that of the later write of the two.

A WORKING row's heartbeat (its `lease_until` and `updated_at`) and a probe that reads an account's windows
again (its `observed_at`) do not rewrite the document by themselves. It is rewritten when the written lease has
under half its length left, or a minute after a renewed account's written observation, the precision of the age
shown; `write_document` returns that
time and the scheduler runs the tier again by then. So the written lease is never later than the store's, and
never runs out while the store's is live. A heartbeat never changes the written `updated_at`, so it does not
reorder RECENT.

A repeated reading means the same roster, and for each account the same name, percents, resets and
seconds-to-full. The written full-at time stays with the written observation, so "full in" can read up to about a
minute low until the next write. A reading with
new seconds-to-full, which the probe computes for each new observation once it has an estimate, is a change
and rewrites the document.

`lcpane::run` is the pane's loop. It waits up to one second for input, then repaints when the inode or length
of either file changed, when `secs` have passed, or after a key, click or resize. Each repaint reads the
document, ages it against the clock (`aged`), derives a `View` (`lcview::view`: every count, grouping and
ordering), and lays it out with `lctui::layout`. The loop starts no program, thread or store connection, and
writes only `ui.json`. A document untouched for more than 300 seconds is flagged in the frame, and more
severely after 900 seconds.

`lctui` presents the view as a tree in which every line is a node. A node with children is in one of three
modes: AUTO (sized to the space left), OPEN (shown whole) or COLLAPSED (its own line only). In AUTO the
frame gives up detail in a fixed order, least important first: recent landings, holds, refusals, blocked
beads and drift thin out; then the state machine drops idle transitions, then empty states; the round and
the "now" sections are never cut. Lines are truncated to the pane width, never wrapped.

`narrow` makes the repository table and narrows the view. Each open item counts in one column: an item
with an `ask` hold is "on you" and nothing else, and an epic (`OPEN`) is in none. Narrowed, another
repository's beads, rounds, questions and builders are left out; what names no repository stays, marked
`[no repo]`, and figures no one repository owns (capacity, hourly rates, refusals) are marked `[all repos]`.
The table itself stays whole. It lists the repositories with something open
or landed in the last day; the rest sit behind one "N more with nothing open" row. Folded, its header says the
open totals. A column that was not read is left out and its source named, once.

`sections::SECTIONS` declares the top-level sections (`capacity`, `decide`, `repos`, `drift`, `rounds`, `round`, `epics`,
`now`, `inflight`, `state`, `blocked`, `refused`, `holds`, `recent`) once. The terminal pane and loom's web
page both draw the same tree over the same `View`, and `sections::violations` reports any section drawn on
one surface and not the other.

The claimable queue is answered from this document too: `claim_keys` produces the `SP_NEXT*`, `SP_READY` and
`SP_SLOTS_READY` keys, and `with_claim_keys` replaces any copy of them in a cockpit snapshot body. A document
older than 60 seconds yields no claim keys, so a reader shows `?`.

### reply

`reply` first looks for an open ask about the bead: the newest mail in the `operator` or `concierge` mailbox
whose `X-Spira-Work-Bead` header names the bead and whose `X-Spira-Kind` is `question` or `decision`. It
then adds the text as a comment through the store's content verb. What follows depends on the ask:

| Situation | What `reply` does |
|---|---|
| An open ask, no `--default` | Sends the text as a mail reply threaded to the ask (`In-Reply-To`), which lifts the hold; copies it to the operator's mailbox as a revision |
| An open ask, `--default <d>` | Records `Default: <d>` on the ask's tracking bead and mails the operator a revision carrying `X-Spira-Default`; the ask stays open |
| No open ask | Runs `spira-lc reply <bead> answer-<bead> claude` to lift an ask hold |

In every case it then delivers the text to a live dwarf holding the bead
(`bead::claimdesc::notify_live_dwarf`).

### resolve

`resolve` closes ask beads only. It asks the lifecycle store whether the id is an ask on the ask machine,
reads the bead's `work-bead:<id>` labels, and checks whether the id has a lifecycle row. A bead with a row
that is not an ask is a work bead and is refused. Otherwise it closes the bead through
`spira_store::lifecycle_row::close` as actor `claude`, then lifts the hold the ask placed: `close-ask --exit
withdrawn` for an ask on the ask machine, or `withdraw-ask <work-bead> claude` for each labelled work bead.
The record of an ask closed this way reads `WITHDRAWN`: the operator did not answer it.

Every answer of his is classed: `--becomes <slug>` (law; `-- enact …` or `-- point …` enters the ruling in
the same step, and the question's words become its case), `--one-off "<why>"`, or `--was-governed-by <slug>`
(a ruling had already answered it: a miss, and a repeat with a defect against the finder when the ruling had a
case). The flags go on the chat close, or alone on an answer already recorded by any route. The finder's
rulings are printed for the closer to judge. An answer with no class counts as a one-off with no reason. The
answer is recorded first, so a failed ruling write or finder run loses nothing and is reported.

When he answered in chat, `resolve --ask <ask-id> --chat-answer "<his words>" --account "<what you did>"` records
that instead. It issues `close-ask --exit answered --channel chat` with his words alone as the quote and `claude`
as the closer, which lifts the hold and closes the bead with `ask answered: <words>` followed by the account. Only
then does it close the bead's lifecycle: closing the bead of an open ask withdraws it, and a withdrawn ask takes
no answer. It is for executing an answer he gave, never a session's own judgement (`law-only-the-operator-closes-his-ask`);

## How it fails

Messages are quoted from the code; `<...>` marks a value filled in at run time.

| Trigger | What is printed | Exit | What clears it |
|---|---|---|---|
| `layout`: `SPIRA_RELEASE` unset | `cockpit: SPIRA_RELEASE is not set — the launcher sets it to the release the running system executes, and every pane's PATH is built from it` | 1 | Setting `SPIRA_RELEASE` in the caller's environment |
| `layout`: `SPIRA_RUN` empty | `cockpit: SPIRA_RUN is unset or empty — refusing to guess a runtime directory` | 1 | A non-empty `SPIRA_RUN` |
| `layout`: run directory cannot be created | `cockpit: runtime directory <run> is not writable` | 1 | A writable run directory |
| `layout`: unknown action | `usage: layout up [--window <target>] \| down \| status \| ensure` | 1 | A listed action |
| `layout up`: the window's session does not exist | `no tmux session for '<window>'` | 1 | Creating the session; `rebuild` does |
| `layout up`: the session pane could not be reopened | `cockpit: could not restore the session pane` | 1 | tmux accepting the split on a later run |
| `layout up` or `ensure`: `concierge.sh` not at `<release>` or `<repo>` | `cockpit: concierge.sh not found (SPIRA_RELEASE='<release>', SPIRA_REPO='<repo>'; tried: <paths>)` | 1 from `up`; logged by `ensure` | `concierge.sh` present at one of the tried paths |
| `layout down`: no untagged pane in the window | `cockpit: no session pane in <window> — run 'layout up' to restore it` | 1 | `layout up` |
| `layout ensure`: the running binary is not `<release>/bin/layout` | `cockpit: ensure refused — this is a copy, not the installed layout binary; run <release>/bin/layout ensure` | 0 | Running the installed binary |
| `layout ensure`: tmux is not installed | Nothing printed; `cockpit-heal.log` gets `headless install: no tmux, nothing to heal` | 0 | Not a failure |
| `layout ensure`: a window's repair failed | Nothing printed; the log gets `<window>: REPAIR FAILED — <error>` | 0 | The next `ensure` tries again |
| `layout ensure`: the from-nothing rebuild failed | Nothing printed; the log gets `rebuild FAILED — <error>` | 0 | The next `ensure` after 60 seconds |
| `rebuild`: unknown argument | `rebuild: unknown argument '<arg>'` | 64 | A listed argument |
| `rebuild`: `COCKPIT_SESSIONS` does not resolve | `rebuild: <configuration error>` | 2 | The key resolving |
| `rebuild`: tmux reports the socket file name too long | `rebuild: the socket path is unusable — 'tmux list-sessions' says the file name is too long.` then `rebuild: that is TMUX_TMPDIR, not the server. Nothing here can fix it; shorten the path.` | 2 | A shorter `TMUX_TMPDIR` |
| `rebuild`: the wedged server has live descendants and `--force` was not given | `rebuild: REFUSING to kill pid <pid> — it still holds <n> live process(es).` followed by three lines naming `ps --ppid <pid> -o pid,etime,args` and `--force` | 3 | `rebuild --force`, or the descendants exiting |
| `rebuild`: the server outlived KILL | `rebuild: pid <pid> survived KILL — cannot continue` | 1 | The process being gone |
| `rebuild`: a session could not be created | `rebuild: could not create session '<session>'` | 1 | tmux accepting `new-session` |
| `rebuild`: the `layout up` child failed | `rebuild: layout up failed` | 1 | Whatever `layout up` printed above it |
| `rebuild`: a verify check failed | The `FAIL` lines, then `rebuild: <n> check(s) failed — the cockpit is NOT fully rebuilt` | 1 | Each `FAIL` line names the property to restore |
| `lc-view`: unknown mode | `usage: lc-view tui [secs] \| once (unknown: <mode>)` | 2 | A listed mode |
| `lc-view`: `XDG_RUNTIME_DIR` unset or empty | `lc-view: XDG_RUNTIME_DIR is unset — there is no runtime directory to read the document from` | 1 | The variable set; `layout` puts it in the pane command |
| `lc-view`: the document is missing or does not parse | The frame is the one line `lc-view: cannot read <path>: <error> — is the scheduler running?` (or `lc-view: <path>: <parse error> — …`) | stays up in `tui` | The scheduler writing the document; the pane repaints when the file changes |
| `lc-view`: a source failed inside the scheduler's read | The frame carries `showing the last good read from <age> ago` | stays up | The source answering on a later pass |
| `reply`: bead id or text missing | `usage: reply <bead-id> "<text>" [--default "<new default>"]   (text - reads stdin)` | 2 | Both arguments |
| `resolve`: bead id or reason missing | `usage: resolve <bead-id> "<reason with evidence>"   (or - to read stdin)` and the chat form's line | 2 | Both arguments |
| `resolve`, chat form: a flag missing or empty, a bare word, or both texts `-` | `resolve: <flag> is required and takes a value`, `resolve: unexpected argument <word>; ...` or `resolve: only one of --chat-answer and --account can be read from standard input; ...` | 2 | The named flags |
| `resolve`, chat form: a text read from standard input is empty | `resolve: --chat-answer and --account may not be empty; nothing was changed. Exit: ...` | 1 | His words and what you did |
| `resolve`, chat form: the id is not on the ask machine | `resolve: <id> is not an ask on the ask machine, which alone records a chat answer; nothing was changed. Exit: ...` | 1 | A new ask, or bare `resolve`, which records no answer |
| `resolve`, chat form: the ask is already closed (or the store refused the answer) | `resolve: ask <id> would not take the answer (<output>); nothing was changed. Exit: ...` | 1 | Running it again while `spira-lc show-ask <id>` reads `OPEN`; otherwise a new ask, and record his answer on that one |
| `resolve`, chat form: the answer could not be recorded | `resolve: could not record the answer on <id> (spira-lc close-ask exit <code>): <output>. Exit: ...` | 1 | Running it again while `spira-lc show-ask <id>` reads `OPEN` |
| `resolve`, chat form: recorded, but the bead was not closed | `resolve: failed to close <id> in <db>`, the store's output, then `The answer is recorded on <id>. Exit: ...` | 1 | `resolve <id> "<what you did>"` |
| `reply`, `resolve`: `-` given and standard input unreadable | `reply: failed to read text from stdin: <error>` / `resolve: failed to read reason from stdin: <error>` | 1 | Readable input |
| `reply`, `resolve`: the database directory has no `.beads` | `cockpit: <path> has no .beads — refusing to guess a database` | 1 | `COCKPIT_DB` or `SPIRA_DB` naming a beads database |
| `reply --default` when the bead has no open ask | `reply: --default revises an open ask, and <id> has none` | 1 | Dropping `--default`; nothing was written |
| `reply`: the comment was not written | `reply: failed to comment on <id> in <db>` followed by the store's output, each line prefixed `  bd: ` | 1 | The store accepting the comment; nothing else was done |
| `reply`: the comment stands but a later step failed | `reply: recorded on <id> (<db>) but <failures>`, where a failure is `not delivered to the operator's mailbox: <error>` or `default not recorded on <ask>: <output>` | 1 | Running `reply` again repeats the failed step (and adds a second comment) |
| `reply`: the hold could not be lifted | `reply: ask hold on <id> not lifted: <error>` on standard error; the exit code is unaffected | 0 | `spira-lc reply <id> answer-<id> claude` |
| `resolve`: the id has a lifecycle row and is not an ask | `resolve: <id> is a work bead (it has a lifecycle row and is no ask); resolve closes an ask bead. To lift an ask hold on a work bead use `reply`; nothing was changed` | 1 | Using `reply` |
| `resolve`: the store could not answer one of its three questions | `resolve: cannot tell whether <id> is an ask (<error>); nothing was changed`, `resolve: cannot tell which work beads <id> names (<error>); nothing was changed`, or `resolve: cannot tell whether <id> is a work bead (<error>); nothing was changed` | 1 | The store answering |
| `resolve`: the close failed | `resolve: failed to close <id> in <db>` followed by the store's output, each line prefixed `  bd: ` | 1 | The store accepting the close |
| `resolve`: closed, but the ask row was not | `resolved <id> (<db>)` then `FAILED: the ask row of <id> was not closed (spira-lc close-ask exit <code>): <output>` | 1 | `spira-lc close-ask` succeeding for that id |
| `resolve`: closed, but a hold was not lifted | `resolved <id> (<db>)` then `FAILED: the ask hold on <work-bead> was not lifted (spira-lc withdraw-ask exit <code>): <output>` | 1 | `spira-lc withdraw-ask <work-bead> claude` |

## How it is tested

Unit tests sit beside each module. The layout's decisions are pure functions over text (`parse_snapshot`,
`window_is_healthy`, `option_writes`, `hook_writes`, `stale_clients`), and `ensure` and `rebuild` are driven
against a scripted tmux stand-in that records every call, so a test can assert that a healthy layout costs
one read and no writes. `reply` and `resolve` run over fake `Commenter`, `Follow` and `Closer`
implementations. `lcview`, `lctui` and `lcgather` are tested with literal snapshots and a scripted store
transport (`lcio::scripted`). `lcview_main` scans its own source and `lcpane` for process starts, threads and
store reads, with a planted positive control.

Four integration targets run under the `integration` feature:

| Target | What it proves |
|---|---|
| `ensure_real_tmux` | Against a real tmux server, the snapshot format expands as the parser expects and the change hooks touch the stamp |
| `pane_idle` | The pane loop over a scripted terminal and clock starts no thread and writes no file while idle, and shows a replaced document on the next repaint |
| `launchers_as_launched` | Each command the harness registers with something outside itself runs under a cleared environment, and fails when deliberately broken |
| `no_fork_edges` | No source starts another harness program except at a site marked `FORK-EDGE:`, with a planted positive control |

Not covered: `rebuild`'s kill path against a really wedged server, and the visual result of a layout on a
real terminal.

See the group document: [Cockpit](../../docs/components/cockpit.md).

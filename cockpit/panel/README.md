# panel

`panel` is a terminal program that lists the things waiting on the operator and lets the operator act on each
with one key. It shows four views over two sources: beads read from the lifecycle store's content verbs,
and the watchdog's control-plane conditions. It calls the store through `spira-store` (`LcClient`), the
`mail` library, and the statute tool `rule.sh`.
Nothing in the harness starts it. The cockpit layout has three panes: the session pane (`concierge.sh
here`), the mail pane (the `COCKPIT_MAIL` command, started by `layout`), and the ops pane (`lc-view tui 15`,
started by `layout`). None of them is the panel, and `layout` knows no pane role for it. The program and
its launcher `cockpit/panel-run.sh` are built and shipped, and run only when someone starts them by hand in
a terminal. The operator's open asks appear in the ops pane's `decide` section and in mail.

## Interface

One program, `panel`, plus a helper, `ansi-svg`, that turns a captured ANSI frame into an SVG image.

| Invocation | Effect |
|---|---|
| `panel` | Interactive |
| `panel --once [--size WxH]` | Print one frame (default 100x16) and exit |
| `panel --dump` | Print the current snapshot as JSON, in the shape `PANEL_FIXTURE` reads back |
| `panel --sel N` | Start with the Nth item selected |

The four views, cycled with `Tab` and `Shift-Tab`:

| View | Contents | Primary key `d` |
|---|---|---|
| DECISIONS | Open beads carrying the ask label or `overseer` that are not events, insights or alerts | Close with a verdict |
| FYI | Beads labelled `insight` and `overseer` | Dismiss (adds the `archived` label) |
| NOTIFICATIONS | Beads of type `event` that are not alerts | Mark read (adds `archived`) |
| ALERTS | Conditions owned by the watchdog (`condition list --owner heimdall`) | Acknowledge; the row stays |

Keys:

| Key | Effect |
|---|---|
| `j` `k` | Move the selection |
| arrows, `PageUp`, `PageDown`, space | Scroll the selected item's body |
| `o` | Open the selected item in a full reading view; `q`, `o` or `Esc` leaves it |
| `Tab`, `Shift-Tab` | Next or previous view |
| `d` (or `x`) | The view's primary act, at once, with no prompt |
| `D` (or `X`) | The same, prompting for a reason; unbound in ALERTS |
| `A` | The primary act on every item of FYI or NOTIFICATIONS at once |
| `Enter` | DECISIONS: type the verdict (a comment, when the bead is not an ask). FYI, ALERTS: comment |
| `c` | Comment; unbound in NOTIFICATIONS |
| `a` | DECISIONS: accept the ask's stated default as the verdict |
| `p` | DECISIONS: reject the ask's premise, prompting for why |
| `e`, `E` | DECISIONS, on a statute proposal only: enact it as written, or edit it first |
| `L` | FYI: compose a statute from the insight and enact it |
| `s` | ALERTS: silence the condition for one hour |
| `h` | FYI, NOTIFICATIONS, ALERTS: show the dismissed or silenced items; `d` there undoes |
| `r` | Force a refresh |
| `Esc` | Cancel input |
| `Ctrl-C` | Quit |

Configuration, read once at startup through `spira_config::process::cfg`; an empty value is refused:

| Key | Meaning |
|---|---|
| `COCKPIT_DB` | The beads database the panel reads, answers and closes in |
| `SPIRA_OPERATOR_ACTOR` | The actor name the operator's comments and closes are recorded under |
| `SPIRA_ASK_LABEL` | The label that means "waiting on the operator" |
| `SPIRA_PATH`, `SPIRA_RELEASE`, `HOME` | Compose the `PATH` given to every child program |

Environment seams: `PANEL_FIXTURE` (a JSON file loaded instead of the live store) and `PANEL_NOW` (epoch
seconds or an ISO stamp that freezes the clock every age is measured against).

`cockpit/panel-run.sh` requires `SPIRA_RELEASE`, sources the harness configuration (`spira/conf.sh`), and
`exec`s `panel` with its arguments. No program, unit or script calls it.

## State it owns

None on disk. In memory it holds one `Snapshot` (beads, comment threads, conditions, fetch time, errors),
the ids hidden after an optimistic act, and a statute draft the statute book refused. Everything durable is
written through the store: comments, labels, closes, condition acknowledgements and silences.

## How it works

The process boundary is crossed on a timer, never on a keystroke. A background thread refreshes the
snapshot every 60 seconds and on `r`; the UI thread only reads the last snapshot and filters it in memory.
A refresh makes two bead listings (everything open, plus everything updated in the last 14 days so recently
closed records still appear), one condition listing, and one comment fetch for each bead that has comments.
A second refresh is never started while one is in flight. The header shows the snapshot's age.

Each view is a filter over the same rows (`store::view_items`). Kind is read from the bead's type, not only
its labels: an event is excluded from DECISIONS even if it carries the ask label, and an alert is excluded
from NOTIFICATIONS. The derived lists are cached against the snapshot's generation number and the pending
set, so moving the selection re-filters nothing.

Acts are optimistic. The row disappears when the key is pressed, the write runs on another thread, and the
id stays hidden until the snapshot shows the write it was covering (`store::settled`: a decision closed, or
the `archived` label present or absent as expected). If the write fails, the row is put back and the error
is shown, so a failed silence can never leave a firing alert hidden.

What each act writes:

| Act | Writes |
|---|---|
| Close a decision | Closes the bead through the lifecycle store as the operator; records the answer on the ask machine (`close-ask --exit answered --channel pane`); lifts the ask hold on each `work-bead:<id>` the ask names; mails the concierge. If the close fails, the typed text is saved as a comment |
| Dismiss / restore (FYI, NOTIFICATIONS) | Adds or removes the `archived` label |
| Acknowledge (ALERTS) | `condition ack <key>`; the condition itself is untouched |
| Silence (ALERTS) | `condition silence <key> --until <now + 3600>`; lifted with `--lift` |
| Comment | Adds a comment as the operator |
| Enact (FYI) | Runs `rule.sh enact <slug> <text>`, then labels the insight `enacted:<slug>` and `archived` |

Nothing in the panel closes an alert. An alert is a condition that clears itself, so only its asserter may
retract it; acknowledging says "seen" and nothing else, and a silence is a deadline that expires by being
read, with no process needed to lift it.

Two decision shapes take a different path from a plain close: a decision that proposes a statute is
enacted or declined through `rule.sh`, and a suit against an existing statute takes a verdict that retires
or re-enacts it. A decision whose premise is wrong can be rejected, which labels it `premise-rejected`.

The render is a pure function of the snapshot, the selection and the clock. The paint loop homes the cursor
and erases per line instead of clearing the screen.

## How it fails

A failed act is shown in the footer as `FAILED: <bead or condition id>: <error>` and stays until the next
key. The errors below are quoted from the code.

| Trigger | What is shown | What clears it |
|---|---|---|
| A configuration key resolves empty | `panel: <KEY> resolved empty — the panel has no value to use` on standard error, exit 2 | A value for the key |
| A configuration key does not resolve | `panel: <configuration error>`, exit 2 | The key resolving |
| `panel-run.sh` without `SPIRA_RELEASE` | `panel-run.sh: SPIRA_RELEASE is not set — it names the release the panel runs from` | Setting it in the caller |
| No snapshot has landed yet | The view reads `loading…` | The first refresh |
| A bead or condition listing failed | The view shows the error (`spira-lc: <first line of the store's answer>`) in place of its rows. The rows of the last good listing are kept in memory | The next refresh that succeeds (every 60 seconds, or `r`) |
| A write failed | `FAILED: <id>: spira-lc: <first line of the store's answer>`; a row hidden for that write is put back | Pressing the key again |
| Closing a decision failed, the answer was saved as a comment | `FAILED: <id>: <error> — still open; your answer is kept as a comment` | Deciding again; the text is on the bead |
| Closing a decision failed and so did the comment | `FAILED: <id>: <error> — AND THE ANSWER WAS NOT SAVED: <the typed text>` | Deciding again; the text is only in this message |
| Acknowledging an alert already acknowledged | `FAILED: <key>: already acknowledged` | Nothing; it is acknowledged |
| Lifting a silence from an alert that has cleared | `FAILED: <key>: this one has cleared — a record, with no silence to lift` | Nothing; there is no silence |
| The statute book refused an enactment from FYI | `FAILED: <rule.sh's refusal> — L restores what you typed` | `L`, edit, submit again |
| `a` on a decision with no default | `no default on this one — ⏎ to decide` | `Enter` |
| `e` or `E` on a decision that is not a statute proposal | `e only enacts law proposals — use ⏎ for verdicts` / `E only amends law proposals — use ⏎ for verdicts` | `Enter` |
| `A` in DECISIONS or ALERTS | `bulk clear is only for record views` | Acting on one item |

## How it is tested

Unit tests in `store.rs`, `model.rs`, `render.rs` and `main.rs` build a literal `Cfg` and drive the store
through a scripted transport and a stub tool directory (`test_support`), so each write's argv is asserted
without a live store. `tests/fixture.json` freezes the data and `PANEL_NOW` freezes the clock, which makes a
frame byte-identical across runs. `capture.sh` runs the binary against that fixture in a scratch tmux
session of a fixed size and writes a text frame and an SVG, because `--once` never exercises the paint loop. The
integration target `no_fork_edges` scans the sources for unmarked starts of other harness programs.

Not covered by an automated test: the interactive paint loop itself, beyond the captures.

See the group document: [Cockpit](../../docs/components/cockpit.md).

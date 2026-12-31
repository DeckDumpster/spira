# pilgrimage

`pilgrimage` records the state of one feature walk. A pilgrimage is the check that follows a feature's
build: the pilgrim persona uses the shipped feature the way a customer would and files what is broken,
then repeats after the fixes land until a walk is clean, at which point the operator's Concierge session is
asked to walk it too. This crate is the state machine for that loop: it accepts only legal moves, keeps the
history and hands the finished walk to the Concierge. It is a library the harness calls and a program of the
same name for the Concierge's answer.

## Interface

Nothing records a move by hand:

| Move | Recorded by |
|---|---|
| `opened` | `bead.sh pilgrimage`, or the first walk of an item filed without it |
| `walk_started` | the dwarf launching a pilgrim; "landed" is when the last blocker did |
| `defects_filed` | the pilgrim's `work file-followup` |
| `waiting`, `clean`, `steps_missed` | the pilgrim's `work done`, which takes `--not-walked "<step>"` |
| `concierge_walk_asked` | the scheduler's `sentinel-call` pass, once the mail takes the request |
| `done`, or back to `waiting` | the Concierge's `pilgrimage report` |

`pilgrimage <verb>`:

| Verb | Does |
|---|---|
| `report <bead> clean` | closes the item as delivered and records `done` |
| `report <bead> defect "<title>" --repo <name> --body-file <file\|->` | files a builder item, blocks the pilgrimage on it, lifts the hold |
| `report <bead> again` | the path or access was changed: lifts the hold, a pilgrim walks again |
| `status [--json] [<bead>]` | prints the state |

`report` is taken only in `concierge-walk`. Exit codes: 0 done, 1 refused, 2 usage. Metrics are published
under `spira_pilgrimage_*` (transitions, walks, defects, seconds from landing to clean, started, closed,
request refused).

## State it owns

`<run>/pilgrimage/<bead>.json`: `{"id": …, "events": [{"event": …, "at": …, …}]}`, an append-only event
list written to a temporary file and renamed. The current state is the fold of the events.

## How it works

The states are `waiting`, `walking`, `defects-filed`, `clean`, `concierge-walk` and `done`. Each move
loads the record, checks that the event is legal from the current state, appends it and writes the file.
An illegal move writes nothing.

A walk that filed defects ends in `waiting`: the item is released and its blockers hold it back. A walk
that filed none holds the item with a manual hold and owes the Concierge a request. A walk that left a
step undone is `waiting` on the Concierge and is never recorded `clean`; its request names the steps.
Every request names the walked feature by the item's title.

A request is owed while the record's last event is `clean` or `steps_missed`. Each pass sends what is
owed and records it only when the mail succeeded, so a failed send is retried and a sent one is not
repeated. Each try sets `spira_pilgrimage_request_refused` (1 refused, 0 sent), and the alert
`spira-pilgrimage-request-unsent` fires while it is 1.

A bead id containing `/` or `.` is refused before any file is opened, so an id can never name a path.

## How it fails

| Trigger | Result | Clears with |
|---|---|---|
| Illegal move | `<id> is <state>; it cannot take <event>` | the move legal from that state |
| Mail refuses, fails or times out, or the title is unread | the pass logs it and the alert fires; the record is unchanged | the next pass that sends it |
| `report` outside `concierge-walk` | refused, nothing changed | waiting for the request |
| A store or filing command fails during `report` | its error, exit 1; nothing recorded | running the same `report` again |

## How it is tested

`src/tests.rs` drives the library over a temporary directory with a fixture metrics sink: a walk with a
defect and a clean second walk (with the mail failing once, and every series the dashboard reads), a
Concierge defect, a missed step, illegal moves and the id check. `tests/it.rs` sends both forms of the request
through the real `mail`, with titles read by the real `spira-lc`. The `bead` calls are not tested.

See also [the group document](../docs/components/dwarves-and-work.md).

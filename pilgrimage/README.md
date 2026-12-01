# pilgrimage

`pilgrimage` records the state of one feature walk. A pilgrimage is the check that follows a feature's
build: the pilgrim persona uses the shipped feature the way a customer would and files what is broken,
then repeats after the fixes land until a walk is clean, at which point the operator's Concierge session is
asked to walk it too. This crate is the state machine for that loop and nothing else: it accepts only legal
moves and keeps the history. It is a small library and a program of the same name; it calls the `mail`
program once, on a clean walk.

## Interface

`pilgrimage <verb> <bead> [flags]`, with `--run <dir>` to override the run directory.

| Verb | Event recorded | Legal from |
|---|---|---|
| `open` | `opened` | no record |
| `walk --landed-at <epoch>` | `walk_started` with the walk number and when the build landed | `waiting` |
| `defects --count <n>` | `defects_filed` (n must be above zero) | `walking` |
| `wait` | `waiting` | `defects-filed` |
| `clean` | `clean`, then the hand-off question | `walking` |
| `handoff` | retries the hand-off question | `clean` |
| `done` | `done` | `concierge-walk` |
| `status [--json] [<bead>]` | none; prints the state | any |

Exit codes: 0 done, 1 refused, 2 usage. Metrics are published under `spira_pilgrimage_*` (transitions,
walks, defects filed, seconds from landing to clean).

## State it owns

`<run>/pilgrimage/<bead>.json`: `{"id": …, "events": [{"event": …, "at": …, …}]}`, an append-only event
list written to a temporary file and renamed. The current state is the fold of the events.

## How it works

The states are `waiting`, `walking`, `defects-filed`, `clean`, `concierge-walk` and `done`. Each verb
loads the record, checks that the event is legal from the current state, appends it and writes the file.
An illegal move writes nothing.

`clean` does two things in order: it records the event, then mails a question to the Concierge asking for
its own walk, with a five-second limit. Only when the mail succeeds is `concierge_walk_asked` recorded,
carrying the question's id. If the mail fails the record stays `clean`, and `handoff` retries the mail
alone.

A bead id containing `/` or `.` is refused before any file is opened, so an id can never name a path.

## How it fails

| Trigger | Printed | Exit | Clears with |
|---|---|---|---|
| Illegal move | `<id> is <state>; it cannot take <event>` (the state reads `unrecorded` when there is no record) | 1 | Use the verb legal from that state. |
| `defects --count 0`, or a walk out of sequence | the same line, ending ` (a walk is numbered after the last, and defects are at least one)` | 1 | Use `clean` for a walk with no defects. |
| Id contains `/` or `.` | `'<id>' is not a bead id` | 1 | Pass a bead id. |
| `status <bead>` with no record | `pilgrimage: <id> has no recorded events` | 1 | `pilgrimage open <bead>`. |
| Hand-off mail fails or times out | `mail send concierge: exit <n>: <stderr>`; state stays `clean` | 1 | `pilgrimage handoff <bead>`. |
| Missing or unknown verb or flag | usage | 2 | Correct the call. |

## How it is tested

`src/tests.rs` holds three unit tests over a temporary directory: the full path from `open` to `done`, an
illegal move leaving the file untouched, and the id check. The binary's argument parsing and the mail call
are not tested.

See also [the group document](../docs/components/dwarves-and-work.md).

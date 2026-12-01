# ctx-meter

`ctx-meter` measures how much context a client session is carrying and prints it. It produces the one-line
status line shown under a session (context size, growth per turn, the archivist's progress, the account's
two rate-limit windows, and what the harness has in flight), and it answers the same figures as `KEY=value`
lines for other programs. The status line is refreshed often, so one refresh is one process that starts no
other and measures nothing: the measuring is done ahead of time by the scheduler, which links this crate's
library. The client runs `ctx-meter line` as its registered status-line command; `archivist` reads
`ctx-meter env`; `spira-runtime`, `cockpit-collect` and `cockpit-ops` use the library.

## Interface

| Invocation | Effect |
|---|---|
| `ctx-meter line --run <dir> --metrics <endpoint>` | Read the client's status-line JSON on standard input, print one status line |
| `ctx-meter env [--run <dir>] [<transcript>]` | Print `SP_CTX_*` and `SP_LIMIT_*` lines for the named transcript, or for the operator's newest live session |

`--run` names the status directory (normally `$XDG_RUNTIME_DIR/spira-ctx-meter`). `line` reads no
configuration and no transcript; both of its flags are required. `env` resolves configuration.

Keys printed by `env`:

| Key | Meaning |
|---|---|
| `SP_CTX_NOW` | Tokens of context at the last turn |
| `SP_CTX_TURNS` | Turns counted in the transcript |
| `SP_CTX_GROWTH` | Average growth per turn over the last 20 turns |
| `SP_CTX_NEXT`, `SP_CTX_HEADROOM` | The next threshold above the current size (`warn`, `high`, `limit` or `over`) and the distance to it |
| `SP_CTX_TURNS_LEFT` | Headroom divided by growth, or `-` |
| `SP_CTX_AGE` | Seconds since the session was last active |
| `SP_CTX_ARCHIVIST`, `_BEHIND`, `_FILED` | The archivist's state for the session, turns since it last ran, items filed |
| `SP_CTX_SCAN_BYTES` | Bytes of transcript read by this call |
| `SP_LIMIT_5H_PCT`, `_5H_ETA`, `_7D_PCT`, `_7D_ETA`, `SP_LIMIT_AGE` | Each window's fill, seconds until it fills at the current rate, and the newest sample's age |

A value of `-` means nothing was found; `?` means a read broke. Neither is zero.

Configuration keys (`Config::from_lookup`): `SPIRA_CTX_WARN`, `SPIRA_CTX_HIGH`, `SPIRA_CTX_LIMIT` (the three
thresholds), `SPIRA_TOKEN_PROJECTS` (where the client keeps transcripts), `SPIRA_RUN`,
`SPIRA_RUNTIME_SOCKET`, and `SPIRA_ARCHIVIST_IDLE` (seconds before a session record counts as gone).

Library entry points: `status::{refresh_session, prune, set_inflight, put, touch, sessions}` and `Config`
(the scheduler's `ctx.status` source and the collector), `archivist` and `fmt::dur` (`cockpit-ops`), `line`
and `env`.

The status-line command is registered in the client's settings by `release session-hook install`.

## State it owns

| Path | Writer | Format |
|---|---|---|
| `<status>/sessions/<session-id>.json` | `ctx-meter line` | A `Record`: session id, transcript path, working directory, transcript length |
| `<status>/status/<session-id>.json` | The scheduler, through `status::refresh_session` and `status::set_inflight` | A `Status`: thresholds, turns, growth, context, the two pre-rendered archivist segments, the in-flight segment |
| `<status>/limits.samples` | `ctx-meter line` | One line per sample: time, then percent and reset time for the 5-hour and 7-day windows |
| `<run>/ctx-meter/<digest>.cursor` | `transcript::scan` | `key=value` lines: path, inode, a digest of the opening bytes, offset, turns, last message id, the tail of per-turn context |

All four are written by rename, so a reader never sees a partial file.

## How it works

`line` parses the hook JSON for the session id, transcript path, working directory, the client's own
context figure and rate-limit windows. It appends a rate-limit sample if the hook carried one, writes the
session's record, and then reads the session's status file. If that file was written or touched within the
last 60 seconds, the line is composed from it: a level block and the context size coloured by threshold,
turns and growth, the archivist segment, the rate-limit segment and the in-flight segment. If the status
file is missing or older, the line falls back to the client's own figure and marks the in-flight segment
unknown. The record `line` writes is what tells the scheduler the session exists.

The scheduler keeps each status file current. Its `ctx.status` source watches the session records and the
archivist's state files, and calls `status::refresh_session` when one changes; that function scans the
transcript, reads the archivist's state, and replaces the status file only if the result differs. The
collector calls `status::set_inflight` on every publish, rewriting the in-flight segment where it changed
and touching the file where it did not. The touch is what keeps a status file fresh. A touch sets the
modification time through a read-only open, which raises no event for a file watcher, so keeping a file
fresh never wakes the source that watches it. A status made for the first time takes its in-flight segment
from `SP_INFLIGHT_SEG` in `<run>/cockpit.env`, read once. `status::prune` removes
records idle longer than the limit and any status without a record.

The transcript scan (`transcript::scan`) reads forward from a cursor. It counts a turn for each line whose
message has a non-empty `usage` and a message id different from the previous one, and records that turn's
context as the sum of input, cache-creation and cache-read tokens, keeping the last 21. The cursor is keyed
on the transcript's path, inode and a digest of its first 256 bytes; if any of them disagrees, the cursor is
dropped and the file is read whole. The cursor can make a scan faster, never different.

Rate-limit samples are kept for six hours, and a run of identical readings is collapsed to its two
endpoints. The burn rate of a window is its movement divided by the span since the window last reset, never
a slope between two adjacent samples, because the percentage is rounded to a whole point. A rate is reported
only over at least ten minutes and two points of movement. The status line shows a projection only when the
window would fill before it resets.

The headline figure is the client's `context_window.total_input_tokens` when the hook's `current_usage` is
not null, and otherwise the status file's last turn. A session with no turn yet reads `ctx fresh`, and a
transcript that could not be read reads `ctx ?`; neither is shown as zero. Growth is the rise across the
last 20 turns divided by 20, so it is zero until 21 turns have been counted.

The archivist segment is rendered from the archivist's state for the session:

| State | Segment |
|---|---|
| `sweeping`, `archiving` | in progress |
| `safe`, at most two turns behind | `safe to clear`, with the number of items filed |
| `safe`, further behind | `safe as of <n>t ago` |
| `failed` or `retry` with a retry time | failed or deferred, with the local time of the retry |
| `failed` with no retry time | failed for good, naming `archivist now <session>` |
| `timeout`, `capacity` | timed out and retrying; deferred for capacity |
| none, and the last sweep was skipped for capacity | `skipped (capacity)` |
| none, context at or above the warn threshold | `not archived` |
| none, below the warn threshold | nothing |
| unreadable | `archivist ?` |

`env` with no transcript picks the operator's session: among session records touched within the idle limit
whose transcript exists, the one whose transcript was modified most recently.

## How it fails

| Trigger | Result | What clears it |
|---|---|---|
| No mode, an unknown mode or flag, a flag without its value, or `line` without `--run` or `--metrics` | `ctx-meter: usage: ctx-meter line --run <dir> --metrics <endpoint> \| ctx-meter env [--run <dir>] [<transcript>]`, exit 2 | A call in that shape |
| `env`: configuration does not resolve | `ctx-meter: <configuration error>`, exit 1 | The key resolving |
| `line`: the session's status file is missing, unreadable, or was last written or touched more than 60 seconds ago | The client's own figure (`ctx <n>k`, or `ctx ?` when the hook gave none), the rate-limit segment, then a red `?inflight` | The scheduler writing or touching the status file |
| `line`: a fresh status file, no figure from the client or the file, and the scan was broken | `ctx ?` followed by the rate-limit and in-flight segments | The transcript becoming readable |
| `env`: no transcript named and no live session record, or the transcript has no counted turn | `SP_CTX_NOW`, `_TURNS`, `_GROWTH`, `_NEXT`, `_HEADROOM`, `_TURNS_LEFT` and the three archivist keys are `-` | A session with at least one turn |
| The samples file is unreadable, not UTF-8, or has a line that does not parse | The whole file is refused: every `SP_LIMIT_*` key is `?` | The next `line` call whose hook carries a rate-limit window rewrites the file from that one sample |
| The samples file is absent or empty | Every `SP_LIMIT_*` key is `-` | The first sample |
| The archivist's state file is unreadable or malformed | The archivist segment reads `archivist ?` | The archivist rewriting its state |
| A session id that is empty, longer than 128 bytes, or has a character outside letters, digits, `-` and `_` | No session record is written and no status file is read, so the line takes the stale form above | A valid id from the client |

Writes are best effort and report nothing: every file here is an instrument, and a failed write shows up as
a stale or unknown reading.

## How it is tested

Unit tests in `src/tests.rs` build a temporary run directory with transcripts, state files and samples, and
assert exact output strings for `line` and `env` under a fixed clock and a fixed time formatter. Two
integration targets run under the `integration` feature: `as_client` runs the status-line command exactly as
the client would, using the text `release::session_hook` registers under a cleared environment, and also
runs it broken to show the test can fail; `no_spawn` scans every source for any way of starting a child
process, with a planted positive control. Not covered here: the scheduler's source that keeps the status
files current, which is tested in `spira-runtime`.

See the group document: [Cockpit](../docs/components/cockpit.md).

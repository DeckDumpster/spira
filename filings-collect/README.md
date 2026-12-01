# filings-collect

`filings-collect` brings findings from product hosts into the graph. A **product host** is a machine that runs
a deployed product; its own checks write each finding as a JSON file, a **filing**, into an outbox directory.
The harness cannot be reached from those hosts, so it pulls: it reads each outbox over ssh, turns each filing
into a builder bead or an addition to one, and acknowledges the filing on the host only after the bead holds
it. The `intake.filings` task in `spira-runtime` decides what to do with each filing and calls the library to
read, word and write it. The library calls `ssh`, and the lifecycle store through `LcClient` and
`bead::door`. The crate builds no program.

## Interface

Config key: `SPIRA_FILINGS_HOSTS`, whitespace-separated `NAME=SSH_TARGET:HOME` entries, where `HOME` is an
absolute directory on that host.

Library entry points: `parse_hosts`, `parse_filing`, `new_bead_body`, `append_body`, the `World` trait, and
`real::Real`, which implements `World` over ssh and the store.

On the host, the contract is a directory layout:

| Path | Meaning |
|---|---|
| `<home>/filings/outbox/<name>.json` | A filing waiting to be collected. |
| `<home>/filings/acked/<name>.json` | A filing the harness has collected. |

A filing is a JSON object with five non-empty string fields: `class`, `action` (`open` or `append`), `repo`,
`title` and `body`. `class` and `repo` must be plain names (letters, digits, `.`, `_`, `-`).

## State it owns

The move from `outbox/` to `acked/` on each host, and the beads it files, for the persona `builder` and the
filing's `repo`. Which bead each host and class is filed under, and which filings are applied but not yet
acknowledged, is the task's carried state.

## How it works

The task walks the hosts and their outboxes. A filing not yet applied is read, parsed and applied: appended
to the open bead for `<host>/<class>` under the heading `## Filing <name> from <host>`, or filed as a new bead
with the filing's title and body, a `## Build` section if the body has none, and a last line
`Collected from <host>: <name>`. It is acknowledged only after the bead holds it, and a filing applied but
not acknowledged is only acknowledged again, never applied twice.

Listing an outbox first checks that `<home>` exists; a missing `filings/outbox` under an existing home is an
empty outbox. Every ssh call uses `BatchMode=yes`, a 10 s connect timeout and a 60 s bound, and every remote
path is single-quoted.

## How it fails

A malformed `SPIRA_FILINGS_HOSTS` entry or a name used twice is refused. A filing that is not JSON, lacks a
field or names an unknown action is refused with the reason. An ssh failure or a missing `<home>` is an
unreadable outbox. A store that cannot say whether a bead is open, or refuses a write, leaves the filing in
the outbox for the next pass. Nothing unacknowledged is lost.

## How it is tested

Unit tests in `src/tests.rs` cover host parsing and filing validation. A test in `src/real.rs` reads bead
openness through a scripted `LcClient` transport, and another checks that the crate forks no bead tool. The
integration test `tests/no_fork_edges.rs` (feature `integration`) scans the source for unmarked child
processes of other harness programs. The task is tested in
`spira-runtime/tests/it/task_f_intake_filings.rs`.

Not covered: the ssh commands against a real host.

# filings-collect

`filings-collect` brings findings from product hosts into the graph. A **product host** is a machine that runs
a deployed product; its own checks write each finding as a JSON file, a **filing**, into an outbox directory.
The harness cannot be reached from those hosts, so it pulls: it reads each outbox over ssh, turns each filing
into a builder bead or an addition to one, and acknowledges the filing on the host only after the bead holds
it. The `intake.filings` task in `spira-runtime` calls the library; the crate also builds a program that runs
the same pass by hand. It calls `ssh`, and the lifecycle store through `LcClient` and `bead::door`.

## Interface

The crate builds one program:

| Invocation | What it does |
|---|---|
| `filings-collect pass --state FILE` | One pass over every configured host, keeping its memory in `FILE`. |

Exit codes: 0 swept (or no host configured), 1 a host or filing failed (each named on stderr as
`filings-collect: ALARM <host>[/<name>]: <reason>`), 2 the arguments, `SPIRA_FILINGS_HOSTS` or the store client
are unusable. Stdout carries one summary line: counts of filed, amended, acknowledged and failed.

Config keys: `SPIRA_FILINGS_HOSTS`, whitespace-separated `NAME=SSH_TARGET:HOME` entries, where `HOME` is an
absolute directory on that host; and `SPIRA_METRICS_ENDPOINT` for the run metric.

Library entry points: `parse_hosts`, `parse_filing`, `new_bead_body`, `append_body`, `pass`, the `State` type
(`parse`, `render`), the `World` trait, and `real::Real`, which implements `World` over ssh and the store.

On the host, the contract is a directory layout:

| Path | Meaning |
|---|---|
| `<home>/filings/outbox/<name>.json` | A filing waiting to be collected. |
| `<home>/filings/acked/<name>.json` | A filing the harness has collected. |

A filing is a JSON object with five non-empty string fields: `class`, `action` (`open` or `append`), `repo`,
`title` and `body`. `class` and `repo` must be plain names (letters, digits, `.`, `_`, `-`).

## State it owns

- The state file given to `--state`, tab-separated lines of two kinds: `bead<TAB><host>/<class><TAB><bead id>`
  (the bead each host and class is filed under) and `applied<TAB><host>/<name>` (a filing applied to a bead
  whose acknowledgement has not reached the host).
- The move from `outbox/` to `acked/` on each host.
- The beads it files, for the persona `builder` and the filing's `repo`.

## How it works

`pass` walks hosts in configured order and each outbox in name order. For each filing:

1. If the name is not a plain `*.json` name, it is reported as failed and left alone.
2. If the filing is not in `applied`, it is read, parsed and applied; then it is added to `applied` and the
   state is saved.
3. The filing is acknowledged: one ssh command creates `acked/` and moves the file into it.
4. The filing is removed from `applied` and the state is saved again.

Saving between apply and acknowledge is what holds the invariant: a filing whose acknowledgement failed is
found in `applied` on the next pass and is only acknowledged, never applied a second time.

Applying looks up the bead recorded for `<host>/<class>`. If that bead exists and its lifecycle state is not
terminal (`LANDED`, `SUPERSEDED`, `DROPPED`, `DONE`), the filing is appended to its description under the
heading `## Filing <name> from <host>`, with a note. Otherwise a new bead is filed with the filing's title and
body, a `## Build` section if the body has none, and a last line `Collected from <host>: <name>`; its id
replaces the recorded one. So there is at most one open bead per host and class.

Listing an outbox first checks that `<home>` exists; a missing `filings/outbox` under an existing home is an
empty outbox. Every ssh call uses `BatchMode=yes`, a 10 s connect timeout and a 60 s bound, and every remote
path is single-quoted.

## How it fails

| Trigger | What is reported | What clears it |
|---|---|---|
| `SPIRA_FILINGS_HOSTS` entry malformed, or a name used twice | `... is not NAME=SSH_TARGET:HOME` or `names "<name>" twice`, exit 2 | Fix the key. |
| No host configured | `unconfigured — SPIRA_FILINGS_HOSTS names no host`, exit 0 | Nothing to clear. |
| ssh fails, or `<home>` is missing | `<host>: cannot read the outbox: <why>`; the host is skipped | The next pass. |
| File name is not a filing name | `<host>/<name>: not a filing name` | Remove or rename the file on the host. |
| Filing is not JSON, lacks a field, or names an unknown action | `<host>/<name>: cannot parse the filing: <why>` | Fix the filing on the host. |
| Store cannot say whether the bead is open, or refuses the write | `<host>/<name>: <store text>`; the filing stays in the outbox | The next pass. |
| Acknowledge fails | `<host>/<name>: applied but not acknowledged: <why>` | The next pass acknowledges without applying. |
| State file cannot be written | `cannot record state in <file>` | A writable state file. |

Nothing unacknowledged is lost: a failed filing stays in the outbox and is tried again on the next pass.

## How it is tested

Unit tests in `src/tests.rs` run `pass` over a fake `World` and cover the no-double-apply invariant, a closed
bead leading to a new one, the state round trip, host parsing and filing validation. A test in `src/real.rs`
reads bead openness through a scripted `LcClient` transport, and another checks that the crate forks no bead
tool. The integration test `tests/no_fork_edges.rs` (feature `integration`) scans the source for unmarked
child processes of other harness programs.

Not covered: the ssh commands against a real host, and the program's argument handling.

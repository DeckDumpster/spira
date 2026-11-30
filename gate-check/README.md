# gate-check

`gate-check` watches the continuous-integration gates that the harness is waiting on and turns what it sees
into work. A bead (work item) can be parked waiting for a workflow run; `gate-check` asks the lifecycle store
which of those waits have resolved or are stuck, raises an event for each failure that needs attention, and
files beads for suites that flake and for a main branch that is red twice in a row. It runs every two minutes as the runtime
task `gate.check` and can be run by hand. It calls the store's door `spira-lc`, the `gh` command line and
`bead.sh`. See [Gates and tests](../docs/components/gates-and-tests.md).

## Interface

One program, `gate-check [--home <dir>]`, and a library whose `engine` module the runtime links to run the
same logic as a task.

Config key: `SPIRA_FLAKY_GH_REPO`, the repository whose workflow runs are examined. With it unset, or with
`gh` absent, only the store check runs.

It emits a `ci.failed` event for each gate the store marks for escalation.

## State it owns

None. Every bead it files and every event it raises is written through another program.

## How it works

A run has four parts.

1. Store check. It asks the store to check the gates of type `gh:run`. The store resolves the ones whose run
   has finished and reports the ones that are stuck. For every line marked `ESCALATE`, `gate-check` looks the
   gate up and emits `ci.failed`.
2. Flaky suites. It reads the annotations of the last 20 completed workflow runs. A suite annotated as flaky
   gets a bead at priority 2, addressed to a builder, unless a live bead for that suite already exists.
3. Red twice on main. When the two most recent runs on the main branch are both red, it files a priority 1
   bead whose body lists the commits since the last green run, or raises an existing bead to priority 1 and
   adds a note.
4. Timing ingest. It hands each recent run to `tsd-ingest.sh` so suite timings reach the time-series files.

Duplicate filing is prevented by reading the open beads from the lifecycle store first. When those rows
cannot be read, filing is skipped for that run rather than risk duplicates.

## How it fails

- A config refusal exits 1 before anything runs.
- Every other failure (the store, `gh`, a filing) is logged and the run continues; the program exits 0. The
  next scheduled run repeats the work.

## How it is tested

Unit tests in `engine.rs` drive the engine through the traits in `ports.rs` with fakes for the store, `gh`
and the filer, covering escalation, deduplication, the unreadable-rows skip and the red-twice rule. Nothing
tests against the real `gh`.

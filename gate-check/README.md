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

It emits a `ci.failed` event for each gate the store marks for escalation. Each `gh` call is counted in the
forge call metrics under the caller name `gate-check:<verb>`.

## State it owns

None. Every bead it files and every event it raises is written through another program.

## How it works

A run has four parts.

1. Store check. It asks the store to check the gates of type `gh:run` and prints the answer unchanged. The
   store resolves the ones whose run has finished. Lines that say `no run ID specified` are gates the store
   can never resolve; they are counted and printed as `<n> stuck`, so that "0 resolved" is not mistaken for
   "nothing to do". For every line marked `ESCALATE` (the store's mark for a run that ended red), `gate-check`
   reads the gate's description to find the bead it names as `blocking <id>`, resolves the gate so that the
   bead returns to the queue instead of waiting behind a gate that will never close, and emits `ci.failed`
   for that bead. A line with no gate id, or a gate that names no blocked bead, is skipped.
2. Flaky suites. It reads the annotations of every job of the last 20 completed workflow runs. A warning
   annotation titled `flaky suite` (red in the parallel pass, green in the serial retry) gets a bead titled
   `flaky suite: <suite>` at priority 2, addressed to a builder, unless an open bead with that exact title
   already exists.
3. Red twice on main. It reads the annotations of the last 10 failed runs on the main branch; only those runs
   carry the whole corpus, so a run for another branch never triggers this. A failure annotation titled
   `red-twice suite` gets a bead titled `suite red on main: <suite>` at priority 1. Its body names the run and
   commit, the last green commit on main, up to ten failing lines from the run's log, and the commits between
   the two. When an open bead with that title exists at a lower priority, it is raised to priority 1 with a
   note instead; one already at priority 1 is left alone. A suite is handled once per pass.
4. Timing ingest. It hands each of the last 20 completed runs to `tsd-ingest.sh` so suite timings reach the
   time-series files.

Parts 2 to 4 run in that order and only when `SPIRA_FLAKY_GH_REPO` is set and `gh` is on `PATH`.

Duplicate filing is prevented by title. A bead counts as open while its row in the lifecycle store is not
terminal; a bead with no row holds nothing open. When the rows cannot be read, the filing part is skipped for
that pass rather than risk duplicates.

Every payload from the store and from `gh` is read tolerantly: a field that is absent or has an unexpected
shape reads as "found nothing this pass", so a changed response degrades to no filing rather than stopping
the program.

## How it fails

- A config refusal exits 1 before anything runs.
- Every other failure (the store, `gh`, a filing) is logged and the run continues; the program exits 0. The
  next scheduled run repeats the work.

## How it is tested

Unit tests in `engine.rs` drive the engine through the traits in `ports.rs` with fakes for the store, `gh`
and the filer, covering escalation, deduplication, the unreadable-rows skip and the red-twice rule. Nothing
tests against the real `gh`.

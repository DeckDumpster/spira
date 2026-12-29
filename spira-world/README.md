# spira-world

`spira-world` holds the operator's controls over the loop as a whole. "The world" is everything the harness
runs on one machine: the scheduler, its supporting services and the live dwarves. The crate builds three
programs: `world` stops, starts, drains and resumes it; `dwarves` shows and sets how many dwarves may run at
once; `slay` stops one dwarf and leaves its bead in a true state. They act through the control socket of
[`spira-runtime`](../spira-runtime/README.md), the unit manager, the lifecycle store and git. Release
activation, the readiness check and the watchtower call them; so does an operator.

## Interface

**Program `world`.** With no verb it runs `status`. A bad command line exits 64.

| Verb | Purpose |
|---|---|
| `stop [--why T] [--cause C] [--work\|--observability\|--maintenance\|--all\|--hard] [--round-drain] [--round-drain-timeout SECS] [--grace SECS]` | halt the loop, stop units of the chosen planes, slay live dwarves |
| `start [planes]` | undo a stop |
| `drain [--until T] [--owner O] [--owner-pid PID\|--owner-unit UNIT] [--reboot] [--timeout\|--for\|--deadline SECS]` | stop new work and wait for live dwarves to finish |
| `drain-check` | push the start time of a standing drain |
| `resume` | end a drain; never lifts a stop |
| `pause --repo R [--lanes L] --reason T --until T` | stop some lanes of one repository |
| `pause --reserve BEADS` | keep named beads from being claimed |
| `unpause` | undo a pause |
| `hold-incoming --why T [--review-by ISO] [--owner O]` | hold every item that becomes claimable from now on |
| `release-incoming` | turn that off and lift the holds it placed |
| `cutover-mode --rev R --reason T` | hold a stopped world by per-repository stops instead of the halt |
| `status` | the state of the world, in words |
| `scheduler-status [--json]` | the scheduler's status; exit 0 running, 1 not answering, 2 halted |
| `cockpit-age` | seconds since the cockpit's writer task last ran |
| `thaw-store` | release a hold on the control store's service (`spira-lc serve`) and start it |
| `store-maintenance --owner O --why T -- COMMAND` | stop the store, run a command, start it again |

**Program `dwarves`.**

| Verb | Purpose |
|---|---|
| `status` (default) | live dwarves, the fleet ceiling, the task pool, and the total they allow |
| `set <n>`, `unset` | set or remove the fleet ceiling, `SPIRA_MAX_LIVE_DWARVES` |
| `pool <n>` | set the task pool, `SPIRA_MAX_DWARVES` |
| `usage [--interval SECS]` | CPU, IO, memory and disk of each live dwarf |
| `usage bead <id> [--days N]` | a bead's sessions and totals from the metrics store |

**Program `bias`:** `bias set <rule>...`, `show` and `clear` keep the operator's order of groups as one row in the control store (`issues:<repo>`, `request:<id>`, `epic:<id>`, `label:<label>`; `rest` is implied last); `show` also counts, per group and for `rest`, what the rule matched, what is claimable and the longest wait, and names the group the next claim goes to and why. The setter is the session's own identity; no flag names one.

**Program `slay`:** `slay --bead <id> [--why T] [--keep-work] [--close REASON | --reopen]`. Exit 0 when the
dwarf is stopped and the bead is consistent, 1 when a step could not be done, 2 on a usage error or an
unknown bead.

Releases also install each program under the alias `world.sh`, `dwarves.sh` and `slay.sh`.

**Config keys:** `SPIRA_RUNTIME_SOCKET`, `SPIRA_RUN`, `SPIRA_MAIL`, `SPIRA_PROD`,
`SPIRA_SCOPED_STOP_REVIEW_SECS`, `SPIRA_SUBMITTED_LABEL`, `SPIRA_DB`, the two dwarf limits, and
`SPIRA_DRAIN_TTL` (the `world drain` timeout in seconds when no flag gives a usable one).

**Library `spira_world`:** `scheduler` (the control socket client and `mismatch`), `sysctl` (unit queries),
`slay` (the decisions, behind ports), and `freeze`, `cutover`, `drain`, `checkpoint`, `fleet`, `stoprec`.

## State it owns

All in `<run>`:

| File | Meaning |
|---|---|
| `world.halted` | the halt stamp: the work plane is stopped. Text: a timestamp and the reason |
| `world.halted.<plane>` | the same for another plane |
| `world.draining`, `world.reboot-drain` | the drain stamp, and a marker that the drain precedes a reboot |
| `world.cutover-mode` | JSON: revision, reason, owner, since, and the stops it placed |
| `store-maintenance.json` | who is holding the store down, since when, with which process |

It also writes a drop-in for the store's service when freezing, one stop record per `stop`, and
`refs/slain/<id>` in a repository when `slay --close` parks a branch.

## How it works

**Planes.** Each unit template declares `Plane=work`, `observability` or `maintenance` in an `[X-Spira]`
section; an undeclared unit is on the work plane. Stop and start act on whole planes, and a plane flag
selects exactly the planes named. With no flag `stop` halts the work plane only, so detectors keep running
through a halt and read the halt stamp as idle; `start` with no flag starts work and observability.
`--hard` is work plus observability, and maintenance moves only when named. A keep list
(`scheduler::KEEP`: the scheduler's service, the two stores' services and heimdall) is never
stopped whatever plane a unit declares, and `status` prints it.

**Stop.** `stop` first reads `round-vm status` and names a round that is using the VM pool. The one signal
it has is that command's `provisioning: pid <n>` line, which is present while a VM is being acquired or
driven by that process; a round that the line does not show is not named. Without `--round-drain` the stop
says the halt may interrupt the round and proceeds. With it, `stop` polls every 10 seconds until the line
clears or `--round-drain-timeout` (default 1800 seconds) passes, and then halts either way: the round is
waited for, never a reason to refuse. It then writes the stamp before stopping anything, so a crash
mid-stop leaves the world marked stopped. It asks the scheduler to halt, which holds every work-plane
effect; warns live dwarves by mail if a grace period was given; stops the units of the chosen planes; and
runs `slay --keep-work` for each live dwarf. A dwarf is never killed directly, because a bare kill leaves
its bead held until the lease expires and charges the attempt. If a unit would not stop or the scheduler did
not take the halt it prints `stop INCOMPLETE` and exits 1.

**Start.** `start` removes the stamps, asks the scheduler to resume, which releases held effects in order,
and lifts the checkpoint holds. It enables and starts every timer the installer enables, and every service whose shipped
unit declares a plane being started (the metrics stack is on observability), leaving a suspended or kept one alone. It waits
up to a minute for those services. If the scheduler does not take the resume, or a timer or service is not active, it reports
the world as running degraded, naming each, and exits 1. It refuses while cutover mode is on. When it would start the work
plane it first runs `doctor --needs` and refuses, changing nothing, on a lack or a doctor that cannot run
([machine needs](../doctor/README.md#machine-needs)).

**Drain.** A drain stops new claims and lets running work finish. `drain` writes the drain stamp, halts the
scheduler, and polls every 10 seconds until no dwarf is live. At `--deadline` it slays what remains and
reopens the beads; at a plain timeout it reports `NOT DRAINED` and exits 1. Nothing but `resume`
removes the stamp. `drain-check` pushes
`spira_world_draining_since` while the stamp stands; the drain-stall alert rule reads it.
`resume` removes the drain stamp and asks the scheduler to resume, except when the halt stamp is present:
a stopped world stays halted until `start`, and `resume` says so and exits 0.

**Status.** `status` prints the stamps, the scheduler's own account (halted or running, held effects, and
per task its mode, last fire, next due time, lag and last outcome), the keep list's units, a round the VM
pool shows in flight, and the live dwarves. It compares the halt stamp with the scheduler and reports
`DEGRADED` when they disagree: a stamp with a running scheduler (cleared by `world stop` again) or a halted
scheduler with no stamp (cleared by `world start`).

**Pause.** A pause stops named lanes (`claims`, `rounds`, `publish`) on one repository and leaves the rest
of the world running. A reservation keeps specific beads unclaimed.

**Incoming hold.** One switch, kept by the lifecycle store, that holds new work as it arrives while rounds,
gates and running work carry on. Its record is `incoming-hold`: `owner` (default `concierge`), `why`,
`since`, and `review_by` (default: `since` plus `SPIRA_SCOPED_STOP_REVIEW_SECS`). While it is on, a row born
`READY` or `SUBMITTED`, or promoted from `OPEN`, is written in the same transaction with a manual
`Sequencing` hold whose actor is the owner and whose detail is `review-by:<review_by> incoming hold (...)`.
That transaction compares the switch, so no row that commits after `hold-incoming` returns is claimable.
Rows that already exist are not touched. Each hold it placed is recorded as `incoming-held/<id>`, the exact
hold raised. `release-incoming` turns the switch off, then lifts each recorded hold only while the row's
manual hold is still that one, and prints every id as lifted or left (re-held by hand, unheld by hand, or
terminal); other kinds of hold are never touched. One item is let through early with
`spira-lc unhold <id> manual`. Passing `review_by` makes `status` say `OVERDUE` and changes nothing else.
The switch is published on `stop/incoming`. A dwarf may run neither verb.

**Cutover mode** holds a stopped world with a pause on every lane of every repository in place of the halt
stamp, so the scheduler can run while no work moves. It is entered only from a stopped world with no live
dwarf, and `world stop` leaves it.

**Store maintenance.** `store-maintenance` records its owner, writes a drop-in that gives the store's service
a condition that can never be met, stops the store for one command, forwards interrupts to it, and restarts
the store. `thaw-store` releases a hold left behind and starts the store and the scheduler.

**Slay.** `slay` confirms the bead exists, records the disposition, and stops the dwarf: it stops the unit,
or sends TERM when there is none, and sends KILL after 60 seconds. It then releases the claim and deals with
the work. Uncommitted changes are saved as a patch and committed to the bead's branch. With `--reopen`, a
branch holding commits the base lacks is kept for the next dwarf; with `--close` it is parked at
`refs/slain/<id>` before deletion. `--keep-work` leaves branch and worktree untouched. It ends by writing a
note on the bead and checking that no process or pid file remains. A slaying charges the bead no attempt,
and the note says so. The decisions run behind four ports (git, the bead store, the lifecycle store and the
dwarf's process); the real adapters remove a worktree or delete a branch only through the `hel` crate's
destruction functions, never with a git command of their own.

**Dwarf limits.** Two numbers bound the fleet and `dwarves status` prints both with the total they imply.
The task pool (`SPIRA_MAX_DWARVES`) bounds dwarves called for queued work. Reactive runes are planned ahead
of the pool, one each, so the pool alone is not the total; only the fleet ceiling
(`SPIRA_MAX_LIVE_DWARVES`) caps everything, and without it the limit is the pool plus one per reactive
rune. The list of reactive runes is read by running one fixed `lib.sh` function through `bash -c`
(`seam.rs`), because a rune file is shell that may compute its fields.

## How it fails

| Condition | Result | Clears when |
|---|---|---|
| Scheduler does not answer halt or resume | `stop INCOMPLETE` or running degraded, exit 1 | the scheduler runs; repeat the verb |
| A unit will not stop | named in the output, exit 1 | stopped by hand; repeat |
| Drain times out | `NOT DRAINED`, exit 1; the stamp stays | `world resume`, or a deadline drain |
| `start` in cutover mode, or `cutover-mode` with a live dwarf | refused | `world stop` first |
| `start` on a machine that lacks something | refused, exit 1, each lack and its command | the commands run |
| `store-maintenance` command cannot run | exit 127; the store is restarted | a valid command |
| `slay` cannot save the worktree | the worktree is left in place, exit 1 | fixed by hand |
| `slay --close` cannot park a branch | deletion refused, exit 1 | fixed by hand |
| `hold-incoming` while it is on | refused, exit 1, naming who set it and when | `world release-incoming` |
| The store does not answer an incoming verb | exit 1; `status` says `incoming hold UNKNOWN` | the store answers; repeat |
| `release-incoming` cannot lift a hold | `NOT lifted <id>`, exit 1; the switch is already off | repeat `release-incoming` |
| The `stop/incoming` publish fails | logged; the store's record stands | the next set or release |
| The dwarf survives KILL | `SURVIVED a KILL`, exit 1 | investigation |
| The holder session is still running after the stop | the claim is left in place, exit 1 | the session ending |

## How it is tested

Unit tests sit in each module; the slay decisions run entirely against fake ports in `src/slay/tests.rs`.
`incoming_hold.rs` runs the incoming verbs and `status` against a real `spira-lc serve`. Among the other
integration tests, `world_planes.rs` reads the shipped unit templates and checks planes and the
keep list, `dwarves_config_lock.rs` checks that limit changes wait for the config lock, and
`no_fork_edges.rs` scans the source for unmarked child process starts. No test in this crate runs the
`world` verbs against a real unit manager.

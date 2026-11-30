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
| `stop [--why T] [--cause C] [--work\|--observability\|--maintenance\|--all\|--hard] [--round-drain] [--grace SECS]` | halt the loop, stop units of the chosen planes, slay live dwarves |
| `start [planes]` | undo a stop |
| `drain [--until T] [--owner O] [--reboot] [--timeout\|--deadline SECS]` | stop new work and wait for live dwarves to finish |
| `drain-check` | page if a drain has outlived its limit or its owner |
| `resume` | end a drain |
| `pause --repo R [--lanes L] --reason T --until T` | stop some lanes of one repository |
| `pause --reserve BEADS` | keep named beads from being claimed |
| `unpause` | undo a pause |
| `cutover-mode --rev R --reason T` | hold a stopped world by per-repository stops instead of the halt |
| `status` | the state of the world, in words |
| `scheduler-status [--json]` | the scheduler's status; exit 0 running, 1 not answering, 2 halted |
| `cockpit-age` | seconds since the cockpit's writer task last ran |
| `guard` | exit nonzero while the world is halted |
| `keep-units` | print the units a stop never stops |
| `freeze-store`, `thaw-store` | keep the control store's service (`spira-lc serve`) from starting; undo that |
| `store-maintenance --owner O --why T -- COMMAND` | stop the store, run a command, start it again |

**Program `dwarves`.**

| Verb | Purpose |
|---|---|
| `status` (default) | live dwarves, the fleet ceiling, the task pool, and the total they allow |
| `set <n>`, `unset` | set or remove the fleet ceiling, `SPIRA_MAX_LIVE_DWARVES` |
| `pool <n>` | set the task pool, `SPIRA_MAX_DWARVES` |
| `usage [--interval SECS]` | CPU, IO, memory and disk of each live dwarf |
| `usage bead <id> [--days N]` | a bead's sessions and totals from the metrics store |

**Program `slay`:** `slay --bead <id> [--why T] [--keep-work] [--close REASON | --reopen]`. Exit 0 when the
dwarf is stopped and the bead is consistent, 1 when a step could not be done, 2 on a usage error or an
unknown bead.

Releases also install each program under the alias `world.sh`, `dwarves.sh` and `slay.sh`.

**Config keys:** `SPIRA_RUNTIME_SOCKET`, `SPIRA_RUN`, `SPIRA_MAIL`, `SPIRA_PROD`,
`SPIRA_SCOPED_STOP_REVIEW_SECS`, `SPIRA_SUBMITTED_LABEL`, `SPIRA_DB`, and the two dwarf limits.

**Environment variable:** `SPIRA_DRAIN_TTL`, the default drain timeout in seconds for `world drain`. It is
not a registered key, so `spira.toml` cannot set it; `world` reads it from the process environment and uses
1800 when it is unset or does not parse.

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
section; an undeclared unit is on the work plane. Stop and start act on whole planes. A keep list, the
scheduler, the stores and the watchdog, is never stopped.

**Stop.** `stop` first names any round in flight, and with `--round-drain` waits for it. It writes the stamp
before anything else, so a crash mid-stop leaves the world marked stopped. It then asks the scheduler to
halt, which holds every work-plane effect; warns live dwarves by mail if a grace period was given; stops the
units of the chosen planes; and runs `slay --keep-work` for each live dwarf. If a unit would not stop or the
scheduler did not take the halt it prints `stop INCOMPLETE` and exits 1.

**Start.** `start` removes the stamps, asks the scheduler to resume, which releases held effects in order,
and starts the units. If the scheduler does not take the resume it reports the world as running degraded
and exits 1. It refuses while cutover mode is on.

**Drain.** A drain stops new claims and lets running work finish. `drain` writes the drain stamp, halts the
scheduler, and polls every 10 seconds until no dwarf is live. At `--deadline` it slays what remains and
reopens the beads; at a plain timeout it reports `NOT DRAINED`, pages, and exits 1. Nothing but `resume`
removes the stamp. `drain-check` pages once when the drain is past its limit or its owner is gone.

**Pause.** A pause stops named lanes (`claims`, `rounds`, `publish`) on one repository and leaves the rest
of the world running. A reservation keeps specific beads unclaimed.

**Cutover mode** holds a stopped world with a pause on every lane of every repository in place of the halt
stamp, so the scheduler can run while no work moves. It is entered only from a stopped world with no live
dwarf, and `world stop` leaves it.

**Store maintenance.** `freeze-store` writes a drop-in that gives the store's service a condition that can
never be met, then stops the scheduler and the store. `store-maintenance` records its owner, stops the store
for one command, forwards interrupts to it, and restarts the store.

**Slay.** `slay` confirms the bead exists, records the disposition, and stops the dwarf: it stops the unit,
or sends TERM when there is none, and sends KILL after 60 seconds. It then releases the claim and deals with
the work. Uncommitted changes are saved as a patch and committed to the bead's branch. With `--reopen`, a
branch holding commits the base lacks is kept for the next dwarf; with `--close` it is parked at
`refs/slain/<id>` before deletion. `--keep-work` leaves branch and worktree untouched. It ends by writing a
note on the bead and checking that no process or pid file remains.

## How it fails

| Condition | Result | Clears when |
|---|---|---|
| Scheduler does not answer halt or resume | `stop INCOMPLETE` or running degraded, exit 1 | the scheduler runs; repeat the verb |
| A unit will not stop | named in the output, exit 1 | stopped by hand; repeat |
| Drain times out | `NOT DRAINED`, a page, exit 1; the stamp stays | `world resume`, or a deadline drain |
| `start` in cutover mode, or `cutover-mode` with a live dwarf | refused | `world stop` first |
| `store-maintenance` command cannot run | exit 127; the store is restarted | a valid command |
| `slay` cannot save the worktree | the worktree is left in place, exit 1 | fixed by hand |
| `slay --close` cannot park a branch | deletion refused, exit 1 | fixed by hand |
| The dwarf survives KILL | `SURVIVED a KILL`, exit 1 | investigation |
| The holder session is still running after the stop | the claim is left in place, exit 1 | the session ending |

## How it is tested

Unit tests sit in each module; the slay decisions run entirely against fake ports in `src/slay/tests.rs`.
Three integration tests exist: `world_planes.rs` reads the shipped unit templates and checks planes and the
keep list, `dwarves_config_lock.rs` checks that limit changes wait for the config lock, and
`no_fork_edges.rs` scans the source for unmarked child process starts. No test in this crate runs the
`world` verbs against a real unit manager.

# ports

`ports` is a library of small traits that stand between harness code and the operating system: the clock, the
random source, child processes, the filesystem and the listening socket. Each trait (a "port") has a real
implementation and an in-memory one, so the same server code runs against the machine in production and
against a seeded, deterministic stand-in under test or in the simulator. The crate also carries three pieces of
accounting that ride on those ports: a per-thread tally of the programs a piece of work starts, a per-work
charge of CPU time and read calls, and compare-before-write helpers for state files. It depends only on `libc`
and [`system-paths`](../system-paths/README.md); the runtime, the lifecycle controller, the stores, the
simulator and several command-line tools link it.

## Interface

`ports` builds no program. Its public items, by module:

| Item | Kind | What it is |
|---|---|---|
| `Clock`, `WallClock`, `VirtualClock` | trait and two impls | Milliseconds on one timeline. `WallClock` is time since the epoch; `VirtualClock` is a shared counter that only moves forward (`advance`, `advance_to`). |
| `Rng`, `SeededRng` | trait and impl | A `u64` stream. `SeededRng` is SplitMix64, the generator the simulator uses, so one seed means one stream everywhere. |
| `os_seed`, `declared_seed` | functions | A seed from `getrandom(2)`; and the reading of a declared `SPIRA_SEED` value (a number is the seed, empty asks the kernel). |
| `Proc`, `ProcSpec`, `ProcOutput` | trait and data | Run one program with arguments, stdin bytes and a deadline; get its exit code, stdout and stderr. |
| `SysProc` | impl of `Proc` | The real one: runs the program as leader of a new process group and owns that group. |
| `CountingProc` | impl of `Proc` | Counts and records every program asked for, then refuses it (`refusing`) or hands it on (`over`). |
| `drain`, `Drain`, `Keep` | function and types | Reads a pipe to end-of-file on its own thread, keeping all bytes or only a tail. |
| `fs::Fs`, `RealFs`, `SimFs`, `SimFaults`, `Meta` | trait, impls, data | Every file call a server makes outside its database. |
| `net::Net`, `Listener`, `Stream`, `Dial`, `Peer` | traits and data | The listener and byte streams a server's event loop runs on. |
| `net::SimNet`, `SimClient`, `SimDial` | impls | The in-memory transport. |
| `tally::*` (`count_start`, `counting`, `in_tally`, `Tally`, `Counted`, `take_untallied`, `started`) | functions and types | The count of programs started, by name. |
| `tally::thread_cpu_us`, `thread_read_calls`, `read_calls_since` | functions | This thread's CPU microseconds and read system calls. |
| `cpu_charge::Charge`, `current`, `charging` | type and functions | CPU and read calls billed to one piece of work across threads. |
| `state::write_if_changed`, `replace_if_changed`, `Unchanged`, `data_writes` | functions | Write a file only when its content differs. |

The crate reads no configuration key itself. `declared_seed` interprets a value its caller read from
`SPIRA_SEED`.

## State it owns

None on disk. In memory it holds two process-wide values: the total of programs started (`tally::started`) and
the map of starts no tally took (`take_untallied` empties it).

## How it works

**Clock and randomness.** A `VirtualClock` is an `Arc<AtomicU64>`; clones share one timeline. `advance_to` uses
a max, so the clock never goes backward. `SimFs` and `SimNet` take a `VirtualClock` and a seed, which is what
makes a simulated run a function of its seed.

**Processes.** `SysProc::run` spawns the program with piped stdin, stdout and stderr and `process_group(0)`. One
thread writes the stdin bytes; two `Drain` threads read stdout and stderr while the child runs, so a child that
writes more than a pipe buffer does not stall. The caller's thread polls `waitid` with `WNOWAIT` every 2 ms: the
child is left unreaped until the group has been killed, which keeps its pid (the group id) from being reused.
When the child exits, `SIGKILL` goes to the whole group and the child is reaped, so nothing it started outlives
the call unless it left the group with `setsid`. The drains then get until the deadline, or 100 ms past the
reap, to reach end-of-file. A process that escaped the group and still holds a pipe leaves a drain thread
running that discards what it reads.

**Tally.** Every spawn path calls `count_start` once per program: `SysProc` does, and other paths call
`Command::counted()`. `count_start` bumps the process total and adds the program's file name to the calling
thread's current `Tally`. `counting(f)` opens a tally for the duration of `f`; `in_tally` carries a tally to a
thread that works on behalf of another. A `Tally` made with `for_effect(task, effect)` remembers its owner:
after `close`, a late start from a straggling thread is filed under that owner in the untallied map instead of
being lost. A start with no tally at all is filed under the thread's name.

**Charge.** `Charge::measure(f)` samples the thread's CPU time (`getrusage(RUSAGE_THREAD)`) and read-call count
(`syscr` in `/proc/thread-self/io`) around `f` and adds the differences. The read sample costs one read itself,
which `read_calls_since` subtracts. `charging` and `current` pass a charge to helper threads the same way
`in_tally` passes a tally.

**Filesystem.** `Fs` covers read, chunked read, append, write, create-new, rename, remove, list, mkdir,
metadata and the two syncs. `RealFs` maps each to `std::fs`; `append` creates the file and holds an exclusive
`flock` for the write, so two processes appending lines to one log do not interleave. `SimFs` keeps two maps of
path to entry, `live` and `durable`, and for each file how many bytes have been synced. `sync_file` marks a
file's current length durable; `sync_dir` copies a directory's live entries (creates, renames, removes) into
the durable map; `create_dir` is durable at once. `crash` replaces `live` with `durable` and truncates each
file to its synced length, which is what power loss would leave. Every call first draws three numbers from the
seed, always in the same order: a delay in virtual milliseconds (accumulated in `accrued_ms`), whether the call
fails, and whether it blocks until `release`. Tests can also force the next `n` calls to block (`hold_next`) or
make the `n`th call from now crash the disk and fail every later call until `revive` (`crash_after`).

**Network.** A `Stream` is poll-based and reports its `Peer` (pid and uid) as a value, so a server never asks a
socket who is on the other end. `SimNet` queues each client action as an event (connect, bytes, close, reset)
on that client's stream. `step` picks one stream that has a queued event using the seed, delivers the first
event on it, advances the virtual clock by 1 ms and wakes whoever waits. Events on one stream never reorder;
the order across streams is what the seed varies. Each connection has a capacity of 1 to 24 bytes drawn from
the seed for server-to-client bytes, so a server write becomes pending until the client reads. `trace` returns
the delivered events in order, one line each.

**State files.** `write_if_changed` and `replace_if_changed` read the file first and skip the write when the
bytes match. `Unchanged::Touch` refreshes the modification time instead, for readers that judge freshness by
it. `replace_if_changed` writes a temporary sibling and renames it over the target.

## How it fails

| Where | Trigger | What the caller sees | What clears it |
|---|---|---|---|
| `SysProc::run` | Program cannot be spawned | `Err("spawn <prog>: ...")` | Fix the path or `PATH`. |
| `SysProc::run` | Deadline passes with the program running | Group is killed; `Err("<prog> exceeded its <deadline> deadline; it printed: <end of stderr>")`, or `...; it printed nothing on stderr`. Stdout is discarded. | A longer deadline or a faster program. |
| `SysProc::run` | Program exits non-zero | `Ok` with that code. An exited program is never an `Err`. | Not an error of the port. |
| `CountingProc::refusing` | Any run | `Err("<prog>: no process may be spawned here")`, and the count rises | Expected in a simulation that must spawn nothing. |
| `declared_seed` | Value is neither empty nor a number | `Err` naming `SPIRA_SEED` and the value | Correct the value. |
| `os_seed` | `getrandom` fails or returns short | `Err("getrandom: ...")` | None; there is no clock fallback. |
| `Fs` (both) | Path does not exist | `ErrorKind::NotFound` | Create it. |
| `Fs::create_new` | File exists | `ErrorKind::AlreadyExists` | Remove it or pick another name. |
| `SimFs` | Seeded failure | `io::Error` "sim: injected failure" | Next call draws again. |
| `SimFs` | After `crash_after` fires | `BrokenPipe` "sim: crashed", then "sim: the process is down" | `revive`. |
| `SimNet::listen` | Path already has a listener | `ErrorKind::AddrInUse` | Drop the first listener. |
| `SimNet` streams | Reset, or connect to a path nobody listens on | `ConnectionReset` on read, `BrokenPipe` on write | A new connection. |
| `state::*` | Target directory missing or unwritable | The `io::Error`; `replace_if_changed` removes its temporary file | Create the directory. |

`Drain::join` waits without a cap: a holder of the write end that never closes it blocks the call. Use
`wait_closed(until)` then `take` where a bound is needed.

## How it is tested

Unit tests only, in each module. `RealFs`, `SysProc`, `Drain` and the state helpers run against the real kernel
in a scratch directory from [`testkit`](../testkit/README.md); `SysProc` is tested by running `true`. `SimFs`
tests cover the disk contract, what a crash keeps, blocking and release, `crash_after`, and that one seed gives
one history. `SimNet` tests show that both delivery orders of two streams occur across seeds, that one seed
gives identical traces, that bytes on one stream keep their order, back-pressure, peer identity and resets.
Not covered here: the deadline path of `SysProc`, `Charge`, and tally hand-off between threads; those are
exercised by the crates that use them.

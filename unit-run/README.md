# unit-run

`unit-run` records every execution of a systemd user unit: which unit ran, when it started and ended, how it
ended, and what it cost in CPU, memory and IO. It learns this from the user service manager's D-Bus signals,
not from the journal, and stores one row per execution in the `unit-run-dbus` family of the metrics store (see
[`tsd`](../tsd/README.md)). The crate has two parts: a listener program started by a user unit, and a library
that contains a dependency-free D-Bus client. The [`runtime`](../runtime/README.md) crate reuses that client
and the signal-folding types for its own control of systemd units.

## Interface

**Program `unit-run`**

| Verb | What it does |
|---|---|
| `watch [--family F]` | Runs the listener until its release is superseded. `F` defaults to `unit-run-dbus`. |
| `ensure-accounting [--dir DIR]` | Writes the user-manager drop-in that turns IO accounting on for every user unit, and re-executes the manager if it had to write it. `DIR` defaults to `$XDG_CONFIG_HOME` or `$HOME/.config`. |
| `check-config` | Validates the configuration the program needs and exits. |

Any other invocation prints the usage line and exits 2; a failed verb prints `unit-run: <reason>` and exits 1.

**Unit.** `systemd/spira-unit-run-dbus.service` (user unit, `Restart=always`, 10% CPU quota, 128 MiB memory
cap) runs `unit-run ensure-accounting` as a pre-start step whose failure is ignored, then `unit-run watch`. It
logs to `<run>/unit-run-dbus.log`.

**Configuration keys:** `SPIRA_INSTANCE` (stamped on each row), `SPIRA_METRICS_ENDPOINT`, and the broker's:
`SPIRA_RUN`, `SPIRA_BROKER_SOCKET`, `SPIRA_PUB_CONNECT_DEADLINE_MS`, `SPIRA_SEED`.

**Topic:** `unit/<name>/ran`, retained: `unit`, `result`, `exit_code`, `exit_status`, `ended_at`,
`invocation_id` of the unit's last run (`spira_pub::units`). It is what wakes the scheduler's rows that
declare a unit, and what one that was stopped reads at start.

A value is retained until a later run replaces it or for seven days, with one exception. A **one-off** unit
(`spira_pub::units::one_off`: a transient name made from a per-run number, commit, digest, time or UUID, or
a container scope) is
never named again, so its value is cleared with an empty retained publish when the manager unloads it
(`UnitRemoved`). Each start, after publishing the stored ends again, also reads `unit/+/ran` and clears those
of one-off units the manager no longer lists. The values of long-lived units and of reused transient names are
never cleared. Readers treat a clearing as a withdrawal, not an end.

**Topic:** `cost/units`, retained: `spira_pub::costs::Costs`, the processor time and disk bytes of the runs
that ended in the last hour, summed by minute of end and by whose work the unit did. A restart rebuilds it
from the stored rows.

**Metrics:** `spira_unit_runs` (count) and `spira_unit_run_seconds`, labelled `unit` and `result`. Transient
unit names of the form `run-r<hex>.service` are collapsed to `run-*.service` in the label.

After the run ends it records, `watch` also pushes `spira_timer_next_elapse_at`, labelled `unit`, for each
active timer the install ships (`spira_config::unit::shipped_timers`): the next elapse in wall-clock seconds,
a monotonic one converted, or `0` when systemd states none. A timer that is not active, or cannot be read,
is not pushed.

**Library:** `dbus::{Conn, Msg, Val, bus_path, unit_object_path, encode_call, encode_call_with, encode_signal,
encode_empty_return, decode, message_len}`; `watch::{Tracker, Next, unit_name, MANAGER, MATCH_RULES}`;
`Record`, `record_fields`, `ensure_io_accounting`; and `run_cli`, the program itself.

## State it owns

- The `unit-run-dbus` family in the metrics store. A row has `unit`, `kind` (`timer-triggered`, `service` or
  `other`), `invocation_id`, `started_at`, `ended_at`, `duration_ms`, `result`, `instance`, and when known
  `exit_code` (`exited`, `killed`, `dumped`), `exit_status`, `cpu_usec`, `memory_peak`, `io_read_bytes`,
  `io_write_bytes`, `triggered_by`. Absent facts are left out, not written as null.
- `<config home>/systemd/user.conf.d/spira-io-accounting.conf`, containing `[Manager]` and
  `DefaultIOAccounting=yes`.

## How it works

**The D-Bus client.** `dbus::Conn::connect` opens the user bus socket, authenticates with the `EXTERNAL`
mechanism and says hello. It can make a method call with a marshalled body and wait for its reply, queueing any
signals that arrive meanwhile, and return the next signal within a timeout. Messages are decoded into a small
value type, `Val`. Only the little-endian wire format and the types systemd uses are implemented.

**Folding signals into records.** The listener adds three match rules: `PropertiesChanged` on any object under
the manager's unit path, `NameOwnerChanged` for the manager's bus name, and the manager's `UnitRemoved`. It then calls the manager's
`Subscribe`. `watch::Tracker` keeps a property set per unit object path for `.service` and `.scope` units:

1. A signal whose `ActiveState` is a live state marks the unit live and asks for a snapshot: the listener reads
   the unit's properties with `GetAll` now, in case the unit object is gone by the time it ends.
2. A signal whose `ActiveState` is `inactive` or `failed`, for a unit marked live, closes the run: the listener
   reads the final properties back and calls `finish`.
3. `finish` produces a `Record` if the unit has an invocation id not already recorded, a start time, and an end
   at or after the tracker's starting point. The result is the manager's `Result` property, or `failed` or
   `success` from the final state.

A read-back whose invocation id is blank or differs from the tracked one is discarded, because a unit that was
already garbage-collected answers with an empty stub that would overwrite what the signals carried. The tracker
remembers the last 8192 recorded invocation ids so that a manager reload re-announcing an idle unit does not
record it twice. If the manager's bus name changes owner (the manager restarted), the listener subscribes
again.

**Starting and restarting without gaps or duplicates.** Before it listens, `watch` reads the last two hours of
the family from the store and retries every 10 s until that read succeeds; it does not start without it. From
those rows it takes the set of invocation ids already stored and the latest `ended_at`. After arming the match
rules it runs `catch_up`: it lists the manager's loaded units, records those that ended since the latest stored
end (or in the last two hours, with no stored row), and marks running ones live so their end is recorded when it signals. Any overlap is absorbed by the
invocation-id set.

**Publishing.** Each record's end is published as it is recorded, whether or not the scheduler is running. An
end the broker has not taken is kept, newest per unit, and offered again at each pass of the listener. A run
that started before one already said of its unit is not published over it.

**Storing.** For each record the listener looks up the unit's `TriggeredBy` once through `systemctl --user show`
and caches it, builds the row, and offers it to a `Backlog`. The backlog pushes rows oldest first through
`tsd::store::Pusher` and stops at the first refusal, so order is kept while the store is down; it holds up to
20 000 rows and then drops the oldest. The metric samples are pushed separately and are best-effort.

**Restarting at any moment.** The watcher never exits on its own; activation restarts it like any service. When it
sees a run go live it stores a start marker in the `unit-run-dbus-started` family. On the next start the markers
of the last two hours with no stored record, and no run going now, are recorded with the start the marker holds
and the moment the watcher found the unit gone as the end (`result` `unknown`): the manager drops a transient
unit that exits cleanly, so a run that both starts and ends while the watcher is down is visible only if it
failed (failed units stay loaded). With an empty store the catch-up window is the last two hours.

**IO accounting.** IO byte counts exist only when the user manager accounts IO and the `io` cgroup controller
is delegated to it. `ensure-accounting` handles the first (the drop-in plus `systemctl --user daemon-reexec`)
and reports the second, which needs root, on stderr.

## How it fails

| Trigger | What is printed | Effect and remedy |
|---|---|---|
| Configuration invalid at `watch` start | `unit-run: <config error>`; exit 1 | Fix the configuration; systemd restarts the unit. |
| Resume read refused | `unit-run watch: resume read refused: <error>; retrying in 10s` | The listener waits; nothing is recorded until the store answers. Runs that end meanwhile are picked up by `catch_up` if their units are still loaded. |
| Bus socket missing or auth fails | `unit-run: <reason>`; exit 1 | Needs a running user manager and session bus. |
| Bus read or decode error while listening | `unit-run: <reason>`; exit 1 | Restarted by systemd; resume logic covers the gap. |
| Broker unreachable | `spira-pub[unit-run]: <reason>` | The end is held and offered again; it is lost if the listener stops first. |
| Store refuses a row | `unit-run watch: N row(s) held: <error>` | Rows wait in the backlog and are retried on each flush. |
| Backlog full | `unit-run watch: backlog full (20000) while the store refuses rows; dropped the oldest` | The oldest record is lost. Restore the store. |
| `io` controller not delegated | `unit-run: the io cgroup controller is not delegated to the user manager, ...; set Delegate=io in a user@.service drop-in (root) and restart the user manager` | Records carry no IO bytes until an administrator does so. |
| `ensure-accounting` with no config home | `neither XDG_CONFIG_HOME nor HOME is set` | Pass `--dir`. |

A run that both starts and ends while no listener is running, on a unit the manager has unloaded before the
next listener's `catch_up`, is not recorded.

## How it is tested

Unit tests in `watch.rs` drive the tracker with hand-built property changes: a successful run, a non-zero
exit and a timeout, a run recorded only once, history that is not an event, an adopted run, the resume point,
and the release-superseded decision. A unit test in `cli.rs` drives the listener over a scripted bus against a
real broker and reads back the retained end. Unit tests in `dbus.rs` encode and decode messages, including a truncated
one, and run `Conn` over a socket pair with a scripted peer. The integration test `tests/accounting.rs`
(feature `integration`) checks that the drop-in is written once, the controller check, that the shipped unit
file runs `ensure-accounting`, and that a record carries the fields its consumers read. `Backlog`, `Triggers`
and the `watch` command's main loop have no tests in this crate, and nothing here runs against a real user
manager; the runtime crate's tests exercise the same client against a fake bus.

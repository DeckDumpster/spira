# watchdog

`watchdog` builds `spira-watchdog`, the one watcher that runs outside the loop. Every other check in the
harness is a task inside [`spira-runtime`](../spira-runtime/README.md), so none of them can report that the
loop itself is gone. This program is run by a timer, looks at the scheduler's unit and control socket,
restarts the scheduler when it is down or stuck, and raises an alarm. It uses the unit manager port and
socket client from [`runtime`](../runtime/README.md) and publishes on the message broker.

## Interface

**Program `spira-watchdog`.**

| Verb | Purpose |
|---|---|
| `pass` | one check: decide, act, exit |
| `render <os> <program> <every-secs>` | print the timer definition for an operating system |

| Exit | Meaning |
|---|---|
| 0 | scheduler healthy, or state unknown this pass |
| 2 | scheduler down or stuck |
| 1 | the pass itself failed |

**Config keys**, all required: `SPIRA_WATCHDOG_BOUND_SECS` (how old the last turn may be), `SPIRA_RUNTIME_SOCKET`,
`SPIRA_WATCHDOG_UNIT` (the scheduler's unit), `SPIRA_RUN`, `SPIRA_WATCHDOG_UNIT_LOG`. The installer reads
`SPIRA_WATCHDOG_EVERY_SECS` to set the timer. `XDG_RUNTIME_DIR` locates the in-flight marker.

**Topics.** It publishes a one-time page on `watch/spira-watchdog/event` and holds the retained alarm
`alarm/watchdog` while the scheduler is down.

**Units.** The installer renders `spira-watchdog-<instance>.service` and `.timer` from `render`.

## State it owns

- `<run>/watchdog-incident.json`: the open incident, with when it began, the reason, how many starts were
  tried, the last error, and whether the page was sent.
- `<run>/watchdog-restarts.json`: the unit's restart count at the last pass.
- The retained topic `alarm/watchdog`.

## How it works

A pass gathers three facts: the unit's state from the unit manager, `passed_at` from `scheduler status`
(the time of the last committed turn), and the age of the in-flight marker. `decide` turns them into one of
four verdicts.

| Verdict | When |
|---|---|
| `Healthy` | the unit is active and a turn committed within the bound |
| `Absent` | the unit is missing, inactive or failed, or its restart count rose since the last pass |
| `Wedged` | the unit is active but the last turn is older than the bound, or it has been starting or stopping longer than the bound, or the socket is silent and the marker is older than the bound |
| `Unknown` | the facts do not settle it; nothing is done this pass |

For `Absent` the watchdog clears the unit's failed state and starts it. For `Wedged` it restarts it. Starts
are spaced: 60 seconds after the first, doubling to 900. After two starts in one incident it pages once,
with the unit's state and the last eight lines of the unit's log. A page that could not be sent is tried
again on the next pass. The alarm is set on every unhealthy pass and cleared on every healthy one, and the
incident file is removed when the scheduler is healthy.

`render` prints a service and timer for the unit manager, a job definition for launchd, or a crontab line.

## How it fails

| Condition | Result | Clears when |
|---|---|---|
| A required key is unset or the bound is zero | exit 1 with the key named | the key is set |
| The unit manager's bus cannot be connected | exit 1 with the error; no restart | the bus is reachable |
| A platform other than Linux | exit 1: `no Units backend reads an installed service on this platform yet` | none |
| The start or restart fails | recorded in the incident as `last_error`; retried after the backoff | a start succeeds |
| The broker is unreachable | the page is marked unsent and retried; the restart still happens | the broker returns |
| `render` given a zero interval or unknown system | refused, exit 1 | a valid argument |

## How it is tested

Unit tests drive `decide` and a whole pass with `ScriptedUnits`, a virtual clock and fakes for the status
read, the marker and the pager. `tests/alarm_topics.rs` is an integration test of the alarm topic. Nothing
tests the rendered timer against a real unit manager.

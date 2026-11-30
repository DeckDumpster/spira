# heimdall

`heimdall` is the library that judges whether the work loop itself is running. It turns a set of readings
(when the sentinel task last fired, how old the bead mirror is, the newest gate results, which builders have
gone silent) into named alert causes, debounces them so one bad sample raises nothing, and describes the
writes that announce them. It repairs nothing. It has no program of its own: the scheduler's
`reconcile.heimdall` task (`spira-runtime/src/tasks/b/reconcile_heimdall.rs`) gathers the readings, calls the
pure functions here and performs the writes through the lifecycle store, the broker and the mail library.

## Interface

Library entry points, all used by the `reconcile.heimdall` task:

| Item | Purpose |
|---|---|
| `hosted::classify(&Readings, &Thresholds) -> Vec<Firing>` | The firing causes for one pass, sorted by key. |
| `hosted::step(...)` | One pass of the debounce machine over the firing set, counters saturated. |
| `reconcile::step_keys`, `reconcile::Step`, `reconcile::Trigger` | The debounce machine and its per-key outcome. |
| `streak::find`, `streak::find_noverdict`, `streak::hold` | The gate streak rules. |
| `gather::gate_runs(&LcClient)` | Reads each repository's newest gate rows from the `Gate/gate` section. |
| `conditions::Conditions`, `conditions::LcConditions` | The port for `condition set`, `clear` and `list` on the store. |
| `alerts::alert_write`, `alerts::body_with`, `alerts::clear_reason_with` | The text and write of one alert. |
| `alarm::step`, `alarm::Announcer`, `alarm::delivered` | The retained `alarm/<key>` topics. |
| `broker::check`, `broker::step`, `broker::perform`, `broker::send_page` | The broker outage check and its one page. |
| `fallback::build`, `fallback::write`, `fallback::remove` | The fallback file. |

The alert causes `classify` can produce:

| Key | Fires when |
|---|---|
| `sentinel-stale` | The sentinel task is not armed in the scheduler, or last fired longer ago than `pass_stale`. Not judged while the world is halted or draining. |
| `mirror-stale` | A wiki is configured and holds no bead mirror, or the mirror's age exceeds `mirror_stale`. |
| `lease-unreclaimed` | At least one bead holds a lease with no live dwarf past the ghost threshold. |
| `restart-loop:<unit>` | A unit restarted more than `restart_threshold` times in the window. |
| `gate-red-streak/<repo>` | The newest N gates since the last PASS all failed `branch-red` on N different beads at one unit and one line. |
| `gate-noverdict-streak/<repo>` | Since the last PASS, N different beads ended `NO_VERDICT` for the same reason. |
| `builder-still:<bead>` | A live builder's command tree has written nothing for longer than `still_secs`. |
| `broker-down` | The broker refused or timed out a connect on two passes running (handled in `broker`, not `classify`). |

Config keys are read by the task, not by this crate: `SPIRA_HEIMDALL_CONFIRM`, `SPIRA_HEIMDALL_CLEAR`,
`SPIRA_HEIMDALL_REFRESH`, `SPIRA_HEIMDALL_PASS_STALE`, `SPIRA_HEIMDALL_MIRROR_STALE`,
`SPIRA_HEIMDALL_GHOST_STALE`, `SPIRA_HEIMDALL_RESTARTS`, `SPIRA_HEIMDALL_RESTART_WINDOW`,
`SPIRA_HEIMDALL_RED_STREAK`, `SPIRA_HEIMDALL_NOVERDICT_STREAK`, `SPIRA_HEIMDALL_STILL_SECS`, and the cadence
key `SPIRA_RUNTIME_RECONCILE_HEIMDALL_SECS`.

Topics published: one retained value per firing key on `alarm/<key>` (the key passed through
`spira_pub::segment`), as publisher `heimdall`. The broker check connects as `heimdall-check` so its coming
and going does not mark the resident publisher gone.

## State it owns

- Control-plane conditions `conditions/heimdall/<key>` of type `Alert` in the lifecycle store, written through
  `spira-lc condition set|clear`. There is one condition per cause: a cause that returns re-raises the same
  key. The message's first line is the alert's title (`alerts::message_of`), which the cockpit's attention
  panel shows. The store counts flaps and forgets an acknowledgement when a condition returns; the
  acknowledgement and silence fields of a condition belong to the panel, and this crate never writes them.
- `<run>/heimdall.alerts.json`, the fallback file: a JSON object with `at`, `db_reachable`, `db_write_ok`,
  `why` and the list of firing alerts. It exists only while the store could not be written.
- The debounce counters, the alarm set and the broker outage record are not files here; the task journals
  them as its carried state.

## How it works

A pass has three stages. First the task builds a `hosted::Readings` value, each field read from the
component that owns the fact: the sentinel task's row of the scheduler's status, the mirror file's mtime,
the halt and drain stamps in the run directory, `<run>/strands.json`, the `Gate/gate` section, and each live
builder's `<bead>.still` file. `classify` is pure: it takes the readings and thresholds and returns the
firing set.

Second, `reconcile::step_keys` advances one `KeyState` per key in the union of the firing set and the keys
already known. A key that is firing increments `seen` and zeroes `unseen`; a key that is not does the
reverse. The triggers are:

| Trigger | Condition | Effect |
|---|---|---|
| `ConfirmRaise` | not firing before, firing now, `seen >= confirm` | set the condition to True; `first` and `flaps` are bumped |
| `ConfirmClear` | firing before, not firing now, `unseen >= clear` | clear the condition |
| `Refresh` | firing before and now, `refresh` seconds since the last write | rewrite the evidence |
| `None` | anything else | nothing |

`Step::on_success` and `Step::on_failure` give the state to keep after the write. A failed raise rolls back
the flap it added but keeps `first`. When the store is unreachable, counters still advance but no trigger is
produced, so the transition happens on the first pass after it answers. `hosted::step` caps `seen` and
`unseen` at their thresholds so a steady key leaves its state byte-identical and nothing is journaled.

Third, the alarm topics follow the sighting, not the debounce. `alarm::step` adds a `Raised` record the
first pass a key fires, with the title frozen so the retained value does not change every pass, and marks a
key `clearing` the first pass its check ran and it did not fire. A key whose reading could not be taken
stands. `Announcer::deliver` publishes every live alarm and clears every clearing one, and re-sends the held
set whenever the publisher reconnects. `alarm::delivered` forgets only the clears the broker accepted.

The streak rules read gate rows newest first and stop at the repository's last PASS. A red streak needs N
consecutive `FAIL` rows with reason `branch-red`, the same `red_unit` and `red_line`, and N distinct beads.
A no-verdict streak walks the `NO_VERDICT` rows that share the newest one's reason, skipping `FAIL` rows,
until N distinct beads are seen. When the gate rows cannot be read, `streak::hold` keeps an already raised
streak firing rather than clearing it on a failed read.

The broker check is separate because its alert cannot travel through the broker. `broker::step` records the
first failed connect, and on the second raises `broker-down` as a condition and sends one urgent mail to the
operator mailbox. The mail is sent on its own thread under a five-second deadline with a claim flag, so a
send reported as failed can never deliver later and produce a second mail for the same outage. The first
pass that connects clears the condition. The mail is of kind `alert`, not `note`, because a note to the
operator is passed on to the Concierge, which reads its mail through the broker and so could not see it.
`broker-down` does not go through the confirm and clear counters and has no `alarm/` topic.

The crate is built so that it cannot hang or contend with the loop it watches: it runs no git command,
opens no checkout, runs no gate or test, and every store call, publish and send is bounded by a deadline.
It does not judge the scheduler that runs it; a check cannot observe the failure of the thing running it,
so that is the job of [watchdog](../watchdog/README.md).

## How it fails

- Store unreachable: no raise, clear or refresh is attempted; the task writes the fallback file listing what
  is firing, and removes it on the first pass the store answers.
- Store call timed out: `conditions::Failure` distinguishes a deadline (saturated) from a store that is not
  listening. A saturated list leaves the store counted as reachable and holds the due write for the next
  pass.
- Gate section unreadable: `gather::gate_runs` returns `None`; raised streaks are held, none is raised.
- Broker not answering: alarm topics are not delivered; `Announcer::deliver` logs
  `heimdall alarm topics: <error>` and returns no cleared keys, so every clear is owed again.
- Page not sent within the deadline: `send_page` returns `the send did not finish within 5s`; the outage
  stays unpaged and the next pass tries again.
- A broker error that is neither unreachable nor a timeout prints
  `heimdall: the broker was not checked: <error>` and leaves the outage state as it was.

## How it is tested

Unit tests sit beside each module and use hand-built readings, rows and state maps: `hosted` (cause firing
and counter saturation), `reconcile` (every trigger and both failure paths), `streak`, `broker` (the outage
step, the deadline claim), `fallback` (file round trip, using `testkit::TempDir`), `conditions` (an
in-memory store exchange) and `gather`. `tests/no_fork_edges.rs`, built with the `integration` feature,
scans the source for any launch of another harness program that is not marked `FORK-EDGE:`. The task-level
behaviour is tested in `spira-runtime/tests/it/task_b_reconcile_heimdall.rs`. Not covered here: a real
broker, a real mail delivery, and the `restart-loop` cause end to end, since the task never supplies restart
counts.

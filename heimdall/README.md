# heimdall

`heimdall` is the library that judges whether the work loop itself is running. It turns a set of readings
(when the sentinel task last fired, how old the bead mirror is, the newest gate results, which builders have
gone silent) into named alert causes, debounces them so one bad sample raises nothing, and describes the
writes that announce them. It repairs nothing. Its program, `spira-heimdall serve`, is a resident unit
apart from the scheduler, so it goes on watching while the scheduler is down. `spira-heimdall pass` is one look, run by hand.
It gathers the readings, calls the pure functions here and performs the writes through the lifecycle store, the
broker and the mail library. `watch::decide` is its decision entry point; the debounce counters, the alarm set and
the broker outage record are carried between passes in `$SPIRA_RUN/heimdall.state.json`.

## Interface

Library entry points, all used by `spira-heimdall`:

| Item | Purpose |
|---|---|
| `hosted::classify(&Readings, &Thresholds) -> Vec<Firing>` | The firing causes for one pass, sorted by key. |
| `hosted::step(...)` | One pass of the debounce machine over the firing set, counters saturated. |
| `reconcile::step_keys`, `reconcile::Step`, `reconcile::Trigger` | The debounce machine and its per-key outcome. |
| `streak::find`, `streak::find_noverdict`, `streak::find_cold`, `streak::hold`, `streak::hold_cold` | The gate streak rules. |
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
| `gate-red-streak/<repo>` | The newest N gates since the last PASS all failed `branch-red` on N different beads at one unit and one line. |
| `gate-noverdict-streak/<repo>` | Since the last PASS, N different beads ended `NO_VERDICT` for the same reason. |
| `gate-cold-streak/<repo>` | The newest N gates that prepared a build directory all built it cold. Raised, it stands until one builds `builder` or `warm`. |
| `builder-still:<bead>` | A live builder's command tree has written nothing for longer than `still_secs`. |
| `facts-unavailable/<task>` | A scheduler task has had no good turn for longer than `facts_secs`, counted from its first turn without facts: the alert says the task is stopped and names the number of turns without facts and the time since a good one; the evidence adds how long ago the latest failed turn was, and its reason. Not judged while the world is halted or draining; an unreadable `scheduler status` holds a raised one. |
| `broker-down` | The broker refused or timed out a connect on two passes running (handled in `broker`, not `classify`). |

## When it looks

An idle host costs nothing: no process start, no store call, no write to `heimdall.state.json`, no metric
push. The program looks again only on a cause, or on a deadline it armed from a fact it read (`wake::next_look`).

| Cause | Heard by |
|---|---|
| A gate row written, a heimdall condition changed | the store's `watch` over `telemetry/sections/Gate/` and `conditions/heimdall/` |
| A `dwarf/<bead>.still` written or removed; `world.halted` or `world.draining` created or removed | inotify on `<run>/dwarf` and `<run>` |
| The sentinel's owed wake or a task's facts run changing in `scheduler status` | the store's `watch` over the runtime's journal (`runtime/state/`, `runtime/schedule/`), then one `scheduler status` call; a journal turn that moved neither is not a look |

| Deadline | At |
|---|---|
| The sentinel's owed wake | `next_due_at` + `SPIRA_HEIMDALL_PASS_STALE` (+1 s: the first second the age is over it) |
| A still file | `since` + `SPIRA_HEIMDALL_STILL_SECS` (+1 s) |
| A facts run | `since` + `SPIRA_HEIMDALL_FACTS_SECS` (+1 s) |
| A key counting toward its raise or clear | `SPIRA_HEIMDALL_SIGHT_SECS` after the sighting |
| A raised key | `SPIRA_HEIMDALL_REFRESH` after its last write |
| A read that failed (the store, `scheduler status`, the Gate section) | `SPIRA_HEIMDALL_SIGHT_SECS` on |

The one look kept on a period is the broker's, every `SPIRA_HEIMDALL_BROKER_SECS`: a hung broker announces
nothing. A connect that finds the outage as it was does nothing else; one that changes it makes a full look
with its reading. A dwarf whose holder dies without removing its still file is not heard until the next cause.

Config keys are read by the program, not by this crate: `SPIRA_HEIMDALL_CONFIRM`, `SPIRA_HEIMDALL_CLEAR`,
`SPIRA_HEIMDALL_REFRESH`, `SPIRA_HEIMDALL_PASS_STALE`,
`SPIRA_HEIMDALL_RED_STREAK`, `SPIRA_HEIMDALL_NOVERDICT_STREAK`, `SPIRA_HEIMDALL_COLD_STREAK` (the cold run's
length; 0 turns the check off), `SPIRA_HEIMDALL_STILL_SECS`, `SPIRA_HEIMDALL_FACTS_SECS`, `SPIRA_HEIMDALL_SIGHT_SECS` and `SPIRA_HEIMDALL_BROKER_SECS`.

Topics published: one retained value per firing key on `alarm/<key>` (the key passed through
`spira_pub::segment`), as publisher `heimdall`. The broker check connects as `heimdall-check` so its coming
and going does not mark the resident publisher gone.

## State it owns

- Control-plane conditions `conditions/heimdall/<key>` of type `Alert` in the lifecycle store, written through
  `spira-lc condition set|clear`. There is one condition per cause: a cause that returns re-raises the same
  key. The message's first line is the alert's title (`alerts::message_of`). The store counts flaps and forgets an acknowledgement when a condition returns; this
  crate never writes a condition's acknowledgement or silence fields.
- `<run>/heimdall.alerts.json`, the fallback file: a JSON object with `at`, `db_reachable`, `db_write_ok`,
  `why` and the list of firing alerts. It exists only while the store could not be written.
- The debounce counters, the alarm set and the broker outage record are not files here; the program carries
  them in `heimdall.state.json`, rewritten only when they change.

## How it works

A pass has three stages. First the task builds a `hosted::Readings` value, each field read from the
component that owns the fact: the sentinel task's row of the scheduler's status, the mirror file's mtime,
the halt and drain stamps in the run directory, the `Gate/gate` section, and each live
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
until N distinct beads are seen. A cold streak reads only the rows with a `build_dir`, and `streak::hold_cold`
keeps a raised one while the section shows no `builder` or `warm` row, since cold rows age out of its window.
When the gate rows cannot be read, `streak::hold` keeps an already raised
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
behaviour is not tested here. Not covered here: a real
broker and a real mail delivery.

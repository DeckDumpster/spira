# heimdall — the watchdog over the loop

Replaces `spira/heimdall.sh`. heimdall has one pass: the `reconcile.heimdall` task the
scheduler hosts (`spira-runtime/src/tasks/b/reconcile_heimdall.rs`, whose contract comment is
the task's contract). This crate is the library `spira-runtime` links: what the tick judges and
what it says. It builds no program.

## 1. Intent

Heimdall's only power is speech. It reads facts from what owns them, asks the store, and
compares what it found to thresholds. It does not repair, restart, reclaim, land, kill or call
anything, and it must not grow the ability to — a watchdog that can act is a second controller
with no supervisor of its own, and the first thing it would do wrong is fight the sentinel over
the same resource.

**Why it exists.** `law-file-it-and-let-the-loop-fix-it` says a harness defect is filed
and fixed by the loop, never by hand — including a fault that stops the loop. That is
only honest if something notices the loop has stopped and says so. Without this, the
statute's one hard case resolves to silence. It judges the sentinel from outside the
sentinel: a check cannot observe the failure of the thing running it. For the same reason it
does not judge its own scheduler; the watchdog watcher on the platform's timer does.

**It must not be able to livelock.** No git, no worktrees, no repo checkouts, no gate, no test
run, no fetch. The observe and every effect carry a deadline.

**The tick** runs every `SPIRA_RUNTIME_RECONCILE_HEIMDALL_SECS` (2 min), single-flight:

1. `reconcile.heimdall.observe`, a probe, takes one snapshot: the sentinel task from
   `scheduler status`, the beads mirror file's mtime under `SPIRA_WIKI`, the store's heimdall
   conditions (the read probe), the gate rows, the world stamps, the strands file, each live builder's still
   file, and one connect to the broker.
2. `decide` classifies it (`hosted::classify`) and steps each key's debounce
   (`hosted::step`). It is pure: the clock and the snapshot go in; the next carry and the
   effects come out.
3. The effects speak:

| effect | what |
|---|---|
| `reconcile.heimdall.raise`, `.refresh` | `condition set <key> --type Alert --status True` |
| `reconcile.heimdall.clear` | `condition clear <key>` |
| `reconcile.heimdall.fallback` | the fallback file, while the store is unreachable |
| `reconcile.heimdall.alarms` | retained `alarm/<key>` on the broker |
| `reconcile.heimdall.broker` | the `broker-down` condition and one operator mail per outage |

**The carry** is journaled as `reconcile.heimdall.state`, written only when it changes: each
key's counters, the standing alarms with any clear the broker has not taken, and the broker
outage. A restart neither forgets a sighting nor pages an outage twice. Nothing else is kept
between ticks, and no per-pass file is written: the pass's liveness is `scheduler status`.

**Where the alert goes.** The control plane is the record: one condition per CAUSE at
`conditions/heimdall/<key>`, type `Alert`, never a bd item. The fallback file
(`$SPIRA_RUN/heimdall.alerts.json`, `fallback.rs`) is written while the store cannot be
reached — its EXISTENCE is itself that statement — and the observe removes it once the store
answers, so there is never a second source of truth standing beside a working first one. With
the store unreachable nothing is written to it, and a tick that would raise is refused unless
the alarms or the broker outage have something new to send.

**Each firing key is also a topic**, `alarm/<key>` (`alarm.rs`): retained `{text, since, at}`,
frozen at the tick the key first fired in, and cleared with an empty publish on the first tick
whose check ran and did not see it. It follows the sighting, not the debounce. A check that
could not run clears nothing. A publish that fails is logged and is not the effect's failure;
the clear stays carried, and the publisher sends what it holds again when it reconnects.

**A down broker** (`broker.rs`): every observe makes one connect. The second failed pass running
raises `conditions/heimdall/broker-down` and mails the operator, once per outage; neither path
uses the broker, and the mail does not wait on the store. The first pass that connects clears
it. It is an `alert` mail because the operator's door sends a `note` on to the Concierge, who
cannot see a down broker's traffic. It does not pass the confirm/clear debounce and has no
`alarm/` topic.

**The condition is a contract with the attention panel** (`cockpit/panel/src/store.rs`): the
message's first line is the title, the store counts `flaps`, and `acked` and `silent_until`
are the panel's to write. The store forgets `acked` when the condition RETURNS; Heimdall never
touches `silent_until`.

**Noise is the failure mode.** Three defences, in this order of how much they matter: (1)
thresholds from settings; (2) a condition must hold for `SPIRA_HEIMDALL_CONFIRM` consecutive
passes before it fires and clear for `SPIRA_HEIMDALL_CLEAR` before it is retracted; (3) one
condition per cause forever, re-raised and flap-counted.

## 2. Contract

### 2.1 Modules

| module | what | pure? |
|---|---|---|
| `hosted.rs` | the classifier: the hosted readings in, firing records out; the saturated debounce step | **yes** |
| `reconcile.rs` | the confirm/clear/refresh machine | **yes** |
| `state.rs` | one key's debounce counters | **yes** |
| `streak.rs` | the gate's shared-red and no-verdict streaks | **yes** |
| `classify.rs` | the firing record | **yes** |
| `alerts.rs` | an alert's body and its write, against the `Conditions` port | no |
| `conditions.rs` | the `condition` verb over the lifecycle socket | no — the port |
| `gather.rs` | the gate rows from the `Gate/gate` section | no |
| `alarm.rs` | the alarms, their topics and the publisher | no — its step is pure |
| `broker.rs` | one connect and the operator mail | no — its step is pure |
| `fallback.rs` | the fallback-file write and remove | no — but its JSON shape is pure |
| `util.rs` | the trim of a store answer | yes |

### 2.2 The store port (`conditions.rs`)

`condition list|set|clear --owner heimdall`, bounded by the client's timeout. A list that
times out is saturation, not an unreachable store.

### 2.3 Files

| path | mode | what |
|---|---|---|
| `$SPIRA_RUN/heimdall.alerts.json` | w/rm | the fallback channel |
| `$SPIRA_RUN/strands.json` | r | strand's episode JSON |
| `$SPIRA_WIKI/raw/spira-beads/spira.jsonl` | stat | the beads mirror; its mtime is the reading, and its absence under a configured wiki is one too |
| `$SPIRA_RUN/dwarf/<bead>.still` | r | a live builder's silent command tree: `since`, `at`, `command`, `command_secs` |
| `$SPIRA_RUN/world.halted`, `world.draining` | r | presence is the reading |

### 2.4 Control-plane conditions

`condition list` (the read probe), `condition set <key> --type Alert --status True` (raise and
re-raise) and `condition clear <key>`. The observe writes nothing.

**The write probe is retired.** It set `heimdall-write-probe` False on every pass. After the
port to the scheduler nothing read its outcome, and each write was a store revision on an
otherwise idle pass. Whether the store takes writes is known from a write something needs: a
raise, refresh or clear that fails is that effect's failure. A row an earlier release stored is
left to the condition tooling.

## 3. Decisions

1. **`heimdall` is its own crate, not a module of `sentinel` or `dwarf`.** No existing crate
   owned this area: heimdall watches the LOOP, including the sentinel, so living inside
   sentinel would be the watchdog housed inside what it watches.
2. **Alerts are control-plane conditions, not bd items.** An alert's state is a fact the
   control plane owns; keeping it in bd made alerts most of bd's rows.
3. **There is no write probe** (§2.4): idle costs no store revision. A condition list that
   answers, even with no rows, is the proof that the store was read.

## 4. Tests

The task is tested through `decide`, its runners and the scheduler's task rig in
`spira-runtime/tests/it/task_b_reconcile_heimdall.rs`, against a real broker where a topic or
an outage is the subject. This crate's unit tests hold the pure rules and the ports, and
`tests/no_fork_edges.rs` refuses an unmarked child process.

# store-view

`store-view` is an in-memory copy of the hot part of the control store, kept current by the store's watch. It
exists so that a long-running process (the scheduler, the cockpit collector, the read endpoint) can answer its
frequent reads, such as the open batch of a repository, the open rounds, the live lifecycle rows and the ready
counts, without a store call each time, and can refuse to answer when it can no longer vouch for what it
holds. The one type is `Projection`. It calls [`spira-store`](../spira-store/README.md) for the client and the
row types, and `spira-config` for two keys. It is called by `spira-runtime`, `cockpit-collect`, `batcher-cut`,
`spira-claim` and [`loom`](../loom/README.md). The group is described in
[Stores](../docs/components/stores.md).

## Interface

The crate is a library of one file. Building and running a projection:

| Call | Meaning |
|---|---|
| `Projection::new(client, stale_after, clock)` | A projection over a client with an explicit staleness bound and clock. |
| `Projection::configured(client)` | The same with the bound from `SPIRA_STORE_VIEW_STALE_MS` on the wall clock; refused when `SPIRA_LC_LIFECYCLE_ON_STORE` is `0`. |
| `Projection::hot(client)` | The process's installed projection if there is one, else a new configured one. |
| `.with_prefixes(extra)` | Adds key prefixes to the watch beyond the fixed six. Their events are reported by `poll` and end held answers, but are not applied to rows. |
| `.load()` | Reads everything afresh. |
| `.refresh_batches()` | Reads only the batch records. Row reads and the ready counts then refuse until a full load. |
| `.batches_current()` | Nothing when a watch is running; otherwise `refresh_batches`. |
| `.poll()` | One step: a load when nothing is held, else one watch call and its application. Returns `Polled::Quiet { rev }`, `Applied { through, keys }` or `Reloaded { rev }`. |
| `.watch_argv()` / `.apply_watch(answer)` | The two halves of `poll`, for a caller that sends the watch itself. |
| `.run(stop, observe)` | Marks the projection as watched and polls until `stop` is set, calling `observe` after each successful poll. Meant for a thread of its own. |
| `.hold_watching()` / `.watching()` | Sets and reads the "a watch keeps this current" mark; the guard clears it when dropped. |
| `install(projection)` / `shared()` | Sets, once, and reads the process-wide projection. |

Reads on a projection. Each returns `Read<T> { rev, value }`, the answer and the store revision it reflects:

| Call | Answer |
|---|---|
| `batch_view(repo)` | `BatchView`: the repository's open batch record, if one is open. `shown()` prints it as `key=value` lines. |
| `batch_view_ended(repo)` | The repository's ended batches as `Record`s, newest opened first. This one makes a store call each time. |
| `round_view(repo)` | `RoundView`: the repository's open rounds, oldest first, each with its phase word. |
| `ready_counts()` | `ReadyCounts`: rows by state; how many are claimable (`READY` or `REWORK` with no hold); how many of those the dispatcher judged claimable; how many are express. |
| `rows(query)` | The held rows matching a `RowQuery` (states, repository, live, ids, hold kind, express), as the store printed them. `None` when the query reaches rows not held. |
| `rows_held(query)`, `ids_answer(ids)` | As `rows`, and for a query by ids alone also the terminal rows, fetched once and kept. |
| `show(id)` | `{"bead": row}` from the held row; `None` when it is not held. |
| `unheld(state, repo)` | Ids of rows in a state, for a repository, that hold nothing. |
| `list_answer(argv)` | The text `spira-lc list …` would print, when the arguments are ones the projection understands (`--live`, `--express`, `--state`, `--repo`, `--hold`, `--ids`, `--batches`, `--delivery`); otherwise `None`. |
| `answer(argv)` | A whole store answer, held until a change could alter it (see below). |
| `claim_view()` | The `claimable` answer, held for up to 300 s. |
| `claim_rev()` | The revision at which lifecycle, readiness or planning keys last changed; `None` unless a current watch holds the rows. |

Free functions for code that has no projection in hand: `held_list`, `held_read`, `held_reply` and
`held_claim_view` answer from the installed projection and return `None` when there is none or the read is not
one it holds; `call_held(client, argv)` and `rows_by_ids(client, ids)` do the same and fall back to the client;
`through_views(client)` wraps a client so that, while the process is watched, every bodiless call tries the
projection first; `watched()` says whether the process has a watched projection; `ids_only(argv)` recognises
`list --ids a,b`.

Configuration read: `SPIRA_STORE_VIEW_STALE_MS` (default 10,000) and `SPIRA_LC_LIFECYCLE_ON_STORE`.

## State it owns

None on disk. In memory:

| Held | Bound |
|---|---|
| The batch records in an open state, by key, with their `create_rev` | At most 512 are asked for at load. |
| The live (non-terminal) lifecycle rows, as printed, with each one's claim verdict | All of them. |
| Rows asked for by id that are terminal or absent | 4,096; at the bound the set is dropped whole. |
| Whole store answers by argument vector | 256; at the bound the set is dropped whole. |
| The confirmed revision, the time of confirmation, whether it came from a watch, the last poll's error, the claim revision | One each. |

## How it works

**Load.** A load makes two store calls. The first, `rc list`, returns every record under `batches/` whose
state is not ended, together with the revision of that snapshot. The second is `list --live`. The projection
then holds both at the listed revision; a change made between the two calls is delivered again by the next
watch. A load ends every held answer.

**Poll.** With nothing held, a poll is a load. Otherwise it sends
`watch <prefixes> --from-rev <rev> --wait-ms <hold> --rows`. The fixed prefixes are `batches/`, `lifecycle/`,
`readiness/`, `planning/`, `history/` and `conditions/`. The hold is 0 for the first watch after a load and
30,000 ms after that. `--rows` asks the store to carry the changed rows in the answer.

| Watch answer | Effect |
|---|---|
| `progress_rev` | `Quiet`: the revision and the confirmation time advance. |
| `events` and `through` | `Applied`, as described next. |
| `too_old` or `future_rev` | `Reloaded`: the projection cannot resume from its revision and loads again. |
| Anything else, or an error | The poll fails. Nothing moves, the watched mark is cleared, and the error is kept for the staleness message. |

Applying events: a batch key with a value replaces the record, and one without removes it. A bead named by a
`lifecycle/` or `readiness/` key is dirty. So is every held bead that waits on a dirty one (its parent, its
declared blockers, its judged blocker), to any depth, because a bead's verdict is judged from its blockers.
Dirty rows carried in the answer are taken from it; the rest are re-read with `list --ids` in chunks of 200. A
row that is now terminal or gone leaves the live set. Nothing is changed unless the whole answer applied.

**Staleness.** Every read checks the age of the last confirmation against the bound. The bound is the
configured staleness, plus one watch hold when the last confirmation was a watch answer, because a quiet store
answers only at the end of the hold. A load or a failed poll gets no extension. Past the bound the read is an
error, and callers are required not to fall back to a store call on that error: a process whose view of the
store is stale should stop answering, not answer from a different source.

**Held answers.** `answer(argv)` serves reads that are costly whole answers: bead content and plan reads,
`show-batch`, `list --batches`, `list --delivery`, `list-asks`, `mending list`, the `ops-view` tables, `ops-graph`,
`section snapshot`, `condition list`, `incidents list` and `claimable`. Each belongs to one or more classes of
change, and each class maps to key prefixes:

| Class | Ended by events under |
|---|---|
| Content | `planning/` |
| Rounds | `batches/`, and `history/` of a held round |
| Conditions | `conditions/` |
| Incidents | `incidents/` |
| Deliveries | `deliveries/` |
| Asks | `asks/` |
| Mending | `mendings/` |
| Records | `lifecycle/`, `readiness/` |
| Landings | `landed/` |
| Edge tally, stay tally | `edges/`, `stays/` |
| Sections | `telemetry/sections/` |
| Duties | `duties/`: ends no held answer; it moves `changes()`, which probe answers are keyed on |
| Graph | No key: a failed poll or a reload |

An answer is held only while a watch is running and that watch names every prefix that could end it; this is
what `with_prefixes` is for. Otherwise `answer` asks the store each time. A per-class generation counter
prevents an answer that was being fetched when a change arrived from being kept. Answers that the clock alone
can move (those with `--window`, `claimable`, `plan inflow`, `section snapshot`, and the edge and dwell
tables) are held for at most 60 s. A `claimable` answer that reports a content error is never held. Only
answers with exit code 0 are held.

**Sharing.** A process has at most one installed projection; the first `install` stands. `spira-runtime` and
the cockpit install theirs and run the watch; code deeper in the same process reaches it through `shared()`
and the `held_*` functions, and makes a store call when none is installed.

## How it fails

| What the caller sees | Trigger | What clears it |
|---|---|---|
| `Refused("the store views are not loaded yet")` | A read before the first successful load. | `load()` or `poll()` succeeds. |
| `Refused("stale past Nms: the views hold revision R, last confirmed Mms ago; the watch is lost: …")` | No confirmation within the bound. | The next successful poll or load. |
| `NotRunning(…)` with the same text | As above, and the last poll found no store server. | The server returns; `run` retries after 1 s. |
| `Refused("the lifecycle rows are not loaded: the views hold the batch records only")` | A row read or `ready_counts` after `refresh_batches`. | A full `load()`. |
| ``Refused("`…` is not a read the views hold")`` | `answer` with an argument vector outside the list above. | Call the store. |
| `Fault("cannot tell: <key>: undecodable round: no …")` | A batch record without a `batch_id`, a known state, or text fields. | Fix the record. |
| `Fault("cannot tell: watch: unreadable answer …")` | A watch answer of none of the three shapes. | The next poll. |
| An error from `configured` | `SPIRA_LC_LIFECYCLE_ON_STORE` is `0`, or a key does not resolve. | Fix the configuration. |
| `None` from `rows`, `show`, `list_answer` or a `held_*` function | The read is not one the projection can serve. | Not an error: the caller makes the store call. |

## How it is tested

Unit tests in `src/lib.rs` use a counting transport and an injected clock to prove the held answers: each
read is asked once while nothing it depends on changes, is asked again after a change under each of its
prefixes, is never held when the watch does not name those prefixes, ages out only if the clock can move it,
and stays within the bound of 256. The integration test `tests/store.rs` (feature `integration`) drives a
projection against a scripted store: load, each watch answer, the dirty-row closure, staleness on both
bounds, and reload on `too_old`. `tests/held_reply.rs` installs a projection, which a process does once, and
proves a delivery list the store refuses keeps its exit code. No test here runs a real store server.

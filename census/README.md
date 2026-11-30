# census

`census` ranks the ways the system has been failing. Every requeue, reopen, reclaim, lapse and recurrence of
a bead is recorded with a cause; over days these add up to thousands of rows, and the question is which class to fix
next. `census` reads those records, folds repeats together, ranks the classes, and hides the ones a remedy
bead is already addressing. It writes nothing. Its reader is the Mimir persona, which reaches it through
the `work` tool's `census` verb.

## Interface

Program `census`:

| Verb | Purpose |
|---|---|
| `census [--with-suppressed]` | Print the ranking. With the flag, also print suppressed classes and the two unranked lists. |
| `census pipeline <cluster\|cluster-merge\|covers\|covers-closed\|handwritten\|deliberate> [file...]` | Run one stage of the ranking over stdin or files. |
| `census sql <events\|event-rows\|handwritten\|deliberate\|class-fold-map\|deliberate-causes> [since_epoch_s]` | Print one query's text. |
| `census sql <run-events\|run-event-rows\|run-handwritten\|run-deliberate> [since_epoch_s]` | Run one query and print its rows. |

| Exit | Meaning |
|---|---|
| 0 | Output printed. |
| 1 | The clock could not be verified, the events could not be read, or a `pipeline` or `sql` name was not recognised. |
| 3 | The home directory, the store program or the release's tool path could not be resolved. |

Config keys, read through the `World` port: `SPIRA_RUN`, `SPIRA_CENSUS_CLOCK_SKEW_TOLERANCE_S` (default
120), `SPIRA_CENSUS_CLUSTER_GAP_S` (default 300; zero is read as the default), `SPIRA_REMEDY_WINDOW` (days,
default 30), `CENSUS_RETRY_DELAY_S` (default 2).

Library: `run`, `split_remedies`, the `ports::World` trait, `real::Real` (the live implementation),
`pipeline` (pure text stages), `facts` (aggregates over lifecycle facts) and `sql` (query text).

`Real` runs the store program `spira-lc` as a bounded child for `admin-store sql`, `fact list` and `state`.

## State it owns

None. It reads `<run>/mimir.watermark`, an epoch time written by the Mimir persona's session.

## How it works

`run` first checks the clock. Event times come from the store; the watermark comes from the host. It asks
the store for its current UTC time and compares it with the host's. If they differ by more than the
tolerance, a windowed query would drop or double-count events, so `census` refuses.

Events are read from two sources and joined into one table: the store's SQL view of older history, and the
lifecycle facts (`spira-lc fact list`). Each row is one detection of one class on one bead.

`pipeline::cluster` turns rows into counts. Within a class, detections closer together than the cluster gap
are one causal event, so a detector that re-reports every pass does not outrank a failure that happened
ten separate times. Classes are ordered by causal events, then distinct beads, then detections, then name.

With a valid watermark, `census` clusters twice, all time and since the watermark, and `cluster_merge`
ranks by the since-watermark counts and prints the all-time causal count beside them:
`<causal> <class> (<victims> victims, <detections> detections, <all-time> all-time)`. Without one, it
prints the all-time counts alone.

Suppression comes from beads labelled `covers:<class>`, with class aliases resolved through the fold map.
`split_remedies` divides them by lifecycle row: a row in READY, WORKING or REWORK is an open remedy; any
later state is closed. Closed remedies older than `SPIRA_REMEDY_WINDOW` are ignored. Each ranked line is
then printed according to its class's remedy:

| Remedy | Line |
|---|---|
| Open | Hidden. With `--with-suppressed`, printed with `[suppressed]`. |
| Closed, not landed, and a branch naming the bead exists | Hidden. With the flag, printed with `[suppressed: remedy closed, not landed]`. |
| Closed, not landed, no such branch | Printed with `[orphaned remedy <ids>: closed, nothing in flight]`. |
| Closed and landed | Printed plainly: the remedy shipped and the class is still occurring. |
| None | Printed plainly. |

With `--with-suppressed` two further lists follow the ranking: beads written by hand, and events recorded
with a deliberate cause. Neither is ranked.

## How it fails

| Trigger | Message on stderr | Result |
|---|---|---|
| Home, store program or tool path unresolved | `census: <error>` | exit 3 |
| Store clock query fails, or its answer does not parse as a time | `census: cannot verify the substrate clock against UTC — refusing to rank blind` and the error or row | exit 1 |
| Clock skew beyond tolerance | `census: substrate clock skew is <n>s (tolerance <t>s) — refusing to rank ...` and both times | exit 1 |
| Either event source fails after its retries | `census: events substrate is unreachable — cannot produce a census` | exit 1, nothing printed |
| No watermark file | `census: no watermark file at <path>; reporting all-time counts` | continues |
| Watermark not all digits | `census: watermark at <path> is unreadable; falling back to all-time counts` | continues |
| Lifecycle rows of the remedies unreadable | `census: the lifecycle machine cannot say which remedies are open (...) — not suppressing any class` | continues; every class printed |
| A remedy bead with no lifecycle row | `census: remedy <id> has no lifecycle row — not suppressing its class` | continues |
| A closed remedy whose land status cannot be read | `census: remedy <id>: land status unknown, not suppressing <class>` | continues |

The rule behind the last three is that hiding a class needs positive evidence of a remedy in flight. The
hand-written and deliberate queries return empty text on failure, so those two lists can be silently
absent.

## How it is tested

`src/tests.rs` runs `run` against a fake `World` with scripted rows, lifecycle states and clocks. It covers
skew within and beyond tolerance, a failed and an unparsable clock answer, an unreachable event source, the
missing and unreadable watermark fallbacks, the merged format with a valid watermark, an open remedy hidden
by default and shown with the flag, a closed remedy with a live branch suppressed, one with no branch
orphaned, one landed neither, an unknown land status warned about, and the two extra lists printed only
with the flag. The same file tests the `pipeline` stages directly: ranking order, merge on malformed input,
alias resolution in `covers`, the window in `covers_closed`, and empty input. `sql.rs` tests the query text
and `facts.rs` tests that the fact aggregates equal what the queries answered on a fixture. `real.rs`
tests its three-attempt retry, which store verbs each read uses, and its glob helper.
There is no `tests/` directory, and nothing runs against a live
store.

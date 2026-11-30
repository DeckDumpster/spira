# test-registry

The test registry records the lifecycle state of individual tests. A test that fails intermittently cannot be
left to turn every gate red, and it cannot simply be deleted either, so the harness keeps a row per such test
saying that it is disabled or quarantined, why, until when, and which bead (work item) will fix it. Gates and
rounds ask the registry for a deny list at a fixed instant and apply it. The [`gate`](../gate/README.md) and
the round write rows when they detect a flip; people and beads clear them. The crate also issues the stable
ids that Rust tests carry. See [Gates and tests](../docs/components/gates-and-tests.md).

## Interface

One program, `test-registry <verb> --name value ... [--json]`. Arguments are named, never positional.

| Verb | Arguments | What it does |
|---|---|---|
| `disable` | `--test --bead --reason --actor [--until]` | Stop running a test. |
| `quarantine` | same | Keep running a test but ignore its result. |
| `activate` | `--test --reason --actor` | Remove the row; the test is active again. |
| `show`, `history` | `--test` | Print the row, or every recorded change to it. |
| `list` | `[--at]` | Print all rows, marking those expired at the given time. |
| `deny-list` | `--at` | Print the rows in force at that instant, in the format gates parse. |
| `clear-landed` | `--bead` (repeatable) `--actor` | Remove every row that names a bead that has landed. |
| `repoint` | `--from --to --actor` | Move rows from one bead to the bead that will fix them. |
| `backup` | `--out` | Write a consistent copy of the registry file. |
| `mint` | none | Print a fresh test id. |
| `stamp` | `--path` (repeatable) | Write `#[test_id(<id>)]` above each unstamped test in the files. |
| `flips` | `[--hours]` | List tests that both passed and failed on one input hash. Default window 168 hours. |
| `rates` | `[--hours] [--test]` | List each test's runs, reds and failure rate, worst first. |

A test is named `test:<id>` for a Rust test, where the id is the last segment of the name the test runner
lists, or `suite:<file>` for a shell suite. Times are epoch seconds or `YYYY-MM-DDTHH:MM:SSZ`.

| Exit | Meaning |
|---|---|
| 0 | Done. |
| 1 | Refused. |
| 2 | Usage error. |
| 3 | The registry cannot be opened, or the log store cannot be read. |

Config keys: `SPIRA_TEST_REGISTRY_PATH` (empty means the registry file in the run directory),
`SPIRA_TEST_REGISTRY_HOLD_SECS` (how long a row lasts when `--until` is omitted), `SPIRA_VICTORIALOGS_URL`
(for `flips` and `rates`) and `SPIRA_SEED` (the id stream's seed).

The library exposes the same operations (`open`, `disable`, `quarantine`, `activate`, `show`, `list`,
`history`, `deny_list`, `try_deny_list`, `digest`).

## State it owns

One SQLite file in write-ahead-log mode, which only this crate opens.

| Table | Content |
|---|---|
| `test_state` | One row per test that is not active: `test`, `state` (`disabled` or `quarantined`), `since`, `until`, `bead`, `reason`, `actor`. |
| `test_state_history` | An append-only log: sequence, time, verb, test, resulting state and the row's fields. |

A test with no row is active. The deny list is text: a header line
`# test-registry deny-list at=<t> rows=<n>` followed by `state<TAB>test<TAB>bead<TAB>until` per row.

## How it works

Every change is one immediate transaction that updates `test_state` and appends to the history, so the two
never disagree. `disable` and `quarantine` require a valid test name, a bead id, a non-empty reason and
actor, and an end time after now. Rows always expire: a row is in force only while `since <= at < until`, so
a forgotten row stops applying without anyone acting.

The deny list is computed for an instant the caller chooses. A gate takes the list once at its start and
uses that text throughout, and includes its digest in the verdict key, so a registry change during a run
cannot alter what the run means.

Test ids make rows survive refactoring. An id is `t` followed by six characters from `0-9a-z`, written as an
attribute above the test. The id belongs to what the test checks, not to its name or location: a renamed or
moved test keeps its id, and a test rewritten to check something else gets a new one. `stamp` reads every id
already present in the work tree and mints ids that collide with none of them. `mint` and `stamp` do not open
the registry.

`flips` and `rates` read `test.result` events from the log store and run nothing.

On opening, the file's schema version is checked. An older file is migrated in place, rewriting rows keyed by
test name to `test:<id>`; a file newer than the binary is refused.

## How it fails

- A name that is not `test:<id>` or `suite:<file>`, an invalid bead id, an empty reason or actor, or an end
  time in the past: exit 1 with the reason. Names in the retired `unit:` and `integration:` forms are refused
  with the form to use instead.
- `activate` on a test with no row: exit 1, "already active".
- `stamp` on a `#[test]` inside `macro_rules!`: exit 1 for that site, which must take the id as a macro
  argument. `stamp` on files outside one work tree: exit 2.
- The file cannot be opened, is locked for more than five seconds, or has a newer schema: exit 3.
- The library's `deny_list` panics when the registry is unreadable. An unreadable registry is never treated
  as an empty deny list, because that would silently re-enable every disabled test.

## How it is tested

Unit tests in `store.rs`, `id.rs` and `cli.rs` run against in-memory SQLite connections with a fixed clock and
a seeded id stream, and cover each verb, expiry, migration and the refusals. The integration test
`tests/git_walk.rs` runs `stamp` against a real git work tree.

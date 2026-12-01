# tsd-lifecycle-export

`tsd-lifecycle-export` is the one writer of the `bead-stage` family: one row per lifecycle transition of a
bead, delivery or batch, held in the metrics store. Reports such as "where is the work now" and "how often is
work reopened" read that family (see [`tsd`](../tsd/README.md)), so they never query the control store
directly. The exporter copies the lifecycle controller's audit log into the family incrementally, remembering
how far it got, and can check whether the family has fallen behind the log. The runtime's world observation
starts the program when the log is ahead of the checkpoint and calls the library's `check` otherwise. The crate
calls the lifecycle controller through [`spira-store`](../spira-store/README.md)'s client, classifies legacy
events with the [`lifecycle`](../lifecycle/README.md) crate, and pushes rows through `tsd::store`.

## Interface

**Program `tsd-lifecycle-export <mode> [--since <ISO8601>]`**

| Mode | What it does |
|---|---|
| `lifecycle` | Drains the control store's audit log from the checkpointed revision to the end, 100 audits per call. |
| `check` | Exits non-zero when the newest `bead-stage` row is more than 600 s older than the newest audit. |
| `legacy` | Exports rows of the older audit `events` table created after the checkpoint; the first run starts from now, or from `--since`. |
| `backfill` | The same source, run once, starting from a fixed date compiled into the program, or from `--since`. |

Exit 0 on success, 1 with `tsd-lifecycle-export: <reason>` on a failed mode or unknown mode, 2 when the
release's `bin` directory cannot be put on `PATH`.

**Configuration keys** (through [`spira-config`](../spira-config/README.md)): `SPIRA_RUN` for the checkpoint
directory, `SPIRA_METRICS_ENDPOINT` for the store, and the lifecycle controller's socket as the client resolves
it.

**Library entry points** used by other crates: `check`, `LAG_LIMIT_SECS`, `legacy_events_query`,
`BdAuditEvent`. The rest (`drain`, `lifecycle_batch`, `map_lifecycle_row`, `fold_legacy`,
`advance_legacy_checkpoint`, `stage_line`, `push_stage_rows`, the checkpoint types) is public for the program
and for tests.

**Metrics.** Each run pushes `spira_component_invocations` and `spira_component_run_seconds` with
`component="tsd-lifecycle-export"` and the mode as `operation`.

## State it owns

- The `bead-stage` family in the metrics store. Each row has `seq`, `machine`, `key`, `event`, `from_state`,
  `to_state`, `applied`, `actor`, `source`, and optionally `refusal` and `reason`; its `ts` is the time of the
  source event, not the time of export.
- `<run>/tsd/.bead-stage-checkpoint-<mode>.json`, one per mode. For `lifecycle` it is `{"last_seq": N}`. For
  `legacy` and `backfill` it holds the last `created_at` exported, the ids already exported at that instant,
  and the next sequence number to assign.

## How it works

**Lifecycle mode.** `drain` loops: ask the controller for `audits --after <last_seq> --limit 100`; map each
audit to a `StageRow` by renaming columns; push the page's rows to the store; advance the checkpoint to the
larger of the last row's `seq` and the page's `next` revision; save the checkpoint; repeat until a page has no
rows and no `next`. The checkpoint is saved after every page, so a run cut short by its caller's time bound
keeps its progress and the next run resumes. The audit's free-text cause, when its evidence carries one, is
exported as `reason`; otherwise `reason` is absent.

Rows reach the store in the same process, with no child program: `stage_line` builds the same line
`tsd-write --family bead-stage` would, and `tsd::store::push_rows` converts and posts it. Because a sample's
time and labels derive from the row itself, re-exporting a page after a crash between push and checkpoint
overwrites the same samples instead of duplicating them.

**Check mode.** `check` asks the controller for the newest audit's time; with no audits it passes. It then
exports the last day of `spira_tsd_value{tsd_family="bead-stage"}` from the store and compares the newest
sample time. No row at all, or a gap over `LAG_LIMIT_SECS`, is a failure.

**How the runtime drives it.** The world observation compares the controller's head revision with the
`lifecycle` checkpoint's `last_seq`. If the log is ahead it runs the program in `lifecycle` mode and takes its
exit status as the verdict. If they are level it calls `check` in-process, so a quiet system pays no process
start.

**Legacy and backfill modes.** These read an `events` table through the controller's `admin-store sql --json`
verb. That table orders by `created_at` with frequent ties and has no numeric sequence, so the checkpoint keeps
the boundary instant plus the set of ids already seen at it, and the exporter assigns `seq` from its own
counter. `fold_legacy` keeps a running fact snapshot per bead, applies each event to it, classifies the
snapshot with `lifecycle::classify`, and emits a row from the previous state to the new one. An event that
changes nothing the classifier can see still produces a row, with `from_state` equal to `to_state`.

## How it fails

| Trigger | Message | What clears it |
|---|---|---|
| Unknown or missing mode | `usage: tsd-lifecycle-export <legacy\|backfill\|lifecycle\|check> [--since <ISO8601>]` | Pass a mode. |
| Controller unreachable or answers non-JSON | The client's error, or `audits: not JSON: ...` | Restore the controller; the checkpoint is unchanged. |
| Controller returns a revision not after the checkpoint | `the source returned seq N, not after M` (or `next N`) | A defect in the source; the run stops before writing. |
| Store refuses a push | `bead-stage: row not stored: ...` | Restore the store. Pages already checkpointed stay exported; this page is retried next run. |
| `SPIRA_METRICS_ENDPOINT` unset | The configuration error for that key | Configure it. |
| `check`: store unreadable | A `metrics-store-*` error | Restore the store. |
| `check`: family behind | `newest bead-stage row is Ns older than the newest lifecycle event (limit 600s)` or `no bead-stage row, and the newest lifecycle event is at T` | Run `lifecycle` mode; investigate if it keeps failing. |
| Legacy: SQL verb fails | `admin-store sql: <stderr>` | Fix the controller or the query's source. |
| Checkpoint unreadable or corrupt | Treated as absent: export restarts from the mode's default start | Harmless for `lifecycle` (same samples are rewritten); slow for a long log. |

## How it is tested

Unit tests in the library cover the legacy fold and checkpoint advance, the audit parser, row mapping, `drain`
with scripted pages (including a source that goes backward and a failed write), the lag verdict, and pushing
rows into `spira_otel::fixture::FakeStore`. The runtime crate has an integration test that runs the built
program against a fake controller socket. The legacy SQL text is checked by the lifecycle controller's own
tests against its store. The program's `main` and its checkpoint file handling have no direct tests here.

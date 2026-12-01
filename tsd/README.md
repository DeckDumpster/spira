# tsd

`tsd` ("time-series data") is the harness's observation log: a library and two programs through which any
component records "this happened, at this time, on this host" as one JSON row, and through which reports and
alarms read those rows back. Rows are grouped into families. A family is either a JSON-lines file under
`<run>/tsd/` or, for a fixed list of families, a set of samples in the metrics store. The crate exists so that
every producer writes the same envelope with its own clock stamp, appends without tearing lines, and so that a
reader cannot mistake an unreachable store for "nothing happened". It depends on
[`spira-otel`](../spira-otel/README.md) for store access and on [`ports`](../ports/README.md); about thirty
crates and the shell library call it. It cannot depend on the configuration crate, which itself depends on
`tsd`.

## Interface

**`tsd-write`** appends one row.

| Form | Effect |
|---|---|
| `tsd-write --family F [--root DIR] [--host ID] [--ts ISO] [--field k=v ...] [--field-str k=v ...]` | Builds one row and stores it. `--field` values that parse as JSON keep their type; `--field-str` values stay strings. `--root` defaults to `SPIRA_RUN`, `--host` to the kernel hostname, `--ts` to now (UTC, seconds). |
| `tsd-write --family F --rows-from FILE\|-` | Stores finished rows, one per line, for a family held in the metrics store. Lines without a readable `ts` are skipped and counted on stderr. |
| `tsd-write escape MEMBER SUITE CLASS [BATCH]` | One `escape` row. `CLASS` must be `mapping_gap`, `gate_gap`, `environment_gap` or `flake`; any other class writes nothing and exits 0. |
| `tsd-write pass --repo R --batch B --pass N --where PLACE --cause CAUSE [...]` | One `cert-pass` record, appended to the file and pushed as metrics. The flags are listed below. |

Exit 0 on success, 2 with `tsd-write: <reason>` on stderr otherwise.

`tsd-write pass` is the way in for a lane that does not build the record in-process. Every flag takes one
value. It needs `SPIRA_RUN`, and pushes metrics only when `SPIRA_METRICS_ENDPOINT` is in its environment.

| Flag | Meaning | When absent |
|---|---|---|
| `--repo`, `--batch`, `--pass` | Repository, round and pass number: the key of the record. | Refused. |
| `--where` | Where the pass ran: `proxmox` (a round VM), `local` or `host`. | Refused. |
| `--cause` | `green`, `red-attributed`, `over-cap`, `vm-lost`, `infra` or `contention-flake`. | Refused. |
| `--members` | Comma-separated bead ids in the round. | Empty list. |
| `--instance-type` | Free-text machine shape. | Empty string. |
| `--vcpus` | Whole number of CPUs. | `null`. |
| `--capacity-wait-s`, `--boot-s`, `--build-s`, `--suites-s`, `--attribution-s` | Whole seconds per phase. | 0. |
| `--detail` | Free text about the cause. | Empty string. |

The fence seconds, disk peak and unit-tier figures of a record have no flag; only a caller that builds a
`PassRecord` in-process can set them.

**`tsd-read`** answers queries. `<hours>` defaults to 720 where optional.

| Verb | Output |
|---|---|
| `where [h]` | JSON: work in progress and dwell per bead stage now. |
| `rework [h]` | JSON: reopens against beads landed, overall and by reason. |
| `sentinel [h]` | JSON: pass wall time (p50, p90) and the three slowest phases. |
| `time [h]` | JSON: seconds in dwarf sessions, gate runs, batch rounds and empty slots. |
| `bead ID` | JSON: one bead's timeline of stage moves, dwarf sessions and gate runs. |
| `baseline F FIELD h` | JSON: average of a field and the row count. |
| `rate F h` | JSON: row rate of a family. |
| `dwell F FIELD p [h]` | JSON: the `p` quantile (0 to 1) of a field. |
| `by-group F GROUP FIELD [h]` | Tab-separated `group`, average, largest first. |
| `count-by F GROUP [h]` | Tab-separated `group`, count, most frequent first. |
| `rows F [h]` | The family's rows, one JSON object per line. |
| `moved F` | Exit 0 if the family lives in the metrics store, 1 otherwise; prints nothing. |

`tsd-read` reads `SPIRA_RUN` from the environment, and `SPIRA_TSD_NOW` (epoch seconds) pins the end of the
window for tests.

**Library.** `build_row`, `append_line`, `family_path`, `valid_family`, `parse_field`, `parse_field_str`,
`parse_ts`, `iso_utc`, `now_iso`, `default_host`; `store::{moved, push_row, push_rows, Pusher, Reader,
endpoint, MOVED}`; `query::{Source, Failure, ...}`; `prune::{prune_root, prune_file, keep_days,
floor_days, parse_overrides, families, oldest_ts, READER_WINDOW_DAYS}`; `pass::{Cause, Place, PassRecord,
from_args, exactly_one, disk_peak_bytes}`; and four typed record modules, each with `validate`, `fields`,
`from_row` and `write`:

| Module | Family | One row per |
|---|---|---|
| `alarm` | `alarm-attempt` | Attempt to deliver an alarm: `delivered` (with id), `delivered-fallback` or `failed` (with reason), optionally the message for a retry. |
| `land` | `land` | Member landed: repository, bead, commit, and the commit it reverts if it is a revert. |
| `stop` | `loop-stop` | Halt or release of the world, or pause of one repository, with a reason from a closed set. |
| `pass` | `cert-pass` | Certification pass of a round: cause, verdict, phase seconds, fences, disk peak, unit-tier figures. |

**Configuration.** The metrics store address is `SPIRA_METRICS_ENDPOINT` from the environment, else the output
of `spira-config get spira.metrics_endpoint` run under a 3 s `timeout`. Retention keys
(`SPIRA_TSD_KEEP_DAYS`, `SPIRA_TSD_KEEP_DAYS_BY_FAMILY`) are read by the caller of `prune`, which lives in
[`spira-config`](../spira-config/README.md) and the runtime's sweep task.

## State it owns

- `<run>/tsd/<family>.jsonl`: one JSON object per line. Every row has `ts` (`YYYY-MM-DDTHH:MM:SSZ`), `host` and
  `family`, then the producer's fields. Writers hold an exclusive `flock` on the file while appending.
- In the metrics store, for the families in `store::MOVED` (`sentinel-phase`, `bead-stage`, `dwarf-session`,
  `reconciler-status`, `reconciler-remedy`, `reconciler-invariant`, `unit-run-dbus`, `vm-signals`,
  `landing-event`): series named `spira_tsd_value` and `spira_tsd_row` under service `spira-tsd`.
- In the metrics store, for each `cert-pass` record: the `spira_cert_pass_*` series described under "Typed
  records". These are a second copy; the file row is the record.
- `<run>/tsd/<family>.jsonl.prune.tmp`: a prune's working file, renamed over the family file or removed when
  the prune ends.

The crate defines the formats of all families but is the producer of none except through its two programs;
each family's writer is the component that observes the fact.

## How it works

**Rows.** `build_row` merges the three envelope keys with the producer's fields into one JSON object and
refuses a field named `ts`, `host` or `family`. A family name must start with a lowercase letter and contain
only lowercase letters, digits and hyphens, because it becomes a file name.

**Appending.** `append_line` first checks the line is a single JSON object with no line break, so a malformed
row never reaches the file. It opens the file for append, takes the lock, and then compares the inode it locked
with the inode now at the path; if a prune renamed a new file into place meanwhile, it unlocks and reopens. If
the file's last byte is not a newline (an earlier writer died mid-line) it writes a newline first so the new
row is not fused to the torn one.

**Moved families.** A family whose every reader is an alarm, a report or an operations view is held in the
metrics store; a family read on the landing path stays a file. `store::series_of` converts a row: each numeric
field becomes a `spira_tsd_value` sample labelled `tsd_family`, `tsd_field` and the row's string and boolean
fields (truncated to 1000 characters, null and empty omitted); a row with no number becomes one `spira_tsd_row`
sample. `host` travels as one of those labels; `ts` and `family` do not, because they are the sample time and
the `tsd_family` label. An array or object field becomes a label holding its JSON text, and any character of a
field name outside letters, digits and `_` becomes `_`, so a row read back carries the changed name.

The sample time is the row's `ts` plus a millisecond derived from a hash of the whole line, so two
different rows in one second do not overwrite each other and the same row pushed twice lands on the same
sample. A row whose `ts` cannot be read is stamped with the time of the push. `push_rows` sends a request each
time 2000 samples have accumulated, each under a 2 s deadline, and returns the first refusal; rows before it
stay stored.

`Reader` exports the family's series and `rebuild` regroups samples that share a label set and timestamp into
rows, restoring `true` and `false` to booleans and whole numbers to integers, and ordering by second, then by
a `seq` field when present. A string field whose text is `true` or `false` therefore comes back as a boolean.
The reader offers three windows:

| Method | Window | Nothing in the window |
|---|---|---|
| `rows(family, since)` | From `since` to now. | Refused with a no-series error: the caller expected data. |
| `rows_or_empty(family, since)` | From `since` to now. | An empty list; the store was still reached. |
| `rows_between(family, since, until)` | Closed interval. | An empty list. |

`Pusher` wraps `push_row` for long-running writers: after one failed push it refuses further pushes for 30 s
with the same error, so a dead store costs one deadline rather than one per row.

**Queries.** `query::Source::rows(family, since)` picks the store for a moved family and the file otherwise.
The computations (`wip_of`, `rework_of`, `quantile`, grouping) are pure functions over rows, so the same
fixtures test both sources. `where` and `rework` fold `bead-stage` rows: a bead's current stage is the one its
highest-`seq` applied row put it in.

**Retention.** `prune_file(path, cutoff)` streams the rows at or after the cutoff into a sibling temporary file
without holding the lock, then takes the lock, copies whatever was appended meanwhile and renames the
temporary over the family file. Rows whose `ts` cannot be read are kept; a file with nothing old enough is not
touched. A partial last line is not copied by the first pass; it is picked up with whatever was appended once
the lock is held. If another process replaced the family file while the prune streamed, the prune gives up
with an error and leaves the file for the next pass.

`keep_days` takes the per-family override, else the configured default, and then raises it to the family's
floor. The floor (`READER_WINDOW_DAYS`) is the longest trailing window any reader queries that family over:

| Family | Floor (days) |
|---|---|
| `suite-timing`, `gate-run`, `cert-pass`, `batch-round`, `admission`, `slots` | 30 |
| `escape` | 7 |
| `backlog` and every family not listed | 1 |

`prune_root` prunes every valid `<family>.jsonl` under `<run>/tsd/` to `now` minus its days and reports each
family's result separately, so one failing family does not stop the rest. Markers, locks and checkpoints in
the same directory are not families and are not touched. Moved families have no file, so nothing here bounds
them; their retention is the metrics store's. `oldest_ts` returns the first readable `ts` among a file's first
64 lines, which is the oldest because rows are appended in time order.

**Typed records.** The four record modules are closed shapes: `validate` refuses an empty required field, an
unknown cause, kind or reason, a `reverts` that is not 7 to 64 hex digits, or a pause without its repository.

A `cert-pass` row carries these fields after the envelope:

| Field | Content |
|---|---|
| `repo`, `batch`, `pass` | The key; none may be empty. |
| `members` | Bead ids in the round. |
| `instance_type`, `vcpus` | Machine shape; `vcpus` may be `null`. |
| `where` | The place: `proxmox`, `local` or `host`. |
| `capacity_wait_s`, `boot_s`, `build_s`, `suites_s` | Seconds per phase; their sum is the pass's total. |
| `attribution_s` | Seconds the attribution legs ran. Already inside `suites_s`, so not added to the total. |
| `cause`, `verdict`, `detail` | The cause, the verdict it implies, and free text. |
| `fence_s` | Object of fence name to seconds. |
| `disk_peak_b` | Largest bytes the pass held on its machine's disk, or `null` when unread. |
| `unit_build_secs`, `unit_run_secs`, `unit_tests`, `unit_slowest` | Unit tier: build and run seconds, test count, and the slowest tests as `<binary>/<test>:secs` pairs. |

The cause decides the verdict, and `Cause::from_exit` derives a cause from a lane's exit code:

| Cause | Verdict | Exit code that yields it |
|---|---|---|
| `green` | `green` | 0 |
| `red-attributed` | `red` | 1 |
| `contention-flake` | `red` | None; set by the caller. |
| `over-cap` | `incomplete` | 124 or 137 |
| `vm-lost` | `incomplete` | Any other code, when the caller reports the VM lost. |
| `infra` | `incomplete` | Any other code. |

`PassRecord::write` appends the row. `push_metrics` then sends, labelled with repository, instance type, place,
verdict and cause, the seconds series `spira_cert_pass_capacity_wait_seconds`, `_boot_seconds`,
`_build_seconds`, `_suites_seconds`, `_attribution_seconds` and `_total_seconds` and the counts
`spira_cert_pass_verdicts` and `spira_cert_pass_causes`, plus one `spira_cert_pass_fence_seconds` per fence,
labelled with repository, place and fence. `from_row` reads a row back and treats `attribution_s`, `fence_s`,
`disk_peak_b`, `detail`, `members`, `vcpus` and the unit-tier fields as optional.

Two helpers serve the writers of pass records. `exactly_one(text, expected)` checks that each expected
`(repo, batch, pass)` has exactly one valid record in a file's text and names those with none or several.
`disk_peak_bytes(text)` returns the largest byte count on a `round-vm: DISK <phase> total|peak <bytes> ...`
line of a pass's output, ignoring `sample` lines and figures marked unread.

## How it fails

| Where | Trigger | Message | Remedy |
|---|---|---|---|
| `tsd-write` | Bad family name | `family "X" must start with a letter and contain only lowercase letters, digits and hyphens` | Rename. |
| `tsd-write` | Field without `=`, empty key, or envelope key | `field "X" is not key=value` / `has an empty key` / `collides with the envelope — pass it as --ts/--host, not --field` | Fix the argument. |
| `tsd-write` | File family, no `--root`, `SPIRA_RUN` unset | `no --root and SPIRA_RUN is unset` | Pass `--root`. |
| `tsd-write` | Moved family, store down or unconfigured | `F: row not stored: <error>`; exit 2. The row has no other copy. | Restore the store and re-run. |
| `tsd-write --rows-from` | File family | `--rows-from stores rows in the metrics store; "F" is a file family` | Use `--field`. |
| `tsd-write escape`, `pass` | `SPIRA_RUN` unset | `SPIRA_RUN is not set — refusing to write ... to a relative path` | Export it. |
| `append_line` | Row not one JSON object | `PATH: refused: row contains a line break` / `is not a JSON object` / `is not valid JSON` | Fix the producer. |
| `tsd-read` | Usage or bad argument | Usage line or `tsd-read: bad <what> "X"`; exit 2 | Fix the argument. |
| `tsd-read` | File family whose file does not exist | Exit 3 (`query::ERR_NO_FAMILY`) | Nothing has been written yet. |
| `tsd-read` | Moved family, store unreachable or empty window | A `metrics-store-*` name (see spira-otel); non-zero exit | Restore the store; an empty window is refused on purpose. |
| `Pusher::push` | Within 30 s of a failed push | `F: row not stored: the store failed a push in the last 30s` | Wait; the caller keeps the row. |
| `tsd-write pass` | Missing or bad flag | `--where is required`, `row has no cause`, `where "X" is not one of ...`, `loss cause "X" is not one of ...`, `--K must be a whole number`, `unknown option --K`, `a pass record needs a repo` | Fix the argument. |
| `tsd-write pass` | Store down or address not exported | None: the file row is written and the failed push is only counted in-process. | Nothing to do; the file row is the record. |
| `prune_file` | Family file replaced during the prune | `PATH: replaced while pruning; left for the next pass` | None; the next pass prunes it. |
| `prune_file` | Lock or file error | `PATH: flock failed` or `PATH: <io error>` | Fix the file's permissions or the disk. |
| `parse_overrides` | Bad retention override | `"X" is not family=days`, `"X" is not a family name`, `"X": days is not a whole number` | Fix the configured value; nothing is pruned on a guess. |
| Record `write` | Shape violation | For example `loss cause "X" is not one of ...`, `a pause record needs the repo it stopped` | Fix the caller. |

## How it is tested

Unit tests cover the row format, time parsing, torn-tail repair, each record module's refusals and round
trips, pruning, the store conversion and the queries; store tests run against `spira_otel::fixture::FakeStore`
and closed ports. One integration test (`tests/victoria.rs`, feature `integration`) starts a real
VictoriaMetrics container with `podman`, pushes rows and checks they read back identically and that the fake
store gives the same answers; it skips when no container runtime can start the image. Concurrent appenders and
a prune racing an append are not tested with real contention here.

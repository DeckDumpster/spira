# spira-otel

`spira-otel` is the telemetry library every harness program links. It turns what a program did into
OpenTelemetry (OTLP) spans, metric samples and log records, and delivers them to the local observability stack:
an OpenTelemetry Collector, a Prometheus-compatible metrics store (VictoriaMetrics) and a log store
(VictoriaLogs). It also reads both stores back, and defines the shape of the harness's shared log events so
that every producer and every query agree on field names. The governing rule is that telemetry never costs the
producer its work: every send has a deadline, nothing is retried, and what cannot be delivered is counted and
dropped. Reads are the opposite: a store that cannot be read is a named error, never a zero. The crate depends
on [`ports`](../ports/README.md), [`system-paths`](../system-paths/README.md), `opentelemetry-proto` and
`prost`; it speaks HTTP itself over `std::net::TcpStream`.

## Interface

No program. The modules, and what other crates use them for:

| Module | Entry points | Purpose |
|---|---|---|
| crate root | `Sink::buffered`, `Sink::emit(&Call)`, `Sink::flush`, `dropped`, `span_request`, `utc_date`, `dir_of`, `exit::ExitCode` | One span per served call, queued and pushed to the Collector. Used by the lifecycle controller. |
| `metrics` | `MetricsSink::{new, for_component, push, try_push, try_push_series}`, `Point`, `Series`, `push_failed` | Metric samples pushed straight to the metrics store. |
| `metrics` (runs) | `Run::{begin, on, end, end_with, finish, finish_exit, event, count, seconds, set_endpoint, set_operation}`, `sink_for`, `operation`, `verb`, `outcome_of`, `outcome_of_exit` | The one meter of a component's run or unit of work. |
| `metrics::process` | `begin`, `begin_with`, `operation`, `event`, `count`, `seconds`, `phase`, `finish`, `finish_exit`, `finish_and_exit`, `discard` | The one `Run` of a command-line process, with an `atexit` backstop and optional phase timing. |
| `logs` | `LogSink`, `LogQueue`, `LogPush`, `Attr`, `read_all`, `dropped`, `queue_dropped`, `push_failed` | Log records, appended to a file the Collector tails or pushed to the Collector. |
| `vlogs` | `Shipper`, `Logs`, `LogsError`, `Stats`, `transition_record`, `transitions_filter`, `transitions_window`, `bead_id` | Ships JSON records to VictoriaLogs and runs LogsQL counts against it. |
| `query` | `Store`, `Exported`, `QueryError` | Reads series back from the metrics store's export endpoint. |
| `rounds` | `emit`, `EVENT`, `ACTORS`, `is_hand`, `hand_managed_query` | The `round.event` log record. |
| `ops` | `emit`, `Op`, `Cost`, `EVENT`, `ops_query` | The `op.done` log record for a heavy operation. |
| `testresult` | `Result`, `Tier`, `Outcome`, `attrs`, `suite_results`, `Logs::{flips, rates, has_test_result, test_summary}` | The `test.result` log record and the queries over it. |
| `cgroup` | `read`, `Counters`, `DiskIo`, `Mark::{own, cost_since}` | Parses a cgroup directory's CPU, IO and pid counters. |
| `fixture`, `metrics::fixture`, `vlogs::fake` | `Sink`, `FakeStore`, `Collector`, `Capture`, `FakeLogs` | Test doubles for the three back ends. |

The crate reads no configuration. Callers resolve `SPIRA_METRICS_ENDPOINT` (metrics store, `host:port`),
`SPIRA_VICTORIALOGS_URL` and the Collector's address through [`spira-config`](../spira-config/README.md) and
pass them in. An empty or absent metrics endpoint disables `MetricsSink::push` silently. Two environment
variables are read directly, both set by a caller timing the process: `PERFWATCH_PHASES` (print phase timings
at exit) and `PERFWATCH_T0_US` (the caller's start stamp).

Metric names a run emits:

| Call | Series | Labels |
|---|---|---|
| ending a `Run` | `spira_component_invocations`, `spira_component_duration_seconds`, any `end_with` extras | `component`, `operation`, `outcome`, and `error_class` (`exit_<code>`, or `exit_unrecorded`) on a failure that has one |
| `event` | `spira_component_events` | `component`, `operation`, `kind`, caller's |
| `count`, `seconds` | the caller's name | `component`, `operation`, caller's |

`outcome` is `ok` or `error`, except where a caller passes its own bounded class to `end`. The OTLP service name is
`spira-<component>` for `Run::begin` and `process::begin_with`, and the component itself for `process::begin`. A unit test reads every shipped
dashboard and refuses a `spira_component_*` name outside these.

## State it owns

- `<run>/otel/<service>.logs.<UTC date>.jsonl`: one `ExportLogsServiceRequest` in OTLP JSON per line, appended
  by `LogSink`. With `capped(bytes, keep)` the live file rotates to `.1`, `.2`, ... and at most `keep` files of
  the service remain. The Collector's file receiver ships these.
- In-process counters of lost telemetry: spans (`dropped`), metric pushes (`metrics::push_failed`), log file
  writes (`logs::dropped`), log queue refusals (`logs::queue_dropped`), log push failures
  (`logs::push_failed`), and a `Shipper`'s own `ShipCounts`.

It owns nothing in the stores; they are external services.

## How it works

**Transport.** `metrics::post` is the one HTTP writer for protobuf: resolve, connect, write and read the status
line, each within what is left of a single deadline, `Connection: close`, success on 200, 202 or 204. Readers
(`query::Store::get`, `vlogs::Logs::get`) send HTTP/1.0 so the store answers un-chunked and ends the body by
closing.

**Metrics.** Every `Point` is encoded as an OTLP Gauge data point stamped with the current time, because the
store drops delta sums and histograms: a `Count` is one sample to be summed over a window by the query. The
OTLP service name is the sink's `service`. `try_push_series` sends `Series` values that carry their own
timestamps and labels, for a producer replaying records that happened earlier; unlike `push` it returns the
error, for callers whose record has no other copy.

**Run metrics.** `Run::finish(code)` pushes one count and one duration and returns the code. A run built with
no endpoint can be given one by `set_endpoint` before it ends, for a config that resolves only during the work.
`process::begin(endpoint, component, operation)` stores a `Run` in a process-wide slot and registers an
`atexit` hook. `process::finish(code)` takes the run and ends it. If the process leaves through a deep
`process::exit` without finishing, the hook pushes the run with `error_class="exit_unrecorded"`. `discard`
ends the run with no push, for a hot read path. The process run's push deadline is 250 ms; `Run::begin` allows 1 s, `set_endpoint` 2 s, and `Run::on` keeps
its caller's sink. When `PERFWATCH_PHASES` is set, the process run prints `PERFWATCH_PHASES=name=ms,...` and
`PERFWATCH_END_US=<epoch µs>` to stderr at exit: phases recorded with `phase`, a computed `client` remainder
and the `push` time; given `PERFWATCH_T0_US`, also `spawn`, `load` and `config` derived from the process start
time in `/proc/self/stat`.

**The bounded queue.** `push::Push<T>` is one queue and one writer thread, shared by the span sink and
`LogPush`. `emit` never blocks: an item is refused and counted when the queue is closed or an item or byte
bound would be passed. The writer takes up to a batch, sends it outside the lock, counts the whole batch as
failed if the send says so, and optionally waits a tick before the next send unless someone is flushing.
`flush(bound)` and `close(bound)` wait until nothing is queued or in flight, or the bound passes.

**Spans.** `Sink::emit` builds one server span from a `Call` (method, caller, sizes, exit code, queue and serve
stage times, store phases, child programs and so on; optional fields are written only when present) and queues
it under an 8 MiB byte bound. Once a second the writer posts the batch twice to the Collector: to `/v1/traces`,
from which the Collector derives request metrics, and to `/v1/logs` as one "wide event" log record per span
carrying every attribute plus `spira.duration_us`. A batch that misses either post counts as lost. `flush`
waits at most 5 s.

**Logs.** `LogSink::write` appends one record to the dated file through `ports::RealFs::append`, which holds an
exclusive `flock`. `LogSink::queue(cap)` moves writes to a thread behind a bounded channel and stamps each
record with `telemetry.dropped`, the running loss count; `pass_on` hands a record to the thread's hook without
writing it. `LogPush` sends records to the Collector's `/v1/logs` through `Push`, merging up to 512 queued
records into one request.

**VictoriaLogs.** `Shipper::ship` queues a JSON record (4096 by default); one thread posts up to 256
newline-joined records per request to the JSON-lines insert endpoint with `stream` and `kind_tag` as stream
fields, `at` as the time field and `kind_tag` as the message. `Logs` runs `<filter> | stats ...` queries and
parses the JSON-lines answer: `count`, `count_by`, `count_groups`, `stats_by`, `newest_at`.

**Shared events.** `rounds::emit`, `ops::emit` and `testresult::attrs` are the single definitions of three
record shapes. `round.event` carries `kind`, `repo`, `batch`, `by` and free string fields; `by` is one of
`batcher`, `concierge`, `operator`, and the last two count as a hand. `op.done` carries `operation`, optional
`phase`, `subject`, timing, `result`, optional cost (`write_bytes`, `cpu_seconds` from two `cgroup::Mark`s) and
test count. `test.result` carries the test id, name, crate, tier, input hash, outcome, duration, runner and the
gate, bead, repository, tree and round it ran under. The query strings built here (`hand_managed_query`,
`ops_query`, `flips_query`, `rates_query`) are pinned by tests to the shipped dashboard panels.

**Reading metrics.** `query::Store::export(selector, start)` calls the store's `/api/v1/export` and parses each
JSON line into labels and `(ms, value)` samples, with a 5 s default deadline and a 256 MiB body cap.

## How it fails

Write paths do not return errors (except `try_push`, `try_push_series`, `LogSink::write`); they count.

| Path | Trigger | Effect | How to see it |
|---|---|---|---|
| `MetricsSink::push` | Connect, write, read or non-2xx | Sample lost | `metrics::push_failed()` |
| `MetricsSink::try_push_series` | No endpoint | `Err("metrics endpoint is not configured")` | Returned |
| `Sink::emit` | Queue over 8 MiB | Span refused | `dropped()`, `Sink::dropped_here()` |
| span writer | Collector down or slower than 2 s | Whole batch lost | Same counters |
| `LogSink::emit` | Directory or file not writable | Record lost | `logs::dropped()` |
| `LogQueue::emit`, `LogPush::emit` | Queue full or closed | Record lost | `logs::queue_dropped()` |
| `LogPush` writer | Post fails | Batch lost | `logs::push_failed()` |
| `Shipper::ship` | Queue full / post fails | Record or batch lost | `ShipCounts::dropped()` / `failed()` |
| `metrics::process` | Process exits without `finish` | Run pushed as `exit_unrecorded` | The metric's `error_class` |

Read paths return named errors whose `Display` begins with a stable name:

| Error | Meaning |
|---|---|
| `metrics-store-not-configured` | Endpoint empty. |
| `metrics-store-unreachable` | Resolve, connect, write or read failed, or the deadline passed. |
| `metrics-store-refused` | Non-200 status; the first 200 characters of the body follow. |
| `metrics-store-malformed` | Bad status line, non-UTF-8 or non-JSON line, mismatched arrays, or a body over the cap. |
| `metrics-store-no-series` | Raised by callers for a window that must hold data. |
| `victorialogs-not-configured`, `-unreachable`, `-refused`, `-malformed` | The same four for `Logs`. |

All of them clear when the store is reachable and configured again; nothing is cached.

## How it is tested

Unit tests in every module, all against loopback listeners. The span sink is tested with `fixture::Collector`,
which can hold a request unanswered to prove `emit` returns, batches form, the byte bound drops, and a slow
Collector is counted. `push` is tested with a scripted send closure. Metrics tests decode pushes with
`fixture::Sink`, `metrics::fixture::Capture` or its one-shot `fixture_sink` variants. `query` and `vlogs` tests
serve canned HTTP answers; `vlogs::fake::FakeLogs` records inserts and answers queries from a script.
`fixture::FakeStore` accepts OTLP pushes and answers `/api/v1/export` with equality and alternation selectors;
[`tsd`](../tsd/README.md) has an integration test that checks it against a real VictoriaMetrics container.
Several tests read shipped files to pin contracts: the Collector configuration's pipelines and the dashboard
panels' queries. No test here talks to a real Collector or VictoriaLogs.

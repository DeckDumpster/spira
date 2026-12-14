# reconciler-flow

The backlog count and its time series. The `flow.watch` observe (`worker-host`) calls it on each
look; nothing here judges the series.

## Interface

- `backlog_of`: how many of the ids given have a lifecycle row that is not terminal.
- `record_backlog_in_process`: appends the count when it differs from the last sample, or when
  that sample is `keep_secs` old or older.
- `append_backlog_sample_in_process`: appends one sample, stamped as told.

## State it owns

The `backlog` time-series family under `<run>/tsd/`. Nothing else writes it.

## How it fails

A family that cannot be read or appended to is an `Err` to the caller.

## How it is tested

Unit tests over hand-built rows and a scratch family. `tests/it/no_fork_edges.rs` checks for
unmarked launches of harness programs.

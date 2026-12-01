# refusal-watch

`refusal-watch` turns repeated refused lifecycle events into incident beads. The lifecycle store refuses an
event that is not legal from a bead's current state and records the refusal. One refusal is normal; the same
actor having the same event refused for the same reason many times a day means some component is stuck in a
loop. This crate reads the store's summary of refusals, picks the classes above a baseline, and files one
incident per class per repeat window through the `incident` library. The scheduler's `watch.refusals` task
runs the library hourly. The crate builds no program.

## Interface

Library: `Class` (with `key` and `title`), `Config`, `read_refusals`, `parse`, `due`, `body`, `pass`,
`Outcome`, `file`, `parse_state`, `render_state`.

It calls the store verb `ops-refusals <window>` over the lifecycle socket, and `incident` in-process.

## State it owns

The filed-at time of each class, keyed `actor|event|from_state|refusal`, carried by the scheduler task.

## How it works

`read_refusals` asks the store for refusals in the window and `parse` reads the answer: the store's clock
(`now`) and a list of classes, each with a count, first and last time, and example beads written as
`<bead>@<epoch>`. `due` keeps a class when its count is strictly above the baseline and it has not been
filed within the repeat window, and orders the result by count, largest first.

`pass` files at most `max_files` of the due classes and reports the rest as deferred. Each filing is an
incident titled `refused <event> from <from_state> (<refusal>) by <actor>`, with the count, the caller, the
first and last times and the examples in its body. `file` hands the title and body to
`incident::intake::file_payload` and sets no reference, so the incident library derives one from the title
(`incident:` plus the title with other characters replaced by `-`, cut at 60 characters) and deduplicates on
that. Only a filing that succeeded is recorded in the state, so a failed one is due again next pass.

## How it fails

An answer that is not JSON, has no `now`, no `classes`, or a class with no count or a negative one is an
error, as is a non-zero `ops-refusals`; nothing is filed. A filing that returns an error is not recorded, so
it is due again; the other due classes are still tried. Under the scheduler an unreadable answer is
journaled as `watch.refusals.blind`.

## How it is tested

`src/tests.rs` runs `pass` with a filer that records or fails on demand and with hand-built answers.
`tests/no_fork_edges.rs` (feature `integration`) scans the source for launches of harness programs that are
not marked. The task is tested in `spira-runtime/tests/it/task_d_watch_refusals.rs`.

# refusal-watch

`refusal-watch` turns repeated refused lifecycle events into incident beads. The lifecycle store refuses an
event that is not legal from a bead's current state and records the refusal. One refusal is normal; the same
actor having the same event refused for the same reason many times a day means some component is stuck in a
loop. This crate reads the store's summary of refusals, picks the classes above a baseline, and files one
incident per class per repeat window through the `incident` library. The scheduler's `watch.refusals` task
runs the library hourly; the `refusal-watch` program runs the same pass from a shell.

## Interface

Program:

```
refusal-watch pass --state FILE [--window-secs N] [--baseline N] [--repeat-secs N] [--max-files N]
```

Defaults: window 86400 s, baseline 5, repeat 86400 s, at most 10 filings per pass.

| Exit | Meaning |
|---|---|
| 0 | The pass ran; zero or more incidents filed. |
| 1 | At least one filing failed; it is retried next pass. |
| 2 | Usage error. |
| 3 | The refusals could not be read, or the state file could not be written. |

Library: `Class` (with `key` and `title`), `Config`, `read_refusals`, `parse`, `due`, `body`, `pass`,
`Outcome`, `file`, `parse_state`, `render_state`.

It calls the store verb `ops-refusals <window>` over the lifecycle socket, and `incident` in-process.

On success the program prints `refusal-watch: <n> classes, <n> filed, <n> failed, <n> deferred` and one
`refusal-watch: filed <title>` line per incident.

## State it owns

The file named by `--state`: one line per filed class, `<class key><TAB><filed-at epoch>`. A class key is
`actor|event|from_state|refusal`. Entries seven repeat windows old or older are dropped on every pass.
Under the scheduler the same map is carried as the task's state.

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

| Trigger | What the program prints | Exit |
|---|---|---|
| First argument is not `pass` | `refusal-watch: unknown command` and the usage line | 2 |
| Unknown flag, a flag with no value, a value that is not a number, `--window-secs 0`, or no `--state` | `refusal-watch: <reason>` and the usage line | 2 |
| Store client unconfigured, `ops-refusals` exits non-zero, or the answer is not JSON, has no `now`, no `classes`, or a class with no count or a negative one | `refusal-watch: cannot read the refused events: <reason>`; nothing is filed | 3 |
| A filing returns an error | `refusal-watch: filing failed — <title>: <reason>`; the other due classes are still tried and the failed one is not recorded | 1 |
| State file cannot be written | `refusal-watch: cannot record <path>: <error>`, after the filings were made | 3 |

A state file that is missing or unreadable is read as empty, and a line that does not parse is dropped, so
a class may be filed again; the incident library then records a recurrence on the open bead instead of a
second bead. Under the scheduler an unreadable answer is journaled as `watch.refusals.blind`.

## How it is tested

`src/tests.rs` runs `pass` with a filer that records or fails on demand and with hand-built answers. Its
cases: a class over baseline is filed with caller, examples and times in the body; a class at or under
baseline is not; a class repeats once per window, not per event; a failed filing is not recorded and is
retried; a batch is bounded and takes the worst class first; an answer of the wrong shape is an error; the
state round-trips; epochs format as ISO times; and `read_refusals` goes through the store client (a fake
exchange). `tests/no_fork_edges.rs` (feature `integration`) scans the source for launches of harness
programs that are not marked. The argument parser and exit codes in `main.rs` have no test. The task is
tested in `spira-runtime/tests/it/task_d_watch_refusals.rs`.

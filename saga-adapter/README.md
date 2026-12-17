# saga-adapter

The program a release ships to run a session's tool and print its [saga](../saga/README.md). An executor's
`run` verb starts it on the worker, which then needs only it and the tool (see "Executors" in
[`dwarf/README.md`](../dwarf/README.md)).

## Interface

```
saga-adapter claude <program> [args...]
```

It runs `<program>` with its own environment and the task on stdin, reads the output with
[`saga-claude`](../saga-claude/README.md), and prints the saga on stdout. The tool's own output goes to
stderr, where it is kept as evidence. `SIGTERM` and `SIGINT` are passed to the tool. It records run metrics
like the other programs.

## How it fails

| Exit | Meaning |
|---|---|
| the tool's | The tool ran; 128 plus the signal when a signal ended it. |
| 127 | The tool could not be started. |
| 2 | Wrong usage. |
| 1 | Reading the tool or writing the saga failed. |

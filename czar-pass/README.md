# czar-pass

`czar-pass` is the check the Czar, the persona that owns the landing queue, runs on a default before it
asks a question: a default may not disable or relax a check. The group is described in
[Detection and repair](../docs/components/detection-and-repair.md).

## Interface

Program `czar-pass`:

| Invocation | Purpose | Exit |
|---|---|---|
| `czar-pass --lint-default <text>` | Refuse a proposed default whose text disables or relaxes a check. | 0 accepted; 1 refused |
| anything else | Names the unknown argument, if any, and prints the usage line. | 2 |

Config key: `SPIRA_METRICS_ENDPOINT`.

## State it owns

None.

## How it works

The text is lower-cased. It is refused when a relaxing verb (`disable`, `relax`, `silence`, ...) is
followed, within 40 characters and before the next `.` or `;`, by a word naming a check (`check`, `alarm`,
`gate`, `threshold`, ...).

## How it fails

A refusal prints the reason on standard error and exits 1. A missing text is an empty one and is accepted.

## How it is tested

A unit test in `src/main.rs` refuses defaults that disable or relax a check and accepts one that restores
a component.

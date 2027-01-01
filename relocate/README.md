# relocate

`spira-move` moves an installation to another machine through its off-box backup.
How to use it: [the failover runbook](../docs/runbooks/failover.md). What it sends:
[what travels with a move](../docs/operating.md#what-travels-with-a-move).

## Interface

- `spira-move ship` reads the config and uploads the five things that changed. Exit 0 sent or unchanged,
  2 failed, including when one of the five could not be read.
- `spira-move handover`, on a halted machine whose two stores are wholly uploaded: records what it holds.
  Exit 0 recorded, 2 not recorded.
- `spira-move arrive --from <url> --to <url>`. Exit 0 ready and halted, 1 moved but this machine lacks
  something, 2 a step failed or the move is refused.

The list of five is fixed; a sixth needs the operator's approval.

## State it owns

`<run>/carried-ship/` (what each destination holds), `<run>/handover.json` (the last handover, until a move
back takes it) and `<run>/move/` (the journal of a move, the download, what was built from it, what it replaced
and the handover it stood on). An earlier move is `<run>/move.earlier`, numbered from the second.

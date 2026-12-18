# sp-yhz81r: a lock-only refresh by an `upgrade` item passes lockfile-lint

`spira-lint` takes `--upgrade-item`. With it, a `Cargo.lock` change with no `Cargo.toml` change is accepted and
the lint says so; without it, that change stays refused. `spira/lint-staged.sh` passes it when the
`--gate-bead` item carries the `upgrade` label.

The round's lint gets it from a new 35th positional argument of the round VM launcher, set when every
member of the batch carries the label; `BatchSpec` gains an `upgrade` field (absent reads as false). A
mixed batch is judged as any other.

# sp-lmdqqf: an `upgrade` item's lock refresh passes a mixed round

`spira-lint` takes `--upgrade-member <id>`, once for each member of a round that carries the `upgrade` label.
The lint allows the `Cargo.lock` bumps that member's `spira: land <id>` merge brought in, when that merge
touched no `Cargo.toml`; every other member's lock-only bump stays refused. The gate still passes
`--upgrade-item`.

The round VM launcher's 35th positional argument is now that list of ids, space-separated, and `BatchSpec`
carries `upgrade_members` in place of `upgrade`.

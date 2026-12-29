# sp-t8vlcz: a commit that names its testenv image differently is asked of its own testenv

- `queue round open` (through `round-vm image-check --build`, a new flag), a round's run and `batcher.local`'s image build now run `cargo` when the commit changes `testenv/src/container.rs` or `spira-config/src/recipe.rs` from the running release's copy: the host that asks needs the Rust toolchain on `PATH`. The built binaries and their cargo target are kept under `$SPIRA_RUN/tag-testenv`, which may be deleted at any time.
- A round member whose image cannot be named is no longer admitted: `queue round open` refuses it with `kind=image-unknown again=next-cut`, a new token of the refused record.
- `batcher.local.round_open`'s deadline is 900 s, so that it can cover that compile.

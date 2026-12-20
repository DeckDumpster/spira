# sp-ldejvn: a builder session can run uv

`flake.nix` adds `uv` to `spira-env`, and `spira/runes/builder.rune` declares `RUNE_BINS="edda,uv"`.
A name in `RUNE_BINS` is now linked from the release `bin/`, else from `~/.local/lib/spira-env/bin`.
Re-run install to rebuild spira-env; a builder started before that refuses to start without `uv`.

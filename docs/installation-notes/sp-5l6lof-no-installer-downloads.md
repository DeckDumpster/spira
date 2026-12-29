# sp-5l6lof: the installer downloads no tools

- `spira-install` no longer fetches `duckdb`, `sccache` or `inotifywait`; spira-env, built from `flake.nix`, supplies them.
- Copies an earlier install put in `~/.local/bin` stay there.

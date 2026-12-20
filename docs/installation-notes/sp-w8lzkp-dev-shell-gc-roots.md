# Repo dev shells are GC-rooted

`print-dev-env` now runs with `--profile run/repo-contract/shell/<key>.root`, so the activation's
`nix-collect-garbage` keeps every dev shell the harness enters. Existing shell caches have no root
and are realised once more on their next use, which roots them. Nothing to configure.

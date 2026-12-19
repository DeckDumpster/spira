# sp-6ih0p2: a weekly Nix upgrade job is filed only when `nix flake update` would move an input

`watch.runtime` gains an executor verb, `watch.runtime.nix_check`, answered by `worker-github`. Add it to the
program's effect list if you keep your own `program.json`. The check extracts `flake.nix` and `flake.lock` from
the repository's base ref into a scratch directory under `SPIRA_RUN`, runs `nix flake update --flake` there and
compares the lock; the repository is not touched. `nix` (2.19 or later, for `--flake`), `git` and `tar` must be on
the worker's PATH.

A repository found current files no job, logs one line, and is checked again a week later. A failed check files
nothing and is retried at the next wake.

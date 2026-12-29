# repo-contract

`repo-contract` judges whether a repository declares what the harness needs in order to work on it. A dwarf
runs a repository's checks before submitting a branch, rounds run its test tiers, and landing may trigger a
deploy; each of those reads a file the repository itself must carry. This crate names those files, checks
them, and can write the missing ones. `work submit` runs the `repo-contract` program when a branch changes
the contract, and `work` links the library to enter a repository's development shell. The crate calls `git`,
`nix`, the `forge` crate for workflow names, the `habits` crate to parse check rows, and `spira-config` for
the repository registry.

## Interface

| Command | What it does |
|---|---|
| `repo-contract check <repo>\|--all [--tree <dir>] [--clauses <csv>] [--cached-shell]` | Judges the clauses; read-only; one line per clause. |
| `repo-contract scaffold <repo> [--into <dir>]` | Writes the contract files the tree lacks. |

`check` reads the repository's landing ref unless `--tree` names a working tree. `--all` covers every
registered repository except the home repository, whose flake is the harness's own. `--cached-shell` answers
the development shell from the cache only and never runs `nix`.

| Exit code | Meaning |
|---|---|
| 0 | Every clause met. |
| 1 | Some clause not met. |
| 2 | Cannot tell, the repository is not registered, or usage error. |

Library entry points used by `work`: `shell::shell_env`, `shell::parse_dev_env`,
`shell::declares_dev_shell`, and the `ShellEnv` and `DevShell` types.

It reads `SPIRA_NIX_PROFILE_BIN` (where `nix` is), `SPIRA_METRICS_ENDPOINT`, the run directory and the
repository registry.

## State it owns

- `<run>/repo-contract/shell/<key>.json`: the cached environment of a development shell. The key is a digest
  of `flake.nix` and `flake.lock`, so it changes when either file does.
- In a target tree, only through `scaffold` and only files that are absent: `flake.nix`, `flake.lock`,
  `.spira/checks.toml`, `.spira/testenv.toml`, `.spira/deploy.toml`.

`repo-contract/tools.toml` is a shipped input, not state: it maps a program name a check row may invoke to
the package that provides it, and pins the toolchain overlay.

## How it works

### The five clauses

Each clause is a function over a `Ports` trait and yields `met`, `not met` or `cannot tell`, with a reason.
A clause that is not met never stops the next one.

| Clause | Met when |
|---|---|
| `environment` | `flake.nix` and `flake.lock` exist, the flake declares a development shell that enters, and every program a check row runs by bare name is on that shell's `PATH`. |
| `submit-checks` | `.spira/checks.toml` exists and parses. Zero rows is allowed. |
| `test-tiers` | `.spira/testenv.toml` parses and declares a non-empty `default` list of tiers. |
| `landing` | Every piece of the registration that `spira-config repo check` reports is in order; for a forge-queued repository, or a `queue.local` one that publishes by pull request, a workflow under `.github/workflows/` on the landing ref has the configured name (its `name:`, or its file name). |
| `deploy` | `.spira/deploy.toml` has a non-empty `after_landing` string. |

A port method returns an error only when the checker itself could not find out; that becomes `cannot tell`,
which is kept distinct from `not met`.

### The development shell

`shell_env` gives the variables a repository's default development shell exports. A tree with no
`flake.nix`, or whose flake names no `devShells`, is `Undeclared` and nothing is spawned. Otherwise it runs
`nix print-dev-env --json` under a deadline, drops the variables that belong to the build sandbox (`HOME`
and the temporary directories), and caches the result. A cached entry is used only while every `PATH`
directory it names still exists, since the underlying store paths can be garbage-collected. A refusal from
`nix` is `DoesNotEnter`; a deadline or a missing `nix` is an error.

### Scaffold

`scaffold` refuses to write into the registered checkout itself or into a tree that has the landing branch
checked out; it is meant for a worktree. It reads what the tree already pins (`rust-toolchain.toml`,
`.python-version`, `uv.lock`), renders a `flake.nix` from those pins, the tool table and the package-set
revision the release's own `flake.lock` pins, and plans the `.spira/` files. Files are created only if
absent, with a create-new open, so nothing is overwritten. In a git tree the new files are marked
intent-to-add before `nix flake lock` runs, because `nix` reads only tracked files there.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| Repository not registered | `repo-contract: <repo> is not in the repo registry`; exit 2 | `spira-config repo add`. |
| Unknown clause name | `no clause "<x>"; the clauses are ...`; exit 2 | Use a listed name. |
| Check row runs a program the shell lacks | `not met environment: check "<row>" runs "<prog>", which the flake's dev shell does not provide` | Add the package to the flake. |
| Flake has no development shell | `not met environment: flake.nix declares no devShells` | Declare one, or run `scaffold`. |
| `--cached-shell` and nothing cached | `the dev shell for flake <key> is not realised; repo-contract check <repo> realises it` | Run `check` without the flag once. |
| `nix` missing or over its deadline | `cannot tell environment: ...`; exit 2 | Set `SPIRA_NIX_PROFILE_BIN`; retry. |
| Scaffold target is the checkout or on the landing branch | A refusal naming the directory | Pass `--into <a worktree>`. |
| A pinned tool has no entry in the tool table | A refusal naming the tool | Add a row to `tools.toml`. |

## How it is tested

Unit tests sit in `clause.rs` (each clause against a fake `Ports`), `shell.rs` (cache keys, parsing, cache
validity, the exit codes of the deadline wrapper, with a stub `nix`) and `scaffold.rs` (pins, rendering,
planning, the target guard, locking with injected `git` and `nix` closures).

`tests/cached_shell.rs` runs the built program on a landing ref in a temporary repository and shows that a
realised shell is answered from the cache with no worktree and no `nix`.

No test runs a real `nix`. The `real.rs` adapter over git and the forge is covered only by that one
integration test and by `work submit` in use.

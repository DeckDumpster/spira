# runtime-watch

`runtime-watch` notices when a registered repository pins a language release that its upstream no longer
supports, and files one bump bead for that repository and runtime. A **pin** is a version named in one of a
fixed set of files, such as `rust-toolchain.toml` or `.nvmrc`. Nobody is told when a pinned release leaves
support, so the crate asks the upstreams and compares. The `watch.runtime` task in `spira-runtime` calls the
library's `pass` over a snapshot it has already read; the crate also builds a program that does the reads
itself. It calls `git` in each checkout, `curl` for the upstream documents, and the lifecycle store.

## Interface

The crate builds one program:

| Invocation | What it does |
|---|---|
| `runtime-watch pass --state FILE [--persona NAME] [--max-files N]` | One pass over every registered repository. `--persona` defaults to `builder`, `--max-files` to 10. |

| Exit code | Meaning |
|---|---|
| 0 | Swept. |
| 1 | A filing or a store read failed; retried on the next pass. |
| 2 | Bad arguments, or the home or store client could not be resolved. |
| 3 | An upstream source or a pin could not be read. Takes precedence over 1. |

Stdout carries a summary line (filed, already open, supported, failed, cannot check) and one
`runtime-watch: cannot check — <repo> <runtime>: <why>` line per unreadable case. The program pushes the gauge
`spira_runtime_watch_cannot_check` and the count `spira_runtime_bumps_filed` to `SPIRA_METRICS_ENDPOINT`.

Library entry points: `pass(world, max_files)`, the `World` trait, the pin readers `rust_pins`, `node_pins`,
`python_pins`, the upstream parsers `parse_rust_stable`, `parse_node`, `parse_python`, `names_bump`,
`civil_date`, and the constants `PIN_FILES`, `LABEL` (`runtime-bump`), `RUST_GRACE` and, in `real`, the four
upstream URLs. `real::Real` implements `World` for the program.

## State it owns

- The ledger file given to `--state`: one line per filed bump, `<repo><TAB><runtime><TAB><bead id>`.
- The bump beads it files, labelled `runtime-bump`.

## How it works

`pass` visits every repository that has a checkout path and a base ref in the repo map, and for each of the
three runtimes reads the pins at the base ref:

| Runtime | Files read | What counts as a pin |
|---|---|---|
| Rust | `rust-toolchain.toml`, `rust-toolchain` | A `channel` value, or the bare first line, that starts with a digit. Named channels such as `stable` are not pins. |
| Node | `.nvmrc`, `package.json`, `flake.nix` | The `.nvmrc` version, the first version in `engines.node`, and each `nodejs_<major>` attribute. |
| Python | `pyproject.toml`, `.python-version`, `Dockerfile` | The first version in `requires-python`, the `.python-version` value, and each `FROM ... python:<version>` image. |

A runtime with no pin in a repository is skipped. Otherwise the pins are judged against upstream, which is
fetched at most once per pass per runtime:

| Runtime | Upstream document | A pin is stale when | Target |
|---|---|---|---|
| Rust | The stable channel manifest | Its major is behind stable, or its minor trails stable by more than `RUST_GRACE` (1). | Current stable. |
| Node | The release schedule and the dist index | Its major line's end date is today or earlier. | The first LTS release in the index whose line is still supported. |
| Python | An end-of-life list | Its `major.minor` line's end date is today or earlier. | The latest release of the first listed line still supported. |

The crate's central rule is that an unreadable answer is never read as "supported". An upstream that cannot be
fetched or parsed, a pin on a release line upstream does not list, and an unreadable pin file all land in
`cannot_check`, and nothing is filed for that case.

For a stale runtime, `open_bump` asks whether a live bump bead already exists. The program's adapter checks
the ledgered bead first; if that bead is gone or terminal, it lists the repository's live beads and accepts
any whose title names the runtime and one of the words `bump`, `upgrade` or `update`. A bump filed by hand
therefore counts, and no second bead is filed.

When none is open, and fewer than `max_files` beads have been filed in this pass, the bead is filed with the
title `bump <runtime> <first stale pin> to <target>`. Its body lists each stale pin, every file at the base ref
that contains the pin's text (found with `git grep -l -F`), and a `## Build` section. The adapter records the
bead id in the ledger and adds the `runtime-bump` label.

## How it fails

| Trigger | What is reported | What clears it |
|---|---|---|
| Upstream cannot be fetched or parsed | `cannot check — <repo> <runtime>: cannot fetch <url>: ...` or the parser's reason; exit 3 | The upstream answering. |
| Upstream does not list the pinned line | `cannot check — ...: upstream does not list release line <line>`; exit 3 | A pin on a listed line. |
| A pin file is unreadable, or `package.json` is not JSON | `cannot check — ...`; exit 3 | A readable file at the base ref. |
| Store cannot say whether a bump is open | `failed — <repo> <runtime>: cannot tell whether <id> is open` or `cannot list ...`; exit 1 | The store answering. |
| Store refuses the filing | `failed — <repo> <runtime>: <store text>`; exit 1 | The cause the store names. |
| Ledger cannot be written after a filing | `failed — ...: cannot record <id> in <file>`; the bead exists | A writable ledger; the live-bead search prevents a duplicate meanwhile. |
| More stale runtimes than `--max-files` | The rest are silently left for the next pass | The next pass. |

## How it is tested

Unit tests in `src/tests.rs` run `pass` over a fake `World` and cover the Rust grace, Node and Python end of
life, the cannot-check cases, the per-pass bound, a hand-filed bump counting as open, the upstream parsers and
the date arithmetic. Tests in `src/real.rs` drive the open-bump lookup through a scripted `LcClient` transport
and check that the crate forks no bead tool. The integration test `tests/no_fork_edges.rs` (feature
`integration`) scans the source for unmarked child processes of other harness programs.

Not covered: the real upstream documents over the network, the `git` reads against a real checkout, and the
program's argument handling.

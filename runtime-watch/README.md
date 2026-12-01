# runtime-watch

`runtime-watch` notices when a registered repository pins a language release that its upstream no longer
supports, and files one bump bead for that repository and runtime. A **pin** is a version named in one of a
fixed set of files, such as `rust-toolchain.toml` or `.nvmrc`. Nobody is told when a pinned release leaves
support, so the crate compares them with the upstreams' answers. The `watch.runtime` task in `spira-runtime`
reads the checkouts, the upstream documents and the lifecycle store, and calls the library's `pass` over that
snapshot. The crate builds no program.

## Interface

Library entry points: `pass(world, max_files)`, the `World` trait, the pin readers `rust_pins`, `node_pins`,
`python_pins`, the upstream parsers `parse_rust_stable`, `parse_node`, `parse_python`, `names_bump`,
`civil_date`, and the constants `PIN_FILES`, `LABEL` (`runtime-bump`), `RUST_GRACE` and, in `real`, the four
upstream URLs.

## State it owns

None. The bump beads the task files are labelled `runtime-bump`.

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

For a stale runtime, `open_bump` asks whether a live bump bead already exists: the task checks the bead it
filed first, and otherwise accepts any live bead of the repository whose title names the runtime and one of
the words `bump`, `upgrade` or `update`. A bump filed by hand
therefore counts, and no second bead is filed.

When none is open, and fewer than `max_files` beads have been filed in this pass, the bead is filed with the
title `bump <runtime> <first stale pin> to <target>`. Its body lists each stale pin, every file at the base ref
that contains the pin's text, and a `## Build` section.

## How it fails

An upstream that cannot be fetched or parsed, a pin on a release line upstream does not list, and an
unreadable pin file are `cannot check`, and nothing is filed. A failed bead read or filing is reported and
retried on the next pass. Stale runtimes past `max_files` wait for the next pass.

## How it is tested

Unit tests in `src/tests.rs` run `pass` over a fake `World` and cover the Rust grace, Node and Python end of
life, the cannot-check cases, the per-pass bound, a hand-filed bump counting as open, the upstream parsers and
the date arithmetic. The integration test `tests/no_fork_edges.rs` (feature `integration`) scans the source
for unmarked child processes of other harness programs. The task is tested in
`spira-runtime/tests/it/task_d_watch_runtime.rs`.

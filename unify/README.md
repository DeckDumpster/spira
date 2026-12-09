# spira-unify

`spira-unify` is an empty package whose dependencies are the registry features that a cargo selection could
otherwise resolve differently from the whole workspace. Cargo resolves features from the packages one command
selects, so a `--bins` build of one set and a test build of another can compile the same library twice. A unit
command that selects `spira-unify` as well resolves the same features whatever else it selects.

No command compiles a unit of it. Its one target requires a feature nothing enables, so cargo resolves its
dependencies and builds nothing of its own: a unit of an empty package would be fingerprinted by its tree's
mtimes and clippy config, and so rebuilt in the next tree over a kept build directory.

## Interface

The [gate](../gate/README.md)'s unit composition and `spawn-tally` fence, `testenv`'s unit tier and `work test`
add `-p spira-unify` when the workspace has the member. It has no library, tests or program.

## State it owns

None.

## How it works

`[dependencies]` names what a target build resolves; `[build-dependencies]` names what a build script or a proc
macro resolves, which cargo keeps apart, and `build.rs`, which never runs, is what makes cargo read that table. An entry is needed
when a package of the registry can be built with fewer features than `cargo tree --workspace -e normal,build,dev
-f '{p} {f}'` shows for it: compare that with `cargo tree -p <member> -p spira-unify`. The `dep-features-aligned`
fence holds every other member that names one of the `[dependencies]` entries to the same features; it does not
read `[build-dependencies]`.

## How it fails

A missing entry makes a unit gate compile some units twice: `twice=` in `gate.log` is above zero. No verdict
changes.

## How it is tested

`gate`'s `compile_once` test runs the composed commands with the real cargo over a fixture workspace whose
unifier is a copy of this one, naming the fixture's dependencies.

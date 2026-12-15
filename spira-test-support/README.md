# spira-test-support

`spira-test-support` is the package of test helpers a provider's tests share with Spira's own. A provider takes it
(with [`spira-test-id`](../spira-test-id/README.md)) as a development dependency and needs the package file and
the public registry only: no clone of Spira, no file of its workspace, no other Spira crate. Linux only. It builds
with Rust 1.82 or newer. Its only dependency is `libc`.

[`testkit`](../testkit/README.md) re-exports every item below from this crate, so there is one implementation of
each helper.

## Interface

A library, no program and no configuration keys.

| Item | What it gives a test |
|---|---|
| `TempDir::new(tag)` | A fresh, empty, canonical scratch directory under the system temp directory, removed on drop, panics included. Derefs to `Path`; `path()`, `mkdir(rel)`. |
| `ChildGuard::spawn(cmd)` | A child process in its own process group, killed with the whole group on drop. `pipes()`, `id()`, `wait()`, `kill()`. |
| `write_exe(path, body)` | Writes an executable (mode 0755) through a forked child, so this process never holds a write descriptor on it and an exec of it cannot fail with ETXTBSY. |
| `env(edits)` → `EnvGuard` | Sets or unsets environment variables under a process-wide lock; restores them on drop. |
| `env_read()` → `EnvReadGuard` | Holds the same lock for a test that only reads the environment. Re-entrant on one thread. |
| `Signal<S>` | State that wakes its waiters. `tell(change)` changes it; `wait(within, probe)` blocks until `probe` answers `Ok`, asking again only when told. |
| `Deadline::after(within)` | One deadline over a wait that wakes more than once: `left(missing)` is the time remaining, and panics naming `missing` once none is. |
| `await_file(path, within, probe)` | Blocks until `probe` of a marker file answers, asking when something in its directory is made, written or moved in. The directory must exist. |
| `alive(pid)`, `gone(pid)`, `gone_in(pid, within)` | Whether a process has not died (a zombie has); and a wait for one, a child or not, to die: true once it has, false at the deadline (30 s for `gone`). |
| `git(dir, args)` | Runs `git -C dir` with a fixed identity; panics on failure; returns trimmed stdout. |
| `manifest_dir()` | The crate under test's directory, read from `CARGO_MANIFEST_DIR` at run time. |

The `shared` module is for `testkit` and is not part of the interface.

## Versioning

The package has its own semantic version, independent of the runtime's, the provider SDK's and
`spira-test-id`'s. A change that stops an existing test from compiling, or changes a documented behaviour,
takes an incompatible version. Any other change takes a compatible one. Starting at `0.1.0`, an incompatible
change moves the minor number until `1.0.0`. The SDK package does not depend on it.

## State it owns

None. The environment lock and the per-thread guards are process memory.

## How it fails

Every helper is test scaffolding and panics, naming what failed, rather than returning an error: a scratch
directory that cannot be made, a program that cannot be started, an executable that cannot be written, a wait
that reaches its deadline.

## How it is tested

The helpers' behaviour is tested through `testkit`'s unit tests (`work test -p testkit`). `testkit`'s
integration target packages this crate and `spira-test-id` with cargo, unpacks both in an empty directory outside
the workspace, builds and tests them there, and builds a small crate whose only Spira dependencies are the two
packages and whose one test uses every helper above under `#[test_id]`. A second test asserts neither package
names a workspace crate, with `testkit` as its positive control.

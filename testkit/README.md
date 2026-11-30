# testkit

`testkit` is the library of test scaffolding shared by the workspace's tests. It exists because several things
a test commonly does are easy to get wrong in a multi-threaded test binary: leaving scratch directories or
child processes behind when an assertion fails, editing the process environment under another test, executing
a file that another thread still holds open for writing, and running a stale binary. Each helper here is the
one sanctioned way to do that thing. Nearly every crate lists it as a dev-dependency; it depends on
[`system-paths`](../system-paths/README.md), `libc`, `toml` and an MQTT client (`rumqttc`).

## Interface

No program. The library's entry points:

| Item | What it gives a test |
|---|---|
| `TempDir::new(tag)` | A fresh, empty, canonical scratch directory under the system temp directory, removed on drop. Derefs to `Path`. |
| `ChildGuard::spawn(cmd)` | A child process in its own process group, killed with the whole group on drop. `pipes()`, `id()`, `kill()`. |
| `write_exe(path, body)` | Writes an executable (mode 0755) without this process ever holding a write descriptor on it. |
| `retry_busy(attempt)` | Re-runs an attempt while it fails with `ETXTBSY`, up to 100 times 20 ms apart. |
| `env(edits)` → `EnvGuard` | Sets or unsets environment variables under a process-wide lock; restores them on drop. |
| `env_read()` → `EnvReadGuard` | Holds the same lock for a test that only reads the environment. Re-entrant on one thread. |
| `env_edits()` | How many times this thread called `env`: evidence that code under test edited no environment. |
| `manifest_dir()` | The crate under test's directory, read from `CARGO_MANIFEST_DIR` at run time. |
| `bin_exe(name)`, `built_beside(...)` | The path of a built binary beside the running test executable, refused when undeclared, missing or stale. |
| `git(dir, args)` | Runs `git -C dir` with a fixed identity; panics on failure; returns trimmed stdout. |
| `union_repo(tag)` | A fixture repository whose merge is clean only if merge attributes are read from the target branch's tree. |
| `index_touch_by(repo, file, read)` | Whether a git read took `index.lock` or rewrote the index while a file's cached stat data was stale. |
| `alive(pid)`, `gone(pid)` | Whether a process has not died (a zombie has); and a bounded wait for it to die. |
| `flock_has_waiter(lock)` | Whether the kernel lists a `flock` request queued behind the holder of a lock file. |
| `OtlpSink::start()` | A fixture OTLP/HTTP endpoint that answers 204 until pushes stop, then returns all request bytes as text. |
| `otlp::Sink::start()` | A second fixture endpoint that keeps request bodies and offers `expect(needles, within)`. |
| `broker::Broker::up()` | A throwaway MQTT broker: the `mosquitto` on `PATH` running the shipped configuration on a Unix socket. |
| `broker::Process`, `Subscriber`, `retain`, `retained` | Lower-level broker pieces: one process, an independent subscriber (MQTT 3.1.1 or 5), and retained-value helpers. |
| `LOADED_HOST_MAX_READ_MS` | The read-time allowance (120 000 ms) for tests that open a real store and are not testing the read limit. |

A crate declares the foreign binaries its tests run in its manifest, under `[package.metadata.spira]` as
`test-bins = ["name", ...]`. `bin_exe` reads that list.

## State it owns

None that persists. While a test runs it owns its `TempDir` directories (`<temp>/<tag>-<pid>-<n>-<nanos>`), its
guarded child processes, and one process-wide environment lock.

## How it works

**Scratch space.** `TempDir::new` claims its directory with a non-recursive `mkdir` and tries another name when
the name is taken. Two test processes that share a temp directory but have separate pid namespaces therefore
never share a directory or delete each other's. `Drop` removes the tree, which also runs when a failing test
unwinds.

**Child processes.** `ChildGuard` makes the child a process-group leader so that `kill` can signal the negative
pid and take any grandchild with it. `kill` first checks `try_wait`; a child that already exited is not
signalled, so a reused pid is never hit. `Drop` calls `kill` again as a backstop.

**Executables.** The kernel refuses to execute a file that any process has open for writing, and a forked child
inherits open descriptors until it execs. `write_exe` therefore has a child shell write the file (`/bin/sh -c
'/bin/cat > "$1"'`, both by absolute path so a test that changed `PATH` cannot break it), then sets the mode.

**Environment.** `env` takes a static mutex, records each key's old value, applies the edits and returns a
guard that restores them in reverse and releases the lock. `env_read` takes the same mutex unless the thread
already holds either kind of guard, tracked in thread-locals, so nested reads do not deadlock.

**Finding a binary.** `bin_exe(name)` resolves `<target>/<profile>/<name>` from `current_exe`, which lives in
`<target>/<profile>/deps/`. It deliberately ignores `CARGO_BIN_EXE_*`. Three checks run before the path is
returned:

1. Declared: the name is the package's own name, one of its `[[bin]]` or `src/bin` targets, or listed in
   `test-bins`. Otherwise nothing guarantees the build made it.
2. Built: the file exists.
3. Fresh: no file the binary is compiled from is newer than the binary. The candidate inputs are `Cargo.toml`
   and `src/**` of the member that builds the binary and of every crate it reaches through non-dev `path`
   dependencies (including build and target-specific ones). A newer candidate only counts if cargo's dep-info
   says it is compiled in: `<bin>.d` beside the binary when present, otherwise the `deps/<crate>-<hash>.d`
   file of the unit the binary is hard-linked to plus those of each linkable library build. A test-only module
   or a manifest edit that cargo did not relink for does not make the binary stale. If a crate with a newer
   file has no dep-info at all, the binary cannot be judged and is refused. The verdict is cached per binary
   per process.

**Broker.** `Broker::up` renders the shipped `systemd/mosquitto.conf` template with its socket placeholder
pointing into a `TempDir`, starts `mosquitto` under a `ChildGuard` with `NOTIFY_SOCKET` set, and returns when
the broker sends `READY=1`. `stop` kills it (it persists nothing), `restart` starts a new process on the same
socket. `retained(filter)` subscribes, then publishes and subscribes to a marker topic; because the broker
serves one connection in order, everything retained under the filter arrives before the marker. `Subscriber`
uses its own client so that a test of the harness's publisher does not verify the publisher with itself.

**OTLP sinks.** Both listen on a loopback port, read one HTTP request per connection by its `Content-Length`,
and answer `204`. Metric names and label values are plain text inside the protobuf body, so tests assert on
substrings.

## How it fails

Helpers panic rather than return errors, because a fixture that cannot be set up must fail the test that needs
it.

| Helper | Trigger | Message | Remedy |
|---|---|---|---|
| `bin_exe` | Name not declared | "binary N is neither built by this crate nor declared: add "N" to `test-bins` ..." naming the manifest | Add it to `test-bins`. |
| `bin_exe` | File absent | "binary N is not built at PATH: build it with cargo before running this test" | Build it. |
| `bin_exe` | A compiled-in source is newer | "binary N at PATH was built T and FILE changed after it (T2): rebuild it with `cargo build -p PKG --bins`, or run the test through `testenv --tests <test> <branch>`" | Rebuild. |
| `bin_exe` | Newer file, no dep-info for its crate | "... cargo left no dep-info for PKG ... cannot be judged: run `cargo clean --profile P -p PKG`, then `cargo build ...`" | Clean that package and rebuild. |
| `bin_exe` | No workspace member builds the name | "no member of ROOT builds it, so its age cannot be judged" | Fix the name. |
| `manifest_dir` | `CARGO_MANIFEST_DIR` unset | "... is not set: this test reads its crate's tree at run time — run it under cargo test or cargo nextest" | Run under cargo. |
| `broker::Process::start` | `mosquitto` missing or exits early | Spawn panic, or "mosquitto exited before it reported ready: STATUS" | Install `mosquitto`; read its stderr in the test output. A test that needs a broker never skips. |
| `broker::*` | No acknowledgement or message within 30 s | "the broker never acknowledged the subscription", "no message arrived", "the end marker never arrived" | Investigate the broker. |
| `otlp::Sink::expect` | Needles not seen in time | "the sink never received [...]; got ..." | The code under test did not push. |
| `git` | Non-zero exit | "git ARGS: STDERR" | Fix the fixture. |

`gone(pid)` does not panic: it returns false after about 30 s.

## How it is tested

Unit tests in `src/lib.rs`. They cover `TempDir` freshness and removal (including after a panic), `env_read`
nesting against a concurrent `env`, the declaration check, and the staleness judgement in detail using
fabricated workspaces with controlled modification times and hand-written dep-info files, in both the layout
`cargo build` leaves and the layout a round's test profile leaves. `alive` and `gone` are tested against the
test process itself and a forked child. The broker module, the OTLP sinks, `write_exe`, `ChildGuard` and the git
helpers have no tests here; they are exercised by the tests that use them.

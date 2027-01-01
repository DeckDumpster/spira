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
| `env(edits)` → `EnvGuard` | Sets or unsets environment variables under a process-wide lock; restores them on drop. |
| `env_read()` → `EnvReadGuard` | Holds the same lock for a test that only reads the environment. Re-entrant on one thread. |
| `env_edits()` | How many times this thread called `env`: evidence that code under test edited no environment. |
| `manifest_dir()` | The crate under test's directory, read from `CARGO_MANIFEST_DIR` at run time. |
| `bin_exe(name)`, `built_beside(...)` | The path of a built binary beside the running test executable, refused when undeclared, missing or stale. |
| `cargo_fixture::registry_package(root, cargo_home, name)` | A registry of one package, in place of crates.io for the cargo that uses `cargo_home`. The package has the feature `extra` and a build script whose output its library includes. |
| `cargo_fixture::unifier(shipped, workspace, dependencies)` | A `unify/` member of the fixture copied from the unifier at `shipped`, naming `dependencies` in place of its own. |
| `git(dir, args)` | Runs `git -C dir` with a fixed identity; panics on failure; returns trimmed stdout. |
| `settle_git_refs(repo)` | Backdates the recently written paths among `.git/refs`, `HEAD` and `packed-refs`, so `spira_config::git_refs::refs_digest` does not move again as the write settles. `.git` must be a directory. |
| `union_repo(tag)` | A fixture repository whose merge is clean only if merge attributes are read from the target branch's tree. |
| `index_touch_by(repo, file, read)` | Whether a git read took `index.lock` or rewrote the index while a file's cached stat data was stale. |
| `alive(pid)`, `gone(pid)`, `gone_in(pid, within)` | Whether a process has not died (a zombie has); and a wait for one, a child or not, to die: true once it has, false at the deadline (30 s for `gone`). |
| `Signal<S>` | State that wakes its waiters. `tell(change)` changes it; `wait(within, probe)` blocks until `probe` answers `Ok`, asking again only when told. |
| `Deadline::after(within)` | One deadline over a wait that wakes more than once: `left(missing)` is the time remaining, and panics naming `missing` once none is. |
| `await_file(path, within, probe)` | Blocks until `probe` of a marker file answers, asking when something in its directory is made, written or moved in. The directory must exist. |
| `flock_has_waiter(lock)` | Whether the kernel lists a `flock` request queued behind the holder of a lock file. |
| `otlp::Sink::start()` | A fixture OTLP/HTTP endpoint that keeps request bodies and offers `expect(needles, within)`. |
| `broker::Broker::up()` | A throwaway MQTT broker: the `mosquitto` on `PATH` running the shipped configuration on a Unix socket. |
| `broker::Process::start(dir, conf)`, `stop_clean()` | One `mosquitto` process running a configuration the test placed itself. `stop_clean` ends it with one SIGTERM and requires a clean exit, which is when a persisting broker writes its database; the configuration needs a `listener 0 <socket>` line. |
| `broker::Subscriber::to(socket, filters)`, `to_v5`, `recv()` | An independent subscriber over MQTT 3.1.1 or 5, returned once the broker has acknowledged every filter. `recv` returns the next message. |
| `broker::retain(socket, values)` | Publishes each `(topic, payload)` retained at QoS 1 and returns once every publish is acknowledged. |
| `broker::retained(socket, filter)` | Each retained `(topic, payload)` a subscriber arriving now would be handed for the filter. |
| `LOADED_HOST_MAX_READ_MS` | The read-time allowance (120 000 ms) for tests that open a real store and are not testing the read limit. |

A crate declares the foreign binaries its tests run in its manifest, under `[package.metadata.spira]` as
`test-bins = ["package", ...]`: each entry is the name of the workspace package that builds the program, never
the program's own name where the two differ. `bin_exe` reads that list.

Three [`spira-lint`](../spira-lint/README.md) rules hold test code to these helpers: `tmp-leak` refuses a bare
`temp_dir()` call outside this crate, `env-set-var-leak` refuses a direct edit of the environment, and
`chmod-exec-leak` refuses an executable fixture written and made executable by hand.

## State it owns

None that persists. While a test runs it owns its `TempDir` directories (`<temp>/<tag>-<pid>-<n>-<nanos>`), its
guarded child processes, and one process-wide environment lock.

## How it works

**Scratch space.** `TempDir::new` claims its directory with a non-recursive `mkdir` and tries another name when
the name is taken. Two test processes that share a temp directory but have separate pid namespaces therefore
never share a directory or delete each other's. `Drop` removes the tree, which also runs when a failing test
unwinds. The directory lives exactly as long as the `TempDir` value: a path copied out of it does not keep it
alive, and there is no way to disarm the removal.

**Child processes.** `ChildGuard` makes the child a process-group leader so that `kill` can signal the negative
pid and take any grandchild with it. `kill` first checks `try_wait`; a child that already exited is not
signalled, so a reused pid is never hit. `Drop` calls `kill` again as a backstop.

**Executables.** The kernel refuses to execute a file that any process has open for writing, and a forked child
inherits open descriptors until it execs. `write_exe` therefore has a child shell write the file (`/bin/sh -c
'/bin/cat > "$1"'`, both by absolute path so a test that changed `PATH` cannot break it), then sets the mode,
which opens nothing. It returns after the writer has exited, so the file is complete and can be executed at
once.

**Environment.** `env` takes a static mutex, records each key's old value, applies the edits and returns a
guard that restores them in reverse and releases the lock. `env_read` takes the same mutex unless the thread
already holds either kind of guard, tracked in thread-locals, so nested reads do not deadlock.

**Finding a binary.** `bin_exe(name)` resolves `<target>/<profile>/<name>` from `current_exe`, which lives in
`<target>/<profile>/deps/`. It deliberately ignores `CARGO_BIN_EXE_*`. Three checks run before the path is
returned:

1. Declared: the name is the package's own name, one of its `[[bin]]` or `src/bin` targets, or a program of a
   package listed in `test-bins`. Otherwise nothing guarantees the build made it.
2. Built: the file exists.
3. Fresh: cargo would not rebuild it. Cargo's fingerprints record which units a binary was built from and,
   by the time of each unit's `dep-*` file (its stamp; a build script run's `output`), when each read its
   sources. The binary is refused when a file one of those units read is newer than the unit's stamp, or when a
   library, proc macro or build script run among them is newer than the binary. A file dated after the binary
   but not after the stamp (a reused build folder whose sources were re-dated and whose stamps were dated after
   them) is no reason, and nor is a build that the binary was not built from.

   The candidate sources are `Cargo.toml` and `src/**` of the member that builds the binary and of every crate
   it reaches through non-dev `path` dependencies (including build and target-specific ones). A candidate only
   counts if cargo's dep-info or a build script's `rerun-if-changed` says it was read, so a test-only module or a manifest edit does not make the
   binary stale.

   Where the units cannot all be followed (a unit, its stamp or its dep-info is gone), the binary's own time
   stands in for the stamps: a newer candidate counts if `<bin>.d` beside the binary lists it or, without that
   file, the `deps/<crate>-<hash>.d` of the unit the binary is hard-linked to or of any linkable library build
   does. If a crate with a newer file has no dep-info at all, the binary cannot be judged and is refused. Where
   the binary is a copy rather than a hard link of its unit's output, this is always the judgement. The verdict
   is cached per binary per process.

`bin_exe` builds and runs nothing. It refuses a stale binary because `cargo test -p <crate>` does not rebuild
another crate's binary, and a stale one fails a test later with a misleading cause.

**Broker.** `Broker::up` renders the shipped `systemd/mosquitto.conf` template with its socket placeholder
pointing into a `TempDir`, starts `mosquitto` under a `ChildGuard` with `NOTIFY_SOCKET` set, and returns when
the broker has sent `READY=1` and then answered a CONNECT: ready comes before the main loop, and that gap on a
loaded host must not be spent from a client's deadline. `answered(socket)` is that wait. `restart` and
`restart_clean` wait the same way. `stop` kills it (a killed broker persists nothing), `restart` starts a new process on the same
socket, and `restart_clean` stops it with SIGTERM first, as systemd does, so what it persists comes back. `retained(filter)` subscribes, then publishes and subscribes to a marker topic; because the broker
serves one connection in order, everything retained under the filter arrives before the marker. A broker
whose queue for the client is full drops the marker like any other message, so `retained` asks for the marker
again whenever the stream goes quiet. `Subscriber` uses its own client so that a test of the harness's
publisher does not verify the publisher with itself; a retained message that the broker delivers before it
has acknowledged every filter is kept and handed out by the first `recv`.

**Git index.** `index_touch_by` moves a tracked file's modification time back an hour, so the index's cached
stat data for it is stale, and then runs the read under test. Whether `index.lock` was taken is read from
inotify events on `.git` after the read returns, so a lock created and removed during the read is still seen
and nothing has to poll. Whether the index was rewritten is a comparison of its inode and content before and
after.

**Waits.** No wait here sleeps and looks again: each blocks on a signal and has a deadline. `alive` is false
for a pid with no `/proc` entry and for a zombie, which has died and only awaits its parent. `gone` polls a
pidfd, which turns readable when the process exits and works for one that is not the test's child.
`Signal::wait` sleeps on a condition variable, `await_file` on inotify events, and `Sink::expect` on the
sink's own `Signal`. `Process::start` waits for either the readiness datagram or the broker's exit.
`stop_clean` first has a CONNECT answered, because the broker reports ready before its main loop sets the run
flag that a SIGTERM clears, and only then signals.

**OTLP sinks.** Both listen on a loopback port, read one HTTP request per connection by its `Content-Length`,
and answer `204`. Metric names and label values are plain text inside the protobuf body, so tests assert on
substrings.

## How it fails

Helpers panic rather than return errors, because a fixture that cannot be set up must fail the test that needs
it.

| Helper | Trigger | Message | Remedy |
|---|---|---|---|
| `bin_exe` | Building package not declared | "binary N is neither built by this crate nor declared: add "PKG", the package that builds it, to `test-bins` ..." naming the manifest | Add the package to `test-bins`. |
| `bin_exe` | File absent | "binary N is not built at PATH: build it with cargo before running this test" | Build it. |
| `bin_exe` | A source is newer than the stamp of the unit that read it | "binary N at PATH was built T and FILE changed (T2) after the unit that read it was compiled (T3): rebuild it with `cargo build -p PKG --bins`, or run the test through `testenv --tests <test> <branch>`" | Rebuild. |
| `bin_exe` | A library, proc macro or build script run it was built from is newer | "binary N at PATH was built T and FILE, which cargo built it from, was built after it (T2): rebuild ..." | Rebuild. |
| `bin_exe` | Units not followed, a compiled-in source is newer than the binary | "binary N at PATH was built T and FILE changed after it (T2): rebuild ..." | Rebuild. |
| `bin_exe` | Newer file, no dep-info for its crate | "... cargo left no dep-info for PKG ... cannot be judged: run `cargo clean --profile P -p PKG`, then `cargo build ...`" | Clean that package and rebuild. |
| `bin_exe` | No workspace member builds the name | "no member of ROOT builds it, so it cannot be declared or judged" | Fix the name. |
| `manifest_dir` | `CARGO_MANIFEST_DIR` unset | "... is not set: this test reads its crate's tree at run time — run it under cargo test or cargo nextest" | Run under cargo. |
| `broker::Process::start` | `mosquitto` missing or exits early | Spawn panic, or "mosquitto exited before it reported ready: STATUS" | Install `mosquitto`; read its stderr in the test output. A test that needs a broker never skips. |
| `broker::Broker::up`, `restart`, `restart_clean`, `answered` | No CONNECT answer within 30 s | "the broker never answered a CONNECT" | Read its stderr in the test output. |
| `broker::Process::stop_clean` | No CONNECT answer, `mosquitto` ignores SIGTERM for 30 s, or exits with a failure | "the broker never answered a CONNECT", "mosquitto ignored SIGTERM for ...", "mosquitto did not exit cleanly: STATUS" | Read its stderr in the test output. |
| `broker::*` | No acknowledgement or message within 30 s | "the broker never acknowledged the subscription", "no message arrived", "the end marker never arrived" | Investigate the broker. |
| `otlp::Sink::expect` | Needles not seen in time | "the sink never received [...]; got ..." | The code under test did not push. |
| `Signal::wait` | The probe never answers `Ok` | The probe's last `Err`, naming what never came, and the deadline | The code under test did not give the signal. |
| `await_file` | The marker never answers | "PATH never came (waited ...)" | The code under test did not write it. |
| `git` | Non-zero exit | "git ARGS: STDERR" | Fix the fixture. |

`gone(pid)` and `gone_in` do not panic on a process that stays alive: they return false at the deadline.

## How it is tested

Unit tests in `src/lib.rs`. They cover `TempDir` freshness and removal (including after a panic), `env_read`
nesting against a concurrent `env`, the declaration check, and the staleness judgement in detail using
fabricated workspaces with controlled modification times and hand-written dep-info and fingerprint files, in
both the layout cargo wrote before 1.100 and since. `alive`, `gone` and `gone_in` are tested against the
test process itself and forked children, and `Signal` and `await_file` against a thread that does or does not
give the signal. `settle_git_refs` is tested on a fresh repository with one commit. `tests/it/`
checks the staleness judgement against a workspace the real cargo built, and covers a broker that exits before it is ready. The rest of the broker module, the OTLP sinks, `write_exe`,
`ChildGuard` and the other git helpers have no tests here; they are exercised by the tests that use them.

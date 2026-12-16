# spira-provider-sdk

`spira-provider-sdk` is the Rust starting point for an executor registered with Spira: the one package a provider
builds against for the helpers the harness itself uses. The interface a provider implements is the "Executors"
section of [`dwarf/README.md`](../dwarf/README.md); this crate carries the code around it. Linux only. It builds
with Rust 1.82 or newer. Its only dependency is `libc`, so the package file and the public registry are all a
build needs: no clone of Spira, no file of its workspace, no other Spira crate.

## Interface

A library, no program and no configuration keys.

| Module | What a provider gets |
|---|---|
| `adapter` | The adapter program a release ships, for a `run` verb to start: its name (`PROGRAM`), finding it on the provider's own `PATH` (`resolve`), and the arguments that run a Claude Code session through it (`claude_args`). |
| `bounded` | Start a program with a deadline (`bounded`, `bounded_for`), capture or stream its output, and end its process group (or, with `kill_tree`, its whole tree). A bounded call answers `timeout`'s exit codes: 124 at the deadline, 128 plus the signal, 127 missing program, 126 not executable, 125 unreadable deadline. |
| `tally` | The count of programs started: `started()` for this process, `counting` and `Tally` by program name within a scope, `Counted` for a spawn path of the provider's own. |
| `toolkit` | The Work toolkit's directory name (`MODEL_BIN_DIR`) and its programs (`MODEL_BINS`). |
| `compile_clock` | The compile-mark convention: the marks directory's variable (`DIR_ENV`), writing a mark (`begin`), asking whether any marked compile still runs (`compiling`), and the file of compiled seconds (`COMPILED_SECS_FILE`). |
| `env_names` | The names of the variables a registered executor finds in the `env` of its request: `SPIRA_RELEASE`, `SPIRA_TOML`, `SPIRA_LC_SOCKET`, `SPIRA_WORK_BEAD_ID`, `BEAD_ID`, `WORK_COMPILE_MARKS` (present when the session has a deadline), `SPIRA_RUNE`, `SPIRA_DWARF`, `SPIRA_WORK`, `SPIRA_MAIL`; `ALL` lists them. A name the request does not carry is not published. |
| `paths` | The Linux host paths (`/proc`, `/etc`, `/usr/bin`, `SYSTEM_PATH`, and the rest of `system-paths`' host constants). |
| `ids` | The item-id prefix rule (`valid_id_prefix`) and the calling user's id (`current_uid`). |
| `test_id` | The test-id rule (`check_id`, `GRAMMAR`). |

## Versioning

The package has its own semantic version, independent of the runtime's. A change that stops an existing
provider from compiling, or changes a documented behaviour, takes an incompatible version. Any other change of
its source takes a compatible one. Starting at `0.1.0`, an incompatible change moves the minor number until
`1.0.0`.

## Pinning a release

Each Spira release carries this package, `spira-test-support` and `spira-test-id` as `.crate` files beside the
runtime tarball, and `release-record.json`, which names the release, its commit, the tarball and each package
with its version and SHA-256 (the release notes repeat them). A provider pins a release by its tag and those
checksums and builds from the downloaded files and third-party crates only:

1. Download the `.crate` files and `release-record.json` of the tag into one directory.
2. Write the provider's pins file, one `<name> <version> <sha256>` line per package, from the record.
3. Before building, compare each file's `sha256sum` with its pin, unpack it to `vendor/<name>`, and depend on it
   with `spira-provider-sdk = { version = "0.1", path = "vendor/spira-provider-sdk" }`.

A compatible later release changes the pins file and nothing else. `examples/linux-executor` is a complete
provider that does this: its `build.sh` is steps 2 and 3, and `spira/release-files.sh pins` writes its pins from a
record.

## State it owns

None. A compile mark is one file in the directory the launcher names; the tally is process memory.

## How it works

Spira's own programs use this code: `spira_config::bounded`, `ports::tally`, `spira_config::compile_clock`,
`system_paths` and `spira-test-id` re-export or call it, so there is one implementation of each helper and a
provider behaves as the runtime beside it does. One tally serves every spawn path, so a program started through
this crate is in the same process-wide total as one started through `ports`.

`src/test_id.rs` is the one source file of the test-id rule. `spira-test-id` reaches it through a symlink, so
cargo carries it into both packages, since neither package depends on the other.

## How it fails

A bounded call does not fail on a missing or unrunnable program or a bad deadline: it answers the exit code
above. A compile mark that cannot be written, or a process whose start time cannot be read, is an `io::Error`.

## How it is tested

Unit tests run in the workspace (`work test -p spira-provider-sdk`). The integration target packages the crate
with cargo, unpacks the package file in an empty directory outside the workspace, builds it there, and builds a
small program that depends only on that package and uses one item of every group. A second test asserts the
package's normal and build dependencies name no workspace crate, with `spira-config` as its positive control.
`dwarf`'s tests assert that every name in `env_names::ALL` is a key of the request dwarf writes for a registered
executor.

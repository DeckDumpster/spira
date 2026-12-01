# spira-config

`spira-config` is the typed configuration of the harness. Every program in the harness needs settings (where
the run directory is, which repositories it works on, which model a persona uses), and each of them must read
the same answer. This crate holds the one document format (`spira.toml`), the registry that declares every
key, the resolver that turns the document into values, and the writers that change it. Almost every other
crate links the library and reads keys through `process::cfg`; shell scripts call the `spira-config` program
for the same answers. The crate also carries a number of small shared rule modules (admission pools, bounded
subprocesses, build directories, rune rosters) that live here because every caller already depends on it.

## Interface

### Programs

| Program | Purpose |
|---|---|
| `spira-config` | Read, validate, resolve and edit the configuration; the verbs are listed below. |
| `spira-admit` | `status [--json]` prints the host-wide admission pools. Any other argument list is executed unchanged, so the program can stand in a compiler-wrapper position without touching a pool. |
| `spira-build-dir` | `lease --who <label> --pid <pid> [--root <tree>] --repo <name>` leases an owned build directory and prints it for use as `CARGO_TARGET_DIR`. |
| `tsd-prune` | `[--dry-run]` applies the retention bound to the time-series directory under the run directory (`SPIRA_TSD_KEEP_DAYS`, `SPIRA_TSD_KEEP_DAYS_BY_FAMILY`). |

### `spira-config` verbs

A `file` argument of `-` means standard input. Verbs that write refuse a path containing `tests/fixtures`.

| Verb | What it does |
|---|---|
| `init [--out F] [--answers F] [--<key> V]...` | Produces a first `spira.toml`. An existing file is validated and left alone. |
| `validate [file]` | Strict validation; prints `ok`, warnings go to stderr. |
| `get <path> [file]` | Prints one value by dotted path, for example `spira.run` or `repo.<name>.mode`. |
| `get --running <KEY>` | Asks the running scheduler, over `SPIRA_RUNTIME_SOCKET`, which value it holds. |
| `export --sh [file]` | Prints the `[spira]` section as shell assignments; secret-shaped keys are left out. |
| `locate` | Prints the configuration spec in force. |
| `resolve --sh\|--sh-all [--conf-d DIR] [file]` | Resolves every registered key and prints shell assignments. Needs `SPIRA_HOME` and `SPIRA_REPO`. |
| `env-bootstrap --sh`, `path-tail` | Print the extra directories appended to the launcher `PATH`. |
| `set [--release DIR] <path> <value> <file>` | Sets one key, preserving comments. `--release` types the value against that release's registry. |
| `unset [--release DIR] <path> <file>` | Removes one key. |
| `rename-persona <old> <new> <file>` | Renames a `[persona.<name>]` table and its references. |
| `schema` | Prints a JSON Schema of the document. |
| `rune names\|get\|roster\|task\|reactive\|partitions\|taking\|for-labels\|model` | Questions about personas (`[persona.*]`) and their runes. |
| `unit <base> [service\|timer]` | Prints the installed unit name systemd actually has loaded, or `?`. |
| `deps list [tier]\|tier\|purpose\|provided\|absent\|require <bin>...` | Reads `<home>/deps.toml`, the list of external programs. |
| `repo <sub>` | The repository registry; see the table below. |
| `retire <spira.key> --bead <id>` / `retire --task <name> --bead <id> [--tree <repo>]` | Applies the source changes that retiring a key or a scheduler task requires. |
| `link-model-bin <release>`, `model-bins` | Create, or list, the short directory of programs a dwarf's model may call. |
| `registry-index <home>` | Writes the registry index a release ships. |
| `local-pass record\|check` | Records or checks that a local test pass exists for a commit, under `<run>/local-pass/<kind>/<sha>`. |
| `convert`, `convert-legacy`, `migrate`, `writeback` | Turn older configuration files into `spira.toml`, and name the file a regenerating caller should write. |

`repo` subcommands:

| Group | Subcommands |
|---|---|
| Read one fact | `field`, `names`, `all`, `root`, `land`, `land-queued`, `gate`, `format`, `base`, `name-at`, `same`, `home-repo` |
| Refs | `landref`, `landrefs`, `ref-remote`, `ref-branch`, `qualify-base-ref` |
| Publishing | `publish`, `publish-forge`, `publishes-nowhere` |
| Change | `add`, `set`, `rm`, `import` |
| Verify | `check`, `containment-check` |

### Library entry points

| Entry point | Use |
|---|---|
| `process::cfg(key)`, `cfg_parse`, `config()`, `run_dir()`, `instance()` | The one way a program reads a key. Resolved once per process. |
| `process::check_config(keys)` | A program's `check-config` verb: proves every key it reads resolves, prints `ok <summary>`. |
| `load`, `load_strict`, `validate`, `validate_strict` | Parse and validate a document. |
| `set_paths_in_file`, `unset_paths_in_file`, `write_atomic`, `lock_config` | Edit a document safely. |
| `registry::Registry` | The set of declared keys. |
| `resolve::resolve`, `resolve_for_process`, `locate_home_for_process` | Full resolution, and finding the harness home. |
| `repos::Registry`, `landref`, `publish_mode` | Repository facts. |
| `release_env::{release_root_for_process, tool, child_path_env_for_process, launcher_path}` | The release in force, its programs, and the `PATH` a child gets. |
| `unit::unit_name`, `resolve_unit` | Unit naming. |
| `delta::{delta_text, fold_fragments}`, `check_delta` | The config delta a source tree carries. |

### Environment it reads

| Variable | Meaning |
|---|---|
| `SPIRA_TOML` | The configuration spec: one file, or `base:override` layers separated by `:`. |
| `SPIRA_HOME`, `SPIRA_RELEASE` | Where the harness's own files are. `SPIRA_HOME` wins; otherwise `<release>/spira`. |
| `SPIRA_REPO` | The checkout the caller is working in. |
| `SPIRA_RUNTIME_SOCKET` | The scheduler's control socket, used to report whether a change took effect. |

## State it owns

- `spira.toml`, at the path `SPIRA_TOML` names. Four kinds of table: `[spira]` (host-wide keys),
  `[repo.<name>]`, `[persona.<name>]` and `[publish.<name>]`. See `spira.toml.example` at the repository root.
- Beside the document: a lock file `.<name>.lock`, temporary files `.<name>.tmp.<pid>.<n>`, and backups
  `<name>.bak.<unix-seconds>.<pid>` written before each change.
- The repo map, at the path `spira.repo_map` names: a generated, pipe-delimited mirror of `[repo.*]` for
  shell readers. Its first line says it is generated.
- In a source tree (written by `retire` only): `spira/conf.d/`, `spira/conf.toml.d/`,
  `spira/config-delta.d/<bead>.toml` and `spira-config/src/retired_keys.rs`.
- In a release being built: `<release>/spira/conf.d.index` and `<release>/model-bin/`.
- Under the run directory: `local-pass/<kind>/<sha>` markers, admission slot leases and build-directory
  leases, each owned by the small module that writes it.

## How it works

### The registry

A key exists because a file declares it. Each file under `<home>/conf.d/` or `<home>/conf.toml.d/` is named
after one key (`SPIRA_RUN`, `COCKPIT_...`; upper case, digits and `_`) and holds a few lines:

| Line | Meaning |
|---|---|
| `TYPE=` | One of `string`, `u32`, `u64`, `bool`, `list`, `onoff`, `czar_stage`. |
| `GROUP=`, `DOC=` | Grouping and a description. |
| `SCHEMA=` | A value starting `REQUIRED:` marks the key required. |
| `MAX=` | A hard ceiling for numeric keys. |
| `DEFAULT<<'SPIRA_CONF_DEFAULT_EOF'` ... | A block holding at most one `: "${KEY:=EXPR}"` statement, the default expression. |

The field name in `[spira]` is the key name without `SPIRA_`, lower-cased (`SPIRA_RUN` is `spira.run`;
`COCKPIT_FOO` is `spira.cockpit_foo`). A key in both directories, or two files giving the same field, is
refused. Keys under `conf.toml.d` have no default expression at all.

A release ships `conf.d.index`, one file that holds every key file's text plus a stamp computed from the
sizes and times of the sources. `Registry::load` uses the index when present and refuses a stale one, so a
process opens one file instead of several hundred. `Registry::for_process` loads once per process and never
remembers a refusal.

### The document and its validation

`validate` parses the text and checks each table. In `[spira]`, every field must be a registered key of the
right type and within its ceiling. Three cases are warnings, not errors, so that a document written by a
different release still loads:

- A field in the retired list (`retired_keys.rs`) is dropped with "is retired ... remove it".
- A field no registry file declares is ignored with "not known to this release".
- An enum value this release does not know is set aside; the reader that needs it refuses later.

`validate_strict`, used by the CLI and by `load_strict`, adds three rules: `id_prefix` is set whenever
`[spira]` sets anything; the roster of personas covers the labels each partitioning persona needs; and every
rostered persona declares a model.

A `[repo.<name>]` table carries `path`, `mode` (how work lands: `push`, `pr`, `hold`, `queue.forge`,
`queue.local`; `queue` is another spelling of `queue.forge`: the type `LandMode` has a variant for each
spelling, they are one mode, and the reader `Registry::land` answers `queue` for both), `base`, `format`,
`lanes`, `forge` and `gate_mode` (`unit`, `suites` or `fences`). A `[persona.<name>]` table carries exactly these fields: `model`
(required), `tools`, `labels`, `reactive`, `uses`, `single_flight`, `lease` (`minutes`,
`heartbeat_seconds`), `system_prompt` (`append` or `replace`) and `escalation_model`. A `[publish.<name>]`
table names a remote, branch and mode; the remote `none` means the repository publishes nowhere.

Outside `[spira]`, a table has a fixed set of fields. `validate` reports a field it does not know as a
warning (`persona.<name>.<field> is not known to this release ... and ignored`), exits 0 and ignores the
value. A persona has no `lane` field, for example, so `lane = "..."` under `[persona.<name>]` has no effect;
lanes belong to a repository, as `repo.<name>.lanes`.

### Layers

When `SPIRA_TOML` names several files, they are merged left to right: tables merge key by key and a later
leaf value replaces an earlier one. Every layer must exist. A successful load is cached on the bytes of the
layers; a refusal is never cached.

`SPIRA_TOML` is the only place the document is looked for: there is no search of the home directory, the
system configuration directory or the checkout. `locate::locate` returns `Found` or `NotFound`, and
`discover` is the same answer as an `Option`. A path the caller passes explicitly is returned without an
existence check, so that the later read error names exactly the path that was asked for. The `locate` verb
prints the spec and exits 0, or prints the reason on standard error and exits 1. `validate`, `get` and `export`
given no file argument read the document `SPIRA_TOML` names, never a file in the current directory and never
standard input unless `-` is given.

### Resolution and precedence

Resolution turns the document into the full set of `SPIRA_*` values. There is no precedence chain. The value
of a key is what `spira.toml` declares, and nothing else:

- **The environment never overrides the file.** The function that fetches a key's value, `seed` in
  `src/resolve.rs`, takes the environment as a parameter and ignores it; it returns the document's entry or
  nothing. Setting `SPIRA_RUN=/elsewhere` in a shell changes nothing.
- **A key the file does not declare is refused**, with
  `<KEY> is not declared: spira.toml has no spira.<k> — every key is required; refusing`
  (`resolve_colon` and `resolve_eq` in `src/resolve.rs`).
- **Registered defaults are applied in one place only**: `resolve_with_defaults`, which sets a thread-local
  flag for the duration of the call. Its single caller is `init` (`src/init.rs`), which uses it to write
  every key into a fresh document. No reading path sets the flag.

The environment does supply a small fixed set of things that are not configuration keys:

| Variable | What it supplies |
|---|---|
| `SPIRA_TOML` | Which document to read. |
| `SPIRA_HOME`, `SPIRA_RELEASE` | Where the registry and the harness's files are. |
| `SPIRA_REPO` | The checkout in use; available to default expressions as `$SPIRA_REPO`. |
| `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` | Available to default expressions. |

Four keys are computed at read time even when the file is silent, which is why `process::cfg` never answers
them from the file alone:

| Key | Rule |
|---|---|
| `SPIRA_AGENT` | The declared value; else the environment variable `SPIRA_CLAUDE` with a deprecation warning; else `claude`. This is the one place an environment variable supplies a key's value. |
| `SPIRA_RUNES_DIR` | The declared value if non-empty; else `<home>/runes`. |
| `SPIRA_RELEASE_REPO` | The declared value; an empty one falls back to the `release-repo` line of a `MANIFEST` at the root of `SPIRA_REPO`, when there is one. |
| `SPIRA_WAKE` | The declared value; else a command built from the checkout's operator-session script when that file is executable; else empty. |

Two more cases yield a value without a declaration: a key under `conf.toml.d` resolves to empty when
undeclared, and the two gate exit-code constants (`SPIRA_GATE_NOVERDICT` = 75, `SPIRA_GATE_BASEFAIL` = 76)
are fixed in code. One retired environment switch is still inspected: `SPIRA_LIFECYCLE_ENFORCE` set to "on"
is a warning and set to "off" is a refusal.

`resolve` runs in three passes. About thirty keys with interdependencies are resolved by hand-written steps
in a fixed order (home repository, instance, database, run directory, workspaces, the lifecycle store's
socket and credentials, releases directory, agent program, repo map, runes directory). The remaining
registered keys follow in dependency order. Keys with no default expression are taken as declared or empty.
Last, a containment check runs: an instance other than `prod` must keep its paths inside its workspaces
directory and may name no checkout with a real network remote.

`process::cfg(key)` is the entry every program uses. It has a fast path: when the merged layers declare
`instance = "prod"` and declare the key with a plain value, and the registry declares the key, the declared
value is returned without resolving anything else. Every other case (another instance, an undeclared key,
one of the computed keys above) runs the full resolve once per process and keeps the result. An
unregistered key is refused by name. A successful resolve is kept for the life of the process; a refusal is
not, so a later call retries.

### Writing

All writers follow one sequence, under the lock file: write a temporary file beside the target, validate it,
stage the repo-map mirror if `[repo.*]` changed, back up the old file, rename the new one into place, write
the mirror (restoring the old document if that fails), release the lock, and tell the running scheduler which
keys changed. `set` and `unset` use an edit that leaves comments and untouched keys byte-for-byte alone.
`set` reports whether the scheduler took the new value and exits non-zero if it kept the old one.

### The repository registry and the repo map

`repos::Registry` answers questions about repositories from `[repo.*]`: the checkout root, the landing mode,
the base ref, the formatter, the name that owns a path. `landref` gives the ref work lands on (for example
`local/main` for `queue.local`).

The repo map is the same data as a text file with one row per repository:
`name | path | land | base | format | | lanes`. It is regenerated on every change to `[repo.*]`. The writer
refuses when the existing map holds rows the document does not (hand-written rows), rows with a gate column,
or values that cannot be represented; `repo import` moves hand-written rows into the document.

`repo add` registers a repository in one idempotent step and scaffolds its `.spira/` directory. `repo check`
walks the pieces a working registration needs (path, landing ref, gate source, publish target) and stops at
the first missing one.

### Inputs to unit rendering and child environments

The installer renders systemd unit templates from values this crate supplies. `unit::unit_name` gives the
installed name `spira-<base>-<instance>.<kind>`. `release_env::launcher_path` gives the `PATH` every unit and
child gets: `<release>/bin`, `<release>/spira`, the pinned tool environment's `bin`, the system directories,
then an optional tail. A tail entry inside a releases directory or inside a git checkout is refused, because
it would let unreleased code run. `release_env::tool(name)` finds one of the harness's own programs in the
release, never by `PATH` search.

`model-bin/` is a directory of relative symlinks to the few programs a dwarf's model is allowed to call
(`work`, `testenv`, `repo-contract`, `test-registry`).

### The config delta and key retirement

A source tree states how its keys differ from the previous release in `spira/config-delta.toml` (the base
file) plus one fragment per bead under `spira/config-delta.d/`, so two branches never edit the same line. A
delta lists added keys in document shape (`[spira]`, `[repo.*]` tables), the lists `removed` and
`removed_tasks`, and a `renamed` table. Release activation applies it to the operator's document.

`delta_text` returns the union, merging the base first and then the fragments in name order:

| Case | Result |
|---|---|
| A key only one file sets | Taken. |
| A fragment sets a scalar the base also sets | The fragment's value replaces the base's, and the fragment now owns the key. |
| Two fragments set one key to different values | Error naming both files. |
| A table against a non-table, or any disagreement under `renamed` | Error. |
| `removed`, `removed_tasks` | Unioned. |
| A fragment sets a key the base lists in `removed` | The key is revived: dropped from `removed`, unless a fragment also removes it. |
| A key ends up both set and in `removed` | The set value is dropped. |

`fold_fragments` (behind `release fold-delta`) writes the same union into the base file, keeping its
comments and layout, and deletes the fragments.

`retire <spira.key> --bead <id>` makes the three source changes a retirement needs: it appends the key to
`RETIRED_SPIRA_KEYS`, deletes the registry file, and adds the key to `removed` in the bead's fragment. It
prints `changed:` lines for what it did and `left to you:` lines for what remains (deleting the reading
code). `retire --task` drops a task from the default of `SPIRA_TASK_MODES` and lists it under
`removed_tasks`.

### The build cache

`build` is the one module that says how a harness build compiles. The gate, `testenv`, `release` and `dwarf`
ask it for the compiler wrapper and the cargo switches; none of them spells either itself.

| Entry point | What it returns |
|---|---|
| `wrapper(path, setting)` | `Wrapper::Sccache(<absolute path>)`, `Wrapper::Off`, or a refusal. `path` is the `PATH` the build will run under and `setting` is `SPIRA_BUILD_CACHE`. |
| `Wrapper::env(store)` | The environment for a cargo call: `RUSTC_WRAPPER` and `SCCACHE_IGNORE_SERVER_IO_ERROR=1`, plus `SCCACHE_WEBDAV_ENDPOINT` and `SCCACHE_WEBDAV_KEY_PREFIX` when a shared store is configured. |
| `one_shot(profile)` | `--config profile.<profile>.incremental=false`, for a build that is not repeated in place. |
| `session_env()` | `CARGO_BUILD_JOBS` and `RUST_TEST_THREADS` for a building dwarf's session, from the sizes in `admission`. |
| `cargo_home_env(get)` | `CARGO_HOME` from `SPIRA_CARGO_HOME`, or nothing when the key is empty. |
| `host_drift(text)` | The keys of a host cargo config that the harness states itself on every cargo call: `build.jobs`, `env.RUST_TEST_THREADS`, and a `build.rustc-wrapper` that names `spira-admit`. |
| `Store::from_values`, `Store::from_env` | The shared store named by `SPIRA_SCCACHE_DAV_ADDR`, or none. |

`SPIRA_BUILD_CACHE` unset, empty or `sccache` means the wrapper is required: `sccache` is looked up on the
build's own `PATH` and used by absolute path, and its absence is a refusal that names the opt-out. `off` is the
explicit opt-out; it sets `RUSTC_WRAPPER` to the empty string, which also overrides a wrapper named in a host
cargo config. Any other value is refused by name.

Three rules follow from how `sccache` builds a cache key for Rust. It hashes every `CARGO_*` environment
variable and the literal compiler arguments, so:

- The module never sets a `CARGO_*` variable to change how a build compiles. Incremental compilation is turned
  off with a `--config` switch, not `CARGO_INCREMENTAL`, so that a dependency built by a one-shot build and the
  same dependency built interactively share one cache entry. For the same reason a cached build is given its
  target directory with `--target-dir` or a link, not the `CARGO_TARGET_DIR` variable.
- Dependency crates are shared across trees and across machines only when the path under `CARGO_HOME` and the
  compiler version are identical on both sides, which is why every site that starts cargo appends
  `cargo_home_env`.
- A workspace crate is compiled once per tree, because its key includes the tree's absolute path, and a
  binary's link step is never cached at all. The module carries no path-remapping switch: remapping would be
  hashed literally and would lose the dependency hits.

`SCCACHE_IGNORE_SERVER_IO_ERROR=1` makes a compile whose cache server vanished run the compiler locally instead
of failing the build.

When a shared store is configured, `Wrapper::env` also makes sure the host's one `sccache` server is on it,
because a server fixes its backend when it starts and ignores the environment of later calls. The server runs
as the transient user unit `spira-sccache-server`, started with `systemd-run`, restarted always, with no idle
timeout and with its temporary directory at `<run>/sccache-server/tmp`, so that no session's removed temporary
directory can break a compile. If the unit is not active after the start, a server started by some other
command holds the port: it is stopped and the unit started again, with one line on standard error. A running
server that reports a backend other than the store is stopped so that the next start is on the store. Neither
case refuses the build, and a host that names no store builds through whatever backend its own `sccache`
configuration names.

### Shared rule modules

These are not configuration, but live here: `admission` (host-wide pools and slot leases), `bounded` (run a
subprocess under a deadline), `build_dir` (owned build directories), `runes` and `rune_file` (the roster and
rune files), `scheduler_link` (the control socket client), `deps` (the external program list),
`containment`, `eval` (the evaluator for default expressions), and a set of small record formats shared by
the round and landing crates.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| `SPIRA_TOML` unset | `SPIRA_TOML is not set — it names the one spira.toml` | Export it. |
| A layer is not a file | `SPIRA_TOML names <path>, which is not a file` | Create the file or fix the spec. |
| Key not in the document | `<KEY> is not declared ... every key is required; refusing` | `spira-config set spira.<k> <value> <file>`. |
| Key not in the registry | `is not a registered config key ... refusing` | Fix the caller, or add the registry file. |
| Wrong type or over ceiling | The TOML path and the expected type, or `exceeds hard ceiling` | Correct the value. |
| Registry directory missing | `no config registry at <dir>` | Point `SPIRA_HOME` or `SPIRA_RELEASE` at a harness. |
| Stale `conf.d.index` | `is stale ... a release must be rebuilt` | Rebuild the release. |
| Neither home variable set | `neither SPIRA_HOME nor SPIRA_RELEASE is set` | Set one. |
| Non-`prod` instance escapes its workspace | A containment refusal naming the path | Move the path inside the workspaces directory. |
| Repo map cannot be regenerated | `refusing to write: the repo-map ... cannot be regenerated` | `spira-config repo import`. |
| Document holds values this release does not know | The writer refuses to serialise it | Write with the release that knows them, or remove them. |
| `retire` on a retired or unknown key | `already retired` / `no registry file declares`, then `nothing changed` | None needed. |
| Scheduler kept the old value after `set` | A line naming the key; exit non-zero | Restart the scheduler or correct the value. |

## How it is tested

Unit tests sit beside the code (`src/tests.rs` and `tests.rs` under most modules). They build documents in
temporary directories, use the complete fixture `spira/testlib/complete.toml`, and serialise environment
changes with the test kit's lock.

Twenty-one integration tests under `tests/` run the built programs and need the `integration` feature. They
cover the CLI for admission, build directories, locking, conversion, a fresh clone, repository registration,
retirement, registry pinning and index generation, `set` against a release and against a scheduler, and
several shell tools that call the program.

Not covered here: the scheduler's side of `get --running` (a stub socket stands in), and systemd itself in
`unit` (a stub `systemctl`).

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
| `spira-admit` | `status [--json]` prints the host-wide admission pools. |
| `spira-build-dir` | `lease --who <label> --pid <pid> [--root <tree>] --repo <name>` leases an owned build directory and prints it for use as `CARGO_TARGET_DIR`. |

### `spira-config` verbs

A `file` argument of `-` means standard input. Verbs that write refuse a path containing `tests/fixtures`.

| Verb | What it does |
|---|---|
| `init [--out F] [--answers F] [--<key> V]...` | Produces a first `spira.toml`. An existing file is validated and left alone. |
| `validate [file]` | Strict validation; prints `ok`, warnings go to stderr. |
| `get <path> [file]` | Prints one value by dotted path, for example `spira.run` or `repo.<name>.mode`. |
| `get --running <KEY>` | Asks the running scheduler, over `SPIRA_RUNTIME_SOCKET`, which value it holds. |
| `export --sh [file]` | Prints the `[spira]` section as shell assignments; secret-shaped keys are left out. |
| `resolve --sh\|--sh-all [--conf-d DIR] [file]` | Resolves every registered key and prints shell assignments. Needs `SPIRA_HOME` and `SPIRA_REPO`. |
| `env-bootstrap --sh` | Print the extra directories appended to the launcher `PATH`. |
| `set [--release DIR] [--by CLASS] <path> <value> <file>` | Sets one key, preserving comments, and records `CLASS` (`operator`, the default; `install`; `program`) as its writer. `--release` types the value against that release's registry. |
| `unset [--release DIR] [--by CLASS] <path> <file>` | Removes one key and its writer record. |
| `writer <path>\|--all [file]` | Who last wrote a key: `operator`, `install`, `program`, or `none`. The record is `<layer>.writers`, beside each layer. |
| `unmarked` | One line per key with no writer record whose value differs from the active release's literal shipped default: `<key> live=<json> shipped=<json>`. A layer or record that cannot be read is an error. |
| `mark <path> mine\|stale` | The operator's verb, run by them or by the Concierge on their instruction. `mine` records the key `operator` and leaves its value; `stale` sets the shipped value and records `program`. Refuses a key with no literal shipped default, no live value, or a record already. |
| `schema` | Prints a JSON Schema of the document. |
| `rune names\|get\|roster\|task\|reactive\|partitions\|taking\|for-labels\|model` | Questions about personas (`[persona.*]`) and their runes. |
| `unit <base> [service\|timer]` | Prints the installed unit name systemd actually has loaded, or `?`. |
| `require <bin>...` | Exit 1 naming each program not on `PATH`. |
| `repo <sub>` | The repository registry; see the table below. |
| `retire <spira.key> --bead <id> [--tree <repo>]` | Applies the source changes that retiring a key requires. |
| `link-model-bin <release>` | Create the short directory of programs a dwarf's model may call. |
| `registry-index <home>` | Writes the registry index a release ships. |
| `local-pass record\|check` | Records or checks that a local test pass exists for a commit, under `<run>/local-pass/<kind>/<sha>`. |

`repo` subcommands:

| Group | Subcommands |
|---|---|
| Read one fact | `field`, `names`, `all`, `root`, `land`, `land-queued`, `gate`, `format`, `base`, `name-at`, `same`, `home-repo` |
| Refs | `landref`, `landrefs`, `ref-remote`, `ref-branch`, `qualify-base-ref` |
| Publishing | `publish`, `publish-forge`, `publishes-nowhere` |
| Change | `add`, `set`, `rm`, `import` |
| Check policy | `policy set\|show\|list\|rm\|digest` |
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

### The check policy of a repository

`spira-config repo policy set <name>` reads a check policy on stdin and replaces the repository's whole policy
in one write; `show <name>` prints the policy, its identity and each fixture's registered digest; `list`
prints every repository that has one; `rm <name>` removes it and keeps the registration; `digest <path>`
prints the digest to register for a file or a directory. `repo rm` removes the policy with the registration.

```
isolation = "offline"         # optional, policy-wide; see below
[[check]]
name = "lint"                 # a plain word
argv = ["cargo", "clippy"]    # not empty
image = "rust:1"
env = { K = "v" }             # optional; so are timeout (seconds) and needs
fixtures = ["corpus"]         # the fixtures this check reads, by name

[[fixture]]
name = "corpus"
path = "/srv/fixtures/corpus" # a file or a directory on the host
sha256 = "<64 hex digits>"    # what `repo policy digest <path>` prints
```

The policy lives in `[repo.<name>.check_policy]`, outside every checkout. It is refused, naming the
repository and the field, when it is written and when it is read, if it has an unknown field, a duplicate or
undeclared name, an empty check list or `argv`, a malformed digest, or a check that has both `needs` and
`fixtures`. It is refused on a repository whose verdict is not what lands a change (`pr`, `queue.forge`)
and on the home repository; changing a repository's mode to a refused one while it has a policy
is refused too, and the refusal names `repo policy rm`. A policy that cannot be read is an error for every
reader; none falls back to the tree's declaration. A directory's digest covers every relative path and every
file's content; a symlink is refused.

`isolation = "offline"` runs every gate and round check in an isolated container: a runtime verified rootless, an image
already on it under its digest and never pulled, no network, no capabilities, no new privileges, and no mounts
but a private checkout of the commit under test and private copies of the check's fixtures, read-only. The image
must hold `sh`: before each check, a container confined as the check is proves it can use both, and a check
whose access is not proven does not start. It is refused, naming the
field, with an image that is not `<ref>@sha256:<64 lowercase hex>` and with a check that sets `needs`. Both
identities cover it; a policy without it keeps the identities it had. For what a round does under it, see
`round-vm`'s README.

A `queue.local` repository's policy has two independent lists: `[[check]]`, the fast gate checks each
candidate passes, and `[[round_check]]`, the full round checks of the combined round, of the same shape and
drawing on the same fixtures. A check may be in either list or both; a name in both is one check and must
be declared alike. `repo policy set` refuses a `queue.local` policy with either list empty, and round checks
on any other mode, naming the field. The **round identity** (`show` prints it as `round identity`) is a digest
over the round checks and the registered digests of the fixtures they name, so changing only the gate checks
leaves round evidence valid, and the reverse. A round of such a repository is certified by running every
round check, and lands only on a recorded pass of them for its tree under the identity in force
(see `queue`'s README).

`text_lands_by_lint = false`, a top-level field, makes a `queue.local` repository land nothing by lint: a
text-only tip is gated at `queue submit` and rides a round, and a lint-only certificate is no evidence to
`queue land-local` or to direct publication. Absent, it is `true`: a text-only tip lands by its lint. No other
mode reads it, and it is part of neither identity.

A check whose `argv` runs a script from the candidate's tree leaves that script in the candidate's hands:
the policy fixes what runs, not what a script of the tree does.

### The gate-owned paths of a repository

`spira-config repo own set <name> <path>...` replaces the repository's list of gate-owned paths in one write;
`show <name>` prints it; `rm <name>` clears it and keeps the registration. A path is repo-relative, has no
`..` and no whitespace, and is listed once; a trailing `/` makes it a directory prefix, as in an `own` line of
`gate.steps`. A change to an owned path enters a round only after its own gate has passed it at that tip; the
landing pass queues that gate, so a deployment needs no producer of its own.

The list lives in `[repo.<name>] gate_owned`. A bad path is refused naming the repository and the path. The
list is refused on any mode other than `queue.local`, and changing the mode of a repository that has one is
refused; the refusal names `repo own rm`. `repo check` fails for a repository that has the list and whose gate
runs no check of its own (no `gate.steps`, no `ci_entry` with a tier, no column), and says how to give it one.
The list works with or without a check policy.

## How it works

### The registry

A key exists because a file declares it. Each file under `<home>/conf.d/` or `<home>/conf.toml.d/` is named
after one key (`SPIRA_RUN`, `COCKPIT_...`; upper case, digits and `_`) and holds a few lines:

| Line | Meaning |
|---|---|
| `TYPE=` | One of `string`, `u32`, `u64`, `bool`, `list`, `onoff`. |
| `GROUP=`, `DOC=` | Grouping and a description. |
| `SCHEMA=` | A value starting `REQUIRED:` marks the key required. |
| `MAX=` | A hard ceiling for numeric keys. |
| `DEFAULT<<'SPIRA_CONF_DEFAULT_EOF'` ... | A block holding at most one `: "${KEY:=EXPR}"` statement, the default expression. |
| `DEFAULT_MACOS<<'SPIRA_CONF_DEFAULT_EOF'` ... | The same, taken on a Mac in place of `DEFAULT`; only for a default that names something a Mac lacks. |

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

Two strict rules: `id_prefix` is set whenever `[spira]` sets anything; and the roster of personas covers the
labels each partitioning persona needs. `validate_strict`
applies them to a document on standard input; `load_strict` and the `validate` verb on a file, or on the
config `SPIRA_TOML` names, apply them to the layers merged (`require_file_strict`).

The library calls accept a partial document. The `validate` verb does not: it refuses, one line per key, every
key that resolution would refuse as not declared (`resolve::undeclared_refusals`).

A `[repo.<name>]` table carries `path`, `mode` (how work lands: `push`, `pr`, `hold`, `queue.forge`,
`queue.local`; the reader `Registry::land` answers `queue` for `queue.forge`), `base`, `format`,
`lanes`, `forge`, `gate_mode` (`unit`, `suites` or `fences`) and `round_executor` (the absolute path of the adapter program that runs the repository's rounds on another host; see [`round-vm`](../round-vm/README.md)). A `[persona.<name>]` table carries exactly these fields: `model`
(required), `tools`, `labels`, `reactive`, `uses`, `single_flight`, `lease` (`minutes`,
`heartbeat_seconds`), `system_prompt` (`append` or `replace`), `escalation_model`, `agent` (the program its sessions run; unset, `SPIRA_AGENT`) and `launch_policy` (profile name to weight, over `[launch_profile.<name>]` tables of `executor`, `agent` and `model`). A `[publish.<name>]`
table names a remote, branch and mode; the remote `none` means the repository publishes nowhere.

A role with no `persona.<name>.model` of its own runs the release's model, and so do
`gate_judge_model`, `reflect_model` and `test_review_model` when unset. The release states two, in
`spira/conf.toml.d/models.toml`: `builder` for the builder and `others` for everything else. Where neither
file gives one, the reader refuses, naming the key.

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
| `SPIRA_AGENT` | The declared value; else `claude`. |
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
delta lists added keys in document shape (`[spira]`, `[repo.*]` tables), the list `removed`, and a `renamed` table. Release activation applies it to the operator's document.

`delta_text` returns the union, merging the base first and then the fragments in name order:

| Case | Result |
|---|---|
| A key only one file sets | Taken. |
| A fragment sets a scalar the base also sets | The fragment's value replaces the base's, and the fragment now owns the key. |
| Two fragments set one key to different values | Error naming both files. |
| A table against a non-table, or any disagreement under `renamed` | Error. |
| `removed` | Unioned. |
| `removed_tasks` | Discarded: nothing reads it, so it never conflicts and a fold drops it. |
| A fragment sets a key the base lists in `removed` | The key is revived: dropped from `removed`, unless a fragment also removes it. |
| A key ends up both set and in `removed` | The set value is dropped. |

`fold_fragments` (run by the round's release cut) writes the same union into the base file, keeping its
comments and layout, and deletes the fragments.

`retire <spira.key> --bead <id>` makes the three source changes a retirement needs: it appends the key to
`RETIRED_SPIRA_KEYS`, deletes the registry file, and adds the key to `removed` in the bead's fragment. It
prints `changed:` lines for what it did and `left to you:` lines for what remains (deleting the reading
code).

### The build cache

`build` is the one module that says how a harness build compiles. The gate, `testenv`, `release` and `dwarf`
ask it for the compiler wrapper and the cargo switches; none of them spells either itself.

| Entry point | What it returns |
|---|---|
| `wrapper(path, setting)` | `Wrapper::Sccache(<absolute path>)`, `Wrapper::Off`, or a refusal. `path` is the `PATH` the build will run under and `setting` is `SPIRA_BUILD_CACHE`. |
| `base_dirs(checkout, build)` | `SCCACHE_BASEDIRS` naming both folders, so the same code elsewhere is a hit, and the variables a crate reads with `env!` that stay part of its key. Every build adds it; `base_dirs_words!` is the same for a shell script. |
| `Wrapper::env(store)` | The environment for a cargo call: `RUSTC_WRAPPER`, `RUSTC=rustc` and `SCCACHE_IGNORE_SERVER_IO_ERROR=1`, plus `SCCACHE_WEBDAV_ENDPOINT`, `SCCACHE_WEBDAV_KEY_PREFIX` and, on Linux, `NO_SERVER` when a shared store is configured. `Wrapper::vars(store)` is the same and starts nothing. |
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
- Dependency crates are shared across machines only when the compiler version is identical on both sides and
  the path under `CARGO_HOME` is, which is why every site that starts cargo appends `cargo_home_env`.
- A library is shared across folders because every build names its checkout and build directory as base
  folders. A crate that reads `CARGO_MANIFEST_DIR`, `CARGO_MANIFEST_PATH` or `SPIRA_HOME` with `env!` is
  keyed by the folder itself, and so is one whose generated source spells a path out. A procedural macro is
  linked, so it is built per folder: a workspace one used only by tests is a dev-dependency, or every crate
  above it misses. A binary's link step is never cached.

The lint pass is cached for `cargo clippy` through `RUSTC=rustc`. `cargo clippy --fix`, the form the
repository's own check runs, is not: cargo puts its fix proxy in front of the compiler and `sccache` calls
every such invocation non-cacheable, with or without that setting.

`SCCACHE_IGNORE_SERVER_IO_ERROR=1` makes a compile whose cache server vanished run the compiler locally instead
of failing the build.

When a shared store is configured, `Wrapper::env` starts the host's one `sccache` server on it. The server runs
as the transient user unit `spira-sccache-server`, started with `systemd-run`, restarted always, with no idle
timeout and with its temporary directory at `<run>/sccache-server/tmp`, so that no session's removed temporary
directory can break a compile. To restart the server, restart the unit
(`systemctl --user restart spira-sccache-server`), never `sccache --stop-server`.

Nothing else starts a server on that port. An `sccache` client starts one of its own when none answers and has
no switch against it, so on Linux a build with a shared store also carries `NO_SERVER`,
`SCCACHE_MULTILEVEL_CHAIN` naming a level that does not exist. A server spawned with it fails before it takes
the port, and `SCCACHE_IGNORE_SERVER_IO_ERROR` compiles locally. A script that starts a private server from
such a build unsets the variable, as a round's does.

A stray server can still come from a shell outside the harness. Before it starts, the unit asks whatever server
holds its port to stop (`ExecStartPre`), which lets the compiles running through it finish; another program on
the port is left alone. A unit started without that line cannot clear its port, so build setup asks for it
when the unit is waiting to restart. If the unit is not active after the start, setup says so in one line on
standard error and the build compiles uncached. A unit that keeps restarting raises `spira-unit-failed`.

A host that names no store builds through whatever backend its own `sccache` configuration names.

### Shared rule modules

These are not configuration, but live here: `admission` (host-wide pools and slot leases), `bounded` (run a
subprocess under a deadline), `build_dir` (owned build directories), `runes` and `rune_file` (the roster and
rune files), `scheduler_link` (the control socket client), `deps` (finding a program on a `PATH`),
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

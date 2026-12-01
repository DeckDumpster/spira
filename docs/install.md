# Installation and first run on a fresh box

## Prerequisites

Spira runs as systemd **user units** on Linux, so you need a systemd user manager (the
installer enables lingering for the installing user) and a login user. The authoritative tool
list is `spira/deps.toml`, which `doctor` reads:

| Tier | Tools | Notes |
|---|---|---|
| runtime (the loop cannot run) | `dolt`, `git`, `python3`, `flock`, `tar`, `gunzip`, `duckdb` | `dolt`, `duckdb`, `gh`, `jq`, `zstd`, `sccache`, `awscli2`, `inotify-tools`, `aerc`, `go`, `nodejs`, `openssl`, `terraform` and `tailscale` are pinned in `flake.nix` as the `spira-env` package; the installer builds it with `nix build` when `nix` is present. |
| optional (one feature off) | `claude` (the agent CLI; `SPIRA_AGENT` names the binary), `tmux` (cockpit), `gh` + `openssl` (`pr`-mode repositories), `jq`, `zstd`, `aws` (EC2 spill), `node`, `cargo` | With no `claude` the loop is armed and calls nothing; `ready.sh` warns. |
| operator | `sccache` (WebDAV backend), `inotifywait`, `aerc`, `hunk`, `go` | The installer fetches `duckdb`, `sccache`, `inotifywait` into `~/.local/bin` and copies a vendored `aerc` from the release when they are missing. |
| development | `rustup` (toolchain pinned by `rust-toolchain.toml`), `nix`, `podman`, `bd`, `bd-embedded`, `terraform` | `podman` runs the test containers; `bd` serves test fixtures only (pinned in `flake.nix` as `spira-dev-env`; a running box needs none), and `bd-embedded` is its embedded-Dolt build. |

## Build and install

A release is an immutable directory under `<releases>/` with a `current` symlink; units execute
out of `current`, so a clone is never the running copy.

```sh
make dist      # cargo build --release --workspace, then spira/build-tarball.sh build --workspace .
               # -> ./spira-<UTC timestamp>.tar.gz
```

Write an answers file (`key = value`, `#` comments). These are required; any other key
registered under `[spira]` may also be given and is validated like the rest:

```
instance  = prod                        # name of this installation
id_prefix = sp                          # prefix of your bead ids, no hyphen
home_repo = <repo>                      # the repository this harness works on
db        = <home>/.local/share/spira/db
run       = <home>/.local/run/spira
releases  = <home>/.local/share/spira/releases
dolt_data = <home>/.local/share/spira/dolt
# optional: the home repository's registry row
home_repo_path = <path to checkout>
home_repo_land = push                   # push | pr | queue.local   (default push)
home_repo_base = origin/main
```

```sh
target/release/release install-tarball spira-<ts>.tar.gz --answers answers.txt
export SPIRA_TOML=<path the command printed>   # required: install and doctor have no default path
export SPIRA_RELEASE=<releases>/current        # required: the release install runs from
<releases>/current/bin/spira-install --dry-run # what it would do
<releases>/current/bin/spira-install           # then for real
```

`release install-tarball` unpacks beside existing releases, swaps `current` atomically and, if
no `spira.toml` exists, writes one from the answers (every unanswered key gets its registered
default; an existing file is validated and never overwritten). With no answers file and a
terminal it prompts; with neither it refuses and names the missing inputs.

`spira-install [<instance>] [--dry-run] [--ephemeral] [--laptop] [--skip-build]
[--no-session-hook] [--system-user] [--proc-starts] [--populate-lifecycle]` runs, in order: dependencies,
`doctor` preflight, conflict checks, config, same-user lifecycle credential, build, database,
units, lifecycle store, desired state, hooks, cockpit, verify (ending with `ready.sh`).
`--system-user`, `--proc-starts` and `--populate-lifecycle` are standalone single-phase modes. `--proc-starts` (root) installs and starts `spira-proc-starts.service`, which counts every process start in the kernel and runs as the owner of the harness home holding only CAP_BPF and CAP_PERFMON, dropped once its programs are attached; run it once per host:

```sh
sudo <releases>/current/bin/spira-install --proc-starts
```

It needs no environment: it takes the release from the path it is run by and reads the config path from the operator's installed `spira-runtime` unit, so run the normal install first. Exit codes: 0
ready, 1 preflight refused, 2 a phase failed, 3 installed but not ready, 5 a conflict (another
copy's units, a live dwarf, the gate lock, an instance/run-dir or Dolt-port collision; the
message names the remedy and the override `SPIRA_INSTALL_CONFLICT_CONSIDERED=1`). It refuses a
beads database inside a git checkout, or one whose own repository has a remote.

To re-render and re-enable units without a full install: `units-install [<instance>]
[--diff | --render | --laptop]`; to install missing units without restarting anything:
`unit-ensure [--diff]`. After a release activates, `spira/first-run.sh --range <A>..<B> --repo
<path>` starts each newly shipped oneshot unit once and files a bead for any that fails.

Put `<releases>/current/bin` and `<releases>/current/spira` on your `PATH`; units and dwarves get
that prefix from their launchers.

## Configuration

**One source.** The configuration is the file or layered spec named by `SPIRA_TOML` and nothing
else: no search of the checkout, XDG or `/etc`, and no default for a key that is not declared.
Unset or missing, `spira-config` and `conf.sh` refuse by name. (`install`, `doctor` and
`ready.sh` adopt `~/.config/spira/spira.toml` when `SPIRA_TOML` is unset and the file exists,
because they run before anything exports it.) `SPIRA_TOML` may be `base:override[:...]`; every
layer must exist. A value resolves environment variable first, then `spira.toml`, then the
registered default; the environment is the seam test fixtures drive.

**Configuration goes through the CLI only.** Only the `spira-config` crate may open, parse or
write `spira.toml` or the repo map; the `config-fence` lint refuses any other code that does.

| Command | Does |
|---|---|
| `spira-config validate [file]` | exit 1 naming the TOML path of the first error; also refuses a `[spira]` table with no `id_prefix` |
| `spira-config get <dotted.path> [file]` | one value, e.g. `spira.max_dwarves`, `repo.<name>.mode`, `persona.builder.model` |
| `spira-config set <dotted.path> <value> <file>` / `unset <dotted.path> <file>` | edit one value in place |
| `spira-config export --sh [file]` | `[spira]` as quoted `KEY=value` lines |
| `spira-config resolve --sh\|--sh-all [--conf-d DIR] [file]` | env > toml > default, as shell assignments |
| `spira-config locate` | the file in force, or the refusal naming why |
| `spira-config init [--out F] [--answers F] [--<key> V]...` | write a first `spira.toml` (never overwrites) |
| `spira-config schema` | the JSON Schema `spira.toml` is validated against |
| `spira-config repo names\|all\|field\|add\|check ...` | the repository registry |
| `spira-config rune names\|get\|roster\|task\|lane\|partitions\|for-labels\|model` | the persona registry |

On an installed (read-only) release, callers that regenerate config resolve their write target
through `spira-config writeback <candidate>`, which redirects away from the release unless
`SPIRA_CONFIG_WRITE=1`. `dwarves` (below) is the friendly door for the two pool-size keys.

**The key registry** is `spira/conf.d/<KEY>`, one file per key: `TYPE=` (`string|u32|u64|bool|list|onoff|czar_stage`),
optional `MAX=` and `SCHEMA=`, `GROUP=`, `DOC=`, and a default block holding the default as one
`: "${KEY:=...}"` statement. `SPIRA_FOO` appears in `spira.toml` as `spira.foo`, and
`COCKPIT_FOO` as `spira.cockpit_foo`. `spira/conf.toml.d/` holds keys that exist only in the
typed config. `spira/conf.d.*.generated.sh` are generated by `spira/conf-gen.sh` and never
edited. `spira-config` and every binary read the registry from the release's `spira/conf.d` and
`spira/conf.toml.d` at start (found by `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`) and refuse, naming
the path, when they cannot; nothing is compiled from it, so adding a key rebuilds no crate. Adding a
key means adding its file, declaring it under `[spira]` in `spira/testlib/complete.toml`, appending
its field name to `spira/conf.key-history` (the `tests/validate.rs` history test names an unrecorded
key; no build step writes the file), and, when a release adds or drops a key, declaring it in
`spira/config-delta.toml` (applied at activation). A key `spira.toml` carries that this release does
not know is warned about and ignored.

**Two keys are deliberately not configurable: `SPIRA_HOME` and `SPIRA_REPO`.** Where the
harness is, is a fact about where `conf.sh` sits. The landing gate extracts a branch to a
scratch tree and runs that tree's suites; a config that could point them at the installed copy
would make the gate test the code already in force.

`spira.toml` has four top-level tables:

| Table | Content |
|---|---|
| `[spira]` | the registered keys (`id_prefix` is required) |
| `[repo.<name>]` | `path`, `mode`, `base`, `format`, `lanes`, `forge`, `gate_mode` (`suites` default, `unit`, or `fences`) |
| `[persona.<name>]` | `model`, `tools`, `labels`, `lane`, `lease`, `system_prompt`, `escalation_model` |
| `[publish.<name>]` | `remote` (`none` = publishes nowhere), `branch`, and `mode` (`pr`, the default, opens a forge PR; `push` fast-forward-pushes the green head and calls no forge API), for `queue.local` repositories |

**Repositories.** A repository's fields have one definition, its `[repo.<name>]` table, written
only through spira-config. The pipe-delimited file named by `spira.repo_map`
(`name | path | mode | base | format | gate | lanes`) is what the harness reads: every
spira-config write that changes a `[repo.*]` table regenerates it, and a write it cannot mirror
(a row with no table, or with a gate column) is refused. `spira-config repo import` moves the rows
of an existing map into the tables. A hand-edited row is reported on stderr.
Register one with `spira-config repo add <name> --path P --queue local|forge [--remote URL]
[--land-ref R] [--format CMD] [--publish <remote>|none [--publish-branch B]
[--publish-mode pr|push]]` (`--publish` is required with `--queue local`, and refused with `forge`) and audit with `spira-config repo check
<name>|--all`. With `--queue local` and no `--land-ref`, the landing ref is `local/<the checkout's
branch>` (`local/main` for a repository `add` initialises), created if missing. `add` commits any
missing `.spira/` plumbing to the landing ref without switching branches (with `--queue forge`, to the
local branch the remote landing ref names, for you to push; with no such branch it reports that it
seeded nothing), and fetches the publish
remote once; a failed fetch is reported and does not fail the add. Change a field with `spira-config repo set <name> path|queue|land|format|lanes|publish-remote|publish-branch|publish-mode
<value>` (prints old and new; `queue` is the mode, `land` the landing ref; an empty
`publish-branch` or `publish-mode` clears it), read the publish target with `spira-config repo
publish <name>|--all` (JSON, an unset key `null`) and unregister, publish table included, with
`spira-config repo rm <name>`. `repo check` fails a repository whose landing ref carries
`.github/workflows/deploy.yml` but whose publish remote is `none`. A repository carries its own gate in the tree under test (`gate.steps`) and, for
repositories other than the harness, its test entry in `.spira/testenv.toml`.

**Personas.** `spira/runes/<name>.rune` and `<name>.md` ([concepts](concepts.md)). The live model per
persona is `persona.<name>.model`; the `RUNE_MODEL` line only seeds it. The dwarf pool size is
`spira.max_dwarves`.

## Starting and stopping the world

`world` (also installed as `world.sh`) stops and starts the work as a whole, by the
`Plane=work|observability|maintenance` each unit declares in its `[X-Spira]` section.

| Command | Effect |
|---|---|
| `world status` | halted / draining / running, essential timers, round-VM state |
| `world stop [--why "..."] [--work\|--observability\|--maintenance\|--all\|--hard] [--round-drain] [--round-drain-timeout SECS] [--grace SECS]` | halt planes (default `work`); `--hard` = work + observability; live dwarves are stopped through `slay`, never killed |
| `world start [--work\|--observability\|--maintenance\|--all]` | default starts work + observability |
| `world drain [--reboot] [--timeout SECS \| --deadline SECS]` | stop calling new dwarves only; loop and landing keep running; `--deadline` slays what remains at the end |
| `world resume` | lift a drain |

`world` never stops Dolt, the cockpit or the Concierge. A halt names any round in flight;
`--round-drain` waits for it first.

Pool size: `dwarves` (show), `dwarves set <n>` (fleet ceiling across all personas), `dwarves unset`,
`dwarves pool <n>` (the task pool, `SPIRA_MAX_DWARVES`). Stop one dwarf: `dwarf stop <bead> [--why
<text>]` or `slay --bead <id> [--why "<text>"] [--keep-work] [--close "<reason>" | --reopen]`.

## Checking health

- `doctor`: read-only; runs every check and exits 1 on any FAIL. It covers release tools,
  config, the store, the compilation cache, round-VM mirror, systemd units, the cockpit, the
  operator channel, the Concierge, git hooks and `spira-env`.
- `ready.sh`: the postflight, "can this installation receive work right now?" (sentinel,
  timers, world, database, ready work, loom, agent, cockpit). Exit 1 on any FAIL or unknown.
- `world status`, `release status [--json]`, and the pages in [operating](operating.md).

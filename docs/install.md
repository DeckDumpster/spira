# Installing and upgrading

This guide takes a machine from nothing to a running harness, and then through an upgrade. It assumes you
have read [concepts](concepts.md). Each step names the program that does the work; the module documents
linked along the way describe every flag and refusal.

Three placeholders are used throughout. `<releases>` is the directory that holds releases (the key
`spira.releases`), `<release>` is one release inside it, and `<run>` is the run directory (`spira.run`),
where the harness keeps its logs, stamps and scratch state.

## What the machine needs

The harness is a set of user-level service units. On Linux they are systemd's, so the machine needs a systemd
user manager for the account that will own the installation. An Apple-silicon Mac works too, with the limits
under [On a Mac](#on-a-mac). Everything else falls into three groups.

**The harness's own programs.** These come with a release: `<release>/bin` holds the compiled programs and
`<release>/spira` the scripts. Nothing is installed into system directories.

**Pinned external programs, supplied by `spira-env`.** `flake.nix` at the root of the tree defines one
package, `spira-env`, pinned to a single nixpkgs revision. It supplies `git`, `python3`, `tmux`, `flock` and
`ionice` (util-linux), `tar`, `gunzip`, `timeout`, `nice` and `stty` (coreutils), `hostname`, `dolt` (the SQL
server), `duckdb` (the query engine), `mosquitto` (the message broker), `gh`, `jq`, `zstd`, `sccache`,
`cargo-nextest`, `aws`, `inotifywait`, `node`,
`openssl`, `rust-code-analysis-cli`, `shellcheck`, `mold` (the linker), `eu-stack` (elfutils), `clang` and `terraform`. Tailscale is opt-in through `spira.tailscale`: where it is true the installer
builds `spira-env-tailscale`, which adds the pinned `tailscale`. The
installer builds this environment with `nix`, and every unit and dwarf session puts it on `PATH`, so `nix`
must be installed first. `doctor` warns when a program `deps.toml` marks `provider = "spira-env"` resolves
from anywhere else.

**Programs the host supplies.** Only what `nix` cannot, besides Linux, its systemd user manager and `nix`.
`spira-config deps provided host` prints the programs `deps.toml` marks this way.

- `/bin/bash` and `/usr/bin/env`: shebangs and the harness reach them by absolute path.
- `claude`, the agent client: its vendor installs and updates it.
- systemd's `journalctl` and `systemd-analyze`: they must match the running systemd.
- The Rust toolchain (`rustup`, `cargo`, `rustc`, `rustfmt`), to build or test the harness: `rustup` installs the
  toolchain `rust-toolchain.toml` pins.
- `podman`, where the metrics stack is configured (`spira.metrics_data` is set) and the container backend is
  `podman`: the stack's units run it, and `doctor` fails without it. With `docker`, they run the Docker client
  instead (below).
- For development, `bwrap` and `podman`.

Where AppArmor restricts user namespaces, only the binaries its profiles name may create them, and a
`/nix/store` copy of `bwrap` or `podman` has no profile.

**A kernel setting (Linux).** `fs.inotify.max_user_instances` limits how many file watches one user holds open, across
every service and test run together. Ubuntu's default of 128 is too low: a full integration run holds up to 88 of its own, beside what the services hold. Set
it in `/etc/sysctl.d/`, for example `fs.inotify.max_user_instances = 1024`. A program that carries on without its watch for this
reason says so with `os error 24` and the setting's name, and `doctor` warns when a test run would not fit in what is
left.

**The container backend.** `SPIRA_CONTAINER_BACKEND` is `podman` or `docker`; `init` asks which. With `docker`,
`SPIRA_DOCKER_HOST` names the daemon: a `unix://` URL with an absolute path, such as
`unix:///run/user/1000/docker.sock`. `DOCKER_HOST`, `DOCKER_CONTEXT` and the Docker client's own configuration never
choose the daemon. The client comes from `flake.nix`; the daemon is the host's, because it needs your user's cgroup v2
delegation and subuid ranges. It must be rootless, run under cgroup v2 with systemd so the CPU and pids limits are
enforced (Docker ignores them otherwise), and be able to mount an overlay filesystem in its user namespace. A run on a
daemon that is missing, not rootless or cannot enforce the limits ends `VERDICT FAULT rc=2 reason=container-backend`
and names the cause; Podman is never tried instead. The fixture container (`testenv container …`) runs on the selected backend.
So does the metrics stack. Its Docker containers run under the daemon, so the units' `CPUQuota` does not bound them.
Each is labelled with `spira.metrics_data`; a container of the same name without that label is left alone and the unit
fails, naming it.

**Programs only test fixtures use.** `flake.nix`'s separate `spira-dev-env` supplies `bd`. `bd-embedded` is a
CGO build of `bd` that you put on `PATH` under that name, and `bdsim` is built from this tree.

**How much each is needed.** `spira/deps.toml` lists every external program the harness invokes, each with
a tier, a purpose and a version probe. The tier does not say who supplies it.

| Tier | Meaning | Examples |
|---|---|---|
| `runtime` | The loop cannot run without it. `release verify` refuses a release when one does not resolve. | `git`, `dolt`, `duckdb`, `mosquitto`, `flock`, `tar`, `gunzip`, `python3` |
| `optional` | A feature degrades without it. | `gh`, `tmux`, `jq`, `openssl`, `shellcheck`, `claude`, `podman` |
| `operator` | Needed by the person at the cockpit. | `inotifywait`, `sccache` |
| `dev` | Needed to build and test the harness. | `rustc`, `rustup`, `nix`, `bwrap`, `clang` |
| `release` | The harness's own programs, expected in `<release>/bin`. | `spira-lc`, `queue`, `work` |

`spira-config deps list [tier]` prints the list, and `spira-config deps absent <bin>` says whether one
program is missing.

`doctor` is the check that all of this is in order. It takes no arguments, prints one line per check tagged
`ok`, `warn` or `FAIL`, and exits 0 when nothing is fatal, 1 on a fatal finding and 3 when it could not
start. Besides programs it checks the configuration, the stores, the compilation cache, where heavy-write
directories sit on disk, the installed units, the cockpit and the git hooks; the full list is in the
[doctor document](../doctor/README.md). The installer runs it for you as its first phase.

Some things must be there before anything is claimed: every required setting, a `gh` sign-in that may
open a pull request in each registered GitHub repository, a sandbox that starts, the landing-test image,
and each root on the disk `[disk]` declares for it. The preflight and every `world start` refuse on a
lack and name its command; `doctor --needs` lists them alone ([machine needs](../doctor/README.md#machine-needs)).
A new `spira.toml` leaves some required settings empty, such as `spira.reaplog` and
`spira.cr_findings_dir`; give them in the answers file or set them when the preflight names them.

### On a Mac

`unitctl`, released under the names `systemctl`, `systemd-run` and `systemd-notify`, reads the same unit files
and has launchd run them. Units run while the account is signed in to the desktop. What differs:

- The runtime directory is `~/.local/run`.
- launchd holds no cgroup, so `CPUQuota`, `MemoryMax` and their like are not enforced. `unitctl` names the ones it
  does not hold.
- `spira-env` also supplies `bash` and the GNU tools the scripts are written for, and must come before the
  system's own on `PATH`.
- Containers run in Podman's own Linux machine. `podman` and `claude` are often outside a login shell's reach
  for a unit: `spira.path` names the folders they are in.
- A `queue.local` repository's landing rounds run in a Linux virtual machine: `round-lima setup --tree <checkout>`
  makes it, and `repo.<name>.round_executor` names `<releases>/current/bin/round-lima`. Run `setup` again after each
  release ([`round-lima`](../round-lima/README.md)).
- macOS's own Seatbelt stands in for `bwrap` around tests. It hides the same things but mounts nothing: a test sees
  its tree where it is, and there is no `/tmp` for it but the one `TMPDIR` names. A boxed session mounts the host's
  own programs in a Linux container, so it does not run.

## Where the first programs come from

Every later step runs a harness program (`release`, `spira-config`, `spira-install`), and an installed
release supplies them from `<releases>/current/bin`. Before any release exists nothing supplies them: the
tree holds no prebuilt programs and no script that downloads them. A first install therefore starts from
one of two things.

**A checkout and the Rust toolchain.** `make build` runs
`cargo build --release --workspace` and leaves every program under `target/release/`.
`spira/build-tarball.sh build --workspace .`, run after it, packages the committed tree, the
built programs under `bin/` and a `MANIFEST` as `./spira-<UTC timestamp>.tar.gz`. The first command of an
install is then `target/release/release install-tarball <tarball>` (below). Before the first release,
`release` and `spira-config` are `target/release/release` and `target/release/spira-config` from that build;
after install they are in `<releases>/current/bin`.

**A release tarball built elsewhere.** The tarball unpacks to a directory `spira-<timestamp>/` whose `bin/`
holds `release`. Unpack a copy into scratch space and run `spira-<timestamp>/bin/release install-tarball
<tarball>`.

Either way `release install-tarball` is built to run where nothing is set up. With neither `SPIRA_HOME` nor
`SPIRA_RELEASE` in the environment it reads the key registry out of the tarball itself, and with no
`spira.toml` it writes one from `--answers` or from a prompt. Programs run straight from `target/release/`
for any other purpose (`spira-config init`, `release build`) need `SPIRA_HOME` set to the checkout's `spira`
directory, because a program finds the registry only through `SPIRA_HOME` or `SPIRA_RELEASE` and refuses
with `neither SPIRA_HOME nor SPIRA_RELEASE is set` otherwise.

Once a release is installed, put `<releases>/current/bin` and `<releases>/current/spira` on your `PATH`;
units and dwarves get the same two directories from their launchers.

## The configuration file

All settings live in one TOML document, `spira.toml`. The environment variable `SPIRA_TOML` names it;
there is no search path. `spira-config init` writes a new one to `$XDG_CONFIG_HOME/spira/spira.toml`
(under `.config` in the home directory when that variable is unset) unless `SPIRA_TOML` or `--out` says
otherwise. `SPIRA_TOML` may also name several files joined by `:`; they are merged left to right and a
later file's value replaces an earlier one.

The document has four kinds of table: `[spira]` for host-wide keys, `[repo.<name>]` for each repository
the harness works on, `[persona.<name>]` for each persona and its model, and `[publish.<name>]` for
publish targets. `spira.toml.example` at the root of the tree shows all four.

Two rules govern how a value is read, and both differ from what many tools do.

- **The file is the only source of values.** An environment variable with a key's name does not override
  the file. The environment says only which document to read (`SPIRA_TOML`) and where the harness's own
  files are (`SPIRA_RELEASE`, or `SPIRA_HOME`). Those two, and `SPIRA_REPO`, are facts about one copy of the
  harness and are not keys: a gate judges a branch in a scratch tree with that tree's own scripts, and a
  setting that could point them at the installed copy would make the gate test the code already running.
- **Every key must be declared.** A program that reads a key the document does not set refuses with
  `<KEY> is not declared: spira.toml has no spira.<k> — every key is required; refusing`. Defaults are
  applied once, by `init`, which writes every registered key into the new document.

**The registry.** A key exists because a file declares it. `<release>/spira/conf.d/` holds one file per
key, named for the key (`SPIRA_RUN`), giving its type (`string`, `u32`, `u64`, `bool`, `list`, or
`onoff`), group, description, an optional ceiling and its default expression. `conf.toml.d/` holds the
few keys that have no default. The field in `[spira]` is the key name without `SPIRA_`, in lower case:
`SPIRA_RUN` is `spira.run`, and a key named `COCKPIT_<X>` is `spira.cockpit_<x>`. A field no registry file
declares is ignored with a warning, so a document written by a newer release still loads. Programs read the
registry from the release at start; nothing is compiled from it, so adding a key rebuilds no crate.

The commands you will use:

| Command | What it does |
|---|---|
| `spira-config init [--profile home\|worker] [--out F] [--answers F] [--<key> V]...` | Writes a first document. An existing file is validated and left alone. `--profile home` (the default) asks for the three outside-monitor URLs (`metrics_alert_path_ping_url`, `metrics_concierge_reading_ping_url`, `metrics_escalation_url`); `--profile worker`, for a stateless model workspace that never starts the metrics stack, leaves them out and writes each declared `""` (an answered one is still checked). |
| `spira-config validate [file]` | Strict validation, including that every required key is declared; prints `ok`, with warnings on stderr. |
| `spira-config get <path> [file]` | Prints one value by dotted path, for example `spira.run` or `repo.<name>.mode`. |
| `spira-config get --running <KEY>` | Asks the running scheduler which value it holds. |
| `spira-config set <path> <value> <file>` | Sets one key, keeping comments. Reports whether the scheduler took the value. |
| `spira-config unset <path> <file>` | Removes one key. |
| `spira-config export --sh [file]` | Prints `[spira]` as quoted `KEY=value` lines for a shell. |
| `spira-config schema` | Prints the JSON Schema the document is validated against. |
| `spira-config rune names\|get\|roster\|partitions\|for-labels\|model ...` | Reads the persona registry. |

`init` needs 17 answers and derives the rest. No value stands in for one you leave out:

- `instance`: the installation's name, `prod` for the only one on a machine.
- `id_prefix`: the prefix of bead ids, without the hyphen.
- `home_repo`: the name of the repository the harness works on.
- `db`: the beads database directory.
- `run`: the runtime state directory.
- `releases`: the directory releases are installed under.
- `dolt_data`: the Dolt server's data directory.
- `cr_tz`: the time zone, as the tz database names it, the review cadence reads its hour in.
- `cr_open_hour`: the local hour (0 to 23) the next scheduled review opens.
- `gate_target_cap_mib`: the MiB the gate's build directories and warm pool may hold together.
- `metrics_flush_minutes`: minutes between flushes of the metrics and logs stores to disk.
- `metrics_data`: the absolute directory the metrics stack keeps its data in. The stack needs the client of
  `container_backend` on the machine.
- `metrics_grafana_addr`: the `ip:port` Grafana listens on; `127.0.0.1:3000` serves this machine only, and a
  wildcard is refused.
- `metrics_alert_path_ping_url`: the outside monitor's `http` or `https` address Grafana pings while the alert
  path is alive. Grafana does not start without it.
- `metrics_concierge_reading_ping_url`: the same for the check that the Concierge is reading.
- `metrics_escalation_url`: the outside monitor's address a post to which pages you. Grafana posts to it
  once when an alarm is still firing, unsilenced, past its escalation time.
- `container_backend`: `podman` or `docker` (see the container backend above).

With `container_backend = docker` there is one more, `docker_host`: the rootless daemon's `unix://` URL.

Give them as flags, in an answers file of `key = value` lines (`#` starts a comment), or at the prompt.
With answers missing and nobody to ask, one refusal names every one of them. This is a complete answers
file; change each value to suit the machine:

<!-- init-answers -->
```ini
instance = prod
id_prefix = sp
home_repo = myrepo
db = /srv/spira/db
run = /srv/spira/run
releases = /srv/spira/releases
dolt_data = /srv/spira/dolt
cr_tz = Etc/UTC
cr_open_hour = 9
gate_target_cap_mib = 81920
metrics_flush_minutes = 60
metrics_data = /srv/spira/metrics
metrics_grafana_addr = 127.0.0.1:3000
metrics_alert_path_ping_url = https://hc-ping.com/<uuid-of-the-alert-path-check>
metrics_concierge_reading_ping_url = https://hc-ping.com/<uuid-of-the-concierge-check>
metrics_escalation_url = https://hc-ping.com/<uuid-of-the-escalation-check>/fail
container_backend = podman
```

Three optional answers register the home repository in the same step: `home_repo_path` (its checkout),
`home_repo_land` (`push`, `pr` or `queue.local`; `push` when omitted) and `home_repo_base` (`origin/main`
when omitted). Any other registered `[spira]` key may be given as an answer and is validated like the rest. One of them,
`metrics_alarm_addr`, is where Grafana posts its alerts: `auto:9433` (the default) is this host's routed
address. A container cannot reach loopback, so Grafana does not start on a loopback or wildcard value.

A persona's table, `[persona.<name>]`, carries `model` (required: a persona with no model is refused),
`tools`, `labels`, `reactive`, `uses`, `single_flight`, `system_prompt`, `escalation_model`, `agent` and a `lease`
sub-table. The model a running dwarf uses is the one in this table, not the one in the rune file. `agent` names the
program that persona's sessions run (an absolute path, or a bare name found on `PATH`); unset, the persona runs
`SPIRA_AGENT`. It is called with Claude Code's arguments, and writes either Claude Code's JSON event lines, which
the [adapter](../saga-claude/README.md) reads into the session's saga, or a [saga](../saga/README.md) of this
release's version itself. A persona's agent that does not exist is refused by name and never replaced by
`SPIRA_AGENT`; `concierge` takes none. A
`[publish.<name>]` table carries
`remote` (`none` publishes nowhere), `branch` and `mode` (`pr` opens a pull request, `push` fast-forwards
the green head and calls no forge API).

An executor places a persona's item sessions. `local`, the built-in one, runs the session as a process on
the dwarf's own host. A deployment registers another under `[executor.<name>]` with `command`, the argv of
an adapter program it supplies (the first element an absolute path), and names it for a persona with
`persona.<name>.executor`. A persona naming an executor that is not registered is refused, naming both, and
a named executor that fails is never replaced by `local`. Sweeps hold no item and stay on `local`. The
executor adapter's contract, verb by verb, is "Executors" in [`dwarf/README.md`](../dwarf/README.md). A release
ships [`saga-adapter`](../saga-adapter/README.md), which the adapter's `run` verb starts on the worker, and no
executor adapter; [`examples/linux-executor`](../examples/linux-executor/README.md) in the tree is a complete one.

**Weekly upgrade jobs.** `spira.upgrades` lists the repositories and kinds that get one: whitespace-separated
`<repository>:<kind>` entries, the repository as registered and the kind `nix` (`nix flake update`) or `rust`
(`cargo update`). To switch a repository on, add its entry (`spira-config set spira.upgrades "spira:nix
other:nix" <file>`); its first job is filed at the next wake, and each later one seven days after the last job
of that kind landed, with none while one is open. An entry whose repository is not registered files
nothing, and an entry that is not `<repository>:<kind>` stops the scheduler's start, naming it.

Every writer takes a lock beside the document, validates the new text before renaming it into place, and
keeps a backup of the old file. `set` exits non-zero when the scheduler kept the old value; restart the
scheduler or correct the value.

## Registering a repository

A repository is a `[repo.<name>]` table: `path` (the checkout), `mode` (how work lands), `base` (the ref
work lands on), and optionally `format`, `lanes` (the kinds of bead the repository admits), `forge` and
`gate_mode` (`suites`, the default, `unit` or `fences`: how much a gate runs). The tables are the one
definition. The pipe-delimited repo map at `spira.repo_map` is generated from them on every write that
changes a `[repo.*]` table, and is never edited by hand.

**Choosing the land mode.** The mode decides which parts of the harness touch the repository.

| Mode | How a branch lands | Choose it when |
|---|---|---|
| `push` | Gated alone, then merged into the landing ref and pushed. | Changes are independent and a single-branch gate is enough. |
| `pr` | One pull request per branch with auto-merge; the pull request's CI is the gate. | The forge's CI is the authority. |
| `hold` | Gated alone and recorded as held; a person lands it. | Nothing should land unattended. |
| `queue.local` | Certified, batched into a round judged on this machine; a green round fast-forwards a local landing ref, and a publish pull request carries it to the forge later. | Branches must be tested together and the machine can run the tests. |
| `queue.forge` | Certified, batched into one batch pull request judged by the forge's CI. | Branches must be tested together and CI runs the tests. |

For the two queued modes one command writes the table, regenerates the repo map and scaffolds the
repository's `.spira/` directory:

```
spira-config repo add <name> --path <checkout> --queue local|forge \
    [--remote URL] [--land-ref R] [--format CMD] \
    [--publish <remote>|none [--publish-branch B] [--publish-mode pr|push]] \
    [--existing-issues file|from-now]
```

`--existing-issues` says what issue intake does with the issues already open on a repository with a
GitHub remote when it first reads it: `file` triages them like any new issue, `from-now` records them
as seen and never files them. The default is `file`; re-running `repo add` without the flag keeps a
stored choice. With no choice recorded, which only a registration older than this default has, intake
reads nothing from that repository and says so until one is set.

`--publish` is required with `--queue local` (`--publish none` registers a repository that publishes
nowhere) and refused with `--queue forge`, which deploys from the forge. For `push`, `pr` and `hold`, write
the `[repo.<name>]` table in the document and run `spira-config validate`. Afterwards `spira-config repo set
<name> <path|queue|land|format|lanes|existing-issues|publish-remote|publish-branch|publish-mode> <value>` changes one field
(`queue` is the mode, `land` the landing ref), `spira-config repo publish <name>` (or `--all`) prints the
publish target as JSON, and `spira-config repo rm <name>` removes the registration and its publish table.
`spira-config repo check <name>` (or `--all`) walks the pieces a working registration needs (path, landing
ref, gate source, publish target) and stops at the first that is missing. It also fails a repository whose
landing ref carries `.github/workflows/deploy.yml` while its publish remote is `none`.

**A check policy.** A `push` or `hold` repository can have the operator decide what its gate runs, in place
of the candidate's own `gate.steps`, `.spira/testenv.toml` and gate column. Write the policy on stdin:
`spira-config repo policy set <name> < policy.toml`, with one `[[check]]` per gate check (`name`, `argv`,
`image`, and optionally `env`, `timeout`, `needs`, `fixtures`) and one `[[fixture]]` per read-only host path
(`name`, `path`, `sha256` from `spira-config repo policy digest <path>`). A top-level `isolation = "offline"`
runs those checks, and a `queue.local` policy's round checks, with no network or capability, on a
digest-pinned image, holding `sh`, already on a rootless runtime (see `spira-config`'s README). `repo policy show|list|rm` read and
remove it. The gate then runs every registered check on the candidate merged onto its landing ref, refuses to
judge (`NO_VERDICT`) when a fixture no longer matches its digest or the policy cannot be read, and records the
policy's identity in each verdict. `testenv <branch> <name>` runs the same checks before a submit. A policy is
refused on `pr`, `queue.forge` and `queue.local` repositories and on the home repository; `repo policy rm` takes
it away. A check whose `argv` runs a script from the candidate's tree leaves that script in the candidate's
hands.

For repositories with no check policy, the site-wide `spira-config set spira.testenv_network offline` runs
every ordinary Testenv fixture container, and the round's bubblewrap probe, with loopback and no other
network; `default` leaves the backend's isolated network. Anything inside a fixture that needs the network,
such as fetching crates or a networked compiler cache, then fails as that test's own failure.

**The repository contract.** The harness reads five things from the repository itself. `repo-contract`
names them as clauses:

| Clause | What the repository must carry |
|---|---|
| `environment` | `flake.nix` and `flake.lock` declaring a development shell that enters and provides every program the check rows run. |
| `submit-checks` | `.spira/checks.toml`: the `[[check]]` rows a dwarf runs before submitting. |
| `test-tiers` | `.spira/testenv.toml` with a non-empty `default` list of test tiers; a repository with a registered check policy needs none. |
| `landing` | A registration that `spira-config repo check` passes; for a forge-queued repository, the CI workflow file on the landing ref. |
| `deploy` | `.spira/deploy.toml` with an `after_landing` command. |

`repo-contract check <name>` (or `--all`) prints one line per clause and exits 0 when all are met, 1 when
one is not and 2 when it could not tell. `repo-contract scaffold <name> --into <worktree>` writes the files
the tree lacks and never overwrites one; it refuses to write into the registered checkout itself. A
repository with Rust code must also list `step bash spira/build-fence.sh` in its `gate.steps`, which
`doctor` checks: a failure for the home repository, a warning for any other.

## Getting a release onto the machine

A release is an immutable directory holding one commit's programs, scripts and unit templates. The harness
runs whichever release the symlink `<releases>/current` names. There are two ways to obtain one, and they
never share a release directory.

**From a published tarball** (a machine with no checkout):

```
release install-tarball <tarball> [--answers F] [--dry-run] [--skip-restart]
```

This unpacks the tarball beside the other releases under a timestamped name, swaps `current`, restarts the
active harness services and prunes old releases. On a fresh machine it first produces `spira.toml` from
`--answers` or by asking; an existing file is validated and never overwritten. When `SPIRA_TOML` was unset
it prints the path it used, to be exported for the steps that follow. The tarball must keep its name: a
file not named `spira-<timestamp>.tar.gz` is refused before anything is written.

**From a checkout** (a machine that builds its own):

```
release build <commit> [--repo R]     # prints the sha; the release is recorded as cut
release verify <sha>                  # every failure is reported; passing records accepted
```

`build` exports the commit, compiles the workspace, copies exactly the declared programs into `bin/`,
writes `MANIFEST` (the commit and a checksum per file) and marks the tree read-only. An existing
`<releases>/<sha>` is never rebuilt. `verify` checks the tree against `MANIFEST`, checks that every program
a unit template starts exists, checks that every `runtime` program resolves, and runs the release's own
`spira/pre-activate.sh`. Every `release` verb accepts `--releases D` and `--run D` when the configuration
cannot yet supply them.

## Running the installer

```
SPIRA_TOML=<file> SPIRA_RELEASE=<release> spira-install [<instance>]
```

`spira-install` requires both variables and runs its phases in order. A failed phase stops the run.

| Phase | What it does and writes |
|---|---|
| Config | Ensures `spira.toml` exists and validates, writing it first when there is none. |
| Dependencies | Fetches the pinned external programs and builds the tool environment from the release's `flake.nix`. |
| Preflight | Runs `doctor`; a fatal finding ends the install. |
| Conflicts | Refuses when another installation would collide: units exec'ing from another installation, a shared run directory, a live dwarf, a held gate lock, a database server on the same port serving other data. |
| Credential | Creates the lifecycle store's credential files, readable only by the owner. |
| Database | Starts a temporary database server and creates the beads database. Refuses a database inside a git checkout. |
| Units | Creates the operator's mailbox, renders every unit template with values from the configuration, writes the unit files into the user's systemd directory, and enables and starts them. |
| Stores | Starts the control store, seeds the shipped statutes, and enables lingering so units run without a login. |
| Hooks | Installs the git hooks in the checkout registered as `[repo.<home_repo>].path`, the agent client's session hook, the `spira-sub` channel plugin, and alert intake when configured. Without the agent client (`claude`) it warns that the plugin was not installed and carries on; once the client is installed, run the command the warning prints, `SPIRA_TOML=<file> SPIRA_RELEASE=<release> spira-install --channel-plugin`. |
| Cockpit | Brings the cockpit layout up. |
| Verify | Runs `spira/ready.sh`. |

| Exit | Meaning |
|---|---|
| 0 | Installed and ready. |
| 1 | Preflight, dependencies or a guard refused. |
| 2 | A phase failed, or a flag was wrong. |
| 3 | Installed, but the readiness check did not pass. |
| 5 | A conflict with another installation. |

`--dry-run` prints what would happen. `--no-session-hook` leaves out the agent client's session
hook. Four flags do one thing each and nothing else. `--system-user`, run as root, creates a separate
system user and system unit for the lifecycle store. `--proc-starts`, run as root once per machine after
the normal install, installs and starts the kernel process-start counter; it needs no environment, because
it takes the release from the path it is run by and the configuration path from the installed scheduler
unit. `--system-io`, run as root once per machine, turns IO accounting on for the system manager, without
which no system service appears in the per-unit I/O series. `--channel-plugin`, unprivileged, installs only the `spira-sub` channel plugin, and fails when `claude` is absent.

A conflict (exit 5) names its remedy. When the other copy's units are meant to be taken over, re-running
with `SPIRA_INSTALL_CONFLICT_CONSIDERED=1` repoints them. The database phase refuses a database directory
that sits inside a git checkout, and one whose own git repository has a remote, because a database with a
remote is one push away from publishing every bead body.

Two smaller programs change units without a full install. `units-install [<instance>] [--diff | --render]`
renders and installs the unit files again, and `unit-ensure [--diff] [--retire]` installs new or changed
unit files and reloads systemd without restarting any running service; `--retire` also stops, disables and
deletes units the release no longer ships. `first-run.sh --range <A>..<B> --repo <path>` starts once each
oneshot unit whose template changed between two commits, and files a bead for one that fails.

**Instances.** An instance is a named installation; `prod` is the default. Every installed unit named
`spira-*` carries the instance before its extension (`spira-runtime-prod.service`), so two instances can
share a machine. An instance other than `prod` must keep all its paths inside its workspaces directory and
may name no checkout with a real network remote; configuration resolution refuses otherwise. `--ephemeral`
makes a throwaway instance with no session hook or plugin.

The units an instance gets are decided by `install`'s manifest from the configuration: the scheduler
(`spira-runtime`), the broker, the control store's server (`lc-serve`), the read endpoint (`spira-loom`),
the metrics stack, the subscriber for the operator's session, the watchdog timer and the backup timers are
always present; the database units exist when a data directory is configured. `units-install --diff` shows
how installed unit files differ from what the release renders, and changes nothing. See the
[install document](../install/README.md) and the [unit templates](../systemd/README.md).

## Activating the first release

For a release built from a checkout, activation is what makes it the running one:

```
release activate <sha>
```

Before `current` moves, `activate` writes any keys the release adds into `spira.toml`, checks the tree
against `MANIFEST`, renders every installed unit against the new release, and builds the tool environment.
When the new release's saga version
differs from the running one's, it then drains the world until running sessions finish, and refuses the switch
if they do not. It then swaps `current`, reloads systemd, installs units that are new, restarts the services whose inputs
changed (the control store's server first), and checks that the store answers reads. Any failure after the
swap puts the previous state back and prints `activating <sha> failed, rolled back to <prev>`.

`release status` prints the current and previous release.

## Confirming the loop is running

| Check | Healthy answer |
|---|---|
| `ready.sh` | Every row passes: scheduler, timers, world, database, ready work, loom, cockpit. The agent row is a warning by design when no agent client is installed, and the cockpit row warns about a `panel` pane that the layout never creates. A row showing `?` could not be read and counts as a failure. |
| `doctor` | `0 fatal, <m> warnings — the harness is healthy.` |
| `world scheduler-status` | Exit 0 (running). Exit 1 means the scheduler does not answer, 2 that it is halted. |
| `world status` | The world is not halted or draining. |
| `skew check` | Exit 0: the activated release is the latest. Exit 3 means it could not check. |
| `units-install --diff` | Exit 0: installed unit files match the templates. |
| `systemctl --user status spira-runtime-<instance>.service` | Active. |

Then file one bead (see [operating](operating.md)) and watch it move through its states in the cockpit.

### A Home repository that ships no Spira runtime

To keep a Home repository's landing and publication while managing the runtime apart, register the
repository under the name `spira` (its own row in the repository map, mode `queue.local`) and set
`spira.home_repo_ships_release` to `false` with `spira-config set`. Landings then build and activate no release; upgrade the
runtime with `release import <tarball>`, `release verify <sha>` and `release activate <sha>` on a published
artifact, never with `deploy.sh`. A failed verify or activation leaves the prior release active.

## Upgrading

An upgrade is a new release made current. The steps are the same whether a person or the harness takes
them; for a repository in `queue.local` mode, landing a round of the harness's own repository builds and
activates the release as part of landing.

What a release asks of an installation beyond these steps is in the files of [installation-notes](installation-notes/).

**Cut.** `release.sh cut [<name-or-path>]` creates an annotated release tag on the base branch naming every
bead landed since the previous tag, and `release.sh show <tag>` prints one. Locally, `release build
<commit>` is the cut: it records the release in the state `cut`.

**Acceptance.** A cut is proved on a clean machine before it is published. `release smoke --tarball
<path>` installs the tarball, files a probe bead and watches it land, and prints `PASS` or `FAIL`.
`release smoke-local <tree>` runs the same thing, executor steps included, in a container from a working tree before any tag exists. In CI a cut builds the tarball for a candidate number, runs the acceptance workflow on that tarball, and only after a pass makes the numbered tag and the published release, with that same file. A cut that fails or is cancelled leaves no tag, release or draft, and its number is taken by the next cut. A cut dispatched from a branch other than `main` is a rehearsal: it runs the same jobs and publishes nothing. Every release carries, beside its tarball, the provider SDK and test-support packages as `.crate` files and `release-record.json`, which names the release, its commit, and the version and SHA-256 of the tarball and of each package (the notes repeat them); acceptance builds `examples/linux-executor` from those files alone, lands a second item through it, and builds the previous release's executor against them when their versions are compatible. Publish checks every file against the record before it makes the tag.

**Activate.** On a machine that builds its own releases: `release build`, `release verify`, `release
activate`. The scheduler's skew task and the landing pass do this through `skew refresh` when the landing
ref moves. On a machine that takes published releases:

```
deploy.sh [--dry-run] [--force] <tag|latest>
```

`deploy.sh` resolves `latest` to the newest published release, refuses a draft or the release already
current, runs `doctor`, drains the world (`world drain`), installs the tarball with `release
install-tarball`, re-renders the units, resumes the world, and then checks `world status`, `doctor` and
`skew check`. If a check fails it restores the prior release and exits 1. Exit 2 is a usage error, a failed
download or a failed activation.

**Rollback.** `release rollback` returns to the previous entry in the activation history. It restores the
`current` link, every installed unit file as the previous release renders it, the tool environment and the
configuration keys the undone activation added or changed. It needs two entries in the history and refuses
with `the record and the system disagree, refusing to guess` when `current` is not the top one. On a
tarball machine, deploy the previous tag.

**Hotfix.** To run a commit that has not landed, activate it with a stated reason:

```
release activate <sha> --hotfix "<reason>"
```

While a hotfix stands, `release status` prints `RUNNING UNLANDED <sha>: <reason>`, and after a threshold
(four hours unless set otherwise) an `ALERT` line that `doctor` reports as fatal. A plain activation is
refused over a standing hotfix unless the new release and the landed ref both contain the hotfix commit, in
which case the hotfix is cleared as superseded. The two ways out are to land the fix or `release rollback`.

`release prune [--keep N]` deletes old releases, keeping `current`, the rollback target and a standing
hotfix; activation runs it. For the mechanism behind each step see
[configuration and releases](components/configuration-and-releases.md) and [release](../release/README.md).

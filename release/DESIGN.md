# release — design

The release producer (sp-m3ipc, work item 1 of the epic "the running system is a release",
brain `wiki/projects/spira/designs/runtime-is-a-release-2026-09-29.md`). It replaces, for
local use, the Makefile's `install` target, `spira/activate.sh` and `spira/build-tarball.sh`.

**sp-jsnbm** (wave 2 of the rewrite programme) extends it to the public (GitHub tag/tarball)
pipeline: `install-tarball` moves `spira/activate.sh`
into this crate, so the GitHub acceptance workflow and `install.sh` call
the same binary the local path does. `spira/build-tarball.sh` stays bash (it produces the
tarball `install-tarball` consumes; a separate concern, untouched here — DESIGN.md "Callers").

## Intent

*"In the running system, there should be ABSOLUTELY ZERO ambiguity about which binaries to
use"*, and using the system is decoupled from building it (the operator, in the approved
design).

The running system executes exactly one thing: a directory `spira-releases/<sha>/` that is
immutable, read-only and named by the commit it was built from. This crate is the only thing
that makes such a directory, checks one, and switches the running system onto one. Nothing it
does ever points the running system at a checkout, a worktree or a `target/` directory.

## Contract

```
release build <commit> [--repo R] [--target-dir T | --bin-dir D]  build spira-releases/<sha>, print <sha>
release verify <sha> [--no-pre-activate]                MANIFEST, unit binaries, pre-activate
release activate <sha> [--hotfix "<reason>"] [--repo R] [--landed-ref REF] [--settle S]
release rollback [--settle S]                           activate the previous release
release prune [--keep N]                                keep the newest N releases
release status                                          current, previous, RUNNING UNLANDED, ALERT
release install-tarball <tarball> [--dry-run] [--settle S]   the public pipeline's own install
release acceptance <tag> --scratch-repo P [...]         release acceptance on a clean machine (DESIGN.md "acceptance")
release session-hook install|status|uninstall|prune S  the client's SessionStart hook + statusLine (DESIGN.md "session-hook")
release intake install|status|uninstall                 wire systemd alert units into incident intake (DESIGN.md "intake")
release round-recert --batch B --repo R                 drive one certification pass of an open round in its own unit (DESIGN.md "round-recert"; also the bare `round-recert` in bin/)
release vm-repro <bead> [--suites L] [--repo R] [--deadline S]   a member's round-VM build-then-test, on the host (DESIGN.md "vm-repro")
```

Every subcommand also takes `--releases D` (else `$SPIRA_RELEASES`, else `spira.releases`,
else `<spira.workspaces>/spira-releases`) and `--run D` (else `$SPIRA_RUN`, else
`spira.run`). `spira.toml` is read from `$SPIRA_TOML`, else
`$XDG_CONFIG_HOME/spira/spira.toml` (`~/.config`) — never from a checkout. A root nothing
resolves is a refusal naming the key; there is no built-in path.

Exit `0` success; `1` refused or failed, with the reason on stderr; `2` usage.

### build

1. Resolve `<commit>` in `--repo` (else `$SPIRA_REPO`, else the current directory; a bare
   repository works) to a full sha. If `spira-releases/<sha>` already exists it is not
   rebuilt: releases are immutable, so an existing one is either right or a verify failure.
2. `git archive <sha>` into `spira-releases/.stage-<sha>-<pid>/` (the same filesystem, so
   step 7 is a `rename(2)`).
3. `cargo build --release --workspace --locked` in the stage, with `CARGO_TARGET_DIR` at
   `--target-dir` (else `$SPIRA_RUN/release/target`, a cache that is not part of any
   release; else a throw-away `.target-<pid>` beside the stage). **With `--bin-dir D`
   there is no cargo build:** the binaries are taken from `D`, a tested build of this commit
   the caller vouches for — `queue land-local` passes the round's own `target/release`
   (law-deploy-the-tested-artifacts: a rebuild is a different artifact from the one that
   passed; sp-gkfg1). `--bin-dir` and `--target-dir` exclude each other.
4. Copy every workspace `[[bin]]` target (from cargo's output or `--bin-dir`) into `bin/`;
   anything else in that directory is not shipped. The list is read from the commit's own
   `Cargo.toml` members ([`workspace::expected_bins`] — the one reader; `queue`'s deploy
   calls the same function). A declared binary the build did not produce is a refusal.
5. **Name clashes:** an executable directly in `bin/` or `spira/` whose name is also a
   command in `/usr/local/bin`, `/usr/bin` or `/bin` is a refusal. Those are the directories
   every launcher's PATH ends with, and the release comes first on it, so such a file would
   silently shadow a system command.
6. Write `MANIFEST`, then `chmod -R a-w` the stage.
7. Rename the stage to `spira-releases/<sha>`. Any failure removes the stage; nothing
   partial is ever named by a sha.

### MANIFEST

Plain text, one record per line, sorted by path after the header:

```
commit <40-hex sha>
built <RFC 3339 UTC>
repo <home repo name>            (only when spira.home_repo is set; conf.sh reads it)
<path> <sha256>                  every regular file, bin/ included
<path> -> <link target>          every symlink
```

The `<path> <sha256>` shape is the one `spira/self-test.sh` and the old `make install`
already read, so a release made here passes the release's own self-test. `MANIFEST` does not
list itself. A tracked file whose path is a header keyword is a build refusal.

### verify

Passes only if all hold, and reports every failure, not just the first:

* `MANIFEST`'s `commit` is the directory's name;
* every listed file exists and hashes to its entry, every listed symlink points where it
  says, and no file or symlink exists that is not listed;
* nothing in the release is writable;
* the name-clash rule still holds;
* **every binary a unit template names exists:** in each `systemd/*` template, every path
  under the release that an `Exec*=` line names (after the release's own placeholders are
  filled) exists, and the program each one runs is executable;
* `bin/spira-lc`'s symbol table (`.symtab`) carries a symbol under `spira_lc::` (v0-demangled; `main` itself is inlined, its closures remain) and `sqlite3_step`, so a
  release built with function names stripped is refused;
* every runtime-tier program in `spira/deps.toml` resolves to an executable on the release's
  own PATH, and meets `version_min` from its store directory name when one is set
  (`deps_check`; files only, nothing is started; skipped with `--no-pre-activate`). For a
  release with a flake, a `provider = "spira-env"` row resolves instead in the `bin/` of the
  env that flake builds, linked in a scratch directory; the installed env link and
  `spira-env.prev` are untouched, and a failed build is a problem that leaves those rows
  unjudged. A release with no flake keeps the installed env, so its rows resolve on PATH;
* the release's own `spira/pre-activate.sh <release>` passes (skip with
  `--no-pre-activate`; a release that has none is a failure).

**pre-activate's environment (sp-vrn3v).** The dependency check and `pre-activate.sh` resolve
binaries against a PATH built from the release, so both run with `SPIRA_RELEASE` and `PATH` set from
the release **under verification** — `<rel>/bin:<rel>/spira:<spira-env bin>:<system dirs><tail>`,
the shape every unit runs with (`release_path_with_env_and_tail`; the env bin is under the
config's `HOME`, the box's own tool tail from `Config::path_tail`) — never inherited from the
caller. Before this, the child ran with whatever `PATH` the caller's
shell had; at cutover that was the old checkout's `spira-config`, which lacked
`path-tail`, and verify failed judging binaries that were never the release's own. Every
other inherited variable is left alone: only `SPIRA_RELEASE` and `PATH` are ever ambiguous
about which release they name.

### activate

`activate <sha>` switches the running system onto a verified release:

1. Check the MANIFEST (the file half of verify: cheap, and the one thing that makes a
   switch safe).
2. **Hotfix rule** (below). A refusal changes nothing.
3. Render every installed unit that comes from one of the release's templates, against
   `spira-releases/<sha>` — never `current`, so a unit states exactly what it runs. Any
   render failure is a refusal before anything is touched.
   Then, **before anything changes**, a release with `flake.nix` and `flake.lock` has its
   `spira-env` built into `~/.local/lib/spira-env` (every unit's tools), with `nix` from
   `$SPIRA_NIX_PROFILE_BIN`, and the env it replaces rooted at `spira-env.prev`. A failed
   build or root refuses with the link as it was. Every later failure points the link back.
   A build also writes `~/.local/lib/spira-env.source`, the sha256 of the release's `flake.nix`
   followed by its `flake.lock`, which `doctor` compares with the running release's; undoing a
   switch puts that stamp back with the link.
   `rollback` does the same for the release it returns to. A release without a flake skips it.
   A switch that stood with a changed env starts the background garbage collection install
   starts, without waiting for it, and no service is restarted for an env change.
4. Install the rendered files that differ (write `.new`, rename).
5. Swap `current` atomically (a symlink written beside it, renamed over it).
6. `daemon-reload`. Then, when the broker's unit is installed and the release ships
   `systemd/mosquitto.conf`, render it into the run directory (`release::broker`, the renderer
   the installers call too), before `unit-ensure` can. A rewrite restarts the broker in step 7
   with "its config changed", whatever its `Exec*=` lines say; a refusal to render, like any
   later failure, puts the old file back. `rollback` does the same for its target.
7. Restart each **service that is active, is not a oneshot, and whose inputs changed**: its
   unit text with the release root collapsed; the bytes of a program an `Exec*=` line runs;
   for a script, its inputs (below); or the config registry (`spira/conf.d`,
   `spira/conf.toml.d`). An `Environment=` line naming a release by sha makes `spira/` an
   input too. `spira/conf.d.index` and the two `spira/conf.d.*.generated.sh` files are left out
   of every comparison: they are derived from the registry. No previous tree to compare is a
   change.
   A script's inputs (`release::script_inputs`), taken from both releases, are the script,
   every file a `.`/`source` statement names, and every path written `<anchor>/<literal>`,
   followed through sourced files and named files that start with `#!`. An anchor is the
   file's own directory (`$(dirname "$0")`, `$(dirname "${BASH_SOURCE[0]}")`, either inside
   `$(cd "…" && pwd [-P])` with an optional literal suffix, or a variable that file assigns
   one of those) or `$SPIRA_HOME`. A directory is taken whole, and so is the one before an
   expansion or glob that cuts a literal short, except the anchor's own: `$HERE/$tool` names
   nothing. A computed source name, which includes one through a variable the file also assigns
   anything else, resolves only through a `# shellcheck source=<path>` line directly above it.
   Otherwise, or when a script cannot be lexed to its end, all of `spira/` is compared and the
   reason names the line that could not be resolved. Scripts are lexed by
   `spira_lint::lex::shell`.
   A process also restarts when it started under another release or still executes a binary
   whose bytes differ. A unit left running has its new file on disk for its next start. An
   active oneshot finishes its run from the old release, which is still on
   disk and still immutable, and its next start reads the new unit file. Inactive units are
   not started: that is their timer's job.
8. Check each restarted unit came up (after `--settle` seconds, default 3): `ActiveState`
   is `active`. If any did not, **roll back**: restore every unit file this activation
   changed, point `current` back where it was, daemon-reload, restart the same units, and
   exit 1 naming the unit that failed.
9. Record the activation in `$SPIRA_RUN/release/history`.

**Which units.** Every regular file in the systemd user unit directory
(`$SPIRA_UNIT_DIR`, else `$XDG_CONFIG_HOME/systemd/user`) that maps back to a template in
the new release's `systemd/`: a shared unit by its own name (`concierge.service`); a
per-instance unit `spira-<x>-<instance>.<service|timer>` to `spira-<x>.<service|timer>`; a
subscriber's `spira-sub-<name>-<instance>.service` to `spira-sub@.service`. Masked units
(symlinks) and units with no template are not touched. Installing a unit for the first time
and removing a retired one remain `systemd/install.sh`'s job; activation re-renders what
is installed. (Decided in sp-gkfg1, queue/DESIGN.md §8 D13: which units a host runs is host
policy with one reader, units.sh; a unit a release adds or retires is a design change whose
cutover steps run install.sh.)

**Render.** `systemd/render.py`'s rules, in Rust: every `@KEY@` is replaced; `%i` becomes
the instance name; a `spira-*.timer`'s `Unit=spira-<x>.service` gains the instance suffix;
the output is compared and written with exactly one trailing newline (what `install.sh` and
`unit-ensure.sh` write). Release keys come from the release: `SPIRA_HOME` and `SPIRA_PROD`
are `<rel>/spira`, `SPIRA_PROD_ROOT`, `SPIRA_REPO` and `SPIRA_RELEASE` are `<rel>` (every
service template sets `Environment=SPIRA_RELEASE=` and `Environment=PATH=` from it,
sp-31gtu), `SPIRA_PROD_COCK` is
`<rel>/cockpit`, and each `SPIRA_<X>_BIN` is `<rel>/bin/<its binary>`. Host keys
(`SPIRA_RUN`, `SPIRA_DB`, `SPIRA_INSTANCE`, `SPIRA_COCKPIT`, `SPIRA_DOLT_DATA`,
`SPIRA_SNAP_STALE_S`, `DOLT`) come from the
environment, else `spira.toml`, and `DOLT` from `PATH`. **A key a template uses with no
value is a refusal** naming the key and the template; render.py silently wrote an empty
string. **`SPIRA_PATH_TAIL`** is the one exception to that refusal (sp-c7b85): the box's own
tool-directory tail (`spira.path`, or its `SPIRA_PATH` environment override), appended after
`Environment=PATH=`'s system directories — empty when nothing is configured, which is the
ordinary case, not a refusal. `host_values` itself refuses (naming the entry) before
rendering anything when a tail segment resolves inside a release or a checkout. The other
keys an empty value fills are listed in `units.rs` `OPTIONAL_EMPTY`; `SPIRA_LC_STORE_PATH`
is one, and empty leaves `lc-serve.service` with no `ConditionPathExists=`.

**Live dwarves.** `activate.sh` refused while dwarves ran. Activation here never restarts an
dwarf (they are transient units with no file in the unit directory) and never restarts a
oneshot mid-run, and a dwarf's tools stay on disk in its release. So there is no guard.

A completed activation publishes the retained topic `release/active` with `{sha, at, restarted}`
and flushes it before the process exits. A publish that fails is logged and never fails the
activation. A failed activation publishes nothing. A rollback publishes the restored sha once it
is switched and recorded, including when it then reports units not up or a late config error.

### config delta

Every registry key is required and the typed config refuses unknown fields, so a release that
adds or drops a key cannot load the config that predates it. The release declares the change
in its own tree, as a fragment `spira/config-delta.d/<bead>.toml` (the round folds fragments into `spira/config-delta.toml`; the `config-delta-folded` lint refuses a branch that edits that file):

```toml
removed = ["spira.old_key"]
[spira]
new_key = 300
```

The delta is a fragment of `spira.toml` under the same schema: the tables and keys are written as
there, merged onto the one source at activation, and loaded by `spira-config`'s typed loader
over `spira/testlib/complete.toml` in the `config-delta` lint and when the release's delta is
read, so a value of the wrong type is refused there, naming the key. `removed` and `renamed`
stay lists because a merge cannot delete a key.

A fragment may set a key the base file already sets: its value replaces the base's and the
fragment owns the key from then on, so a second fragment with a different value is refused,
as are a table against a non-table and any conflict under `renamed`. The fold writes the
value over the base line, keeping its position and trailing comment. A `[replaced]` entry is
for values that must overwrite a live config at every activation; an ordinary key changed this
way is written only where the config lacks it.

A fragment may also set a key the base file lists under `removed`: the key is revived. The
merged delta adds it without removing it, and the fold writes the value and deletes the base's
`removed` entry. A key that any fragment removes stays removed. The round folds with the running
release's `batcher-cut`, so a branch relying on a revival lands only once a release with this
rule is running. A revived key, or one the activated release's registry declares, that an
earlier activation left to be removed is no longer removed.

A release that stops registering a scheduler task declares it `removed_tasks = ["name"]`: activation
drops that entry from the host's `spira.task_modes` before `current` moves. A host entry naming a task
the release's `SPIRA_TASK_MODES` default lacks and `removed_tasks` does not name refuses the
activation, naming the entry. A restarted unit must still be `active` after the settle time, or the
activation is rolled back.

A renamed config key is declared `[renamed]` with `"spira.old" = "spira.new"`, never as removed
plus added: activation carries the operator's value to the new key and drops the old one, and
`config-delta` refuses a delta that drops and adds a key pair differing only by a rename word.

`activate` (and `rollback`, from a record it kept) applies it with the flip:

1. Resolve it against the layers `$SPIRA_TOML` names, in memory, and run the **release's own**
   `bin/spira-config validate` on the result. A refusal names the key and changes nothing — an
   added key with no declared value is refused here, because the new release finds it missing.
2. Write the added keys (into the base layer; a key already set in any layer is the operator's
   and stays). The old release has not stopped yet, so nothing it needs is gone.
3. Flip `current` as above. If the switch fails, every layer is restored.
4. Remove the dropped keys, from every layer that has them.
5. Keep `$SPIRA_RUN/release/config-undo/<sha>`: the keys step 2 added and the values step 4
   dropped. `rollback` applies it the same way, validated by the release it returns to.

Edits are made on the TOML value, not the typed schema this binary links, which cannot know
the other release's keys. No instant satisfies both schemas when a release both adds and drops
a key; the exposure is the flip, not the deploy.

`activate` and `verify` hand over to the target release's own `bin/release` (same argv) when
another binary runs them and the target's files pass the manifest check; a target that fails it
is refused, and a release carrying no `bin/release` is handled by the caller's binary. A release
is therefore judged by its own code against its own registry. So `activate` resolves its own config
from the layers with the whole delta already applied (a scratch copy; the files in force are
untouched until step 2) — otherwise its registry refuses the keys `activate` is about to write.
It also reads its own registry, `<releases>/<sha>/spira`, with or without a delta: after a rollback
the caller's inherited `SPIRA_HOME` names an older registry, which refuses the keys added since.
A release with no `spira/conf.d` is refused.

After a successful flip `activate` runs the new release's own `bin/unit-ensure`, which installs
and enables the units the release adds (`switch` only rewrites units already on disk). Its
failure is an activation error, never a silent miss; the release stays active.

Once restarts have settled, a release that ships
`spira/claude-plugins/.claude-plugin/marketplace.json` has its own
`bin/spira-install --channel-plugin` run, which installs the `spira-sub` channel plugin into the
coding agent client (`spira-install` is run rather than linked: `install` depends on `release`).
It runs only when `spira/claude-plugins` differs in bytes from the release `current` named before
the switch, or there was none, or the two cannot be compared; otherwise the activation reports
the plugin unchanged. So a step that failed earlier is not retried by a later activation of the
same tree. Nor does `rollback` run the step: after rolling back across a plugin change, a later
activation can match the release rolled back to while the last install ran for another. In both
cases run `spira-install --channel-plugin` by hand.
A failure is a `release: WARN:` line and never undoes the activation; `doctor` fails until the
client lists the plugin. `install-tarball` does not run it.

Then, on an activation but not a rollback, the new release's own
`bin/spira-lc admin-ensure-indexes` runs under a 120 s bound, creating whichever window index
(`issues.updated_at`, `issues.closed_at`) the beads database lacks, and its answer is printed as
a `release:` line. Only an operator-ordered act changes what is installed: serve reports a
missing index and never creates one. It is skipped, with a line saying why, in system mode and
when `SPIRA_INSTALL_LC_STORE_CONSIDERED` is set, as install's phase 4.4 is. A failure is a
`release: WARN:` line and never undoes the activation: the content door serves without them.
`install-tarball` does not run it.

### Retiring a key or a task

`spira-config retire spira.<key> --bead <id>` and `spira-config retire --task <name> --bead <id>`, run in the worktree,
make every change below; its `--help` points here.

| Rule | Where it fires | What retire does |
| --- | --- | --- |
| The registry no longer declares the key | `config-delta` lint | deletes `spira/conf.d/<KEY>` (or `conf.toml.d`) |
| The delta names it | `config-delta` lint, activation | adds it to `removed` in `spira/config-delta.d/<bead>.toml` (`--bead <id>`) |
| The active release still registers the key | `gate fixture-config --base`, `work submit` | leaves this key's line in `spira/testlib/complete.toml`, and deletes the lines of earlier-retired keys that have left both the landing ref and the active release |
| A retired key is listed in `RETIRED_SPIRA_KEYS` | `no_key_leaves_the_registry_unretired` (spira-config/tests/validate.rs) | adds the `RetiredKey` entry to `spira-config/src/retired_keys.rs` (`merge=union`, so two retirements merge clean) |
| A retired task is named | activation | drops it from the `SPIRA_TASK_MODES` default and adds it to `removed_tasks` in `spira/config-delta.d/<bead>.toml` |

What retire cannot do is delete the code that reads the key or registers the task; it prints
that as left to the builder. That code, the registry file, the delta entry and the task drop land
in the one change. The fixture line is the only part that waits: while the active release
registers the key, every key is required (`spira-config/src/resolve.rs`), and `work submit`'s
reads gate refuses an early drop. No follow-up item is filed for it. The next retirement of a key
or task, or `spira-config retire --sweep`, after the key has left both the landing ref and the
active release deletes the line and names it under `changed:`. A key is swept only when
`RETIRED_SPIRA_KEYS` lists it and the tree, the landing ref and the active release all register
nothing for it; if either of the last two cannot be read, no line is deleted and the report says
which.

### Hotfix: activate an unlanded commit

`activate <sha> --hotfix "<reason>"` activates as above and records
`$SPIRA_RUN/release/hotfix` (`sha`, `reason`, `at`). `release status` prints
`RUNNING UNLANDED <sha>: <reason> (since <at>)` while it stands, and, once it has stood at
least `hotfix_alert_hours` (env `SPIRA_HOTFIX_ALERT_HOURS`, else `spira.hotfix_alert_hours`,
else 4), an additional `ALERT hotfix <sha> standing <n>h >= threshold <n>h` line
(sp-6p20x). Every consumer reads these two lines from `release status`'s own text rather
than re-deriving the age or the threshold: `doctor`'s `doctor_check_hotfix` (WARN on
`RUNNING UNLANDED` alone, FAIL once `ALERT` joins it), the cockpit ops pane
(`spira/cockpit.sh`'s snapshot carries them as `SP_HOTFIX_LINE` / `SP_HOTFIX_ALERT`;
`cockpit/health.sh`'s `hotfix_banner` renders them), and `watchtower` (files a bead once
per standing hotfix — `SPIRA_INCIDENT_REF=incident:hotfix-<sha>`, so incident.sh's own
dedup bumps a recurrence rather than piling up beads while the same one stands).

A later activation **without** `--hotfix`, while a hotfix stands, **supersedes it only if
the hotfix commit is an ancestor of both the new commit and `--landed-ref`** (default
`local/main`) in `--repo`. Otherwise it is refused, naming the hotfix, until the fix lands or
is rolled back. A second `--hotfix` replaces the first. `rollback` off a hotfix clears the
record; `rollback` onto a release that was activated as a hotfix restores it.

### rollback

`$SPIRA_RUN/release/history` is a stack, one activation per line
(`<sha> landed|hotfix [reason]`). `activate` pushes; `rollback` requires the top to be what
`current` names (otherwise the record and the system disagree, and it refuses rather than
guess), activates the entry below it, and pops. Beyond `current`, this and the hotfix record
are the only mutable state, and both live in `$SPIRA_RUN`.

### prune

Keep the newest `--keep` releases (else `$SPIRA_RELEASES_KEEP`, else
`spira.releases_keep`, else 5 (the shipped conf default is 10); about 120 MB each) by the MANIFEST's `built` time. Never
removed, whatever their age: what `current` names, the rollback target, a standing hotfix,
and any release named by a worktree git hook or by a live process's command line or
environment (a server left running may read its registry from a release by sha).
Stage directories whose builder process is gone are removed too. A release is made writable
before removal; one that still cannot be removed is reported, and prune exits 1.
`activate` runs the same prune after a successful switch; a prune failure warns and never
fails the activation.

### install-tarball

The public pipeline's own install (`spira/activate.sh`'s replacement): unpack a tarball
`spira/build-tarball.sh` built beside existing releases, swap `current` atomically, and
restart. It is a second, timestamp-named release lineage alongside `build`'s sha-named one
(DESIGN.md "install-tarball: differences from activate" below), and the two never share a
directory.

1. `<tarball>` must be `spira-<timestamp>.tar.gz` (or `.tgz`); the release name is the
   basename with the extension stripped — the tarball and the directory it unpacks to name
   each other, exactly as `build-tarball.sh`'s own NAMING section documents. A name that
   does not fit this shape is a refusal before anything is touched.
2. If `spira-releases/<name>` already exists it is not re-unpacked (releases are immutable,
   and this is the mechanism `deploy.sh`'s rollback depends on: re-running `install-tarball`
   against a tarball already installed is a cheap re-activation, not a rebuild).
3. Otherwise: extract into a staging directory beside the release dirs, confirm it produced
   the promised `<name>/` (a mismatch is a refusal, nothing is moved), **move it into place
   before marking it read-only** — renaming a directory into a different parent rewrites its
   own `..` entry, which needs write permission on the directory being moved, so a read-only
   source would make every install fail at the rename (`spira/activate.sh` chmods after its
   own `mv` for the same reason; sp-jsnbm found this the hard way, in this crate's own unit
   tests, before it ever reached a real install).
4. Atomically swap `current` (a temp symlink beside it, renamed over it — same mechanism as
   `activate`).
5. `daemon-reload`, then restart every **active** `spira-*.service` unit that is not
   transient. Best-effort: a `daemon-reload` or restart failure is a warning, not a refusal
   — `deploy.sh` already wraps the whole call in its own coarser-grained rollback.
6. Prune: keep the newest `--keep` (`cfg.keep`, the same key `build`/`prune` read)
   timestamp-named releases, newest name first (the name is the timestamp, so lexical order
   is chronological order), excluding whatever `current` now names. Best-effort, reported,
   never fails the install.

`--dry-run` reports the same three intentions `activate.sh --dry-run` printed and changes
nothing.

#### install-tarball: differences from `activate`

Kept deliberately close to `spira/activate.sh`'s own behaviour rather than upgraded to
`activate`'s stricter one:

- **Every active `spira-*.service` unit restarts, not only the ones whose `ExecStart`
  changed.** A tarball install has no prior release's rendered units to diff against — that
  diff is what `activate`'s unit-render step (DESIGN.md "activate") produces, and
  `install-tarball` never renders units at all (`install.sh --skip-build`, run separately by
  the caller, does that for the public pipeline).
- **A `daemon-reload` or restart failure is a warning, not a rollback.** `activate` rolls
  back the whole switch when a restarted unit fails to come up; `install-tarball` does not,
  because `deploy.sh` (its only caller) already wraps the call in its own rollback at the
  whole-deploy grain, and a public-pipeline install has no "previous unit files" to restore
  to in the first place (it never renders any).
- **No live-dwarf guard.** `spira/activate.sh` refused while dwarves were live
  (`SPIRA_ACTIVATE_FORCE=1` overrode it) — installing while dwarves held worktrees under the
  release directory destroyed in-flight work (scar: sp-s6hk). Under the "running system is a
  release" design (DESIGN.md's own Intent) a dwarf's worktree is never under
  `spira-releases/`, so there is nothing left to disrupt, and the same reasoning
  `activate`'s own "Live dwarves" section already gives applies here unchanged; the guard and
  its override are dropped rather than ported.
- **A bad tarball name or missing file is a refusal (exit 1), not a usage error (exit 2).**
  It is a domain refusal, like "no release `<sha>` in ..." from `verify::release_dir` — the
  crate's own convention (DESIGN.md "Contract": "`2` usage") reserves 2 for CLI
  argument-parsing errors, not for a malformed argument's content.
- **The prune keep default is `cfg.keep` (5), not `spira/activate.sh`'s own hard-coded 100.**
  Both still respect `SPIRA_RELEASES_KEEP` identically; only the unconfigured default moves,
  to the one the rest of this crate already uses (DESIGN.md "prune").
- **No cryptographic MANIFEST check.** `build-tarball.sh`'s own MANIFEST only hashes the
  shipped binaries, not every tracked file (`build`'s MANIFEST hashes everything) — the two
  are different, incompatible shapes, and `spira/activate.sh` never checked either. Verifying
  the tarball's own promise (a real commit exists, the binaries it lists are present) is
  `build-tarball.sh verify`'s job, run separately in the release workflow, not
  `install-tarball`'s.

### acceptance

**sp-ak7qm** (rewrite wave 3) moves `spira/acceptance-run.sh` and the library it sourced,
`spira/acceptance-lib.sh`, into this crate. Both scripts are deleted.

**Intent.** Before a release is published, prove on a genuinely clean machine that its
tarball installs, lands a bead end to end, and uninstalls. When a predecessor is given, also
prove that it upgrades from the predecessor, rolls back to it, and upgrades a populated,
aged install without losing state. The verdict is one line, and a git note on the tag records
it. A PASS has to mean the thing works. So every check reports what it looked at, and a check
that cannot look reports FAIL, never a pass.

**Acceptance is the release gate, not a per-landing check.** `acceptance.yml` fires on
`spira-release-*` tag pushes and on `workflow_dispatch`, never on a push to a branch: a
per-landing run costs 25-40 minutes and a runner VM each, and re-reports one unfixed defect
on every landing. The `gate-workflow` spira-lint rule fails a trigger on a branch or pull request.

It lives in `release` because it drives `install-tarball` and nothing else in the workspace
knows the release lineage. It also gets onto a clean machine for free. The acceptance workflow
takes the candidate tarball's own `bin/release` and runs `release acceptance`, so the
acceptance logic comes from the same commit as the artifact under test. Before, it came from
the tag's checkout, which was the same commit by another route.

```
release acceptance <tag> --scratch-repo <path> [--prev-tag <tag>] [--record]
                   [--notes-repo <path>]
                   [--agent <path>] [--waive-upgrade] [--tarball <path>]
                   [--prev-tarball <path>]
```

The flags keep the script's meanings (`--tarball`: phase A uses a local file and every deploy of
`<tag>` gets `deploy.sh --tarball`; `--prev-tarball` does the same for `<prev-tag>`;
`--waive-upgrade` clears any `--prev-tag` and skips B/C/D, and the note says so). The one new
flag is `--notes-repo`. Environment knobs are unchanged: `SPIRA_ACCEPT_CALL_SECS` (180),
`SPIRA_ACCEPT_ASSET_WAIT_SECS` (600), `SPIRA_ACCEPTANCE_FORENSICS`, `SPIRA_NOTES_REPO`,
`SPIRA_FORGE_REPO`/`GH_REPO`/`GITHUB_REPOSITORY`.

Exit `0` every check passed; `1` a check failed; `2` usage, or a failed prerequisite.

**Phases.** The same four, with the same check names, so a log from the script and a log from
the binary compare line for line. The prerequisites are the positive control of the tool lookup;
`dolt`, `git`, `gh` and `python3` on `PATH` (`install.sh` and `systemd/render.py`
still need python3); a working `systemctl --user`; and a git scratch repo. **A** checks the
positive control of the binary check, then acquires the tarball (a bounded wait for the forge
asset, sp-5olmi), stages it into the local release source, and runs `install-tarball`. It then
requires every native binary, runs `install.sh --skip-build`, and requires `ready.sh` to
exit 0. It files a probe bead, requires the builder predicate to be able to claim it, and
follows it through called, committed, closed-or-submitted and landed by ancestry on
`origin/<land ref>`. Before uninstalling it proves, on the box's real `systemctl --user`, that `cadence.sh set` never leaves a started fixture timer without a next elapse (a naive drop-in is the positive control, and a never-elapsing set must be refused and its drop-in restored). Finally it uninstalls and requires no `spira-*` unit to remain and the user unit directory to be byte-identical to its state before the install (an install that changed nothing is the positive control). **B**
installs `<prev-tag>`, snapshots the unit set, runs `deploy.sh --allow-draft <tag>`, and
starts every oneshot. It requires the `.tags/<current>` sidecar to name `<tag>` and
`SPIRA_PROD` to point into the releases directory. **C** runs `deploy.sh <prev-tag>`, starts
the oneshots, and requires the unit set to equal B's snapshot. **D** installs `<prev-tag>`
over the surviving state, seeds beads and statutes, writes an operator override
(`SPIRA_CHECK5_MAX_FILE`, a key conf.sh honours), starts the world, and deploys `<tag>`. It
then requires bead and memory counts to be preserved, `doctor` to exit 0, the override to
survive, no unit to fail within 2 min, and the world to be live, and requires a second probe
bead to land. The forced rollback must either succeed with a live world or refuse and name
the migration.

**Schema.** Each check prints `  ok    <name>` or `  FAIL  <name>: <reason>` on stdout and
writes one JSON line to `<forensics>/checks.jsonl`:
`{"phase","check","verdict":"ok"|"fail","reason"?,"ts","elapsed"}`. The first failure in a
phase takes a forensics snapshot, `<forensics>/NN-first-fail-<phase>/`, and the end of the
run takes one too. A snapshot holds the timers, unit status, per-unit journals, the
store's list, claim view and probe, the run dir, the instance config directory, the scratch repo's refs, `ps`,
`free` and `df`. A forensics failure never changes the verdict. The summary is
`<pass> passed, <fail> failed`, followed by `verdict: PASS|FAIL  tag=<tag>  date=<rfc3339>`.
The note on `refs/tags/<tag>` under `refs/notes/acceptance` has this form:

```
PASS|FAIL
<rfc3339> <tag>  <n> passed, <m> failed
sha256:<hex> tarball:<name>            (when a tarball was acquired)
aged-install from=<prev>: PASS|FAIL    (when a predecessor was tested)
upgrade phases waived by operator      (when waived)
```

**The store is the installed release's.** Every probe, seed, count and snapshot read goes
through `spira-lc` on the release's launcher environment; the run starts no `bd`. So a
predecessor must have the content writer: acceptance accepts the previous release only.

- A probe is filed with `content create`, so the filing contract judges its labels and body.
  `create-bead` is then polled until the row exists.
- "Claimable" is `spira-lc claimable` offering the probe to a builder, or its history showing a
  builder already claimed it, which takes it out of the view.
- The closed seed is closed with `spira-lc close`: the content door refuses its own `close`.
- A seed's lifecycle row is read with `show`. A row nothing has moved has no history.
- A seed the store did not take is a FAIL, so the counts are never compared over nothing.
- The installed instance's `db` is `$HOME/.local/share/spira/db`.
- The installer's answers include `metrics_flush_minutes` and `gate_target_cap_mib`: typed keys with
  no registered default.

**Structure, where the script had text.** The `acceptance-run` spira-lint rule held the
script to about 55 textual invariants, because the script ran for real only on a clean
machine. In Rust each one either is structural or is a unit test:

- There is one `tool()` constructor for `deploy.sh`, `uninstall.sh`, `world.sh`, `doctor`
  and every `conf.sh` read. So "every call runs under `_ci_deploy_env`" has no other way to
  be written.
- There is one `deploy_tag()` that always passes `--allow-draft`.
- There is one `start_sentinel()` that resolves the instance-suffixed unit from
  `list-unit-files`.
- There is one probe-bead routine shared by A and D, labelled `acceptance,<plan>,<scope>,repo:<scratch>`.
- The override key is a constant, and a test checks it against `conf.sh`'s `SPIRA_CONF_KEYS`.

Tests run the whole run, all four phases, against a fake `Host` and a fake clock. They cover
a PASS, each class of FAIL, and the waiver.

**Decisions** (behaviour dropped or changed, deliberately):

1. **The `release` that installs a tarball is this binary itself** (`current_exe`), not
   `${SPIRA_RELEASE_BIN:-release}` from `PATH`. On a clean machine nothing had put a
   `release` on `PATH`, so the bare name could not resolve there.
2. **Everything the release runs gets the release's launcher environment**:
   `SPIRA_RELEASE=<releases>/current` and `PATH=current/bin:current/spira:$PATH`. That covers
   `install.sh`, `ready.sh`, `deploy.sh`, `uninstall.sh`, `world.sh`, `doctor` and the
   `conf.sh` reads. The script put only `current/bin` on PATH, and only for the last four. It
   then called `deploy.sh` and the others by bare name (sp-gypjk), but they live in
   `current/spira/`, which that PATH never reached. `install.sh` ran on the caller's own PATH
   and so could not resolve `doctor` or `spira-config`. Both are phase A FAILs on
   local/main: `release: command not found`, then `uninstall.sh` exit 127.
3. **`conf.sh` is read from the release under test** (`current/spira/conf.sh`), not from
   the checkout the script sat in. There is no checkout: a release is the only thing that
   runs.
4. **`--notes-repo` replaces the script's own checkout** (`$HERE/..`) as the repository the
   note is written to and the forge repo is derived from. It defaults to
   `$SPIRA_NOTES_REPO`. **`--record` with neither is a usage error (exit 2)**, where the
   script always had a checkout to fall back on.
5. **A count that cannot be read is a FAIL.** A `list | count || printf 0`
   read an unreadable store as 0 both before and after the upgrade, and 0 ≥ 0 passed. Now
   phase D fails when it cannot count. The same applies to a `SPIRA_RELEASES` that the
   release conf does not yield: phase B's sidecar check no longer guesses
   `$HOME/spira-releases` in its place.
6. **The per-step `$TMP/*.log` tee copies are dropped.** `$TMP` was removed at exit, so no one
   could ever read them. Tool output streams to stdout, as it did through `tee`.
7. **The default forensics directory outlives the run.** It is a `mktemp`-style directory of
   its own, not `$TMP/forensics`, which the script deleted at exit while printing its path.
8. **`journalctl --since`** carries an explicit `UTC`. The script passed a UTC wall time
   that journalctl read as local time.
9. **JSON is parsed with serde_json.** The script parsed it with inline python. A reply that
   cannot be parsed still counts as "not claimable" or "not finished", as before. Every reader
   parses **stdout alone**, which is the script's `2>/dev/null`. The first cut appended stderr
   to stdout, and in a real run a bd warning after the JSON turned a claimable probe into a
   FAIL.
10. **Unit lists are read with `--plain`.** Without it, `systemctl list-units --state=failed`
    prefixes a failed unit with `●`. The script's `awk '{print $1}' | grep '^spira-'` then
    dropped exactly the units it was looking for, so the phase D crash-loop check passed
    vacuously.

### session-hook

**sp-7jr34** (rewrite wave 6b) moves `spira/install-session-hook.sh` here. The script is
deleted.

**Intent.** The coding agent client's `SessionStart` hook and status line are registered in
its own settings file, outside every checkout — no landing gate can see that file and nothing
that lands can fix it. Exactly one Spira entry for each must ever be registered, addressed so
that it keeps working across every future release activation without being re-registered.

**THE DEFECT THIS BEAD FIXES (P0, found in the bead's own comments).** The script computed its
registered command from `SPIRA_HOME`, which a release activation sets to that release's own
sha-pinned directory (`spira-releases/<sha>/spira`, never `current` — DESIGN.md "activate":
"never current, so a unit states exactly what it runs"). `install`'s own idempotence only
stripped a command byte-identical to the CURRENT invocation's own path, so every activation
registered a command the next activation's `install` did not recognise as "ours" — 27 had
accumulated before this was found, and the same shape was found again, once, in the course of
fixing it (a leftover bare sha-pinned entry the hand-fix had missed) — proof the fix must
recognise every earlier form, not just exact matches. Every one of the 27 exited 1: a hook
registered as a bare path runs under the CLIENT's own environment, which does not carry the
launcher's PATH, so `conf.sh` could not find `spira-config` and failed closed. The status line
had no installer at all and was wired by hand into the identical broken shape.

**The fix.** The registered command is always addressed through `<releases>/current` — never a
sha directory — and is SELF-CONTAINED: `env SPIRA_RELEASE=<releases>/current
PATH=<release_path_with_tail> <releases>/current/spira/hooks/session.sh` (and the same for
`bin/ctx-meter line --run <runtime dir>/spira-ctx-meter --metrics '<endpoint>'`, as `statusLine`; the
meter reads no configuration, so its command names no `SPIRA_TOML`, and `status` calls an older
`bin/ctx-meter` registration STALE). It carries its own environment regardless of what invoked it,
so it no longer matters which release's `install-session-hook.sh` — now `release
session-hook` — happened to run it. "Ours" is recognised by a command SUFFIX
(`spira/hooks/session.sh` / `bin/ctx-meter`, and the retired `spira/ctx-meter.sh`, which `install` converges and `status` calls STALE), not by exact match, so `install` converges
any number of earlier forms — sha-pinned, bare "current", wrapped or not — to exactly one
entry, on both `hooks.SessionStart` and `statusLine` (a test plants three sha-pinned entries
plus a bare "current" one and asserts `install` leaves exactly one:
`session_hook::tests::three_activations_converge_to_one`).

**Why `install`/`status` need a release and `uninstall`/`prune` do not.** Only `install` and
`status` need to construct the canonical command, which needs the releases directory
(`Config`). `uninstall` and `prune` touch only the settings file and recognise entries by
suffix alone — resolving `Config` for them would refuse an uninstall on a box whose releases
directory cannot be found, which is exactly the state an uninstall may be reached from. `main.rs`
resolves `Config` only inside the two branches that need it.

**The `current`-or-`SPIRA_RELEASE` fallback** (`release_root_for_session_hook` in `main.rs`).
`install`/`status` prefer `<releases>/current` when `Config` resolves AND that path actually
exists — production's own shape, where a release rotates and `current` never does. When
either is untrue (no `spira.toml`/`SPIRA_RELEASES` at all, or a releases directory with no
`current` link yet), they fall back to `$SPIRA_RELEASE` itself as the release root directly,
with no `current` join. This never fires in production; it fires in an environment with
exactly one release and no rotation at all — `concierge.sh start`'s own test fixtures, and
`testenv`'s synthetic per-run release — where "through `current`" has no meaning to begin
with, and refusing to register anything would be strictly worse than addressing the one
release that exists.

**What is kept vs. dropped, against the script:**

* Same four verbs, same `SessionStart`-only, no-matcher registration, same `PostCompact`
  retirement (a stale registration from before `SessionStart`'s own `source=compact` was known
  to cover it), same `prune <substring>` as the deliberate, one-at-a-time way a foreign entry
  is removed.
* **`statusLine` is now managed too** (bead requirement 1) — the script never touched it; it
  had been wired by hand into the exact shape that broke. `install` refuses (changing nothing)
  when either the hook or the meter file is not an executable file — a registered command that
  does not exist is a hook error at every session start, worse than one still absent.
* **The settings document round-trips through `serde_json` with `preserve_order`** (the
  crate's `Cargo.toml` opts the whole workspace build into the feature — additive, changes no
  other crate's correctness, only the order `Value` iterates and serialises in), so a rewrite
  of the operator's live settings file does not reshuffle every other key into alphabetical
  order. The python script preserved order by construction (a plain `dict`); `BTreeMap`-backed
  `serde_json::Map` would not have.
* **Backup and atomic write are unchanged**: `<path>.spira.bak` written only when the prior
  content differs from what is about to be written, `write_atomic` (temp file, `rename(2)`).

**Requirement 3's own test.** `release/tests/session_hook_minimal_env.rs` builds a real release
fixture (a freshly-built `spira-config` binary, the checkout's own real `spira/`), runs
`session.sh` and the `ctx-meter` binary (`ctx-meter/tests/as_client.rs`) through the REGISTERED COMMAND `session_hook::install` writes,
under `env -i HOME PATH=/usr/bin:/bin` — the client's own minimal environment, never the
launcher's — and asserts `rc=0` and non-empty output. A second test runs the OLD, unwrapped
bare-path form under the same minimal env and asserts it FAILS, so the first test's pass is
known to be about the fix and not about a fixture that would have passed either way
(law-absence-needs-a-positive-control).

### intake

**sp-7jr34** (rewrite wave 6b) moves `spira/install-intake.sh` here. The script is deleted.

**Intent.** A systemd alert template's `OnFailure=` reaches a human (Pushover); a drop-in adds
a second `ExecStart=` that also files the event as an incident bead, so it becomes work with an
identity instead of a notification that scrolls past. A drop-in survives the alert template
being re-rendered by its own repo's deploy, which an edit to the unit file itself would not.

**No default glob.** `SPIRA_ALERT_GLOB` names the caller's own alert units (a `find -name`
pattern); unset, every subcommand is a deliberate no-op (prints why, exits `0`) — a default
would be one box's inventory, and the wrong one would silently wire nothing while reporting
success. On this host it is unset today, so `intake` is presently inert in production; the
mechanism is exercised end-to-end by this crate's own tests with a planted template.

**Kept from the script, unchanged in shape:** the drop-in filename and content
(`50-spira-intake.conf`, a second `ExecStart=-<incident.sh> systemd %i`, the leading `-` so a
failure here cannot fail the alert), writing only the templates whose drop-in would actually
change, a `daemon-reload` only when something changed, and the post-write verify against
`systemctl --user cat <template>@probe.service` (a template's own always-nameable instance,
so `cat` can show the merged unit including the drop-in without that instance ever running).
`find` is still shelled to (behind a [`intake::Templates`] trait, so tests never run a real
one) rather than reimplemented, because `find -name`'s glob (`*`, `?`, `[...]`) is exactly what
`SPIRA_ALERT_GLOB`'s own documentation promises and a hand-rolled matcher is a second place for
that promise to drift from what it actually does.

**The `Systemctl` trait gained one method, `cat`** (`systemctl --user cat <unit>`), for this
verify step alone — `activate`/`rollback`/`install-tarball` never call it.

**Needs no `Config` at all** — only the systemd unit directory
(`config::unit_dir_from_env`, the same fallback chain `Config::resolve` uses for its own
`unit_dir` field, pulled out to a standalone function precisely so `intake` is never coupled to
the releases directory resolving, which it has nothing to do with).

### vm-repro

`release vm-repro <bead>` is the round VM's own sequence for one member, run on the host, for
anyone who sees a member red only on the VM and needs to know whether the build path is why.

1. Resolves `spira/<bead>` in `--repo` (the branch is always named: a bare `HEAD` is the
   harness's own) and adds a detached worktree of that tip at `$SPIRA_RUN/worktree/vm-repro-<bead>`.
2. `cargo build --profile release --workspace --config profile.release.incremental=false` in it,
   with the compile pool (`spira-admit`) and the shared cache wired as a dwarf's cargo gets them;
   a missing piece is said at the top of `build.log` and the build goes on.
3. The tree's own `testenv --mode parallel --artifacts <tree>/target/release --suites L
   --deadline 600 spira/<bead> <repo>`. `L` is `--suites`, topped up so it holds a sim-lane suite
   (its install runs in a second container, which a run without one never exercises) and a suite
   outside the sim lane; each addition is printed.
   With no `--suites`, `L` is the suites the bead's newest round last recorded red (`PassRed`
   `red_suites`, read with `spira-lc list --batches`; one the tree lacks is said and skipped),
   topped up the same way; if none are recorded or the read fails (said), just those two. A tree with no `spira/test-*.sh` is left to testenv.
4. Prints testenv's `VERDICT` line, the lanes and suites that actually executed, and one outcome:
   `REPRODUCED` (a failure; with `--was VERDICT[:STEP]`, the same verdict and step), `NOT REPRODUCED`
   (the same selection passed, or failed differently) or `NOTHING TESTED` (every suite skipped).
   Keeps `build.log` and `testenv.log` in `$SPIRA_RUN/vm-repro/<bead>/`.
5. Removes the worktree on every exit, and one left by a killed run before it starts.

Exit `0` GREEN, `1` RED, `3` FAULT (a failed build is `VERDICT FAULT reason=build`), `2` usage.
A GREEN line over a failing exit, or the reverse, is a FAULT.

It runs with no inherited environment: `PATH` (the release's directories, then `spira.path`,
the pinned tool environment and `~/.cargo/bin`), `SPIRA_RELEASE` (the release this binary runs
from, or `--release`) and `SPIRA_TOML` (as `spira_config::process::spec` reads it; unset is a refusal) are its own;
only `HOME` is required of the caller.

## Layout

| module | what |
|---|---|
| `workspace` | `expected_bins(tree)`: the workspace's `[[bin]]` names from its own manifests |
| `manifest` | write, parse and check `MANIFEST` |
| `config` | resolve the releases dir, run dir, keep, unit dir and host keys |
| `build` | archive, cargo, bins, clash check, MANIFEST, read-only, rename |
| `verify` | the checks above |
| `spira_env` | build, root and restore the release's tool env, and start the background nix collection (`GcPlan`) that removes superseded ones (shared with `spira-install`) |
| `units` | installed-unit ↔ template mapping and the renderer |
| `systemctl` | the `Systemctl` trait; the real one runs `systemctl --user` (`$SPIRA_SYSTEMCTL`) |
| `git` | the `Git` trait (resolve, archive, is-ancestor) |
| `activate` | activate, rollback, the hotfix rule, history, status |
| `prune` | prune |
| `install` | `install-tarball`: unpack, swap, restart, prune a timestamp-named release |
| `acceptance` | `release acceptance`: the release acceptance run (phases A-D), its checks, forensics and note |
| `session_hook` | `release session-hook`: the client's `SessionStart` hook and `statusLine` |
| `intake` | `release intake`: systemd alert templates wired to `incident.sh` via a drop-in |

Unit tests run activation and rollback against a fake `Systemctl` and a temporary unit
directory; `install-tarball` against a fake `Systemctl` and a fake `Unpack` (no real `tar`);
`intake` against a fake `Templates` (no real `find`) and the same fake `Systemctl`.
`session_hook`'s JSON transformation is pure and needs no fake at all; one further test
(`release/tests/session_hook_minimal_env.rs`) runs the real `session.sh`
and, in `ctx-meter/tests/as_client.rs`, the built `ctx-meter` through the registered command (sp-7jr34's own requirement 3). Nothing in a test
touches the host's systemd, a real tarball, or a real `bd`/`git`.

## Callers

`queue land-local` builds (`--bin-dir`), verifies and activates every landing of the harness
while a release is in force, and `queue rollback-local` verifies and re-activates the previous
round's (sp-gkfg1, queue/DESIGN.md §8 D13); `skew.sh refresh` in release mode builds,
verifies and activates the checkout's head. The Makefile's `install` target is deleted.

`spira/build-tarball.sh` remains for the public pipeline only (sp-jsnbm keeps it bash: it
produces the tarball this crate's `install-tarball` consumes, a separate concern from
unpacking one): the GitHub release workflow builds its tarball with it
(`.github/workflows/release.yml`, `make dist`, `acceptance-local.sh`). `install-tarball`
replaces `spira/activate.sh`, which is deleted: `deploy.sh` (`SPIRA_ACTIVATE_SH`, default
`release`, now takes `install-tarball` as its own first argument),
`release acceptance` (which runs its own binary's `install-tarball` with `SPIRA_RUN` as a
sibling of the releases dir — DESIGN.md "install-tarball" resolves `state_dir()`
unconditionally; sp-ak7qm replaced acceptance-lib.sh's `_install_from_tarball`) and
`install.sh`'s own messages. `release acceptance` replaces `spira/acceptance-run.sh` and
`spira/acceptance-lib.sh`, which are deleted: `acceptance-ci.sh` (acceptance.yml) and
`acceptance-local.sh` run the candidate tarball's own `bin/release acceptance`. `systemd/render.py`
remains for `install.sh` and `unit-ensure.sh`, which own unit membership.

`release session-hook` replaces `spira/install-session-hook.sh`, which is deleted: every
former bare-name caller is repointed — `concierge.sh`'s `start` (no longer overrides
`SPIRA_HOME` first: the registered command is addressed through `current` regardless of which
release's `concierge.sh` runs it, so there is nothing left to override), `install.sh`'s and
`systemd/install.sh`'s own phase 5, `spira/owned.sh`'s `_session_hook_status`, and
`spira/uninstall.sh`'s removal step. `cockpit-ensure.service`'s `ExecStartPre` is repointed to
`@SPIRA_PROD_ROOT@/bin/release session-hook install` (was `@SPIRA_PROD@/install-session-hook.sh
install` — `@SPIRA_PROD@` is the sha-pinned `spira/install-session-hook.sh` is deliberately no
longer addressed by, DESIGN.md "session-hook"). `release intake` replaces
`spira/install-intake.sh`, which is deleted: `install.sh`'s own phase 5 and
`spira-ops.service`'s `ExecStartPre`, repointed the same way to `@SPIRA_PROD_ROOT@/bin/release
intake install`. `spira/uninstall.sh`'s ALERT DROP-INS step never called
`install-intake.sh` (it removes each drop-in file directly, by the paths `owned.sh` names) and
needed no change beyond its own comments.

## Not this bead

Launchers that set PATH (sp-31gtu, sp-gypjk).

## Build IO (sp-z61hj)

`release build` without `--bin-dir` compiles through the box's sccache
(`spira-config/DESIGN-build-cache.md`): absent sccache is an error, `SPIRA_BUILD_CACHE=off`
opts out loudly. The target is passed as `--target-dir`, never `CARGO_TARGET_DIR` (sccache
hashes every `CARGO_*` variable, so an env target would give every release its own cache
keys), and a caller's `CARGO_INCREMENTAL` is removed.


## The release machine

A release moves `cut` → `accepted` → `published` → `activated`, and `activated` → `rolled_back`
when `release rollback` moves `current` off it; a rolled-back release may be published again. `build`
records `cut`, `verify` records `accepted`, `activate` records `published` before it switches and
`activated` after, and `rollback` records `rolled_back` on the release it left. Each move is an
event with a reason in `$SPIRA_RUN/release/machine/<sha>.json`; an illegal move is refused naming the
state, and a failed write fails the command. A release built before the record existed is backfilled
through the earlier states, each event saying so.

`release status --json` prints `current` and every recorded release, newest first, with its state,
reason, age and events — the record read back and nothing else. The `release-state-readers` lint
keeps operator tooling off the history, hotfix and machine files.

The batch machine carries the matching states: `GREEN` → `LANDING` (the ref has not moved) →
`DEPLOYING` (the ref moved, members marked) → `LANDED`, with `LandAborted` returning to `GREEN` and
a deploy fault landing the batch with the fault in its reason. The landing callers still use the
direct `GREEN` → `LANDED` move; they move over, and the machine moves into the lifecycle store, once the
write path is measured to have room for it.

### round-recert

`round-recert --batch <id> --repo <repo>` drives one certification pass of an open round, so a
watcher's `RUN:` can re-certify a round nobody is driving. It is a `[[bin]]` of this crate (a `RUN:`
program must be a bare name in the release's `bin/`) and also `release round-recert`.

1. `queue round status <repo>` must list `<id>` with a phase that has not ended; otherwise it is
   refused naming the state (`round r is landed, not open`, or `not open in <repo>` with the open
   rounds). Nothing is started.
2. The unit is `round-recert-<id>`. `systemctl --user is-active` says a driver is already running:
   the unit is reported and nothing starts. Otherwise `systemd-run --user --collect` starts this
   binary as `--drive` in that unit and the verb exits `0` printing `started <unit>`: the caller's
   deadline covers starting the pass, not the pass, and a restart of the caller does not end it.
3. `--drive` certifies with `queue round certify <id> <repo>` and, only on exit `0`, lands with
   `queue round land <id> <repo>`: the verbs the rounds loop calls, so the archive ref and mail are
   the landing's own. A held queue lock, an unanswered deadline or an unreachable lifecycle is
   waited out, not a verdict. It reports landed only when land exits `0` (or `3`, landed with its
   release not activated) and the round has left `queue round status`; a red or incomplete
   certify leaves the round open and the unit exits `1`. The `is not green:` line names certify's
   red steps, else its `fault=` line (`FAULT …` before `over-cap …`/`capacity …`); with neither,
   it carries certify's last `queue.sh …:` line.

It does not clear the rounds loop's pause after a landing; that stays the loop's own. The certify lock is the guard against a second certify of the same batch, whoever started it.

# spira (the shell layer)

The `spira/` directory holds the part of the harness that is not compiled: shell scripts, git and agent
hooks, the configuration key registry, and the data files that Rust programs read at run time. A release
ships this directory unchanged beside `bin/`, and every unit puts both `<release>/bin` and `<release>/spira`
on `PATH`, so a script and a binary are both invoked by bare name.

Most scripts here are one of three things. A **shim** resolves configuration and then hands over to a Rust
binary of the same name. An **operator tool** is run by a person at a terminal and by nothing else. A
**helper** is started by a Rust program, a workflow or another script for one narrow job. The tables below
say which is which, and name the caller of each.

This document covers the files directly under `spira/` plus `hooks/`, `metrics/`, `testenv/`, `testlib/`,
`claude-plugins/`, `wiki-hooks/` and the data directories. The simulator (`spira/sim`), the runes, the
statute texts and the mail templates are described elsewhere. For how this layer fits around the Rust
programs, the units and the CI workflows, see
[scripts, units and workflows](../docs/components/scripts-units-and-workflows.md).

## How a script finds its configuration

Two files are sourced by almost every other script.

| File | What it does | Sourced by |
|---|---|---|
| `conf.sh` | Resolves configuration into shell variables. It sources the generated key allowlist, refuses when `SPIRA_TOML` does not name an existing file or `spira-config` is not on `PATH`, then evaluates the output of `spira-config resolve --sh-all` and `spira-config env-bootstrap --sh` and exports a fixed list of keys. It also defines `spira_config_set` and `spira_config_unset`, which write the config file through `spira-config`. | `lib.sh`, every shim, `rule.sh`, `cockpit.sh` |
| `lib.sh` | Sources `conf.sh`, creates `<run>`, and defines about 170 shell functions (repository map lookups, rune lookups, capacity pause, branch and worktree removal, counters). Most bodies are one-line calls to a Rust binary (`strand`, `spira-claim`, `spira-lc`, `hel`, `queue-helpers`); the functions that still have a real body are listed in `spira-lint/lib-sh-shims-allow`. | `concierge.sh` and about thirty scripts in this directory; a few Rust seams run one function through `bash -c` |

The config file is the only source of a registered key's value, and that rule is applied inside
`spira-config`, not in shell: an environment variable of the same name does not override the file, and a
key the file does not declare is refused, not defaulted. The environment only names the file (`SPIRA_TOML`).

## Configuration generation and the key registry

| File | What it does | What calls it |
|---|---|---|
| `conf.d/` | The key registry: one file per configuration key (672 files), named for the key. Each holds `TYPE=`, `GROUP=`, `DOC=`, optionally `SCHEMA=` and `MAX=`, and a `DEFAULT` heredoc with the shell default statement. | `spira-config` (at run time), `conf-gen.sh`, `spira-lint` |
| `conf.toml.d/` | Registry files for the three keys that exist only in `spira.toml` and have no shell variable. | `spira-config` |
| `conf-gen.sh` | Regenerates `conf.d.keys.generated.sh` (the allowlist) and `conf.d.defaults.generated.sh` from `conf.d/`. Refuses to write an empty allowlist. Both outputs are untracked. | `conf.sh` (when an output is missing or older than the registry), `build-tarball.sh`, `testenv`, the round VM run |
| `conf.key-history` | Every key name the harness has ever used, one per line, so a retired name is recognised rather than read as a typo. | `spira-config`, `spira-lint`, `rebase-stale` |
| `config-delta.toml`, `config-delta.d/` | The keys a release adds to or removes from the operator's config file at activation. A change adds its own file under `config-delta.d/`; the release tool folds them into the main file. | `release` (activation and `config-stage`), the gate's `fixture-config` step, `batcher-cut` |
| `configure.sh` | Writes a first `spira.toml` for a new installation: asks about the few keys whose default is likely wrong (production path, dwarf limits, Loom address) and writes the rest as comments. Never overwrites an existing file. | operator; `spira-config` tests |
| `ci-config.sh` | On a hosted CI runner, writes a resolvable config to the runner's temp directory by filling the empty keys of `testlib/complete.toml`. | `gate.yml`, `testenv-image.yml` |
| `testlib/complete.toml` | The complete fixture config: every registered key with a fixture value. Lints and gate fences resolve against it, never against the operator's file. | `lint-staged.sh`, `ci-config.sh`, the gate's `fixture-config` step, crate tests |
| `cadence.sh` | Overrides how often an installed timer fires by writing a systemd drop-in, then verifies the timer has a next elapse (`list`, `show`, `set`, `clear`, `verify`). | operator; `release acceptance` phase A |
| `overrides.sh` | Applies, lists and checks operator overrides held against a production checkout (`apply`, `list`, `doctor`). | `skew` (after a refresh), `spira-runtime`, `doctor` |

## Gate helpers

The gate itself is the `gate` binary and its step list is the repository's `gate.steps`. These scripts are
the entry points and helpers around it.

| File | What it does | What calls it |
|---|---|---|
| `gate.sh` | Shim for `gate <branch> [repo]`. Stays the parent process rather than `exec`, because process scans match this script's path on the command line. Exits 75 when `gate` is not on `PATH`. | `gate-run`, `landing-pass`, `queue`, the gate worker task, the repository map's gate column |
| `gate-run.sh` | Shim for `gate-run`: runs the gate detached and reports in bounded slices. | `dwarf`, `landing-pass`, `cockpit-collect` (process scan) |
| `gate-check.sh` | Shim for `gate-check`. | no caller found |
| `gate-diag.sh` | Shim for `gate-diag <results-root>`: prints the failing lines of each red suite. | `testenv`, `gate.yml` |
| `gate-retry.sh` | Re-runs a failed batch's red suites once, serially. Red twice fails; red then green passes and marks the suite flaky with a workflow warning. Skips the re-run when too many suites are red. | `gate.yml` |
| `gate-sweep.sh` | Removes stale `.gate.<repo>` worktree registrations from a repository, skipping any whose lock is held. | `gate` (before it takes its lock) |
| `gate-locks.sh` | Reports each gate lock file as held, free or stale, resolving the real holder from the `.lock.holder` file. | operator; `gate` tests |
| `gate-timing.sh` | Appends one tab-separated row per finished run to the batch timing ledger. | `testenv` |
| `pass-rate.sh` | Reads that ledger and reports gate passes per landed round (`check`, `watch`, `health`). | no caller found; the `watch.pass_rate` runtime task computes the same figure |
| `yield.sh` | Records each gate verdict and classifies reds as defect or gate fault (`record`, `pass`, `classify`, `report`, `show`, `list`). | `gate` (records), operator (reports) |
| `escape-classify.sh` | Classifies a red suite that a round attributed to a member as a mapping gap, gate gap, environment gap or flake, and keeps a census. | `batcher-cut`, the batcher and escape-census runtime tasks |
| `unit-tests.sh` | Runs the Rust unit tests of the crates a diff affects, from the crate list `testenv` leaves in `target/unit-tests.crates`. | `testenv --suites unit-tests` |
| `target-clean.sh` | Makes a reused cargo target directory safe for a tree: cleans the workspace crates whose bytes differ from the recorded tree, then records the tree (`<root>`, `--release`, `--stamp`). | `unit-tests.sh`, the build-directory lease in `spira-config`, `queue`, `gate` |
| `coverage-round.sh` | For a green round, writes `coverage.json` and `coverage.txt` into the results directory and keeps the report for the next delta. Always exits 0. | the round VM run (`round-vm`) |
| `plan-matrix.sh` | Regenerates the untracked coverage matrix under `docs/test-plan/` from the catalogues, suite headers and suite timings. | `batcher-cut` |
| `suite-coverage-json.sh` | Emits every suite's tier and coverage header as JSON, read through `suite-select header`. | `coverage-round.sh`, `plan-matrix.sh`, `plan-lint.sh` |
| `tsd-timings-json.sh` | Emits per-suite median wall time as JSON, or `{}` on any failure. | `plan-matrix.sh` |
| `plan-lint.sh` | Checks that every shell suite declares a tier and coverage and that every use case has a covering suite (`--check`, `--gaps`, `--orphans`). | no caller found |
| `suite-covers.sh` | Header-parsing functions, marked retired in its own text. | no caller found |
| `testenv-guard.sh` | Sourced prelude that bails out when a suite requiring the test container runs outside it. | no caller found (the tree has no shell suites) |
| `testdb.sh` | Sourced library that creates, seeds, resets and drops a throwaway bead database for a test. | `testenv` (baseline fixture), `dwarf` teardown, the test image |
| `tsd-ingest.sh` | Pulls a CI gate run's time-series rows into the local `<run>/tsd/` tree, once per run id. | `gate-check` |
| `tsd-query.sh` | Queries over the time-series families: baselines, rates, percentiles, grouped counts. Delegates to `tsd-read` for families the metrics store holds and to DuckDB for the rest. | `escape-classify.sh`, `tsd-timings-json.sh`, `suite-select`, `cockpit-collect`, runtime tasks |

## Fences and lints

A fence is a check that refuses a change before it lands. The ones written in shell are here; most others
are rules of `spira-lint`.

| File | What it does | What calls it |
|---|---|---|
| `lint-staged.sh` | Runs `spira-lint` under the tree's fixture config and staged config delta. With `--tree` it builds the tree's own `spira-lint` first. | `gate.steps`, `.spira/checks.toml` |
| `build-fence.sh` | Compiles the workspace (`make build`) when the diff touches a manifest, a crate source, the toolchain pin or the `Makefile`; skips otherwise. Exits 2 when it is given no diff to read. | `gate.steps`, the dwarf fast tier |
| `boundary.sh` | Renders the `boundary` ownership table into the documents that publish it (`render`, `write`, `check`, `sync`). `check` exits 1 when the repository README's region is stale. | `gate.steps` (`check`), `queue` at a local landing (`sync`) |
| `round-image-preflight.sh` | When a diff touches a round VM image recipe input, runs the image setup inside a throwaway base-OS container. `round-vm preflight-plan` decides whether it runs. | `gate.steps` |
| `round-image-preflight-guest.sh` | The part of that preflight that runs inside the container. | `round-image-preflight.sh` |
| `orphan-test.sh` | Refuses a diff that removes a token from a source file while an unmodified test still asserts on it. Exits 77 with no diff context. | `gate.yml`; `build-fence.sh` reads the same file list |
| `exclude.sh` | Keeps bead data out of the repository (`check`, `staged`, `filter`, `scope`, `harness`, `harness-in`), and `install` writes the `.gitignore` stanza and points `core.hooksPath` at `hooks/`. | `hooks/pre-commit`, `install`, `gate`, `skew` |
| `branch-guard.sh` | Refuses a dwarf-identity commit on the base branch (`staged`), and reports such commits (`check`). | `hooks/pre-commit` |
| `pre-commit-guard.sh` | Refuses staged paths that were already dirty when the dwarf session began, from a snapshot in the git directory. | the per-worktree pre-commit hook that `worktree-hooks.sh` composes |
| `worktree-hooks.sh` | `install <worktree>` arms every tracked hook inside one dwarf worktree, composing the pre-commit and reference-transaction hooks so that a per-worktree hooks path does not disarm the repository's. | `dwarf` |
| `confine.sh` | Decides whether a spike bead's branch may land: exit 0 allowed, 1 it changes files outside the allowed trees, 2 could not evaluate. | `landing-pass`, the landing runtime task |
| `czar-fence.sh` | `<class>`: exit 0 when the czar may mutate the queue for that incident class, 1 when the class is in shadow. Hands over to `bead`. | the czar rune's tool allow-list |
| `script-running-guard.sh` | Agent pre-tool hook: refuses an in-place write to a shell script that a live process is executing. | `dwarf` (session settings) |
| `broker-allowlist-lint.sh` | Checks that the broker's environment variables are in the allowlist and that `broker.sh` is a shim. | no caller found |
| `docs-links.sh` | Prints broken relative links and anchors in `README.md` and `docs/`. | no caller found |
| `wiki-lint-links.sh` | Fails when a commit adds a wikilink to a page the same index does not track. | `wiki-hooks/pre-commit` |
| `wiki-hooks-install.sh` | Points a wiki checkout's `core.hooksPath` at `wiki-hooks/`. | operator |

## Hooks

`hooks/` is tracked so that a clone carries its fences. Git hooks are armed by `exclude.sh install`
(repository) and `worktree-hooks.sh install` (each dwarf worktree). Agent hooks are registered in the
settings a launcher passes to the agent client.

| File | Kind | What it does | Registered by |
|---|---|---|---|
| `hooks/pre-commit` | git | Runs three fences in order: `exclude.sh staged`, the cheap `spira-lint` rules, `branch-guard.sh staged`. | `exclude.sh install` |
| `hooks/commit-msg` | git | Refuses a message that cites a bead id the store does not hold. A dwarf session asks through `work`, the operator through `spira-lc`. | `exclude.sh install` |
| `hooks/reference-transaction` | git | Refuses deletion of a bead branch (`refs/heads/spira/*`) unless it comes through the sanctioned removal path. | `exclude.sh install`, `worktree-hooks.sh` |
| `hooks/session.sh` | agent, session start | Prints one line per watcher (name, health, unread count) and unread mail. | `release session-hook install` |
| `hooks/dwarf-fence.sh` | agent, pre-tool | Blocks queue-operating commands inside a dwarf session by printing a block decision. | `dwarf` |
| `hooks/dwarf-amend-block.sh` | agent, pre-tool | Blocks every tool call while an amendment to the dwarf's bead is unanswered, except `work ack`. | `dwarf` |
| `hooks/dwarf-mail-deliver.sh` | agent, post-tool | Moves new messages from the dwarf's mailbox to `cur/` and returns them as additional context. | `dwarf` |
| `hooks/statute-check-hook.sh` | agent, pre-tool | Finds `statute-check` and runs `statute-check hook`, which stops the first decision command of each class and shows the governing statutes. | `dwarf`, `concierge.sh` |
| `hooks/concierge-raw-pr-fence.sh` | agent, pre-tool | In the Concierge session, refuses `gh pr create` and `gh pr merge` against a registered repository. | `concierge.sh` |
| `wiki-hooks/pre-commit` | git | Runs `wiki-lint-links.sh` on the wiki checkout. | `wiki-hooks-install.sh` |

## Build and release

| File | What it does | What calls it |
|---|---|---|
| `build.sh` | Runs `make build` in the repository; `--skip-build` only prints the expected binaries. | `install` |
| `build-tarball.sh` | `build` assembles a release tarball: every tracked file at a commit, `bin/<name>` per workspace binary, a vendored `aerc`, and a `MANIFEST` with the commit and a hash per binary. `verify` checks a release directory against a repository. | `Makefile` (`dist`), `release.yml`, `release-dry.yml`, `acceptance-daily.yml`, `acceptance-local.sh` |
| `build-aerc.sh` | Builds the static mail client from the flake and places it under the tarball's `vendor/bin`; fails when the result refers into the nix store or reports the wrong version. | `build-tarball.sh` |
| `release.sh` | `cut` creates an annotated release tag naming every bead landed since the previous tag; `show` prints one. Refuses a cut when the forge release list cannot be read. | `gate.yml` (cut job), operator |
| `release-order.sh` | The one ordering of release tags, read from stdin (`sort`, `latest`, `next`, `stem`, `tag`). | `release.sh`, `deploy.sh`, `acceptance-local.sh`, `acceptance-prev-tag.sh`, `release.yml` |
| `release-notes.sh` | Generates a release body from the landed beads between two commits, scrubbed of home paths, the host name and `inventory-deny` matches. | `release.yml` |
| `release-retract.sh` | Deletes the draft release and tag of a cut that did not publish. Never touches a published release. | `acceptance.yml` |
| `stale-drafts.sh` | Lists draft releases older than a day and exits 1 if any exist. | `acceptance-daily.yml` |
| `deploy.sh` | Operator deploy of a named release or `latest`: downloads the tarball (or takes `--tarball`), checks the store's layout, drains the world, runs `release install-tarball --skip-restart`, re-renders and restarts the units with `units-install`, resumes the world, and rolls back to the previous release when `world status`, `skew check` or `doctor` fails; it then runs `verify-landed.sh` and `first-run.sh`. It calls neither `release verify` nor `release activate`. Refuses a draft unless `--allow-draft`. | operator; `release acceptance` |
| `pre-activate.sh` | The checks a release must pass before the `current` link moves to it: config validates against the release's schema, every key a binary reads is registered, the store is reachable and has the expected columns, the self-test passes. | `release verify` |
| `self-test.sh` | Checks that every binary in a release's `MANIFEST` is present, executable and has the recorded hash. | `pre-activate.sh` |
| `verify-landed.sh` | After activation, runs the `verify:` command each landed bead declared; a pass is a comment on the bead, a failure files a child bead. | `deploy.sh` |
| `first-run.sh` | After activation, starts once each oneshot unit whose template changed between two releases; a failure files a bead. | `deploy.sh` |
| `schema.sh` | The one declaration of the bead model: kinds, statuses, labels (`contract`, `check`, `name`, `kinds`, `statuses`, `dims`). | `bead`, `schema-apply.sh`, `spira-lint` |
| `schema-apply.sh` | Writes the declared model into a Dolt-served store, idempotently. | operator |
| `seed.sh` | Writes the shipped statutes into the installation's store; never overwrites one in force unless `--force`. | `install`, `ready.sh` (`--list`) |
| `ready.sh`, `ready-lib.sh` | The post-install check: can this installation receive work now (scheduler running, timers armed, store reachable, statutes seeded). `ready-lib.sh` holds its row printers. Its cockpit row looks for tmux panes tagged `panel` and `health`; the layout tags panes only `health` (the ops pane) and `mail`, so the `panel` row always warns that the pane is absent. | `install`, `release acceptance`, operator |
| `owned.sh` | Declares and verifies what one installation owns outside its checkout (`list`, `check`). | `uninstall.sh` |
| `uninstall.sh` | Removes what `owned.sh` lists. Keeps data unless `--purge` or `--purge-database`. | operator; `release acceptance` |
| `runner-deps.sh` | Makes a cold CI machine able to run the suite corpus; `--check` asserts only. | `gate.yml` |

## Acceptance

Acceptance installs a release on a clean machine and drives one bead through the loop. The run itself is
`release acceptance`; these scripts are its shell-only edges.

| File | What it does | What calls it |
|---|---|---|
| `acceptance-ci.sh` | Parses the workflow's arguments and runs `release acceptance` from the candidate's own binary. `--tarball` tests a locally built tarball and refuses `--record`. | `acceptance.yml`, `acceptance-daily.yml` |
| `acceptance-local.sh` | Builds a tarball from a working tree and runs acceptance inside a test container, before any release is cut (`<tree>`, `start`, `stop`). | operator; `release.sh` requires its recorded pass |
| `acceptance-agent.sh` | Stand-in for the agent client: drains the prompt, commits a probe file, runs `work submit`, prints a minimal result. | set as the agent by both acceptance workflows and `acceptance-local.sh` |
| `acceptance-claude-stub.sh` | Stand-in `claude` that answers only the plugin commands the installer runs; every other call exits 127. | both acceptance workflows, `acceptance-local.sh` |
| `acceptance-prev-tag.sh` | Prints the newest published release tag other than the one under test, or nothing. | `acceptance.yml` |
| `acceptance-waiver.sh` | Prints `waive` or `run` for the upgrade phases, from the event type and the standing repository variable. | `acceptance.yml` |
| `acceptance-daily-report.sh` | Turns a red daily run into forge issues, one per failing check, commenting on an open one instead of duplicating it. | `acceptance-daily.yml` |

## Credentials and the forge app

| File | What it does | What calls it |
|---|---|---|
| `app-token.sh` | Mints a forge App installation token from an app id, installation id and private key, with `openssl` and `curl`. | `gate.yml`, `acceptance-daily.yml` |
| `git-credential-app.sh` | Git credential helper that returns an App token for a push. | `queue-helpers` (`credential.helper`) |
| `gh-app.sh` | `gh` wrapper that sets `GH_TOKEN` from `broker token`. Takes effect only when the operator sets the `SPIRA_GH` key to its path. | configuration only |
| `broker.sh` | Shim for `broker`. | no caller found |
| `aws-mfa.sh` | Exchanges an MFA code for a one-hour role session written to a named profile. | operator |

## Operator tools around beads and branches

| File | What it does | What calls it |
|---|---|---|
| `bead.sh` | Shim for `bead`: file, lint, amend and link beads through the filing contract. | `concierge.sh`, runes, many Rust programs name it in commands and messages |
| `incident.sh` | Shim for `incident`. Resolves the binary with `command -v` because a same-named source directory sits at the checkout root. | `batcher-cut`, `testenv`, `watchtower`, `landing-pass`, runes |
| `mimir-trigger.sh` | Shim for `mimir-trigger`. | no caller found |
| `hold.sh`, `unhold.sh` | Claim a bead for a non-dwarf actor with a pid file and a heartbeat, and release it. | operator; `hold.sh --release` calls `unhold.sh` |
| `holds.sh` | Lists open beads whose branch touches any of the given paths. A non-zero exit means the check could not complete. | `dwarf` |
| `held.sh` | Reports branches waiting on a person in hold-mode repositories; `--merge` and `--drop-empty` act on them. | operator |
| `branch-sweep.sh` | Deletes remote bead branches proven merged into the base branch; reports the rest. | operator |
| `bare-main.sh` | Makes a repository's main worktree bare while linked worktrees stay working (`check`, `apply`). | operator |
| `capacity.sh` | Reports and sets the account capacity pause, and gives back attempts an outage charged (`status`, `scan`, `reclassify`, `pause`, `resume`). | operator |
| `pilgrimage.sh` | Epic completion: detect, notify, subscribe (`check`, `watch`, `unwatch`, `status`, `list`). | operator; the sentinel performs `check` itself |
| `reflect.sh`, `reflect-recur.sh` | Asks a model to diagnose a stalled set of beads, and files a bead when the same proposed check recurs. | `reflect.sh` calls `reflect-recur.sh`; nothing else calls either |
| `sop-lint-watch.sh` | Runs `sop lint` and files an incident on a finding or when the shelf cannot be read. | no caller found |
| `publish-backlog.sh` | Alarms when a locally landed repository has too many, or too old, unpublished commits. | no caller found |
| `tokens.sh` | Reports token spend from the session transcripts on disk. | operator |
| `model-switch-report.sh` | Four figures comparing landing rate and cost around a fixed point in time. | no caller found |
| `archive.sh` | Keeps every session transcript, indexed by time and lineage (`sweep`, `hook`, `query`, `lineage`, `restore`, `verify`, `where`). | `archivist` (`lineage`), operator |
| `law-synth.sh` | Regenerates the statute page of a configured wiki from the statute book; does nothing when no wiki is configured. | `rule` (its synth hook) |
| `wiki-commit.sh` | Under a lock, stages the named files in a wiki checkout, commits and pushes; a failed push undoes the commit. | `rule`, `dwarf` |

## Services, backup and the metrics stack

| File | What it does | What calls it |
|---|---|---|
| `loom.sh` | Sources `conf.sh`, then `exec loom`. | `spira-loom.service` |
| `sccache-dav.sh` | Requires the address and root on the unit, then `exec sccache-dav`. | `sccache-dav.service` |
| `lc-backup.sh` | Off-box backup of each store, its age check and its restore drill (`run`, `age`, `drill`, `restore`, `explain`, `explain-drill`; also `watch` and `health`). | `lc-backup.service`, `lc-backup-drill.service` |
| `metrics-stack.sh` | `vm`, `logs`, `collector` or `grafana`: starts that container of the metrics stack with `podman`. With no data directory configured it reports ready and idles until the config file changes. | the four `spira-metrics-*.service` units |
| `metrics/stack.env` | Image pins, retention and network name for the stack. | `metrics-stack.sh` |
| `metrics/collector.yaml` | Collector pipeline: OTLP and `<run>/otel/*.jsonl` in, span metrics to the metrics store, logs to the log store. | the collector container |
| `metrics/grafana/` | Provisioned data sources, one alert rule, and sixteen dashboards. | the Grafana container |

## Test container

| File | What it does | What calls it |
|---|---|---|
| `testenv/Containerfile` | Multi-stage definition of the image suites run inside. Its build context is this directory. | `testenv container` |
| `testenv/doctor-check.sh` | During the image build, checks that every runtime-tier program in `deps.toml` is on `PATH` or waived. | `testenv/Containerfile` |
| `testenv/doctor-waivers` | Programs deliberately absent from the image, each with a reason. | `doctor-check.sh` |
| `testenv/shots-capture.mjs` | Captures page screenshots at given widths with a headless browser. | `testenv` |
| `testenv/factory-probe.mjs` | Measures a rendered page and writes screenshots. | no caller found |
| `test-fixtures/` | Copies of an external provision and teardown action, read by a `spira-lint` workflow rule. | `spira-lint` |
| `testdata/` | Two sample sentinel logs. | no reader found |

## Data files

| File | Format | Read by |
|---|---|---|
| `deps.toml` | One `[[dep]]` per external program: name, tier (`runtime`, `optional`, `operator`, `dev`, `release`), purpose, minimum version, version probe. | `doctor`, `spira-config`, `testenv`, `doctor-check.sh` |
| `doors.toml` | One `[[resource]]` per protected resource: the sanctioned tool (its "door") and how a command is recognised as touching the resource. | `statute-check hook`, `spira-lint` |
| `boundary` | `owner | path | what it is` rows saying which repository owns each path. | `boundary.sh` |
| `watchers` | `name|kind|target[|health]` rows naming the logs `watchd` follows. | `watchd`, `install` |
| `statute-guards` | `slug | refuse|show|plan | regex` rows matched against a decision's text. | `statute-check`, `mail`, `work` |
| `statute-vocab` | Synonym sets, one per line. | `statute-check` |
| `mend-fences` | Paths a mend may touch only with an ask attached. | `mender`, `queue` |
| `perf-probes` | `name<TAB>command` rows: read paths timed end to end. | `perf-watch`, the `watch.perf` runtime task |
| `inventory-deny` | Extra regular expressions the inventory lint refuses; ships empty. | `spira-lint`, `release-notes.sh` |
| `payload-argv-lint-allow` | Exceptions to the payload-on-argv lint. | `spira-lint` |
| `actors.example` | Example mapping of commit authors to a class. | no reader found |
| `claude-plugins/` | A plugin marketplace with one plugin, `spira-sub`, whose server command is `spira-sub channel --as concierge`, plus the managed settings that admit it. | `install`, `concierge.sh` |

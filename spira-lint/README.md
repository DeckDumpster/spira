# spira-lint

`spira-lint` is the harness's set of static fences in one program. A fence is a check on the source tree that
refuses a property the project has decided it never wants, such as a subprocess call with no timeout or a
test that sleeps on the real clock. Ordinary linters cannot express these project-specific rules, and running
each as its own script walked the tree many times. `spira-lint` walks the tree once and runs every rule over
that walk. The first step of `gate.steps` runs it through the wrapper `spira/lint-staged.sh`, the
continuous-integration workflow runs selected rules, and [`test-registry`](../test-registry/README.md) links
its library to find Rust tests. It calls git, and uses the [`suite-select`](../suite-select/README.md) and
[`test-plan`](../test-plan/README.md) libraries. See [Gates and tests](../docs/components/gates-and-tests.md).

## Interface

```
spira-lint [--root <dir>] [--only <rule>] [--base <rev> | --diff <rev>] [--emit-allow]
           [--findings <file>] [--deny-list <file>] [--gate-bead <id>]
spira-lint --only inventory --scan <file>
```

| Flag | Effect |
|---|---|
| `--root <dir>` | The tree to lint. Default: the git work tree containing the current directory. |
| `--only <rule>` | Run one rule. An unknown name exits 2 and prints every rule name. |
| `--base <rev>` | The revision the branch is judged against, for rules that compare with it. Default: `SPIRA_GATE_BASE`. |
| `--diff <rev>` | As `--base`, and report only findings on lines the branch adds or changes. |
| `--emit-allow` | With `--only`, print the allow list that matches the tree as it stands, for the rules that count per file. |
| `--findings <file>` | Also write each finding as one JSON line, with the rule's source file and allow file. |
| `--deny-list <file>` | The test deny list, for `test-id-row-orphan`. An empty value exits 2. |
| `--gate-bead <id>` | The bead the gate is judging, which may delete its own disabled test. An empty value names none. |
| `--scan <file>` | With `--only inventory`: scan one file's content instead of a tree and print each offending token. Always exit 0. |

| Exit | Meaning |
|---|---|
| 0 | Clean. |
| 1 | At least one finding. |
| 2 | Usage error. |
| 3 | A rule refused to report clean, or an input could not be read. |
| 4 | The tree could not be walked. Nothing was linted. |

A finding is one line on stdout, `<rule>: <path>[:line]: <message>`. On a clean run each rule that reports a
count prints `fence: <rule> checked <n> <unit>` on stderr, followed by one line for the whole program,
`fence: spira-lint checked <n> files (<k> rules: ...)`. A red run ends with one summary line on stderr naming
which rules refused, which errored, and which only reported.

The library exposes `Tree`, `Rule`, `Finding`, `LintError`, `all_rules`, `run`, `DiffScope`, the `rules`
modules, `rust_test` (locating `#[test]` sites and their ids) and `lex` (Rust and shell lexers that separate
code from comments and strings).

## State it owns

It writes nothing except the optional `--findings` file. It is the reader of the allow lists, which are
source files kept in the tree under `spira-lint/`, and of the other declaration files named in the rule table.

## How it works

The walk asks git for the tracked files and for the untracked files that are not ignored, and remembers which
is which. File contents are read on first use and cached, so a file read by ten rules is read once.

A rule is one module under `src/rules/`. The build script collects every module in that directory, so adding
a file adds a rule with no list to edit. A rule states its name, which files it applies to, how to check the
walk, and optionally an allow file, a hint printed once when it has findings, a checked count, and a report.
Rules are independent and are checked on up to eight threads; output order is fixed by rule order, never by
which thread finished first.

Three properties hold for every rule.

- Positive control. A rule with nothing in scope, or without an input it needs, does not pass. It returns an
  error and the program exits 3. A matcher that silently stopped matching therefore cannot read as clean.
- Shrink-only allow lists. Where violations existed before a rule did, they are recorded in an allow list.
  The list can lose entries and never gain them: a file with more violations than its count fails, and a file
  with fewer fails until the count is lowered to match. Some lists are directories with one file per entry,
  so two branches removing different entries do not conflict.
- Named exemptions. Where a single line is a considered exception, the rule accepts a marker in a comment on
  that line that must carry a reason.

Rules that compare the tree with its base use the commit the branch forked from, not the base's current tip,
so changes that landed on the base afterwards are never attributed to the branch. Under `--diff` those rules
are reported whole, because they already judge only the branch's change.

### Rules

The crate holds 76 rules in 74 modules; `config_delta.rs` and `round_record_readers.rs` define two each. In the
last column, "none" means the rule has no allow list and no marker: the code is changed or the finding stands.

| Rule | Refuses | Allow list or exemption |
|---|---|---|
| `bare-unit-name` | Non-test code spelling an installed unit as a bare `spira-<name>.service` or `.timer` literal; installed units carry an instance suffix. | `spira-lint/bare-unit-name-allow` |
| `bd-stdin-lint` | A bare `-` passed as the body of a store note or create command, which stores the dash and discards the input. | none |
| `bdq-read` | A new raw read of bead content outside the store's own code. | `spira-lint/bdq-read-allow` (count per file); line marker `BDQ_READ_CONSIDERED="<why>"` |
| `bin-tests-skipped` | A `[[bin]]` marked `test = false` whose source holds tests, which would then never run. | none |
| `call-deadline` | A subprocess, socket or network call with no explicit timeout, or with one above 5 seconds. | `spira-lint/call-deadline-allow` (count per file); comment marker `batch-job: <why>` |
| `chmod-exec-leak` | Test code that writes an executable fixture and sets its mode by hand instead of through `testkit::write_exe`. | `spira-lint/chmod-exec-leak-allow` |
| `cockpit-no-bd` | Anything under `cockpit/` or `cockpit-collect/` invoking the bead tool; bead state comes through `spira-lc`. | none |
| `cockpit-no-round-files` | Anything under `cockpit/` or `cockpit-collect/` reading a round's pass from a file instead of the batch row. | none |
| `compile-time-path` | A Rust file that fixes a filesystem path at compile time. | `spira-lint/compile-time-path-allow.d/`; a `not a path` marker with a reason |
| `concierge-send-keys-fence` | A component outside a fixed set typing into a terminal pane or calling the Concierge's wake verb. | none; the permitted paths are constants in the module |
| `conf-key-registry` | A key that `spira/conf.sh` accepts and that does not survive the config converter and shell export unchanged. | none |
| `config-delta` | A config key added to or dropped from the registry relative to the base without a declaration in `spira/config-delta.toml`. | none |
| `config-delta-folded` | A branch editing the folded delta file `spira/config-delta.toml` directly; branches add fragments under `spira/config-delta.d/` and only the round's exact fold of them may change the file. | none |
| `config-door` | A crate other than `spira-config` resolving the config file's path or parsing it. | none |
| `config-env-read` | A binary reading a registered config key straight from the environment instead of through `spira_config::process::cfg`. | `spira-lint/config-env-read-exceptions` |
| `config-fence` | Code outside `spira-config/` naming the config file or repo map, parsing config TOML, or writing the config path. | `spira-lint/config-fence-allow.d/` (one file per entry) |
| `config-fixture` | A registry key missing from the complete test fixture `spira/testlib/complete.toml` or from `spira/conf.key-history`. | none |
| `config-key-registered` | Production code naming a `SPIRA_...` variable that is not a registered key under `spira/conf.d/`. | `spira-lint/config-key-registered-allow` (environment-only names per file) |
| `config-literal-fallback` | A binary defaulting a config value to a bare path or bare identity value instead of resolving it. | `spira-lint/config-literal-fallback-allow` |
| `config-registry-runtime` | A `build.rs` naming the config key registry, or an `include_str!`/`include_bytes!` embedding it; the registry is read at run time. | none |
| `core-full-list` | A request to the control store for its unfiltered `list`. | none |
| `counter-label-ban` | A script writing an attempt, reclaim, requeue, timeout or recurrence counter as a label; counters are events. | none |
| `deps-lint` | An external program the harness invokes that `spira/deps.toml` does not declare. | none; standard utilities are the module's `SYSTEM_ALLOW` constant |
| `doors-coverage` | A tool whose usage text says it is the only path for something and that has no row in `spira/doors.toml`. | `spira-lint/doors-coverage-allow` |
| `dwarf-state-readers` | Code that reports on a dwarf reading its run from a marker file, pidfile, lease file or `/proc` instead of the lifecycle row. | none |
| `env-edit-shared-binary` | A test that edits the process environment through `testkit::env` sharing a test binary with a test that runs without the environment lock. | none |
| `env-set-var-leak` | Test code calling `env::set_var` or `env::remove_var` directly instead of through `testkit::env`. | `spira-lint/env-set-var-leak-allow` |
| `event-taxonomy` | An emitted event kind that is not declared, a declared kind that does not fit the events table, or a named call site that is no longer wired. | none; `spira-lint/event-kinds` is the declaration list it reads |
| `fence-scripts` | A new shell fence or lint script; new fences are rules in this crate. | `spira-lint/fence-scripts-allow` |
| `ffx-vocabulary` | A retired vocabulary term in a path or file. Reports or enforces according to `SPIRA_FFX_VOCABULARY_MODE`. | line marker `ffx-ok` |
| `forge-batch-readers` | Code outside the queue reading a batch's `open`, `prepared` or `forge-state` file from a queue directory. | `spira-lint/forge-batch-readers-allow` |
| `fresh-host-entry` | A script an operator runs on a host with nothing installed that resolves something from outside its own release tree. | none |
| `gate-state-readers` | Operator-facing tooling reading a gate from `gate.log`, admission or record files, or a process scan, instead of `gate status`. | `spira-lint/gate-state-readers-allow` |
| `gate-workflow` | A CI workflow that does not run the real gate, or a release cut from a gate that ran nothing. | none |
| `hash-iter-output` | Iterating a `HashMap` or `HashSet` into anything printed, written, joined or collected unsorted. | `spira-lint/hash-iter-output-allow` (count per file) |
| `incident-cause-lint` | A shell site that sets `SPIRA_INCIDENT_REF` without `SPIRA_INCIDENT_CAUSE` within the surrounding lines. | none |
| `integration-opt-in` | A `tests/` target not gated behind the `integration` feature. | none |
| `inventory` | One operator's infrastructure in the tree: home-directory paths, real mail addresses, attributions to a named person, and patterns the operator adds. | none; `spira/inventory-deny` adds patterns |
| `journal-reads` | Shipped code that reads the system journal. | `spira-lint/journal-readers-allow.d/` (one file per entry) |
| `lc-serve-no-spawn` | `spira-lc` starting a process anywhere but through `spira-lc/src/proc.rs`. | none |
| `lib-sh-shims` | A function in `spira/lib.sh` or `spira/conf.sh` that is more than a one-line shim onto a binary. | `spira-lint/lib-sh-shims-allow` |
| `literal-lint` | A configured name written as a literal outside the files that declare it. | line marker `literal-ok` |
| `liveness-readers` | Operator-facing tooling deciding whether a dwarf or watcher is alive by scanning processes or pidfiles. | `spira-lint/liveness-readers-allow` |
| `lockfile-lint` | A version rising in `Cargo.lock` with no `Cargo.toml` change since the base that names the package. | none |
| `loop-blocking` | A blocking call on the runtime's event loop or in its handlers. | `spira-lint/loop-blocking-allow` (count per file); comment marker `loop-safe: <why>` |
| `no-download-install` | A script installing software by piping a download into a shell or archive tool, or by running a file it just downloaded. | none |
| `no-new-shell-suite` | A branch adding a shell test script. "New" is decided from the base's tree. | none |
| `one-runtime` | Source or test files in a language other than the runtime the repository declares in `.spira/testenv.toml`. | none |
| `otel-binaries` | A workspace crate that builds a binary without depending on `spira-otel`. | `spira-lint/otel-binaries-allow.d/<crate dir>` |
| `payload-argv-lint` | A JSON payload handed to an interpreter through argv or the environment instead of stdin. | `spira/payload-argv-lint-allow` |
| `plan-matrix` | A change that removes a use case's last cover, or a catalogue the coverage matrix cannot be built from. | none |
| `pool-state-readers` | Operator-facing tooling reading the VM pool's state files instead of `round-vm status --json`. | none |
| `process-exit-in-library` | A call to `process::exit` outside `fn main`. | `spira-lint/process-exit-in-library-allow` |
| `registry-readers` | A mismatch between the crates whose sources read the config registry and the list in `suite-select/src/readers.rs`. | none |
| `release-spawn-env` | A release binary spawning `bash` or a script without putting its own release first on `PATH`. | `spira-lint/release-spawn-env-allow` |
| `release-state-readers` | Operator-facing tooling reading release history files or the `current` link instead of `release status --json`. | `spira-lint/release-state-readers-allow` |
| `release-tool-exec` | Executing a release-shipped tool by bare name instead of resolving it through the release. | `spira-lint/release-tool-exec-allow` |
| `round-record-readers` | Code other than the queue's own reader and the installer's remover reading a round file from a queue directory. | none |
| `round-records-live-only` | Inside `queue/`, any caller of `open_records` other than `live_records`. | none |
| `scratch-fence` | Working notes or hand-patched `*.fixed` files tracked at the repository root. | `SCRATCH_FENCE_OK=1` for the commit that removes them |
| `script-callers` | A caller that invokes, sources or names a script that is not in the tree. | `spira-lint/script-callers-allow` |
| `script-exec` | An operator-runnable `spira/*.sh` without the execute bit. | none |
| `sift-state-readers` | Operator-facing tooling reading the pre-round screen's files instead of `sift status --json`. | `spira-lint/sift-state-readers-allow` |
| `state-from-text` | A decision about an object's state made by parsing text output. | `spira-lint/state-from-text-allow` (count per file and class) |
| `store-door` | Code other than the store's door invoking the database or the bead tool, or connecting to the database server. | `spira-lint/store-door-allow` (count per file); line marker `STORE_DOOR_CONSIDERED="<why>"` |
| `test-id-duplicate` | A literal `#[test_id(<id>)]` that appears more than once in the tree. | none |
| `test-id-row-orphan` | A branch removing the last `#[test_id(<id>)]` that an active registry row names. | none; the gated bead may delete its own disabled test |
| `test-id-unstamped` | A Rust `#[test]` or `#[tokio::test]` without `#[test_id(<id>)]`. | none |
| `test-real-clock` | Test code that sleeps, or asserts on a reading of the real clock. | line marker `clock-safe: <why>` |
| `testenv-result-readers` | Operator-facing tooling reading a run's `.result` files or `batch.meta` instead of `testenv status --json`. | `spira-lint/testenv-result-readers-allow` |
| `time-only-wait` | A wait that names no object or signal it waits on, or carries no cap. | `spira-lint/time-only-wait-allow`; marker `waits-on:` |
| `tmp-leak` | Test code taking scratch space from a bare `temp_dir()` instead of `testkit::TempDir`. | `spira-lint/tmp-leak-allow` |
| `two-plane` | The control plane holding planning data, or calling a lifecycle record a bead. | `spira-lint/two-plane-allow`; `spira-lint/two-plane-records` lists the record names |
| `wall-clock-budget` | A test asserting a measured duration against a constant. | `spira-lint/wall-clock-budget-allow` |
| `wiki-add-fence` | Blanket staging (`git add -A`, `git add .`, `git commit -a`) aimed at the wiki checkout. | none |
| `workflow-config` | A workflow step that runs a release binary with no resolvable `SPIRA_TOML`. | none |

## How it fails

- Exit 1: findings. Fix the code, or, where a rule offers one, add its reasoned marker. Allow lists do not
  accept new entries.
- Exit 3 with `<rule>: error: ...`: the rule could not check. Causes are an empty scope, a malformed allow
  file line (named by file and line), a missing base for a rule that needs one, a base that shares no history
  with the tree, or a missing declaration file. Supply the input; the rule never passes without it.
- Exit 4: the root is not a git work tree, or git failed to list it.
- Exit 2: an unknown flag, an unknown rule name, `--scan` or `--emit-allow` with a rule that does not support
  it, or `--deny-list` with no value.
- An allow list entry that is now too high is itself a finding against the allow file, with the instruction
  to lower it.

When the gate runs the program with no deny list configured, `test-id-row-orphan` reports a count of zero and
the gate treats that as a silent fence.

## How it is tested

Each rule module has unit tests that build a `Tree` from explicit path lists and temporary files, so no git
repository is needed; git reads are answered by a closure the test supplies. Tests assert both that a rule
fires and that it refuses when its scope is empty. `lib.rs` tests cover diff scoping and the red summary. The
integration test `tests/findings_record.rs` runs the program and checks the `--findings` output.

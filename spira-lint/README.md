# spira-lint

`spira-lint` is the harness's set of static fences in one program. A fence is a check on the source tree that
refuses a property the project has decided it never wants, such as a config value with a built-in fallback or
a test that edits the environment without a guard. Ordinary linters cannot express these project-specific rules, and running
each as its own script walked the tree many times. `spira-lint` walks the tree once and runs every rule over
that walk. The first step of `gate.steps` runs it through the wrapper `spira/lint-staged.sh`, the
continuous-integration workflow runs selected rules, and [`test-registry`](../test-registry/README.md) links
its library to find Rust tests. It calls git, and uses the [`spira-config`](../spira-config/README.md) and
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
| `--diff <rev>` | As `--base`, and report only findings the branch's change accounts for (see "Diff scope" below). |
| `--emit-allow` | With `--only`, print the allow list that matches the tree as it stands and exit 0. Supported for every rule whose allow file is a count list. |
| `--findings <file>` | Also write each finding as one JSON line, with the rule's source file and allow file. |
| `--deny-list <file>` | The test deny list, for `test-id-row-orphan`. An empty value exits 2; without the flag the rule refuses (see below). |
| `--gate-bead <id>` | The bead the gate is judging, which may delete its own disabled test. An empty value names none. |
| `--scan <file>` | With `--only inventory`: scan one file's content instead of a tree and print each offending token. Always exit 0. |

| Exit | Meaning |
|---|---|
| 0 | Clean. |
| 1 | At least one finding. |
| 2 | Usage error. |
| 3 | A rule refused to report clean, an input could not be read, or no `--root` was given and git says the current directory is not in a work tree. |
| 4 | git says the root is not a git repository. Nothing was linted. |
| 75 | git could not answer: it could not be started, was killed at its deadline, or failed some other way. The command, exit status and stderr are printed. Nothing was judged; the gate reads this as a harness fault. |

A finding is one line on stdout, `<rule>: <path>[:line]: <message>`. Findings are printed rule by rule in
the registry's order, which is the sorted order of the module file names, and within a rule by path and then
line. After a rule's findings its text, which says what
to do about them, goes to stderr once as `<rule>: <hint>`. On a clean run each rule that reports a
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

A rule is one module under `src/rules/`, listed in `rules/mod.rs` and `all_rules_with_source`; a test holds
that list to the directory. A rule states its name, which files it applies to, how to check the
walk, a text (required: `Rule::hint` has no default), and optionally an allow file, a checked count, and a report. The dwarf shows every rule's text to a builder working an item in the home repository, so the text is the craft to follow, in one to three sentences.
Rules are independent and are checked on up to eight threads; output order is fixed by rule order, never by
which thread finished first.

Three properties hold for every rule.

- Positive control. A rule with nothing in scope, or without an input it needs, does not pass. It returns an
  error and the program exits 3. A matcher that silently stopped matching therefore cannot read as clean.
- Shrink-only allow lists. Where violations existed before a rule did, they are recorded in an allow list.
  The list is kept exact, so it can only lose entries as the code is fixed: an entry that no longer matches
  anything is itself a finding, and new code gets no entry.
- Named exemptions. Where a single line is a considered exception, the rule accepts a marker in a comment on
  that line, or for some rules on the line above, that must carry a reason.
- Layout independence. `cargo fmt` changes no verdict. In Rust a marker comment also covers the construct it
  annotates, found from brackets and separators (`lex::cover`): a trailing comment covers the statement or list
  element it ends, and a comment on its own line the one that follows it, or, after an opening bracket or at the
  end of a block, the code rustfmt moved it away from. A count list counts each occurrence, never each line.

Allow files share one syntax: a line is an entry unless it is blank or its first non-blank character is `#`.
They come in two shapes.

| Shape | Entry | How it stays exact |
|---|---|---|
| Count list | `<count>`, or `<count> <key>` where the rule counts a class of site separately (a variable name, a state class, a named command). No path: the allowance is a number of sites, found wherever the allowed code now is, so renaming, moving or splitting a file edits no allow file. A line of any other shape, a path among them, does not read, and the rule is refused. | The sites of a key over its count all fail and are printed; a count the sites no longer fill fails until it is lowered or removed; a count above the one the branch's base allowed fails. A site added anywhere, to a moved file or a new one, is over the count. |
| Exact list | A path, a regex or a `file:function` pair that names a thing by identity: `fence-scripts`, `lib-sh-shims`, `payload-argv-lint`, and `config-env-read` (a path with the reason it cannot resolve the key). | A listed entry with nothing left to allow is a finding against the list. |

`--emit-allow` writes a count list for every rule in the first shape. It reports every site, so the list it prints is the count the tree has now.

Two pieces of machinery are shared so that rules cannot disagree about what they are looking at. The lexers
in `lex` let a rule match a construct in code and not in prose: `lex::rust` classifies every byte of a Rust
source as code, comment or literal, and `lex::shell` recovers each simple command of a shell script (its
words, the parameters each word expands, and its redirections), including commands nested in `$(...)`,
backticks and `<(...)`, with comments dropped and heredoc bodies skipped as data. The shell lexer does not
parse the string given to `bash -c` or `eval` as code. The classifier in `rust_test` decides what is Rust
test code: a whole file under a `tests/` directory or named `tests.rs`, a whole file with an inner
`#![cfg(test)]`, an item under `#[cfg(test)]` (never `cfg(not(test))`), and every file a `mod name;` inside
test code loads, transitively. Rules that exempt test code, or judge only test code, all use it.

Rules that compare the tree with its base use the commit the branch forked from, not the base's current tip,
so changes that landed on the base afterwards are never attributed to the branch. A rule that needs the base
and has none refuses. Each git read a rule makes runs under a 120-second guard.

### Diff scope

Under `--diff` the program takes one zero-context diff of the work tree against the fork point and keeps a
finding in any of these cases:

- it carries a line, and the line is one the diff adds or changes;
- it carries no line, and its file is one the diff touches;
- its file is untracked, or changed as a binary;
- its message names, as an exact path, a file the diff touches or deletes.

Everything else is dropped, so a violation already on the base never fails a branch that did not touch it; a
run without `--diff` is where such a violation is judged. Fifteen rules are exempt from the filter and always
reported whole, because they judge the branch's change themselves or report at a file the branch need not
have touched: `plan-matrix`, `lockfile-lint`, `config-delta`, `config-delta-folded`, `workflow-config`,
`otel-binaries`, `bin-tests-skipped`, `journal-reads`, `release-tool-exec`, `bare-unit-name`,
`workspace-license`, `persona-prompt-refs`, `published-command-refs`, `new-shell-suite` and `test-bins`. The list is `BASE_RELATIVE` in `lib.rs`.

### Rules

Each module holds one rule, except `config_delta.rs` and `round_record_readers.rs`, which define two each. In the
last column, "none" means the rule has no allow list and no marker: the code is changed or the finding stands.

| Rule | Refuses | Allow list or exemption |
|---|---|---|
| `bare-unit-name` | Non-test code spelling an installed unit as a bare `spira-<name>.service` or `.timer` literal; installed units carry an instance suffix. | `spira-lint/bare-unit-name-allow` |
| `bd-stdin-lint` | A bare `-` passed as the body of a store note or create command, which stores the dash and discards the input. | none |
| `bdq-read` | A new raw read of bead content outside the store's own code. | `spira-lint/bdq-read-allow` (a count of sites); line marker `BDQ_READ_CONSIDERED="<why>"` |
| `bdq-resolve` | Rust source outside test modules that resolves `bdq` or runs `gh` through it. `spira-lint/` is exempt: its fixtures name what it refuses. | none |
| `bin-tests-skipped` | A `[[bin]]` marked `test = false` whose source holds tests, which would then never run. | none |
| `bin-without-tests` | A bin whose source holds no test and is not marked `test = false`, a `test = false` `[lib]` that holds tests, or a `[[test]]` marked `test = false`. | — |
| `chmod-exec-leak` | Test code that writes an executable fixture and sets its mode by hand instead of through `testkit::write_exe`. | `spira-lint/chmod-exec-leak-allow` |
| `cockpit-no-bd` | Anything under `cockpit/` or `cockpit-collect/` invoking the bead tool; bead state comes through `spira-lc`. | none |
| `cockpit-no-round-files` | Anything under `cockpit/` or `cockpit-collect/` reading a round's pass from a file instead of the batch row. | none |
| `compile-time-path` | A Rust file that fixes a filesystem path at compile time: `env!` or `option_env!` of `CARGO_MANIFEST_DIR`, `OUT_DIR` or `CARGO_BIN_EXE_*`, or a string literal that is an absolute path. Fixture paths count. A baked path does not fail closed: it reads the builder's tree for as long as that tree exists. | A line ending `// not a path: <reason>`, which cannot excuse a filesystem root; `system-paths/src/lib.rs` and `spira-provider-sdk/src/paths.rs` are the only files allowed to hold system paths |
| `concierge-send-keys-fence` | A component outside a fixed set typing into a terminal pane or calling the Concierge's wake verb. | none; the permitted paths are constants in the module |
| `conf-key-registry` | A key that `spira/conf.sh` accepts and that does not survive typed configuration and shell export unchanged. | none |
| `config-delta` | A config key added to or dropped from the registry relative to the base without a declaration in the config delta, which is `spira/config-delta.toml` merged with the fragments under `spira/config-delta.d/`. Also a delta that does not load under the typed config schema. | none |
| `config-delta-folded` | A branch editing the folded delta file `spira/config-delta.toml` directly; branches add fragments under `spira/config-delta.d/` and only the round's exact fold of them may change the file. | none |
| `config-door` | A crate other than `spira-config` resolving the config file's path or parsing it. | none; files whose `toml::from_str` parses some other document are the module's `EXEMPT_TOML_FROM_STR` constant, and stay barred from resolving the config path |
| `config-env-read` | A binary reading a registered config key straight from the environment instead of through `spira_config::process::cfg`. | `spira-lint/config-env-read-exceptions` (`<path> <reason>` per line; a line with no reason is a finding) |
| `config-fence` | Code outside `spira-config/` naming the config file or repo map, parsing config TOML, or writing the config path. | `spira-lint/config-fence-allow` (a count of files) |
| `config-fixture` | A registry key missing from the complete test fixture `spira/testlib/complete.toml` or from `spira/conf.key-history`. The finding is reported at the key's own registry file, which is the file a branch adding the key touches. | none |
| `config-key-registered` | Production code naming a `SPIRA_...` variable that is not a registered key under `spira/conf.d/`. | `spira-lint/config-key-registered-allow` (`<count> <NAME>` per line, for names that are environment and not config; a name is allowed only as often as it is counted) |
| `config-literal-fallback` | A binary defaulting a config value to a bare path or bare identity value instead of resolving it. | `spira-lint/config-literal-fallback-allow` |
| `config-registry-runtime` | A `build.rs` naming the config key registry, or an `include_str!`/`include_bytes!` embedding it; the registry is read at run time. | none |
| `core-full-list` | A request to the control store for its unfiltered `list`. | comment marker `batch-job: <why>` for a true batch job, or `not-a-lifecycle-list:` for a verb that only shares the word, on the line or the line above |
| `counter-label-ban` | A script writing an attempt, reclaim, requeue, timeout or recurrence counter as a label; counters are events. | none |
| `deps-lint` | A program the harness starts that is in none of the release (the workspace's binaries), the tree's own `spira-env`, or the `system` stage of `spira/testenv/Containerfile`; a package only another system's `spira-env` has counts too. It reads them with nix and the declared container backend, keeps each answer under the user's cache directory until its input files change, and refuses to report clean when one cannot be read. With `WORK_KEPT_LINT_ANSWERS` set (a boxed session's checks) it reads no source: without a kept answer it is named as not run, and the run does not fail for it. | none |
| `dev-feature-split` | A dev-dependency that adds a feature, or restores default features, on a crate the same manifest's normal dependencies name; the bins build and the test build would then compile it, and everything above it, twice. | none |
| `doors-coverage` | A tool whose usage text says it is the only path for something and that has no row in `spira/doors.toml`. | `spira-lint/doors-coverage-allow` |
| `dwarf-state-readers` | Code that reports on a dwarf reading its run from a marker file, pidfile, lease file or `/proc` instead of the lifecycle row. | none |
| `decider-pure` | A crate marked `decider-crate = true` depending on a crate that does input or output, or naming the standard library's clock, files, network, processes or environment. | none |
| `effect-default-answer` | An effect a `<dir>/program.json` declares with no entry in its `default_answers`: the simulator cannot answer it, so every seeded run that asks it is red. | none |
| `env-edit-shared-binary` | A test that edits the process environment through `testkit::env` sharing a test binary with a test that runs without the environment lock. | none |
| `env-set-var-leak` | Test code calling `env::set_var` or `env::remove_var` directly instead of through `testkit::env`. | `spira-lint/env-set-var-leak-allow` |
| `event-taxonomy` | An emitted event kind that is not declared, a declared kind that does not fit the events table, or a named call site that is no longer wired. | none; `spira-lint/event-kinds` is the declaration list it reads |
| `fence-scripts` | A new shell fence or lint script; new fences are rules in this crate. | `spira-lint/fence-scripts-allow` |
| `ffx-vocabulary` | A retired vocabulary term in a path or in a file's text. The config key `SPIRA_FFX_VOCABULARY_MODE` selects `enforce`, where each hit is a finding, or `report`, where hits and a count per term are printed on stdout and the rule passes. | line marker `ffx-ok` |
| `forge-batch-readers` | Code outside the queue reading a batch's `open`, `prepared` or `forge-state` file from a queue directory. | `spira-lint/forge-batch-readers-allow` |
| `fresh-host-entry` | A script an operator runs on a host with nothing installed that resolves something from outside its own release tree. | none |
| `gate-state-readers` | Operator-facing tooling reading a gate from `gate.log`, admission or record files, or a process scan, instead of `gate status`. | `spira-lint/gate-state-readers-allow` |
| `gate-workflow` | A CI workflow that does not run the real gate, or a release cut from a gate that ran nothing. | none |
| `hash-iter-output` | Iterating a `HashMap` or `HashSet` into anything printed, written, joined or collected unsorted. | `spira-lint/hash-iter-output-allow` (a count of sites) |
| `incident-cause-lint` | A shell site that sets `SPIRA_INCIDENT_REF` without `SPIRA_INCIDENT_CAUSE` within the surrounding lines. | none |
| `integration-opt-in` | A `tests/` target not gated behind the `integration` feature. | none |
| `inventory` | One operator's infrastructure in the tree: home-directory paths, real mail addresses, attributions to a named person, and patterns the operator adds. | none; `spira/inventory-deny` adds patterns |
| `journal-reads` | Shipped code that reads the system journal. | `spira-lint/journal-readers-allow` (a count of files) |
| `lc-serve-no-spawn` | `spira-lc` starting a process anywhere but through `spira-lc/src/proc.rs`. | none |
| `lib-sh-shims` | A function in `spira/lib.sh` or `spira/conf.sh` that is more than a one-line shim onto a binary. | `spira-lint/lib-sh-shims-allow` |
| `literal-lint` | A configured name written as a literal outside the files that declare it. The names are read from `spira/schema.sh` at check time, both the configured value and the shipped default of each, and only hyphenated names are guarded. | marker `literal-ok` on the line or the line above |
| `liveness-readers` | Operator-facing tooling deciding whether a dwarf or watcher is alive by scanning processes or pidfiles. | `spira-lint/liveness-readers-allow` |
| `proc-walk` | A `read_dir` of the proc root, or any use of the shared process table (`spira_config::procs`), in Rust code. | `spira-lint/proc-walk-allow` |
| `lockfile-lint` | A version rising in `Cargo.lock` with no `Cargo.toml` change since the base that names the package. | none |
| `loop-blocking` | A blocking call on the runtime's event loop or in its handlers, and a bare `spawn_blocking` outside `runtime/src/offload.rs`. | `spira-lint/loop-blocking-allow` (a count of sites); a call inside the arguments of `offload(...)` or `on_pool(...)`; comment marker `loop-safe: <why>`. Handler modules take neither exemption. |
| `new-shell-suite` | A `spira/test-*.sh` the base does not hold: the round reads it as a corpus suite, and no new shell suite is allowed. | none; rename the file, or write the test in Rust |
| `no-download-install` | A script installing software by piping a download into a shell or archive tool, or by running a file it just downloaded. | none |
| `one-runtime` | Source or test files in a language other than the runtime the repository declares as `runtime` in `.spira/testenv.toml`. A file's language comes from its extension or, without one, its shebang; shell, data and prose have none. A repository that declares no runtime passes. | none; `build_tools` in the same file admits a frontend toolchain |
| `outside-door` | A push or a GitHub write that does not go through `spira_config::outside`: in Rust, a write's arguments (or a write method, in a file that speaks to GitHub) in a statement that names neither the door nor a command bound from it; in shell and runes, such a command typed without `spira-config outside`. `release-retract.sh`, which runs on GitHub's runners, is not read. | none; an `outside-door:` comment on the statement says why it is not a change outside Spira |
| `otel-binaries` | A workspace crate that builds a binary without depending on `spira-otel`. | `spira-lint/otel-binaries-allow` (a count of crates) |
| `payload-argv-lint` | A JSON payload handed to an interpreter through argv or the environment instead of stdin. An argument or environment string over the kernel's size limit fails the exec, and the caller reads empty output. | `spira/payload-argv-lint-allow` (one case-insensitive regex per line, matched against `<path>:<line>: <source line>`; a regex that does not compile is an error) |
| `persona-prompt-refs` | A `spira/runes/*.md` line naming a tool, verb, skill or `{{…}}` path the tree does not ship. A skill is named as a backticked name followed by the word `skill`, and ships as `spira/claude-plugins/<plugin>/skills/<name>/SKILL.md` in a plugin the marketplace lists. With a base, also a bare `tool verb` whose bin the branch renamed or dropped. `rule audit` asks the same matcher (`tool_refs`) of an installed release. | `persona-prompt-refs-allow`: `<count> <skill>`, unshipped skills only |
| `plan-matrix` | A Rust `// covers: UC-...` line naming a use case no catalogue declares, or a catalogue the coverage matrix cannot be built from. | none; an `uncovered` record in the catalogue |
| `pool-state-readers` | Operator-facing tooling reading the VM pool's state files instead of `round-vm status --json`. | none |
| `process-exit-in-library` | A call to `process::exit` outside `fn main`. | `spira-lint/process-exit-in-library-allow` |
| `published-command-refs` | A published text naming a `*.sh` script, or a `tool verb` pair, the tree does not ship. The texts are every string literal outside test code in a workspace member (path arguments excepted) and every argument word of a `*.sh` that runs `spira-pub`. A bare pair counts in backticks, at the start of a text or after `: `, `; ` or `(`, for shipped tools only. Names resolve as `persona-prompt-refs` resolves them. | `spira-lint/published-command-refs-allow` (`<count> <token>`, the token as the finding names it) |
| `release-spawn-env` | A release binary spawning `bash` or a script without putting its own release first on `PATH`. | `spira-lint/release-spawn-env-allow` |
| `release-state-readers` | Operator-facing tooling reading release history files or the `current` link instead of `release status --json`. | `spira-lint/release-state-readers-allow` |
| `release-tool-exec` | Executing a release-shipped tool by bare name instead of resolving it through the release. | `spira-lint/release-tool-exec-allow` |
| `round-record-readers` | Code other than the queue's own reader and the installer's remover reading a round file from a queue directory. | none |
| `round-records-live-only` | Inside `queue/`, any caller of `open_records` other than `live_records`. | none |
| `scratch-fence` | Working notes (`sp-*`) or hand-patched `*.fixed` files tracked at the repository root. Untracked files are not judged. | `SCRATCH_FENCE_OK=1` in the environment, for the commit that removes them |
| `script-callers` | A caller that invokes, sources or names a script that is not in the tree. | `spira-lint/script-callers-allow` (a count of sites) |
| `script-exec` | An operator-runnable `spira/*.sh` without the execute bit. | none; a file whose first 10 lines say `Sourced, never executed` is not meant to run |
| `sift-state-readers` | Operator-facing tooling reading the pre-round screen's files instead of `sift status --json`. | `spira-lint/sift-state-readers-allow` |
| `state-from-text` | A decision about an object's state made by parsing text output. The four classes are `output` (a predicate on a command's output), `cannot-tell` (matching the words "cannot tell"), `state-word` (matching a state name as a substring) and `unit-name` (taking an identity out of a unit name). | `spira-lint/state-from-text-allow` (`<count> <class>`) |
| `store-door` | Code other than the store's door invoking the database or the bead tool, or connecting to the database server. The doors are the module's `DOORS` table. | `spira-lint/store-door-allow` (a count of sites); line marker `STORE_DOOR_CONSIDERED="<why>"`, which is logged on stderr each run |
| `test-bins` | A `[package.metadata.spira] test-bins` entry that is not a package of the workspace, or is a package that builds no program; the finding names the package that builds a program of that name. No package without a program is a right entry: the list exists to have programs built. | none |
| `test-id-duplicate` | A literal `#[test_id(<id>)]` that appears more than once in the tree. | none |
| `test-id-row-orphan` | A branch removing the last `#[test_id(<id>)]` that an active registry row names. | none; the gated bead may delete its own disabled test |
| `test-id-unstamped` | A Rust `#[test]` or `#[tokio::test]` without `#[test_id(<id>)]`. | none |
| `testenv-result-readers` | Operator-facing tooling reading a run's `.result` files or `batch.meta` instead of `testenv status --json`. | `spira-lint/testenv-result-readers-allow` |
| `tmp-leak` | Test code taking scratch space from a bare `temp_dir()` instead of `testkit::TempDir`. | `spira-lint/tmp-leak-allow` |
| `two-plane` | The control plane holding planning data, or calling a lifecycle record a bead. | `spira-lint/two-plane-allow` (`<count> <what>`, `<what>` being the finding's name); `spira-lint/two-plane-records` lists the record types as `<path>::<Type>` |
| `unit-test-binary` | A call of `testkit::bin_exe` in a file under a crate's `src/` (the unit tier, `--lib --bins`): a test that launches a binary belongs in the crate's `tests/` targets (`law-a-unit-test-calls-no-binary`). Strings and comments are not calls; `testkit/src/` is out of scope. | A reason on the call's line, `// unit-test-binary: <reason>`; an empty reason is itself a finding |
| `wall-clock-budget` | A test asserting a measured duration against a constant. Paths with a `perf-checks` component are out of scope; that is where a real latency check lives. | `spira-lint/wall-clock-budget-allow` |
| `wiki-add-fence` | Blanket staging (`git add -A`, `git add .`, `git commit -a`) aimed at the wiki checkout. | none |
| `workflow-config` | A workflow step that runs a release binary with no resolvable `SPIRA_TOML`. | none |
| `workspace-license` | A `[workspace] members` crate that does not give `Apache-2.0` as its licence, directly or by inheriting the root `[workspace.package]`; a root `LICENSE` that is missing or is not the Apache License 2.0 text; a missing root `NOTICE`. | none |

## How it fails

- Exit 1: findings. Fix the code, or, where a rule offers one, add its reasoned marker. Allow lists are not
  the place for new code.
- Exit 3 with `<rule>: error: ...`: the rule could not check. Causes are an empty scope, a malformed allow
  file line (named by file and line), a missing base for a rule that needs one, a base that does not resolve
  to a commit or shares no history with the tree, or a missing declaration file. Supply the input; the rule
  never passes without it. Rule-specific causes include a `SPIRA_FFX_VOCABULARY_MODE` that is neither `report`
  nor `enforce`, a malformed `runtime` or `build_tools` declaration for `one-runtime`, a pattern in
  `spira/inventory-deny` that does not compile, and a deny list `test-id-row-orphan` cannot read or parse.
- Exit 3 with `spira-lint: ...`: no `--root` was given and the current directory is not inside a git work
  tree; `--diff` could not compute its diff; or the `--findings` file could not be written.
- Exit 4: the root given is not a git repository.
- Exit 75 with `git could not answer ...`: read the status and stderr printed; run it again once git answers.
- Exit 2: an unknown flag, an unknown rule name, `--scan` or `--emit-allow` with a rule that does not support
  it, a `--scan` file that cannot be read, or `--deny-list` with no value.
- `--only inventory --scan` exits 3 when `spira/inventory-deny` holds a pattern that does not compile; it
  never scans with a broken pattern set and reports nothing.
- A count that is now too high, or an exact entry that names a file with nothing left to allow, is itself a
  finding against the allow file, with the instruction to lower or remove it.
- `literal-lint` does not refuse when `spira/schema.sh` is missing, not executable or yields no names: it
  warns on stderr and checks against its built-in default names, so the name list is never empty.
- `scratch-fence` refuses only when nothing at all is tracked. Having no offending file is its normal clean
  result, not an empty scope.

With no deny list `test-id-row-orphan` refuses (exit 3). Two calls an older release makes are excepted, and
there the rule judges nothing and reports a count of zero: a run given `--findings` (a round's), and a `--diff`
run on the same ref as `SPIRA_GATE_BASE` (the fast tier's).

## How it is tested

Each rule module has unit tests that build a `Tree` from explicit path lists and temporary files, so no git
repository is needed; git reads are answered by a closure the test supplies. Tests assert both that a rule
fires and that it refuses when its scope is empty. `lib.rs` tests cover diff scoping and the red summary. The
integration test `tests/findings_record.rs` runs the program and checks the `--findings` output.

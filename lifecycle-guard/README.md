# lifecycle-guard

`lifecycle-guard` is a static analyser. Lifecycle state (which state a bead is in, who holds it, whether it has
landed) has one writer, `spira-lc`, and one record, the lifecycle row. The planning store that holds bead
content also has a `status` column and a command-line tool, `bd`, that can close, reopen and claim beads. Code
that writes lifecycle through `bd`, or decides lifecycle by reading `bd`'s status, bypasses the state machine.
This program scans shell scripts, Rust sources and rune briefs (rune being a dwarf's persona prompt) for those
bypasses and reports each one. It runs as a step of the gate, where a finding refuses the change, and as a
fence of the reconciler.

## Interface

One program:

```
lifecycle-guard [--json] [--gate] [--rules <file>] <path>...
```

| Flag | Meaning |
|---|---|
| `<path>...` | Files or directories to scan. Directories are walked. |
| `--gate` | Gate mode: only the refused classes fail the run, fixtures are skipped, and scanning zero files is an error |
| `--json` | Print findings as JSON instead of one line each |
| `--rules <file>` | A JSON file with `retired_labels` and `deleted_state_paths`; both are empty by default |

| Exit code | Meaning |
|---|---|
| 0 | No finding (in gate mode: no finding of a refused class) |
| 1 | Findings |
| 2 | Usage or I/O error, or gate mode scanned no file |

Callers: `gate.steps` runs `lifecycle-guard --gate .` as a gate step, and `reconciler` runs it with
`--gate <tree>` as its fence named `lifecycle-guard`. `spira/mend-fences` lists the crate's directory as fence
code, so a mender may not edit it without an ask.

The program reads `SPIRA_METRICS_ENDPOINT` and, when it is set, pushes one operation record (component
`spira-lifecycle-guard`, operation `gate` or `scan`). It reads no other configuration.

The library half of the crate exports `ROWLESS_CONTROLS` from `bd_status.rs` and the finding types; nothing
outside the crate links it.

## State it owns

None. It reads source files and writes to standard output only.

## How it works

### Discovery

The walk classifies each file by name and first line. A file ending `.sh`, or starting with a `bash` or `sh`
shebang, is shell. A file ending `.rs` is Rust. A `.md` or `.rune` file under a `runes/` directory, and not
under `disabled/`, is a brief. Everything else is ignored. The walk prunes `.git`, a top-level `target`, and in
gate mode any `tests/fixtures/` directory.

### Shell analysis

Shell files are parsed with `tree-sitter-bash` (`shell.rs`). The analyser collects every function, every
`source` edge between files and every call site, and then judges:

- **Direct writes.** A call to `bd` (or the `bdq` wrapper) whose verb is `close`, `reopen`, `claim`, `reclaim`,
  `unclaim` or `supersede`, or `update` with `--status` or `--claim`, or `ready --claim`. Global flags that take
  a value are skipped so the verb is found. A literal array expanded into the call is followed.
- **Dynamic verbs.** A `bd` call whose verb is a variable, since it could be any of the above.
- **Wrapper writes.** A function that forwards its arguments to `bd` is judged at each of its call sites, and
  reachability is followed backwards, so a script that reaches a direct write through any chain of functions and
  sourced files is reported at its own call.
- **Lifecycle reads.** A `bd show`, `bd list` or `bd status` whose output decides a branch: used in a test, a
  `case`, or captured into a variable that is later tested.
- **Landed-state calls and paths.** Calls to the old landed ledger's functions (`land_mark`, `landed`,
  `landed_sha`) or to the oracle subcommands of `landing-pass` (`mark`, `state`, `landed`, `cited-commit`,
  `close-on-land`), and reads of files under a `landstate` directory by `ls`, `cat`, `find`, a redirect or a
  glob loop.
- **Credentials.** Any mention of the lifecycle database account names.
- **Rules-file classes.** Use of a label listed in `retired_labels`, or a write to a path listed in
  `deleted_state_paths`.

### Rust analysis

Rust files are not parsed. Each file is first masked (`mask_rust` blanks comments and the contents of string
literals where the rule needs code only) and then scanned line by line with regular expressions. Each rule is
its own module:

| Module | Class | What it matches |
|---|---|---|
| `bd_status.rs` | `bd-status-read` | A comparison, `match` arm, query or assignee test against a `bd` status word (`open`, `in_progress`, `closed`, `blocked`, `deferred`, `tombstone`, `hooked`, `pinned`) |
| `bd_close.rs` | `bd-close-rust` | `"close"` passed in an argument vector to `bd` |
| `bd_reopen.rs` | `bd-reopen-rust` | `"reopen"` passed to `bd`, or an assign to the empty assignee |
| `bd_read.rs` | `bd-read-rust` | `"ready"` or `"events"` passed to `bd` |
| `bd_status_write.rs` | `bd-status-write` | Inside `spira-lc/src/`, a call to the store's `close` or `reopen` outside the two files allowed to make it |
| `hold_label.rs` | `hold-label` | Adding the poison or ask label by hand, or a rune excluding beads by those labels |
| `landstate.rs` | `landstate-call`, `landstate-path` | Calls to the landed ledger's functions that do not resolve to a local definition, and file reads on lines naming `landstate` |

Each rule has a short list of files that are out of scope because they are the implementation of the door the
rule protects: the `lifecycle` and `lifecycle-guard` crates, the `spira-lc` modules that speak to the planning
store, the non-work bead rules in `spira-config`, test files, and everything after a `#[cfg(test)] mod` line.
Calls that go through the sanctioned doors (`spira-lc close`, `spira-claim`, `content close`) are recognised
and not reported. Lines that name forge issue or pull-request states are skipped, since `open` and `closed`
mean something else there.

### Brief analysis

A rune brief is scanned for the whole word `bd` (`brief.rs`). A dwarf is never told to run `bd`; the finding
class is `brief-bd`.

### The rowless controls

Some beads have no lifecycle row at all (asks, events, proposals), and a control that looks for beads missing a
row has to read the planning store's status to find them. Those controls are exempt from `bd-status-read` by
file and function name, listed in the `ROWLESS_CONTROLS` constant in `bd_status.rs`. A status read in a listed
function is not a finding; the same read anywhere else in the same file still is.

| File | Function | What it is |
|---|---|---|
| `watchtower/src/probes.rs` | `rowless_beads` | The probe that reports beads the planning store holds open with no lifecycle row |

The exemption is by exact file and exact function name. A function of the same name in another file, or a
function whose name only begins the same way, is still held to the rule. The control is exempt because its
answer cannot come from the lifecycle rows: a bead with no row has no state except the planning store's, so the
only way to find one is to ask the planning store which beads it considers live and look each up. That read
audits coverage and decides nothing about a bead that has a row.

There is no allow-list file, suppression comment or pattern that exempts a read by its shape. A
`bd-status-read` finding is cleared by moving the read to `spira-lc`, by deleting it, by naming the non-work
kind through `spira_config::nonwork` when the bead has no row, or by adding a named entry to `ROWLESS_CONTROLS`,
which is a change to the rule itself.

### Finding classes and the gate verdict

A finding has a class, file, line, and where known the enclosing function, the callee and a detail. It prints as
`file:line: [class] in fn: detail (callee: x)`.

| Refused at the gate | Reported only |
|---|---|
| `direct-write`, `wrapper-write`, `dynamic-verb`, `lifecycle-read`, `landstate-call`, `landstate-path`, `bd-status-read`, `bd-close-rust`, `bd-reopen-rust`, `bd-status-write`, `hold-label` | `credential`, `retired-label`, `deleted-path`, `brief-bd`, `bd-read-rust` |

In gate mode the program prints the refused findings followed by a `REFUSED` message, and counts the others on
one line beginning `not yet refused at the gate:`. With no refused finding it prints
`fence: lifecycle-guard checked <n> files` and exits 0.

## How it fails

| What the caller sees | Trigger | What clears it |
|---|---|---|
| Exit 1 and a `REFUSED` message in gate mode | A finding of a refused class | Read lifecycle through `spira-lc show`, `list` or `state` (or `spira_store::lc_state` in Rust); use `spira_config::nonwork` for beads without a row; if the rule is wrong, change the rule on the same branch. The operator can land past the gate with `SPIRA_LAND_UNGATED=<reason>`. |
| Exit 1 outside gate mode | Any finding | The same, or accept it: outside the gate nothing is refused |
| Exit 2, a usage line | Unknown flag, no path, unreadable `--rules` file | Fix the command |
| Exit 2 in gate mode with zero files | The path given held no shell, Rust or brief file | Point it at the tree; an empty scan is treated as a broken gate, not a clean one |

A file that cannot be read or parsed is an I/O error (exit 2), not a clean file. The Rust rules are textual, so
they can miss a write built from pieces at run time and can flag a line that only resembles one; the
out-of-scope lists and the sanctioned-door patterns are how false positives are removed.

The metrics push is best-effort: a failed push does not change the exit code.

## How it is tested

Unit tests live in each rule module and feed it source text directly. `cli_tests.rs` runs the scanner in
process over directories under `tests/fixtures/`, one per behaviour (a clean tree, each finding class, scoped
files, global flags, wrapper chains, rune briefs), and asserts the findings and the exit code in both modes.

There is no integration or simulator tier; the crate's only inputs are files. The real gate run over the whole
tree is the check that the rules produce no false positive on the harness itself.

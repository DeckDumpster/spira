# sop

A *runbook* (the code calls it an SOP, standard operating procedure) is a short structured text that says
how to recognise a known failure, confirm it, and fix it. `sop` keeps the *shelf* of runbooks: it validates
them on the way in, finds the ones that match an incident, and records each time one was applied and whether
the fix held. It exists so that a failure diagnosed once is handled the same way the next time, and so that
a runbook whose fix does not hold is noticed. The program is used by sessions, chiefly the operations
persona; the library is used by the runtime's shelf lint task, by `watchd` to run a runbook's tool before
escalating, and by [`rule`](../rule/README.md) for the retirement record format. It stores runbooks in the
planning store through `spira-lc`'s content door and calls `spira-lint` and `cockpit-collect`.

## Interface

**Program `sop`.** A slug may be written with or without `sop-`.

| Verb | Purpose |
|---|---|
| `write <slug> [--revive] [-\|<file>]` | write or amend a runbook; `--revive` to write over a retired slug |
| `show <slug>` | the full text; follows a rename |
| `list [--retired]` | the shelf with word counts and symptoms, or the retirement records |
| `match [-\|<file>]` | runbooks matching an incident payload, best first |
| `validate <slug>` | run the validator on text from standard input, without touching the shelf |
| `applied <slug> (--bead <id> \| --pass <id>) --check pass\|fail --held yes\|no\|unknown [--why -\|<file>]` | record a use |
| `log [--bead <id>] [--pass <id>] [--sop <slug>] [--check pass\|fail] [--since <epoch>]` | read the ledger, oldest first |
| `retire <slug> --reason <why>` | remove a runbook, recording who, when and why |
| `lint` | validate every runbook on the shelf |
| `alert-runbooks --shelf <slug>...` | whether each slug resolves, `<slug> held\|missing`; the gate asks this before it repeats a verdict the fence contributed to |
| `alert-runbooks --tree <dir> [--base <rev>]` | the gate fence: every provisioned alert rule's `runbook` annotation resolves as `show` would; exit 75 when the shelf cannot be read |

Exit codes: 0 success; 1 refusal or failure; 2 when the content door is not configured, and from `log` when
the ledger is missing or corrupt rather than empty.

**Library.** `logic` (one function per verb, returning a `Report` of output lines and exit code),
`validate::validate`, `match_sop::score`, `run_spec::{parse, RunSpec, FIELDS}`, `shelf` (parsing and
`Retired`), `ledger`, `synth::render`, `ports::{Bd, Proc, Clock}` and their real implementations in `real`.

**Config keys.** `SPIRA_WIKI`, `SPIRA_TZ`, `SPIRA_RUN`. Environment: `SOP_WORD_CAP` (default 250),
`SOP_WHY_CAP` (default 400), `SOP_PAGE`, `SPIRA_SOP_LEDGER`, `SOP_METRIC_COCKPIT`, and `BEADS_ACTOR`,
`SPIRA_DWARF` or `USER` for the actor.

## State it owns

| What | Format |
|---|---|
| store keys `sop-<slug>` | the runbook text |
| store keys `retired-sop-<slug>` | JSON: `by`, `at`, `epoch`, `reason`, `text`, optional `replaced_by` |
| `<run>/sop/applied.jsonl` | the ledger: one JSON object per line with `ts`, `epoch`, `sop`, `bead` or `pass`, `check`, `held`, `actor`, `shelf`, `note`, `why`; append-only |
| `wiki/notes/standard-operating-procedures.md` in the wiki checkout | generated whole from the shelf |

## How it works

**The shape of a runbook.** A runbook is plain text with labelled fields, each starting a line:

| Field | Required | Meaning |
|---|---|---|
| `SYMPTOM:` | yes | what the failure looks like |
| `CHECK:` | yes | how to confirm this really is that failure |
| `FIX:` | yes | what to do |
| `MATCH:` | no | a regular expression tried against each line of an incident |
| `METRIC:` | no | `KEY subcommand`: a cockpit probe value that must read zero once the fix has worked |
| `RUN:` and `DEADLINE:` | no | a program a watcher may run on the runbook's behalf, and its limit in seconds |
| `ESCALATE:`, `REF:` | no | rendered on the page |

**Validation.** One validator serves `write`, `validate`, `lint` and the runtime's lint task. It requires
the three mandatory fields, a `MATCH` that compiles, a `METRIC` of the stated shape, a text within the word
cap, and a well-formed `RUN`. `RUN` is not shell: the program must be a bare name (it is resolved only
inside the release's program directory), arguments may not contain shell metacharacters, the only
placeholders are `{bead}`, `{batch}` and `{repo}`, a `MATCH` line must be present (a match on the slug's
words alone is too weak to run a tool on), and `DEADLINE` must be 1 to 900 seconds. `write` additionally passes the text through `spira-lint`'s inventory rule, which refuses
real hosts and absolute paths.

**Writing and retiring.** `write` stores the text, then regenerates the wiki page and commits exactly that
page (pulling and pushing when the checkout has an upstream). `retire` first stores a retirement record
holding the full text, then removes the runbook; if the removal fails the record is removed again. Writing
to a retired slug is refused without `--revive`, which also deletes the record.

The page's path is `SOP_PAGE` when set, otherwise `wiki/notes/standard-operating-procedures.md` under
`SPIRA_WIKI`. When the current directory is itself a worktree of that wiki, the page is written in the
worktree instead. The two are compared by git's common directory, not by path, because a worktree and its
origin checkout are one repository under two paths.

**Matching.** `match` scores each runbook against a payload. With a `MATCH` line the score is the number of
distinct payload lines the expression hits, case-insensitively. Without one the score is the number of the
slug's words (longer than three letters) found in the payload, a deliberately weak fallback. Output is one
tab-separated line per hit: key, how it matched (`MATCH`, `key-tokens` or `BAD-REGEX`), score, `run` if it
declares a tool, and the symptom.

**Recording a use.** `applied` needs an incident to attach to (`--bead` or `--pass`), whether the `CHECK`
confirmed, and whether the fix held. `--check fail --held yes` is refused, since a fix that was never run
cannot have held. When the runbook has a `METRIC` and the caller claims `held yes`, `applied` runs the probe
and downgrades to `unknown` unless the value is zero. It then writes a note on the bead and appends the
ledger line. If the shelf cannot be read, the record is still written, marked unverified.

**Reading the shelf strictly.** The store read is retried four times with growing pauses. Verbs that draw a
conclusion (`lint`, `retire`, `write`) treat an unreadable shelf as an error, never as an empty
one. `list` and `match` are informational and treat an unparseable answer as empty.

**Ports.** `logic.rs` reaches the outside only through three traits: `Bd` (the store), `Proc` (the lint scan
and the metric probe) and `Clock`. Tests and the runtime task supply their own implementations.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| content door not configured | `the content door is not configured`; exit 2 | fix the configuration |
| text does not validate | each violation | fix the text; `sop validate` checks without writing |
| text names operator infrastructure | the offending lines | use configuration variables instead |
| `spira-lint` missing | refusal; an unchecked text is not clean | install the release's programs |
| slug was retired | who retired it, when and why | `--revive` |
| shelf unreadable | the verb's refusal to report zero or clean | the store answering |
| `applied` without an incident or with invalid values | the valid choices, explained | supply them |
| ledger line written but bead note failed | told to add the note by hand; exit 1 | add it |
| ledger missing or every line unparseable | `log` exits 2 | `applied` creates it; repair a corrupt file |
| page committed but not pushed | `page committed locally, not pushed` | push the wiki checkout |
| wiki checkout holds other uncommitted changes | `committed … locally; not pushed: the checkout holds other writers' changes`; exit 0 | nothing: a later `sop` commit pass that finds the tree clean pushes it; nothing is stashed |

## How it is tested

`logic/tests.rs` drives every verb through fake `Bd`, `Proc` and `Clock` implementations. Each of
`validate`, `match_sop`, `run_spec`, `shelf`, `ledger`, `synth` and `real` has unit tests beside it.
`tests/it/` (feature `integration`) runs `commit_page` and the `alert-runbooks` diff path in temporary git repositories. The real
content door and the real metric probe are not exercised in this crate.

# habits

`habits` gives a dwarf's session feedback on the code it just wrote, while it is still writing. A habit is
a repository-declared command (a formatter check, a linter, a complexity measure) that runs after an edit
and reports only findings on lines the session changed. It exists so that mechanical review comments
reach the session within seconds instead of at the gate. The `dwarf` runner registers it as an agent hook
for runes that set `RUNE_HABITS=1`; it reads the repository's `.spira/habits.toml` and runs the commands
listed there. The `work` client also links the crate to read check rows.

## Interface

One program, `habits`, started by the agent as a hook. It takes no arguments; the hook payload arrives as
JSON on stdin (`session_id`, `cwd`, `hook_event_name` and the call, or a saga `call_started` entry with
`version` and `work_tree`); the files are those the call changes. It answers on stdout with hook JSON and
always exits 0.

Config file `<repo>/.spira/habits.toml`:

| Table | Fields |
|---|---|
| `[[habit]]` | `name`, `glob`, `run`, `budget_ms` (default 2000), `threshold`, `format` (`gcc`, `rustfmt`, `complexity`, `traceability`). |
| `[[stop]]` | `name`, `run` (may contain `{crate}`), `budget_ms` (default 150000). |

Unknown fields are refused. Library: `habits::dispatch` (the whole hook) and `habits::config` (the file
parser). Metrics: `habit_findings_total`, `habit_resolved_total`, `habit_runtime_ms`, under the service name
`spira-habits`.

## State it owns

`<tmp>/spira-habits/<session>.json`: per session, the set of warnings already shown, the findings last
seen per habit and file, and whether the stop pass has run.

## How it works

On a PostToolUse event for an edit, `habits` finds the repository root from the payload's directory, loads
the config, and selects the habits whose `glob` matches the edited file. They run in parallel, each under
its budget. Output is parsed by the habit's format into findings with a file and line. Findings are kept
only if their line differs from the file's committed version, at most three per habit, and returned to the
session as `additionalContext` under a line of the form
`habits: <name> found N on lines you edited in <file>`. A finding seen before and now gone is counted as resolved.

Two formats carry logic of their own. `complexity` measures each function's cognitive complexity against a
limit (default 20) and against the committed version, reporting only functions that are new or newly over
the limit. `traceability` requires a touched test to name the use case it covers.

On a Stop event, once per session, `habits` works out which crates the session changed and runs each
`[[stop]]` command per crate, again keeping only findings on changed lines, and returns them as a
`systemMessage`.

## How it fails

| Trigger | Result | Clears with |
|---|---|---|
| A habit's program is not found | Skipped; once per session: `habits: <name> skipped (tool not found)` | Install the tool or fix the row. |
| A habit exceeds its budget | Killed and skipped; once per session: `habits: <name> skipped (over its N ms budget)` | Raise the budget or speed the command. |
| `.spira/habits.toml` unreadable or invalid | Once per session: `habits: .spira/habits.toml is unreadable (<error>); no habits run` | Fix the file. |
| No config file | Silent exit 0 | Nothing to clear. |
| Internal panic or the 590-second overall cap | Swallowed; exit 0 with no output | Nothing; a hook never blocks the session. |

## How it is tested

Unit tests in each module cover the config parser, glob matching, each output format, diff-hunk filtering,
budget handling and the session state file, using temporary directories and small shell commands as
habits. There is no integration tier and no test against a real agent hook.

See also [the group document](../docs/components/dwarves-and-work.md).

# spira-ctrl

`spira-ctrl` records which parts of the harness an operator has switched off on purpose. A suspension names
a subject (a unit or a watched condition), a reason and an owning bead, so that a unit found stopped can be
told apart from a unit that broke. The program `ctrl` edits the record; the installer, the reconciler and
the watchtower read it, the last two through the library, to leave suspended subjects alone.

## Interface

**Program `ctrl`.**

| Verb | Purpose | Exit |
|---|---|---|
| `suspend <subject> --reason <text> --owner <bead> [--until YYYY-MM-DD] [--force]` | record a suspension | 0, 1 when refused |
| `resume <subject>` | remove it; a subject that was not suspended is said so and is not an error | 0 |
| `check <subject>` | is it suspended; prints nothing, for use in a shell condition | 0 yes, 1 no |
| `reason <subject>` | print the reason, or nothing when there is none | 0 |
| `list` | every suspension with its fields | 0 |
| `suspended` | one `subject<TAB>reason` line each, so a caller reads every suspension in one process | 0 |
| `divergence` | where the record and the units disagree, one `ctrl: DIVERGENCE …` line each | 0 with `ctrl: 0 divergences`, 1 if any, 2 if the file is unreadable |

A record file that does not exist is an empty record to every verb: `check` answers 1, `reason` and
`suspended` print nothing, `list` says there are no entries.

**Library `spira_ctrl`:** `read`, `reason`, `declared` and `subject_of_masked_unit`.

**Config keys:** `SPIRA_CTRL` (the path of the record), `SPIRA_INSTANCE`, `SPIRA_TZ`. The environment
variable `SPIRA_SYSTEMCTL` replaces the unit manager's command-line program in tests.

## State it owns

One JSON file at `SPIRA_CTRL`: subject, then the operation `suspend`, then the fields `reason`, `owner`,
`when`, `by` and optionally `until`. `when` is the date of the suspension in the time zone `SPIRA_TZ`, and
`by` is the invoking user. Keys are sorted and the file is replaced by writing a temporary file and renaming
it. `resume` removes the subject's `suspend` entry, and the subject itself once it holds no other operation.

## How it works

The subject of a unit is its file name without the extension and without the `-<instance>` suffix. `suspend`
accepts a subject only if something consults it: a unit file exists for it, or it is one of the watchtower's
named conditions. `--force` records any subject, and a subject that is already suspended is recorded again
without the check. Each change emits the metric event `spira_ctrl_state_changes`.

`ctrl` records intent and never applies it: it does not stop anything, and nothing re-applies the record on
a timer. Stopping or masking the unit is a separate act. A tool that enforced its own record would hide a
unit someone stopped by hand behind a re-enable, so `divergence` reports the disagreement instead, in both
directions: a suspended subject whose unit is active or enabled, and a masked unit with no suspension. It
asks the unit manager for each unit form a subject expands to, and maps a masked unit file back to its
subject by the rule above.

## How it fails

| Condition | Message |
|---|---|
| `suspend` without `--reason` or `--owner`, or with either empty | `ctrl: --reason is required` or `ctrl: --owner is required`, exit 1 |
| `--until` not a date | `ctrl: --until must be a YYYY-MM-DD date`, exit 1 |
| An unknown flag | refused, exit 1 |
| A subject nothing consults, without `--force` | `ctrl: refused: nothing consults <subject>. …` followed by the watchtower's condition names, exit 1 |
| The record cannot be written | `ctrl: failed to update control file: <error>`, exit 1; the old file stands |
| The record is not valid JSON | `read` returns an error naming the file; `divergence` prints `ctrl: cannot read control file: <error>` and exits 2 |

## How it is tested

Unit tests in `src/lib.rs` cover the file format, the subject rule, the refusals and divergence, with a
temporary directory and a stand-in for the unit manager program. There is no integration tier.

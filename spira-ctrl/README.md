# spira-ctrl

`spira-ctrl` records which parts of the harness an operator has switched off on purpose. A suspension names
a subject (a unit or a watched condition), a reason and an owning bead, so that a unit found stopped can be
told apart from a unit that broke. The program `ctrl` edits the record; the installer, the reconciler and
the watchtower read it, the last two through the library, to leave suspended subjects alone.

## Interface

**Program `ctrl`.**

| Verb | Purpose | Exit |
|---|---|---|
| `suspend <subject> --reason <text> --owner <bead> [--until YYYY-MM-DD] [--force]` | record a suspension | 0 |
| `resume <subject>` | remove it | 0 |
| `check <subject>` | is it suspended | 0 yes, 1 no |
| `reason <subject>` | print the reason | 0 |
| `list` | every suspension with its fields | 0 |
| `suspended` | one `subject<TAB>reason` line each | 0 |
| `divergence` | where the record and the units disagree | 1 if any, 2 if the file is unreadable |

**Library `spira_ctrl`:** `read`, `reason`, `declared` and `subject_of_masked_unit`.

**Config keys:** `SPIRA_CTRL` (the path of the record), `SPIRA_INSTANCE`, `SPIRA_TZ`. The environment
variable `SPIRA_SYSTEMCTL` replaces the unit manager's command-line program in tests.

## State it owns

One JSON file at `SPIRA_CTRL`: subject, then the operation `suspend`, then the fields `reason`, `owner`,
`when`, `by` and optionally `until`. Keys are sorted and the file is replaced by writing a temporary file
and renaming it.

## How it works

The subject of a unit is its file name without the extension and without the `-<instance>` suffix. `suspend`
accepts a subject only if something consults it: a unit file exists for it, or it is one of the watchtower's
named conditions. `--force` records any subject. Each change emits the metric event
`spira_ctrl_state_changes`.

`ctrl` does not stop anything. Stopping or masking the unit is a separate act; `divergence` reports the two
ways the record and the units can disagree: a suspended subject whose unit is active or enabled, and a
masked unit with no suspension.

## How it fails

| Condition | Message |
|---|---|
| `suspend` without `--reason` or `--owner` | refused, naming the missing flag |
| `--until` not a date, or an unknown flag | refused |
| A subject nothing consults, without `--force` | refused, naming the subject |
| The record is not valid JSON | `read` returns an error naming the file; `divergence` exits 2 |

## How it is tested

Unit tests in `src/lib.rs` cover the file format, the subject rule, the refusals and divergence, with a
temporary directory and a stand-in for the unit manager program. There is no integration tier.

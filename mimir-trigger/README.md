# mimir-trigger

`mimir-trigger` is the library that decides when a periodic persona pass is due. Mimir is the persona that
reviews recent failures and proposes improvements; its work arrives as an ordinary bead, and something has
to file that bead at the right moments without filing a second while one is open. This crate holds the pure
trigger rules and the reads they need. It has no program. The scheduler's `trigger.mimir` task
(`spira-runtime/src/tasks/f/trigger_mimir.rs`) is its main caller, and the `trigger.groom` and
`trigger.warden` tasks reuse its lane and open-trigger checks.

## Interface

| Module | Functions | Purpose |
|---|---|---|
| `engine` | `time_trigger(elapsed, threshold)`, `landing_trigger(count, threshold)` | The two threshold rules; each fires at its threshold. |
| `engine` | `landing_id`, `parse_landing_ids` | Extract landed bead ids from commit subjects, deduplicated. |
| `engine` | `invalid_closed_rows` | Deduplicate invalid-closed findings by bead id, dropping rows marked `ALLOWED-IC`. |
| `engine` | `TriggerReason`, `reason_text`, `description`, `trigger_labels`, `parse_repo_map` | The filed bead's title reason, body and labels. |
| `lanes` | `LaneLabels`, `repo_lanes`, `lane_admitted` | Whether a repository admits beads on a lane. |
| `observe` | `open_trigger_count_on`, `json_ids`, `unfinished_count` | How many trigger beads are still open. |
| `observe` | `read_epoch`, `landings_since`, `landings_everywhere`, `git_log_subjects` | A stored time, and the landings since a time. |
| `observe` | `invalid_closed_raw` | Runs `strand`'s invalid-closed detector in-process. |
| `observe` | `pinned`, `lane_labels`, `registry` | Reads from the task's pinned configuration. |

Config keys read by the `trigger.mimir` task: `SPIRA_RUNTIME_TRIGGER_MIMIR_SECS` (cadence),
`SPIRA_MIMIR_MAX_GAP_SECONDS`, `SPIRA_MIMIR_LANDING_INTERVAL`, `SPIRA_MIMIR_MAX_BEADS`,
`SPIRA_MIMIR_LABEL`, `SPIRA_RUN`, `SPIRA_REPO_MAP`, `SPIRA_HOME_REPO`, and the six lane label keys
(`SPIRA_PLAN_LABEL`, `SPIRA_INCIDENT_LABEL`, `SPIRA_GROOMER_LABEL`, `SPIRA_MIMIR_LABEL`,
`SPIRA_SPIKE_LABEL`, `SPIRA_CZAR_LABEL`).

`git_log_subjects` runs one outside program, `git log`, bounded, on a repository's base ref.

## State it owns

None. It reads one file the persona's session writes, `<run>/mimir.watermark`, the time up to which
failures have been reviewed. The time of the last completed pass comes to the task on
`persona/mimir/pass`.

## How it works

The task files at most one trigger bead per pass, and only when every guard passes and at least one rule
holds. Its `decide` function checks the guards in this order:

1. The world is not halted.
2. `open_trigger_count_on` returned zero. It lists beads carrying the trigger labels through the store's
   `content list`, then counts those whose lifecycle row is in a builder state (READY, WORKING or REWORK)
   and does not hold `poison`. A bead with no row is not counted.
3. `lane_admitted` says the persona's lane is admitted: by the home repository, or failing that by a
   repository in the map.
4. The three numeric keys parse.

Rules, any one of which fires:

| Reason | Rule |
|---|---|
| time | `now - lastpass >= SPIRA_MIMIR_MAX_GAP_SECONDS` |
| landing | landed beads since the watermark `>= SPIRA_MIMIR_LANDING_INTERVAL` |
| invalid-closed | `strand`'s detector reports at least one row that is not `ALLOWED-IC` |

`landings_everywhere` sums `landings_since` over the home repository and every other repository in the map
whose path is a directory. `landings_since` resolves the repository's landing ref and reads commit subjects
after the given time. `git_log_subjects` holds the result per tip commit, so an unchanged ref is not read
again; a held read that started later than the time now asked for is read afresh. `landing_id` recognises
the landing commit form, the merge forms and a subject that begins with a bead id and a colon.

The filed bead is titled `Mimir pass — <reason>`, of type task and priority 3, labelled with the persona's
labels and `delivers:note:<run>/mimir.log`. The task adds two protections of its own: it skips when it
filed a trigger less than `SPIRA_MIMIR_MAX_GAP_SECONDS` ago, and its file effect counts open triggers again
before writing, under an idempotency key derived from the quarter-hour.

## How it fails

- `open_trigger_count_on` returns `Err` when the content list cannot be called
  (`content list unreadable (...)`), exits non-zero, is not a JSON array, or when the lifecycle rows cannot
  be read (`lifecycle state unreadable (...)`). The task records the pass as skipped with `unreadable`; an
  error is never taken for zero.
- `read_epoch` returns 0 for a file that is missing, empty or not all digits. A task that has heard no
  finished pass takes the elapsed time to be the whole epoch, so the time rule fires; a missing
  `mimir.watermark` counts landings from the beginning.
- `landings_since` returns 0 when the repository has no landing ref or its path is not a directory.
  `git_log_subjects` returns no subjects when `git` cannot be run. Either way the landing rule sees fewer
  landings and the time rule still applies.
- `pinned` and `lane_labels` return `<key> is not in the task's pinned config`; `registry` returns the
  error from locating the home directory. Each fails the task's observe step.
- `invalid_closed_raw` returns `Err` when `strand`'s configuration does not resolve or the store client is
  not configured, which also fails the observe step.
- A lane that is not admitted, or a numeric key that does not parse, skips the pass (`lane`, `unreadable`).

## How it is tested

All tests are unit tests inside the modules; there is no `tests/` directory.

- `engine`: each commit-subject form, precedence between forms, deduplication of a merge and its landing
  commit, a fixture window of real subjects, repo-map parsing, both thresholds at their boundary,
  invalid-closed filtering and deduplication, labels with and without a scope, reason text and description.
- `lanes`: no lanes column and an empty field admit every lane; each repository mode's lane set; the home
  repository checked first and the map as fallback.
- `observe`: `git_log_subjects` against a temp-directory git repository (held per tip, cut by the requested
  time, re-read on a moved tip or an earlier time); landings read from a repository whose only remote is not
  `origin`; `unfinished_count` over hand-built rows, including a poisoned trigger and one already handed on;
  and the open-trigger count through a fake store transport.

The task's guards and filing are tested in `spira-runtime/tests/it/task_f_trigger_mimir.rs`.

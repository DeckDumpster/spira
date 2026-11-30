# test-plan

`test-plan` holds the use-case catalogue: a typed list of the behaviours the harness promises, each with an
id and the cheapest tier of test that would catch its regression. The catalogue exists so that test coverage
is measured against stated behaviour rather than against lines of code, and so that deleting the last test of
a behaviour is noticed. The crate validates the catalogue files, joins them with what each suite says it
covers, and produces a coverage matrix. Its library is used by [`spira-lint`](../spira-lint/README.md), whose
`plan-matrix` rule enforces it at the gate; its program is used by scripts and by rounds for reporting. See
[Gates and tests](../docs/components/gates-and-tests.md).

## Interface

One program. `FILE|-` means a file, or stdin when the value is `-`.

| Verb | What it does |
|---|---|
| `catalogue-ids --catalogue-dir DIR` | Print one `<id> <tier>` line per use case, sorted. |
| `validate --catalogue-dir DIR [--suites FILE\|-] [--prev-suites FILE\|-]` | Report catalogue errors, then ids a suite names that no catalogue declares, then use cases orphaned since the previous snapshot. |
| `orphans --catalogue-dir DIR --suites FILE\|- --prev-suites FILE\|-` | Report catalogue errors and orphaned use cases only. |
| `gaps --catalogue-dir DIR --suites FILE\|-` | Report use cases that nothing covers and that carry no `uncovered` record. |
| `launcher-gaps --catalogue-dir DIR --suites FILE\|-` | List declared launchers no suite covers. Reports; always exit 0. |
| `launcher-sites --catalogue-dir DIR --root DIR` | Check each launcher's file exists and contains its marker string. |
| `matrix --catalogue-dir DIR --suites FILE\|- [--timings FILE]` | Print the coverage matrix as JSON. |
| `render [--matrix FILE\|-]` | Turn a JSON matrix into markdown. |
| `write-matrix ... --out-json PATH --out-md PATH` | `matrix` and `render` in one process, written to files. |
| `coverage-report --catalogue-dir DIR --suites FILE\|- [--prev FILE] [--round ID] --out-json PATH --out-txt PATH` | Write per-area coverage for a round and push gauges to `SPIRA_METRICS_ENDPOINT`. Reports; never gates. |
| `schema catalogue\|matrix` | Print the JSON Schema of either document. |

Checking verbs print `ok` and exit 0 when clean, and print each violation and exit 1 otherwise.

Library entry points: `load_catalogues`, `parse_catalogue`, `unknown_uc_violations`, `orphan_violations`,
`tier_budget_flags`, `coverage_gaps`, `launcher_gaps`, `launcher_site_violations`, `build_matrix`,
`render_markdown`, and the types `Catalogue`, `UseCase`, `Tier` and `SuiteCoverage`.

## State it owns

None at run time. The catalogue files themselves, `docs/test-plan/<area>.toml`, are source files that people
edit; this crate defines their format. The matrix documents it writes go where the caller says.

## How it works

A catalogue file describes one area. It carries an `api_version`, an `area` that must equal the file's name,
and a list of use cases. A use case has an `id`, a `tier` from `T0` to `T4`, a `statement` of the behaviour,
and two optional tables. `uncovered` records why nothing covers the use case yet, and must give a reason, a
date and a bead; a marker without all three is rejected. `launcher` declares a command that something outside
the harness starts, by naming the file that writes it (`site`) and a string that file must contain (`needle`),
so the declaration cannot outlive the thing it describes.

Every structure rejects unknown fields, so a misspelt key is an error rather than a field nobody reads.
Loading reports each problem with the file and the path inside it, and rejects an id declared twice anywhere.

Suite coverage arrives as JSON: for each suite its path, tier and the tokens on its `# covers:` line. This
crate does not parse suite headers; [`suite-select`](../suite-select/README.md) owns that parser. The `UC-`
tokens on a covers line are the use cases the suite claims.

Four checks are built on the join:

| Check | Refuses |
|---|---|
| Unknown use case | A suite names an id no catalogue declares. |
| Orphan | A use case that some suite covered in the previous snapshot and no suite covers now, unless it carries an `uncovered` record. |
| Gap | A use case of tier T0 to T3 that nothing covers and that carries no `uncovered` record. |
| Tier budget | A suite whose measured time exceeds its tier's provisional budget. This only flags a matrix row. |

The matrix is a deterministic document: the same inputs give the same bytes, with files and rows sorted, so
two matrices can be compared with a plain diff.

## How it fails

- A catalogue that does not parse, whose area does not match its file name, or that repeats an id: each error
  names its path and the program exits 1.
- Unknown arguments, or a required flag missing: a usage message and exit 1.
- `--prev-suites` without `--suites`: refused.
- A suites or timings file that is not valid JSON: the error names the file.

## How it is tested

Unit tests in `lib.rs` and `coverage.rs` cover parsing, each check, matrix construction and rendering from
inline TOML and JSON. The integration test `tests/validate.rs` runs the program against catalogue directories
on disk.

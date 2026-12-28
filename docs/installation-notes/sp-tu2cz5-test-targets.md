# Tests no longer link a program for a `test = false` target

The gate, the round and `work test` select test targets by their `test` flag (`--tests`, `--lib`,
`--bin <name>`) instead of `--bins` and `--all-targets`, which linked an empty test program for every
`test = false` target. A `[[bin]]` or `[lib]` marked `test = false` is no longer built as a test, so a
test added to one does not run; `spira-lint` refuses that (`bin-tests-skipped`, `bin-without-tests`), and
refuses a bin with no test that is not marked `test = false`.

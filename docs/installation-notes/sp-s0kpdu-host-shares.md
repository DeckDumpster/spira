# A session is told what it may use

The `sweep.pool` task now also writes `.shares.json` (jobs, tests at once) under the first
`SPIRA_DWARF_BUILD_BASE`. A builder starts only when it is there, so the scheduler must be running.
`testenv` and `gate` read nothing of the machine: whoever starts `gate` by hand sets `CARGO_BUILD_JOBS`.
For this release only, so that the one before it can judge it, an absent number is stood in for:
`testenv` takes `SPIRA_BATCH_MAXPAR` (else 2) suites at once and 6 jobs, and `build-fence.sh` 6 jobs.

`SPIRA_TESTENV_MAX_RUNS` now defaults to 4. `SPIRA_CERTIFY_PAR` and `SPIRA_TEST_PAR` are required.

Retired: `spira.batch_psi_threshold`, `spira.batch_peak_warn_frac`, `spira.testenv_load_max_pct`,
`spira.testenv_load_wait`. Nothing waits for load or memory pressure, and testenv no longer drops warm
slots when the scratch disk runs short.

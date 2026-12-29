# A step not handed its jobs is refused

`spira/build-fence.sh`, `spira/unit-tests.sh` and a repository's declared tiers no longer stand in 6
jobs: whoever starts one by hand sets `CARGO_BUILD_JOBS`. `testenv` hands `unit-tests.sh` its number.
A `testenv` from an older release hands the script none, so its `--suites unit-tests` run of a tree
carrying this change is refused: activate the release that carries it.

`testenv` refuses an empty `spira.testenv_max_runs`; activation writes 4 where it was empty.

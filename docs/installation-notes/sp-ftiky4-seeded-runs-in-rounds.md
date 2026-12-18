- **A local round of the harness's repository plays new simulator seeds before it lands, and files what the base already breaks.**
  Five new configuration keys: `SPIRA_SIM_SEEDS` (seeds per world per round, `8`; `0` turns it off),
  `SPIRA_SIM_SCENARIOS` (`failures-forge failures-local`), `SPIRA_SIM_SEED_FIRST` (`1000`), `SPIRA_SIM_FILE_MAX` (jobs filed
  per round, `3`) and `SPIRA_SIM_WALL_SECS` (`600`, under the land step's 900 s).
  - Who: the operator of a machine whose rounds run on the host. The step builds `spira-sim` in the round's tree and in a
    detached worktree of the repository at `<run>/sim-base/<repo>`, each under its own `target/`; the first round after
    install may spend its wall on a cold build and then names its seeds as unplayed.
  - Check: `sim-round` rows in the time-series store list the seeds each round played; a failing base is filed as a job
    titled `simulation: <scenario> breaks "<promise>"`. The rounds dashboard has two new panels.
  - If not done: nothing breaks. Set `SPIRA_SIM_SEEDS=0` to switch the step off.

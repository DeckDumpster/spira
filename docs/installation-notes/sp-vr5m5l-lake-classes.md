- **`lake-classes.sh` sorts the session lake's sessions into classes and prints three counts, with two new configuration keys.**
  `SPIRA_LAKE_SPLITS_FILE` (default `$XDG_STATE_HOME/spira/lake-splits.json`) is where accepted class splits are
  recorded, as session ids only; `SPIRA_LAKE_SPLIT_CMD` is a command that reads a prompt on stdin and prints JSON,
  the model that proposes splits (empty: no model is asked and no class is split).
  - Who: the operator, on the machine that holds the lake reader's key (`SPIRA_LAKE_READ_*`).
  - Check: `lake-classes.sh` prints `classes seen = N`, `classes with a test = M`, `sessions in no class with a test = K`
    and the classes, largest first; with `SPIRA_LAKE_READ_URL` unset it says so and reads nothing.
  - If not done: nothing breaks. Keep the splits file with the installation's backups: without it a rerun finds
    the unsplit classes again and asks the model again.

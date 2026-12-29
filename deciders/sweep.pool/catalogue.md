### `sweep.pool`

**Trigger:** A release marker or low-space signal arriving under a build base's `.released`, or a change to the host round's slot

**Reads:** Free space of the build bases' disks and the sizes of pool folders, in `worker-housekeeping`

**Writes or publishes:** Trims released build folders, deletes idle ones, keeps `.pool.json` and `.no-room` in the bases, pushes the `build_dir_*` metrics

**Library:** `deciders` (the decision); `spira-config`, run in the `worker-housekeeping` program

**On failure:** The markers stay, so the next release or signal repeats the pass. A request past its deadline counts as done.

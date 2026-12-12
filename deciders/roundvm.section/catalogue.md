### `roundvm.section` (b)

**Trigger:** Its files and the deadlines it arms; at least 300 s apart

**Reads:** Certification pass rows, the pool state file, the store

**Writes or publishes:** The `VmPool/pool` section in the store, only when the reading changed or the last publish is older than half the section's maximum age

**Library:** `deciders` (the decision); `round-vm` for the read and the publish, which run in the `worker-git` program

**On failure:** A failed publish is asked again at the next wake that measures a difference.

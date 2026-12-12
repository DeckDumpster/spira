### `pilgrimage-close` (CORE)

**Trigger:** No period. A change under `lifecycle/`, `planning/` or `readiness/` or to a branch ref under `spira/`; arms the end of a grace

**Reads:** The live lifecycle rows, the open content rows, the epics' children by parent (closed ones too), the rows of those children by id, and the `push-branches.read` fact of `source-disk`: each live push-mode `spira/<bead>` branch and the repository holding it

**Writes or publishes:** `sentinel-pass.pilgrimage_close` once for each complete epic

**Library:** `decider`

**On failure:** Anything that could not be read decides nothing and leaves what is carried; a close that failed is forgotten so the next turn asks again.

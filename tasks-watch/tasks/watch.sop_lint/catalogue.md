#### `watch.sop_lint` (d)

**Trigger:** 3600 s

**Reads:** The standard-procedure shelf, linted; the world halt

**Writes or publishes:** Files one incident naming the lint findings

**Library:** `sop`, `incident`

**On failure:** Stateless; the incident reference deduplicates. A halted world decides nothing.

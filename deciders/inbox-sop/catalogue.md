#### `inbox-sop` (CORE)

**Trigger:** An offer from `inbox-backlog` or `inbox-health`

**Reads:** The candidates of the offer

**Writes or publishes:** The attempt of the standard procedures, run by `source-watchers`; each candidate's verdict is handed back to the half that offered

**Library:** `deciders` (the decision); `watchd`, `sop` (the attempt, in `source-watchers`)

**On failure:** An attempt that failed or was lost hands nothing back, so the half offers again at its next pass. An answer that is not a list of verdicts escalates every candidate.

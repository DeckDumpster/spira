### `steward-departure`

**Trigger:** Store change under `lifecycle/`, `planning/` or `facts/`

**Reads:** The `steward-departure` and `steward-departure-entry` facts; for each departed item its repository, the brief and head of the landing ref, and the state of the item carrying its entry

**Writes or publishes:** `steward depart <item>` for each entry owed with new inputs (`steward-departure.act`); one retained condition on `watch/steward-departure/<item>` while an entry cannot be committed or landed

**Library:** `deciders::steward_departure` (the decider); `steward` and `git` for the observe and act, which `worker-git` runs

**On failure:** Nothing is held. An observe that did not answer is asked again at the next wake; a failed act is retained and tried again when the landing ref or the carrier moves.

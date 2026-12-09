### `cockpit-tier-600s` (g)

**Trigger:** Cadence `SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS`; early wake on `lifecycle/`, `readiness/`, `batches/`, `planning/`

**Reads:** Five probes: `core_detail`, `dup_refs`, `unsent`, `czar_triggers`, `hel`

**Writes or publishes:** The same merged snapshot

**Library:** `cockpit-collect`

**On failure:** As the fast tier.

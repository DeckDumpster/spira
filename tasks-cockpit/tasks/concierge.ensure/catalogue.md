### `concierge.ensure` (g)

**Trigger:** Its inputs moving; at least 600 s apart, the first look 60 s after the first wake

**Reads:** The Concierge session record, the process running in its directory, the session-hook settings file, the target of the release's `current` link, and whether the session reads its deliveries

**Writes or publishes:** Starts the installed Concierge unit when the session is gone or changed; one operator alert per episode in which the session is not reading (signal plane)

**Library:** `spira-sub`, `release`

**On failure:** A start that failed is not repeated under an unchanged observation. Whether to start, resume or refuse stays with the unit's own script.

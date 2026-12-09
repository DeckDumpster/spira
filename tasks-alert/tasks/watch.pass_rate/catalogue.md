### `watch.pass_rate` (e)

**Trigger:** 900 s

**Reads:** The gate-timing ledger over a trailing window

**Writes or publishes:** A mail to the Concierge when the failure rate crosses the limit, in either direction (signal plane)

**Library:** none (file read), `mail`

**On failure:** A missing ledger reads as healthy. An unchanged state sends nothing.

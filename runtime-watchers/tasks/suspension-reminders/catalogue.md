#### `suspension-reminders` (CORE)

**Trigger:** A change under `lifecycle/` or to the control file `SPIRA_CTRL` (`deliveries/`, `readiness/` and `locks/lifecycle/` are looks and wake nothing)

**Reads:** Suspensions whose `until` date has passed or whose owner has landed

**Writes or publishes:** One reminder mail per suspension; the book of reminders sent

**Library:** `reconciler`

**On failure:** A reminder whose mail fails or is lost is unsent and goes again at the next wake.

#### `watch.off_box` (e)

**Trigger:** a store revision, a ship-directory change or a deadline it armed

**Reads:** The control store's head revision, the newest shipped revision and its time, the last revlog drain's error, the oldest staged snapshot

**Writes or publishes:** Condition on `watch/off-box/all` while the shipped revision lags past its bound or the oldest snapshot is too old

**Library:** `decider` (the `watch-off-box` decider, which takes `ship-status` as a declared fact); the observe of the ship directory is `tasks-alert`'s runner, on `state-store-sqlite`

**On failure:** A failed observe makes and clears nothing. Blind for longer than `SPIRA_LC_SHIP_MAX_AGE_SECS` it says `CANNOT TELL` once. A missing shipped marker is an error, never revision 0.

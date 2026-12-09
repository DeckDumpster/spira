### `cockpit.ensure` (g)

**Trigger:** No period. First look 120 s after the first wake, then on a change to a file it watches or an end of its unit, looks at least 60 s apart

**Reads:** The tmux socket and a few files and settings that are the cockpit's inputs

**Writes or publishes:** Starts the installed cockpit-ensure unit on the first tick and when an input moved

**Library:** `cockpit-ops`

**On failure:** The start is recorded when asked, so a failed run is not retried until an input moves. It never judges cockpit health itself.

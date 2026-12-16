### `untagged-images` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `source-host.images.read`: the declared container backend's storage root and its dangling image count

**Writes or publishes:** an incident `reconciler:untagged-images` for a gap standing past the grace

**Library:** `decider`

**On failure:** A reading `source-host` did not answer is handed to an incident `reconciler:untagged-images` once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again. An answer that a command was cut off at its bound, standing past the same grace, raises that incident titled as a slow container backend, with the measured time.

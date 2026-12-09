### `intake.kit_bump` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_INTAKE_KIT_BUMP_SECS`; early wake on `lifecycle/`

**Reads:** The crate registry named by `SPIRA_KIT_REGISTRY` over HTTP; the carried bumps per site

**Writes or publishes:** A bump bead per site for a new release, or an amended target on an open one

**Library:** `kit-bump`

**On failure:** Per-site failures are a wide-event field only. A version that is not semver fails the probe. An empty registry key makes every tick a no-op.

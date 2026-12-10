### `forge-hook`

**Trigger:** `funnel.state` only, from `tailscaled`'s own notifications; no timer

**Reads:** Whether Tailscale Funnel forwards `/github` to the `forge.changed` listener, as the source judged it from `tailscaled`'s status and serve configuration

**Writes or publishes:** Condition on `watch/forge-hook/funnel` while Funnel is not forwarding; the Funnel-returned cause to `forge.changed` (`forge-hook.funnel-returned`), once per return

**Library:** `deciders::forge_hook` (the decider)

**On failure:** Nothing reads Tailscale's state on an interval. A mapping edited without a `tailscaled` notification is heard at the next one or the next start; `spira-doctor` names a mapping that is absent or points elsewhere. The first state a start hears raises or clears but gives no cause: the listener reads the delivery log at its own start.

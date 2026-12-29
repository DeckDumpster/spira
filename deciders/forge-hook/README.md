# forge-hook

Whether Tailscale Funnel forwards the webhook path to the `forge.changed` listener. It hears
`funnel.state` from the Funnel source, which follows tailscaled; it reads nothing and arms no timer.

While Funnel is not forwarding, the condition is held on `watch/forge-hook/funnel` with the source's
reason. When it forwards again after a not-forwarding state, the condition clears and one
`forge-hook.funnel-returned` request, keyed by the return's number, tells the listener's catch-up
source. A first state that is already forwarding says nothing. A body that does not parse is ignored.
A state that names the listener dormant although deliveries are expected holds `watch/forge-hook/listener`
with that line, and the next state that does not clears it. A could-not-tell leaves Funnel's condition as
it was.

A wake says again what is held, for a publisher that lost it.

The carry is the one an earlier release left on the Funnel source's stream, resumed once by the row.

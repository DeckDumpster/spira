# fleet

Asks for a builder call when fewer dwarves are live than the claimable work some rune takes and the live ceiling
(`SPIRA_MAX_LIVE_DWARVES`) allow. The desired count is the live count plus the judged-claimable,
unheld beads with a nonempty `runes` list, bounded by the ceiling's headroom and by the room the sentinel call's last pass left to start (a full class or a refusal is no gap); the claim view is a declared fact and the live count is
the host program's answer to `unit.live_dwarves`. The step is one `call.wanted` for the
`reconciler` rune, judged effective when the gap is back to nothing by the next backstop. With no
live count delivered, or no room said yet by the sentinel call, it takes no step.

A store change under `lifecycle/` or `readiness/` wakes it. The claim view also reads
`locks/lifecycle/` and `planning/`, which change no count, so it looks at them and does not wake.

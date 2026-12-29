# sp-f19ags: a round being repaired, building or queued for the host slot is not a stalled landing

`watch.throughput` now also reads `spira-lc mending list --live` and wakes on `mendings/`. A pass's
progress carries `build_log`, the bytes of the unit build's logs, and `watch.throughput.observe`
answers `slot_waiting`. When a stall episode ends, the incident item it filed is closed as
`cleared` if it is still unclaimed. No key, verb or unit changes; the activation restarts what
it replaces.

- The stall alarm (`spira-lifecycle-edge-stalled`) stays quiet for an item whose gate gave way to a
  host round, while a round holds the host, up to `SPIRA_TRANSITIONS_GAVE_WAY_MAX` times (default 2)
  for one tip. New `spira-lc gate-wait` verb, written by `worker-git`; `lc-serve` reads
  `SPIRA_ROUND_VM_STATE_DIR` and tells `spira_lifecycle_gave_way`.

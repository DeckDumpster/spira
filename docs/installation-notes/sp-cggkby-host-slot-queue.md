# sp-cggkby: rounds queue for the host round slot and a wait never ends a round

- `round-vm run` no longer exits 78 (`HOST_SLOT_HELD`) and writes no `host-slot-holder` file: a pass
  waits for the host slot in the order it asked, with no end. Its wall counts from when it takes the slot.
- The wait order is kept by tickets in `host-round-queue/` under `SPIRA_ROUND_VM_STATE_DIR`; they need no
  setup and a dead waiter's ticket is swept.
- After each `SPIRA_ROUND_CERTIFY_WALL_SECS` of waiting the pass writes `no slot after Ns, position P,
  holder pid X` on stderr. A holder with the same pid through three of those raises the retained
  `alarm/host-round-slot` (`text`, `since`, `at`), cleared when the holder lets go.
- The batcher no longer certifies again on exit 78, no operator note is sent for a slot wait, and
  `host_slot_held` is no longer kept on a round's stored row (an old row that carries it is read as before).
- `queue round` runs `round-vm run` without `timeout`: its own hang guard stands still while the pass's
  results hold `host-slot-wait`.

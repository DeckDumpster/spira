# asks

Holds a condition on `watch/asks/<ask>-<hash>` for each open ask the store already settles: an
item on its `work-bead:` labels is over, or a design page it names is approved. The line carries
the `resolve` command that closes the ask and the fact that decided it, cut in the fact and never
in the command. A condition stays held while its ask is open, whether or not the fact can be read
again, and is cleared when the ask is no longer open. It closes nothing.

It is woken by a change under `planning/` or `lifecycle/` or in the wiki's design directories,
and at most every `SPIRA_RUNTIME_SWEEP_SECS` seconds, and decides from two store reads (the open
asks under `SPIRA_ASK_LABEL`, the states of the `work-bead:` ids it carried from its last turn)
and the design pages `worker-host` answers to `design-asks.observe`. An item whose state it has
not read yet settles nothing until the turn after, which it asks for at once. A read that fails
or cannot be parsed changes nothing.

Reading an item that is WORKING also reads its claim lock under `locks/lifecycle/` for the lease,
which `asks` does not use: the state change it acts on is already a wake on `lifecycle/`, so it
looks at the lock and does not wake on it.

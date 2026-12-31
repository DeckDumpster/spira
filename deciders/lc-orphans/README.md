# lc-orphans

Requeues a bead that is IN_DELIVERY with no open batch naming it, one per turn. The store's dry run
of `requeue-orphans` is the declared fact: its `orphans` are the gap and its `repos` map each
orphan's round to its repository. Before the apply, the host program is asked which of those rounds
have a live leg or pass scope (`unit.live_rounds`); each round that does, and each whose liveness
was not delivered, is spared with `--live-round`. A dry run that cannot be read applies nothing.

The dry run reads `deliveries/` for each bead no open batch names and leaves out one delivering outside a
round, so the row wakes on it.

The dry run also looks at `locks/lifecycle/` (the lease of a WORKING member that left a round that
never began) and `locks/round/` (a round's lease). Neither changes what it decides from, so it does
not wake on them.

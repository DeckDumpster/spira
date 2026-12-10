# lc-orphans

Requeues a bead that is IN_DELIVERY with no open batch naming it, one per turn. The store's dry run
of `requeue-orphans` is the declared fact: its `orphans` are the gap and its `repos` map each
orphan's round to its repository. Before the apply, the host program is asked which of those rounds
have a live leg or pass scope (`unit.live_rounds`); each round that does, and each whose liveness
was not delivered, is spared with `--live-round`. A dry run that cannot be read applies nothing.

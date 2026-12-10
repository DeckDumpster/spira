# call-wanted

Calls the builder in while plan beads are ready. When the claim view calls any bead of the plan
(`<scope>,plan`) claimable, it emits `call.wanted` on `sentinel-call`'s stream with the count, which
wakes that task to look at the world and start a dwarf. A count the claim view could not give emits
nothing.

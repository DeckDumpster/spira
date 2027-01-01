# batcher.forge

The forge-batch state machine of each `queue` repository. A wake, a forge delivery or a hand-off
(`work.submitted`, `queue.step.cut_wanted`) asks for an observe, handed the pool the store
listed; its answer is decided against the carry, the open batches the store's rounds show and
the effects in flight the store's journal lists. An idle repository with an open batch hands its
settlement to `queue.step` (`batch.settle_wanted`) and arms the merge queue; otherwise it cuts a
round (`fetch`, `assemble`) and asks to open its batch, adopting a batch the store already holds
for the round's members instead of opening a second (and handing its settlement on the same way). An open that fails keeps the round and asks
only the open again; each distinct error gets one red verdict and one message until a batch opens,
and stands as the repository's `batcher` condition, which the ops pane shows. An open refused
because members moved writes a red verdict and forgets the round. One that would recur holds those members, tips and base: a member whose branch brings
a non-member's commits is sent back, and a refusal naming none is mailed to the Concierge; a member that does not merge with the landing ref is withdrawn on the
cut that finds it, and one that conflicts only with members ahead of it after two cuts running at one tip;
a withdrawal that fails is asked again. `src/decide.rs` is the
contract's side; `src/lib.rs` is the machine and its `TABLE`.

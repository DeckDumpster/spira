# batcher.local

The round state machine of the local batcher. A wake or a hand-off (`work.submitted`,
`queue.step.cut_wanted`) asks for an observe of every admitted repository, handed the pool the
store listed; the observe's answer is decided against the carry and the effects in flight the
store's journal lists, and each leg, git action, write, mail and `publish_wanted` is an effect it
asks for. A `unit.ran`, or a `unit.facts` answer that shows a leg ended, moves its round at once
unless the rounds the store lists show it settled. `src/decide.rs` is the contract's side;
`src/lib.rs` is the machine.

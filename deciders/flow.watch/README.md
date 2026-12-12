# flow.watch

The reconciler's flow pass. A wake asks `flow.watch.observe`, the row's runner, what the flow series
read as at that instant: backlog and its baseline, each repository's landings, the stage family
(dwell, round health, rework, dwell regression), the slot samples and the sentinel's longest pass.
The turn that hears the answer judges every invariant through the reconciler's hysteresis, with
the sentinel call's carry as its one declared fact: the task limit it judged and any slot refusal.

A gap past its grace is mailed once per streak on `flow.watch.mail`; a kind named in
`SPIRA_RECONCILER_SHADOW_KINDS` is judged and recorded but not mailed. Every verdict goes to
`flow.watch.status` as a `reconciler-status` row. It carries each invariant's streak, the streak
last alerted for, and the word each last read as. A failed look is asked again at the next wake or the backstop.
Otherwise it wakes when a grace ends, or when a reading next changes by time alone, no sooner than a
look gap after the answer.

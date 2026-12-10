# queue-waiters

Keeps the queue-wait label and hold on the beads that wait behind the queue. With
`SPIRA_QUEUE_WAIT_LABEL` set, a ready bead that blocks on a bead CERTIFIED or IN_DELIVERY and is not
yet labelled gets the label and a `wait` hold; one labelled that no longer does has both removed; a
labelled claimable bead the ready list does not name has both removed too. A labelled bead whose row
is LANDED loses the label and the hold. With no label set it does nothing, and it decides nothing
while the rows or the beads cannot be read.

The ready list is not read: no source supplies it, so the third rule removes every labelled
claimable bead and no bead is added. That is what the sentinel pass did before this decider, and is
reported, not repaired here.

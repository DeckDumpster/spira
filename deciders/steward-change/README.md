# steward-change

Gives each submitted tip its repository's brief selects a steward pass, and records each selected
landing. A woken turn is given four control-store reads, made under its name: the event head,
the keys that moved since the revision it read through, the SUBMITTED, CERTIFIED and IN_DELIVERY
rows, and the states of the ids it carried (those that moved, and the landed items still owed).
It asks the observe (`steward-change.observe`, a request the row's runner answers from git, the
brief at each tip, the item's content and steward facts, and the captures on disk) about the rows
in flight and the landed ones. From the answer it asks for each owed pass or landing record
(`steward-change.act`, which files the pass, writes the fact and pushes the landing metric). A tip with
no verdict holds nothing and publishes nothing. An in-flight tip that cannot be read is read again on the next
pass, and is a retained condition on `watch/steward-change/<item>` once it has stood unreadable past
`SPIRA_RECONCILER_GRACE_SECS` and past `SPIRA_STEWARD_DEADLINE_SECS` from submit; a good read starts that grace
over. The row wakes when the grace runs out. Ids that moved but are not read yet wake it at once; a changed
carry is journaled only when what is owed or held changed, since any other write moves the head it reads.

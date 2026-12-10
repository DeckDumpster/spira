# skuld-drafts

Holds one condition on `watch/skuld-drafts/<request>` for each Skuld request that is DONE and
holds a draft neither filed nor declined, until none is unfiled. It is woken by a change under
`lifecycle/` or `planning/`, at most once a minute.

A look is made of rounds. It is given the keys that moved in the store since the revision it
carried (the first look takes the head as its baseline and holds nothing), adds the requests it
already holds, and reads their states a hundred at a time. For each one that is DONE it asks for the
content of the request (`content show`), which carries its labels, notes and metadata; the answers
decide what is held, from `drafts` for what became of each draft. The line says when a steward
pass owes verdicts, and says OVERDUE once `SPIRA_STEWARD_DEADLINE_SECS` has passed since the
drafts were ready; the earliest such deadline is a wake of its own.

A request that cannot be read does not stop the others. If it was held it stays held; if it was
not, the revision does not move past it, and the look is made again after a minute. A look whose
slice was read in full is followed by another without waiting for a change.

Only a look that changed what is held journals its carry: any other write would move the head the
next look reads, and the look would never end. Everything between the rounds of a look, and a
revision that moved alone, is kept in memory, and a restart resumes from the last journaled carry.

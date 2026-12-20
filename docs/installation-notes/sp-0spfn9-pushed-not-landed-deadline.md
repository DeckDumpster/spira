# sp-0spfn9: the "pushed but not landed" note waits for a deadline

The queue-step decider no longer mails "pushed but not landed on the store" when the store refuses the
land. It carries the refusal (`unlanded`, a new defaulted field of the repo's carry) and mails only if the
batch is still open `LAND_DEADLINE_MS` (10 minutes) later. A batch the reconciler lands in that time sends
nothing. Carries written before this change load unchanged.

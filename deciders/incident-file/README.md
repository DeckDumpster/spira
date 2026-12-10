# incident-file

Files the incident rows their raiser left unfiled. A wake asks for the look
(`incident.file.observe`, a request the store worker answers from the incident view and the
repository map): each unfiled row as what it waits on, with the lanes its repository admits now.
From the answer the decider asks for one pass (`incident.file.run`, one at a time) when any row is
eligible, and otherwise to be woken when the earliest retry time or claim lapse comes. A pass that
claimed rows is looked at again in a second, one that only failed in a minute, and a look or pass
the store did not answer in a minute. It does not poll. `src/lib.rs` is the decision.

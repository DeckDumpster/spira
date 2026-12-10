# incident-file

Files the incident rows their raiser left unfiled. The rows (`incidents list`) are a declared
fact. A wake over a refused row asks which lanes its repository admits now
(`incident.file.observe`, answered by `worker-host` from the repository map); any other wake
judges the rows at once. The decider asks for one pass (`incident.file.run`, one at a time) when
any row is eligible, and otherwise to be woken when the earliest retry time or claim lapse comes.
A pass that claimed rows is looked at again in a second, one that only failed in a minute, and rows
the store could not list or a request that failed in a minute. It does not poll. `src/lib.rs` is
the decision.

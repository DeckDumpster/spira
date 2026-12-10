# watch.refusals

Files an incident for each class of refused lifecycle event that repeats. Each wake reads the
store's refused events over the last day (`ops-refusals`, a declared read), grouped by actor,
event, state and refusal. A class whose count is over the baseline and that was not filed inside
the repeat window is asked filed, worst first and at most a bound per wake, with its key, title
and body. A class is recorded only when its filing succeeded, so a failed one is filed again on
the next wake; the next wake is the end of the earliest repeat window. An unreadable answer is
journaled blind and asked again a cadence later. `src/lib.rs` is the decision; the row's runner in
`tasks-watch` files the incident.

# incident.settle

Settles open incidents. Each wake asks the observe for every open incident: its fixes, each
fix's state and landing (on the landing ref, and whether the active release carries it), the
detector's reading and the label its fix set would carry. From those, `incident-pure`'s
`settle_one` decides per incident: close it with the landings as evidence (or as cleared, when
its detector read the condition end), record a persisting alarm with a note and then a label, or
wait. A changed waiting line, a close and a persist are each logged once. What only time
settles, and a write that failed or was lost, is looked at again a cadence later. `src/lib.rs`
is the decision; the row's runners in `tasks-reconcile` read the store, git and the units, and
make the writes.

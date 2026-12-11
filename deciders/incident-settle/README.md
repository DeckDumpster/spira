# incident.settle

Settles open incidents. The incidents that carry the incident label, the lifecycle rows of the
beads they wait on and the rows of each superseded one's successors are declared facts. Each wake
hands the program the open incidents and their fixes; the program reads each fix's landing (on
the landing ref, and whether the active release carries it), the detector and the label its fix
set would carry. From those, `incident-pure`'s `settle_one` decides per incident: close it with
the landings as evidence (or as cleared, when its detector read the condition end), record a
persisting alarm with a note and then a label, or wait. The close, the note and the label are
store calls the scheduler runs; the log line is the program's. A changed waiting line, a close and a
persist are each logged once. A fix not yet in force waits for a release activation and a
detector that fires or cannot be read for the end of its unit; a write that failed or was lost is
looked at again a cadence later. `src/lib.rs` is the decision; `worker-host`'s
`incident_settle` module reads git and the units.

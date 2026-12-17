# content-drift-check

Raises `incident:lifecycle-content-drift` (priority 1) once the content store has held open, for
the sustain window, more beads than the slack allows whose lifecycle row is terminal: every reader
of content status sees a backlog that is not there. The condition clears, closing the beads it
filed, once the count is back within the slack.

A pass is woken by a bead entering or leaving a terminal state (`bead/+/state`), a content bead
closing or reopening (`bead/+/content`), an ask's state (`ask/#`), or the end of a sustain window it
armed. `source-disk` runs the `reconcile-content` dry run (`content-drift.read`) over the beads with
a lifecycle event since the seq the last read went through, plus those closed or reopened and those
drifted then, and answers the seq it read through and the beads it would close. Each run reads one bounded slice of
events; the source repeats it until it reaches the head, starting no new slice after 2 s, and a read still short of the
head is followed by another at the next sentinel period. A store that did not answer, or an answer that
does not read, raises and clears nothing. It reads `SPIRA_CONTENT_DRIFT_SLACK` (10) and
`SPIRA_CONTENT_DRIFT_SUSTAIN_SECS` (1800) from its environment and passes them back in the reading.

Keys: `SPIRA_CONDITIONS_MAX_FILE`.

Carries the conditions it has standing and the last read (its through-seq and drifted beads):
what the sentinel kept in `content-drift.state`.

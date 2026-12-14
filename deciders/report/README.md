# report

Appends one line to `watchtower.log` for a sweep that is not nominal, counting the escalations its
readings raise, and then advances the lapse marker. It reads the `sweep.report` reading of the
`source-tower` program each time it wakes, which is at least every 30 minutes, when a file the reading
is gathered from changes and at the moment a reading crosses its threshold with no write. A halted
world writes nothing.

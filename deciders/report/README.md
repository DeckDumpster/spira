# report

Says the sweep on `persona/ops/pass` for the ops persona: `wanted` with the rendered report as its
prompt when anything is off, or `nominal` once when nothing is, and then advances the lapse marker.
It also appends one line to `watchtower.log` for a sweep that was not nominal. It reads the
`sweep.report` reading of the `source-tower` program each time it wakes, which is at least every
30 minutes, when a file the report is read from changes and at the moment a reading crosses its
threshold with no write. A halted world says nothing.

# idle-while-ready

Takes the `idle` reading of the `source-tower` program each time it wakes, which pushes each rune's ready work left idle. It raises no alarm: the idle-while-ready rule reads what the reading pushes. It wakes at most every 30 minutes, on a change to the files and records it declares. While a rune is found idle it is also woken within 24 hours.

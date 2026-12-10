# cockpit.ensure

Starts the installed `cockpit-ensure.service` (`layout ensure`) only when an input of the cockpit
moved; it never judges cockpit health. A wake asks one observe of the tmux server's identity, the
change stamp tmux hooks touch, the down marker, the `layout` binaries' mtimes and the cockpit's
conf. On its answer the unit is asked started the first time and whenever the observation differs
from the one the last start ran against; the start is recorded when it is asked, so a red run is
not retried until an input moves. The first wake of a task that has never looked waits
`BOOT_DELAY_MS` for the boot to settle. `src/lib.rs` is the decision; the row's observe in
`tasks-cockpit` reads the files and the tmux socket.

# watch.mend

Watches the mender's bounds and lifts scoped stops whose condition is met. Each wake asks the
observe for the scoped stops that carry a bead condition; the bead's history (a declared read, the
cursor naming the bead) says, one bead a turn, whether it has reached its state. Then, with the
store's `mend-watch --times` (a declared read), a mending past its
deadline, a bead mended more than twice in a day, a stop lifted and a stop kept because its
condition cannot be read are each logged once while they stand; a stop whose bead reached its
state is asked lifted every turn until it is gone. The next wake is the earlier of the next
mending deadline and the time a bead over the daily cap sheds a mend. `src/lib.rs` is the
decision; `worker-host` reads the stops, appends the log and lifts the stop.

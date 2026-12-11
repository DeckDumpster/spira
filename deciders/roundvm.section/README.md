# roundvm.section

Keeps the `VmPool/pool` section of the store current. A wake asks `worker-git` for the hour's
reading of the pool (the pass rows and the pool's state file) and then to publish it. A reading
unlike the one last published is a journaled request; an unchanged one is published in memory
only, so the store hears the pool is still observed and commits nothing. The carry is the
reading a publish answered, so a refused write is asked again on the next wake. The next wake is
when the oldest pass leaves the hour, and a publish that succeeded is refreshed before the
section's maximum age lapses. `src/lib.rs` is the decision; the runners are in `worker-git`.

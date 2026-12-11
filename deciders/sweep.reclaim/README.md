# sweep.reclaim

Four clean-ups, nothing else: idle top-level temporary directories are removed, each checkout
(the wiki's included) with a backlog gets git maintenance, the compile cache is trimmed oldest
first to its cap, and each log over its cap is capped in place. A wake asks `worker-housekeeping`
to observe the host (the disk is the only source; no store row is read), and from that snapshot
asks one request per removal, per checkout, per cache trim and per log. The carry is the pass: it
is reclaiming until each request has ended, whatever the way, and a wake while it reclaims asks
nothing. A removal is lossless but for the lines a log cap drops, so the task runs on a halted
world too. The next wake is when the soonest too-fresh temporary directory has idled long enough,
and a lock-age after a maintenance that failed. `src/lib.rs` is the decision; the runners that
touch the disk and git are in `worker-housekeeping`.

# watch.skew

Asks the operator when the release in force is not the code that landed. Each wake asks the observe
for a snapshot (the `current` release, its manifest and tags, git's tip of the landed base, the
release tool's verdicts, the queue lock); on its answer skew's own check runs over that snapshot and
a question goes out once for each condition it finds. Under a release or a checkout a running commit
behind its base is refreshed, unless the queue lock is held: the pass declines, and the decline is
counted a cadence at a time from its first pass, alarming in the refresh log at three and every 180
after. The next wake is the time the standing decline next alarms.

`src/lib.rs` is the decision. `src/skew_core.rs` and `src/ports.rs` are skew's check and refresh over
the `World` seam, which the `skew` program uses over the host; `src/release_tag.rs` is the release
tags' one ordering. The row's runners in `tasks-watch` read the host, send the question, append the
log and run the refresh.

# watch.throughput

Whether landing has stalled in any registered repository. A wake (a store change, a landing-ref
or world-state message, or the deadline it armed) asks the observe for the landings, the
waiting beads, the day's rounds, the live mending rows and the round record files; the answer is decided against the
carry, with the batchers' carries (declared facts) naming the members they refused for an
unlanded prerequisite. A stall is held on `watch/throughput/<repo>` as soon as it is seen and
ended by the next landing; it files no item, since Grafana's `spira-landing-stalled` reports the
same condition. A stall whose every bead waits on a live prerequisite is reported once instead.
No stall is held while an open round of the repo has progressed within the stall bound (its store row,
the pass's recorded progress and build log, a certify leg it has not been at, its mender's pickup,
commits and checks, or a forge batch's CI activity) or a forge batch's CI run is queued or running
inside its time limit (its workflow's `timeout-minutes`, else `SPIRA_QUEUE_CI_MAXSEC`); a round quiet that long is named with the
phase it stands in, or with the repair of its red. A round whose mender is inside its deadline is
never stalled, and one waiting for the host round slot progresses with the rounds that are not.
The episode's end closes an item an earlier release filed for it, unless someone holds it. Reserved beads, and repos whose `rounds` or `land` lane is stopped, are not
waiting. A passed round left unlanded (at once, with the refusal's line, when a batcher carries that its land was refused and says so with `batcher.local.land_refused`), an undated waiting bead, BLIND and a round
record refused clearing are held as conditions; record files nothing live names are cleared. It
wakes again at the first moment something it is waiting on lapses.

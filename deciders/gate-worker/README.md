# gate.worker

Drains the local gate queue and files one verdict per job.
A wake asks `worker-git` to observe (the queue, the host's measured headroom, whether a host round
is open and how each started leg ended). From that snapshot an idle slot claims the next job
(fix branches, then express, then overdue, then gate-owned, then priority, then the repository
running the fewest, then the oldest; only an express, gate-owned or off-host job while a host round is open; and, unless no gate is running and no host round is open, no gate while the host's cpu or io pressure `some avg10` is above `SPIRA_GATE_CPU_SOME_AVG10_MAX` / `SPIRA_GATE_IO_SOME_AVG10_MAX` or `MemAvailable` is under `SPIRA_GATE_MEM_AVAILABLE_MIN_MIB`, the same for every repository, until the pressure falls or a gate ends), the claim asks the branch's tip, a tip
that matches starts the gate as a transient unit keyed by its slot, and one that moved or is gone
discards the claim.

Each claim counts against every job left waiting, and the carry keeps the count. A job
`MAX_CLAIMS_AHEAD` claims have gone ahead of is overdue: it goes before every job but a fix or
express one, the most passed over first. While a host round holds an overdue job back, no job that
is less overdue starts, unless it is fix, express or off-host, so the slot is free for the overdue
job in the gap between rounds. A job's count starts again once it is claimed.

An off-host job is one whose repository's rounds never take the host round slot (the landing pass
marks a `queue.forge` repository's jobs each time it queues them): no host round holds it back or
cancels it.

A gate-owned job is one whose tip changes the gate's own files (the landing
pass marks it each time it queues it, whether or not it is held): the batcher leaves such a change out of every cut until this gate
passes it, so it is gated while rounds run back to back instead of waiting for a gap that may
never be long enough for a leg. The exception is an overdue job a round holds back: the
gate-owned job then waits for the gaps with it, until its own count puts it first. While a host round is open every job that is neither express,
gate-owned nor off-host gives up the host: a claim whose leg has not been asked for goes back to the inbox, and a gating one has `gate.worker.cancel` asked of it on each pass until its leg ends. The cancelled run ends `NO_VERDICT reason=host-round`, records nothing in the lifecycle, and filing it puts the job back in the inbox as it was. Each gate that gives way is noted with `spira-lc gate-wait`, and each claim ends the note: the lifecycle-wait alarm reads it, and no item state moves. A leg that ended is filed: a verdict that is not PASS keeps its output first.
A leg whose start was refused is filed as not started. A slot waiting on an answer for two
minutes is recovered, and a request that fails or times out (not one lost at a restart) wakes it
again 30 s on. A filed verdict wakes it at once. A request lost at a restart changes nothing: a
leg that was running is observed again and filed once.

The carry is the slots, kept as one row per slot in use (`slot/0003`) and the pool's width, the
rows the earlier release wrote; a slot also keeps the base environment its claiming snapshot gave,
for the leg it starts.

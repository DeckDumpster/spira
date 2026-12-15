# hold-sweep

Looks over every live hold and acts on the ones that have stood too long: raises an ask nobody
has answered, resurfaces a delivered one after 24 hours, reminds the placer of a manual hold every
72 hours, files the `issue-match` pass of a held tip that has none two minutes after it was taken,
reports to the Concierge a tip held for its issue's images with no `issue-match` verdict
`SPIRA_ISSUE_MATCH_DEADLINE_SECS` after it was taken (once per tip), and gives a poisoned bead or a tripped no-progress breaker to a diagnosing agent. A
`wait` past its time is left to `hold-lift`. It wakes on a change under `lifecycle/`,
`readiness/` or `planning/`, a verdict file, and the earliest time it armed for a standing hold.

A pass is a run of turns on the decider contract. The first asks the observe (the world-halt
check, the earlier release's state file, the mailboxes, the diagnosis cases and their verdicts);
the declared facts give the live holds of each kind and the open asks. Each following turn reads
one held bead's history, row and issue, and the turn after the last judges them all and asks for the
first step of each act. Every step is an effect: `reconciler.mail`, `store.call`,
`hold-sweep.start` and `hold-sweep.case`; `hold-sweep.record` writes the log
and the remedy events. Intermediate turns keep their carry unjournaled, so only the carry a pass
ends with is kept; after a restart the sweep begins afresh.

The sweep's state (`last_pass`, `acted`, `next_due`) is the carry. The first pass adopts the
file an earlier release kept, once.

`rule` holds the judgement (what a hold calls for, the breaker, the next time to act); `history`
reads a bead's events; `acts` builds the steps of an act and the texts they send.

- `SPIRA_RECONCILER_SHADOW_KINDS`: kinds the sweep records but does not act on (`*` for all).
- `SPIRA_NO_PROGRESS_BREAKER_CLAIMS` and `..._WINDOW_MINUTES`: the breaker; unset or zero skips
  every wait and says so.
- `SPIRA_ISSUE_MATCH_DEADLINE_SECS`: how long a tip waits for its match verdict.
- `SPIRA_HOME_REPO`: where a diagnosis's harness defect is filed for Skuld.
- `SPIRA_HOLD_DIAGNOSIS_DEADLINE_SECS` and `SPIRA_HOLD_DIAGNOSIS_FALLBACK` (`1` mails the concierge and holds on no verdict).

A failed `list-asks` read fails the whole pass: it cannot tell, acts on nothing and keeps the time
last armed.

## Delivered

`delivered` is the one judgement, shared with `bead-sweep`, of what was delivered for an ask hold.
An operator question is an open ask (`list-asks`). A Concierge question has no ask record: it is a
`question` or `decision` mail naming the bead, in the Concierge's mailbox, read, unread or
archived, which both sweeps' observes read (`worker-host`'s `concierge_mail`). It counts for a hold
only if delivered no more than ten minutes before the hold was placed and not answered before it.
A delivered question is waited for and reminded once after 24 hours, to the mailbox it went to; one
already answered is left to the lift. An ask hold with none is raised as never delivered. When the
asks or the mail cannot be read, the ask holds are skipped and the reason is logged.

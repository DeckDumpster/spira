# sp-28llij: a pilgrimage ends on the Concierge's report

A pilgrim's `work done` no longer closes its item. A walk with defects waits on them. Any other is
held (a manual hold) and the Concierge is mailed a request, sent again by the scheduler's pass until
the mail takes it. The Concierge answers with `pilgrimage report <id> clean|defect|again`.

- `pilgrimage` keeps only `report` and `status`; `open`, `walk`, `defects`, `wait`, `clean`,
  `handoff` and `done` are gone, because the work itself records them.
- `work done` takes `--not-walked "<step>"`, repeatable.

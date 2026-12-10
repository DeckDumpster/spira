# epic-edges

Rewrites a `blocks` edge onto an open epic as a parent-child edge: an epic closes only when its
children do, so the edge could never clear. It is woken by a change under `planning/` and by the
reconciler's backstop, reads the open epics and the edges that depend on the ones the last turn
saw, and converts the first such edge, once per turn: the `blocks` edge is removed, and when that
was done the parent-child edge is added. A step is judged by whether the count of such edges
shrank; steps that do not close the gap, or a reading that stays unreadable past the grace, are
handed to an incident as `reconciler:epic-edges`.

# sp-lefz29: six scheduler deciders that never acted are removed

`spira.cockpit_dashboards`, `spira.epic_labels` and `spira.default_watchers` are no longer keys. Remove
them from `spira.toml` if present.

What each decider was for, and what does that now:

- `recompute-blocked`: asked for the blocked state to be recomputed when the plan was starved; every
  request was refused. The `content recompute-blocked` verb stays, and `strand-check` sends it.
- `inconsistent-rows`: reported rows whose holder disagreed with their state. Nothing does; nothing read
  the report.
- `cockpit`: rebuilt a missing tmux server or session and healed dashboards and hooks. `cockpit.ensure`
  still runs `layout ensure`. Rebuilding a missing server or session unasked is dropped: run `cockpit.sh`
  or `rebuild`.
- `epic-edges`: turned a `blocks` edge onto an open epic into a parent-child edge. Nothing does it
  unasked; `bead dep convert` does it by hand.
- `takeover-end`: freed a bead whose directed-takeover owner had died. Nothing does it unasked; the
  `spira-lc takeover-end <bead> <owner>` verb stays.
- `pilgrimage-close`: announced and closed a finished epic. `spira-lc reconcile-content` closes an epic
  once every child is terminal. The completion notice to the watchers or the operator is dropped.

The three keys' lines in `spira/testlib/complete.toml` stay in this change so the fixture still resolves
against the active release. They go in a later change, once this release is in effect.

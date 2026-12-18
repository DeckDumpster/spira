# sp-bxp22u: landed work that old-tree landings undid is back

Four things an installation depends on return:

- `queue activate-landed` (the verb, and the detached activation wrapper and deploy-fault retry unit that
  run it; the deploy-fault unit text changes, so reinstall units with `install`).
- An edit's event in the control store holds only the changed columns (`notes_added`, `description_at`,
  `description_cut`, `description_added`) in place of the whole item. Events written meanwhile keep the
  whole shape and need no conversion.
- `spira-lc admin-history` is sent over the socket by the client.
- `spira/metrics-stack.sh` allows 60 seconds for its first network create instead of 5.

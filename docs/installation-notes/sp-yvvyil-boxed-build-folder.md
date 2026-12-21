# A boxed session leases a build folder

- A boxed builder session now holds two build folders: the ordinary one on the host, and one under
  `<base>/<repository>@box/` that the box writes.
- The box's folder is emptied when the session ends, so each boxed session builds cold.

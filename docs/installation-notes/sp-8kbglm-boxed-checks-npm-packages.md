# A boxed session's checks get their npm packages

Nothing to configure. Where a repository's check runs `npm` or `npx`, `work checks` for a session in a
box fetches the locked packages on the host, so the host needs to reach the npm registry, and `npm` from
the repository's dev shell or on the host. A branch that changes a `package-lock.json` cannot run those
checks in a box.

To check: `dwarf box-drill --repo <name> --stand-in --test ""` reads `ran` on every line.

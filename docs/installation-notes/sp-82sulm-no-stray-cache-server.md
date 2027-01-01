- **A harness build no longer starts an `sccache` server of its own** when a shared store is configured; while
  `spira-sccache-server` is away it compiles uncached. A script run by such a build that starts a private server
  must `unset SCCACHE_MULTILEVEL_CHAIN` first.
- The `spira-sccache-server` unit already running keeps its old definition until it next stops. To give it the
  one that clears a stray server itself, run `systemctl --user stop spira-sccache-server`; the next build
  starts it again.

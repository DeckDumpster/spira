`work test` in a worktree with no `tools/test-sandbox/runner` now runs `testenv <commit> <repo>`, and a boxed
session's run is made by the host through its session door. Such a repository needs a suite testenv can run: a
registered check policy or `.spira/testenv.toml`. Without a check policy, a boxed session can edit the tiers
that then run on the host's container runtime with network; register an offline policy to close that.

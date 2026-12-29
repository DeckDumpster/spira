# The undeclared-program lint reads nix and the container engine

`spira-lint`'s `deps-lint` no longer reads `spira/deps.toml`. A host that runs the full lint (the
gate and the landing round) needs nix, a substituter it can list, and a container engine, which
builds the `system` stage of `spira/testenv/Containerfile`. Under the gate the engine and nix's path
are those of the tree's fixture config (podman, the default profile), not the host's. The first run
after either file changes downloads and builds; without them the lint refuses.

`spira-env` gains `psmisc` on Linux, and the test image gains `openssh-client`.

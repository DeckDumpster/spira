# The undeclared-program lint reads nix and the container engine

`spira-lint`'s `deps-lint` no longer reads `spira/deps.toml`. A host that runs the full lint (the
gate and the landing round) needs nix at `spira.nix_profile_bin`, a substituter it can list, and the
declared container backend, which builds the `system` stage of `spira/testenv/Containerfile`. The
first run after either changes downloads and builds; without them the lint refuses.

`spira-env` gains `psmisc` on Linux and `openssh` on macOS. On a Mac, that `ssh` comes ahead of the
system's on Spira's PATH and does not read Apple's `UseKeychain` option.

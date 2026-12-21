# An activation no longer collects the nix store

Install and `release activate` start no `nix-collect-garbage` unit, and `run/nix-gc.log` is no
longer written. Repo dev shells now stay in the store until nix itself frees space.

Add `min-free` and `max-free` (bytes) to the machine's `nix.conf` (`/etc/nix/nix.conf`, or
`$NIX_CONF_DIR`) so the store is still bounded; `doctor` warns, under spira-env, while either is unset.
`SPIRA_NIX_PROFILE_BIN` stays and is still required.

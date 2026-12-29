- **A host round no longer needs the round-VM settings, and takes `sccache` from its own `spira-env`.**
  Rounds that go to a VM are refused as before.
  - Who: nobody has to act. An installation with no round VMs may remove a `SPIRA_ROUND_VM_HOST_KEY` or
    `SPIRA_ROUND_VM_CACHE_HOME` it set only to get a host round through, and a `sccache` it linked into its
    cargo home's `bin`.
  - Check: a host round starts with both settings unset.
  - With `SPIRA_CARGO_HOME` and the cache home both empty, a host round of the harness uses `~/.cargo`. It
    installs the tree's toolchain there and relinks `~/.cargo/bin` to it when the two differ; set
    `SPIRA_CARGO_HOME` to another directory to keep `~/.cargo` as it is.
  - If not done: nothing breaks.

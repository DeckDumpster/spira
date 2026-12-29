`gate prebuild` now takes the build a host round kept, and compiles only when there is none.

- A round's tests compile under the `dev` profile into `target/debug`. The `unittest` cargo profile stays in
  `Cargo.toml` only so the release already running can certify the change that replaces it.
- A host round's `target/debug` and `target/spawn-tally` are links into `<SPIRA_GATE_TARGET_ROOT>/host-round/`.
  The first round after this release rebuilds those from nothing, and its selective clean drops the workspace
  crates once. The old `<run>/host-round/round-work/target/unittest` is left unused and can be deleted.

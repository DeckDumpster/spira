# A boxed builder can be drilled, and its `work review` is its own tool's

- New command: `dwarf box-drill` runs every `work` command a builder needs in the real box and prints
  `ran` or `refused` for each. It makes a scratch item and branch and removes them. To drill a boxed
  tool that no persona lists, name its sign-in: `dwarf box-drill --sign-in <tool>:<dir>`.
- In a box, `work review` now runs the session's own tool, in a second read-only box. No Claude
  reviewer is started there. Sessions outside a box are unchanged.
- The box's config now carries `testenv_build_hang_secs` and the four `*_test_deadline_*` keys, so
  `work test` runs in it.
- `release smoke` has a new step, `box drill`, which needs rootless podman and the toolchain spira-env
  installs, and a new shipped file, `spira/acceptance-acp.sh`.

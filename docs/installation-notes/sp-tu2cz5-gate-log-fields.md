# gate.log: programs reused, and why a builder's directory was not used

A `gate.log` line gains `test_binaries_reused=` beside `test_binaries_linked=`, which now counts only
the test programs the build linked. A gate that did not build in its builder's directory adds
`builder_unused=<reason>`. A round prints `round-vm: TEST-PROGRAMS linked=<n> reused=<n>`.

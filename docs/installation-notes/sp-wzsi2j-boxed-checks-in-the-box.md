# A boxed session's checks run in its own box

Where a repository registers no check policy, a boxed session's `work checks` and `work submit`
run their rows and the contract check in the box's own toolchain (offline, over a private root);
a registered check policy still decides when there is one. The box now also mounts
`spira/conf.toml.d` beside `spira/conf.d`, and `work review` defaults to the repository's landing
ref (`WORK_LANDING_REF` in a box). A release without `spira/conf.toml.d` mounts only `conf.d`, as before.

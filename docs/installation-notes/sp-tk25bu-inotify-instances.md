A Linux host needs `fs.inotify.max_user_instances` high enough for Spira's services and a test run together (a full
integration run holds 88 instances). `doctor` now has a `file watches` section that warns, with the command that raises
the limit, when too few are left. It never fails the run. Set it in `/etc/sysctl.d/`, for example
`fs.inotify.max_user_instances = 1024`.

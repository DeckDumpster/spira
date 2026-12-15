# system-paths

`system-paths` is a library of string constants: every absolute operating-system path the harness names, on the
host or inside a container or virtual machine it builds. It exists so that one crate is the only place a
literal such as `/proc` or `/etc/systemd/system` appears; every other path in the workspace is relative or
joined to a root resolved at run time (the run directory, the release directory, a repository checkout). Its host
constants are defined in [`spira-provider-sdk`](../spira-provider-sdk/README.md) and re-exported here; it depends on nothing else and calls nothing. About two thirds of the workspace's crates depend on it.

## Interface

No program, no configuration keys. The library exports `&str` constants in two namespaces and three macros.

| Group | Examples | Used for |
|---|---|---|
| Kernel filesystems | `PROC`, `PROC_SELF`, `PROC_SYS`, `PROC_PRESSURE`, `PSI_IO`, `PSI_CPU`, `SYS`, `SYS_FS_CGROUP`, `DEV`, `DEV_NULL`, `DEV_URANDOM`, `DEV_STDIN` | Reading process, pressure and cgroup counters. |
| Temporary and cache roots | `TMP`, `VAR_TMP`, `VAR_CACHE`, `RUN`, `RUN_USER` | Defaults before a run-time root is known. |
| System configuration | `ETC`, `ETC_PASSWD`, `ETC_SYSTEMD_SYSTEM`, `LIB_SYSTEMD_SYSTEM`, `USR_LIB_SYSTEMD_SYSTEM`, `DOVECOT_DROPIN`, `CLAUDE_MANAGED_SETTINGS` | Installing and checking units and host settings. |
| Container markers | `RUN_CONTAINERENV`, `DOCKERENV` | Detecting that the process runs in a container. |
| Homes and binaries | `HOME`, `ROOT_HOME`, `BIN`, `USR_BIN`, `USR_LOCAL_BIN`, `BIN_SH`, `BIN_BASH`, `USR_BIN_BASH`, `BIN_TRUE`, `BIN_FALSE`, `BIN_ECHO`, `USR_BIN_ENV`, `USR_BIN_TRUE`, `USR_SBIN_NOLOGIN` | Spawning a program by absolute path. |
| `PATH` values | `SYSTEM_PATH`, `SYSTEM_PATH_MIN`, `LOGIN_PATH` | The `PATH` handed to a spawned child. |
| Harness fixed points | `LC_SYSTEM_SOCKET`, `FROZEN_CONDITION`, `NONEXISTENT`, `ROOT` | The system lifecycle controller's socket; a unit condition path that never exists, used to keep the store frozen; a path guaranteed absent. |
| `guest::*` | `WORKSPACE`, `WORK`, `SRC`, `VAR_SPIRA_CARGO`, `VAR_SPIRA_CARGO_TARGET`, `TMP_SPIRA_TESTDB`, `VAR_TMP_SPIRA_TESTDB`, `VAR_CACHE_SPIRA_TESTDB_TEMPLATES`, `VAR_CACHE_SPIRA_FOREIGN_TARGET`, `VAR_CACHE_SPIRA_FOREIGN_CARGO`, `FOREIGN_DENY_LIST`, `TMP_SANDBOX_TREE`, `TMP_SANDBOX_TARGET`, `RUN_USER_1001`, `IMAGE_TOOL_PATH`, `ROOT_TEMPLATE_WORK`, `ROOT_DEVICE`, `TESTENV_RUNNER`, `SHOTS`, `SPIRA_SHOTS`, `ETC_PVE`, `ETC_UFW` | Paths that are absolute inside a container or round VM the harness builds: mounts, caches, the test runner's location. |

The macros `foreign_cache_target!()`, `foreign_cache_cargo!()` and `foreign_deny_list!()` expand to the same
literals as the `guest` constants of those names. They exist because `concat!` needs a literal when a path is
spliced into a shell script at compile time.

The crate has an `integration` feature with no effect of its own; it exists so dependants can forward the
workspace-wide feature of that name.

## State it owns

None.

## How it works

The crate is one file of `pub const` declarations, each with a one-line doc comment saying what the path is.
There is no logic. The rule it supports is enforced elsewhere: the workspace's lint program rejects an absolute
path literal in any other crate, which is why code that needs a URL path or a cgroup path in a string marks it
with a `// not a path:` comment.

What belongs here is a path the code must name absolutely at run time: a host path, or in `guest` a path that
is absolute inside a container or VM the harness builds. A constant is named for what the path is, not for the
crate that reads it. A test fixture or an invented root does not belong here; a fixture path is relative, or
joined to a `testkit::TempDir`. The lint's marker comment needs a reason after the colon and cannot excuse a
filesystem root.

Two conventions follow from that rule. First, a path under one of these roots is built by joining, for example
`Path::new(system_paths::PROC).join("locks")`, not by writing the longer literal. Second, a path that depends on
the installation (the run directory, a release, a user's home) is never a constant here; it comes from
configuration through [`spira-config`](../spira-config/README.md).

## How it fails

It cannot fail at run time. A constant that names a path absent on a given host fails in the caller, as the
ordinary `NotFound` of whatever opened it.

## How it is tested

It has no tests of its own. The constants are exercised by every crate that reads through them, and the rule
that literals live only here is checked by the lint program's own tests.

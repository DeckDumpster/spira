//! The Linux host paths a provider names absolutely. Everything else is relative or joined to a root resolved at run time.

/// Where services keep their state.
pub const VAR_LIB: &str = "/var/lib";
/// The root directory.
pub const ROOT: &str = "/";
/// The proc filesystem root.
pub const PROC: &str = "/proc";
/// The calling process's proc directory.
pub const PROC_SELF: &str = "/proc/self";
/// Kernel tunables under proc.
pub const PROC_SYS: &str = "/proc/sys";
/// The PSI directory.
pub const PROC_PRESSURE: &str = "/proc/pressure";
/// The sysfs root.
pub const SYS: &str = "/sys";
/// The cgroup v2 mount.
pub const SYS_FS_CGROUP: &str = "/sys/fs/cgroup";
/// The device directory.
pub const DEV: &str = "/dev";
/// The null device.
pub const DEV_NULL: &str = "/dev/null";
/// What macOS names its disks under the device directory.
pub const DEV_DISK: &str = "/dev/disk";
/// The program that talks to launchd.
pub const BIN_LAUNCHCTL: &str = "/bin/launchctl";
/// macOS's process lister, which is setuid.
pub const BIN_PS: &str = "/bin/ps";
/// macOS's program that runs another under a Seatbelt policy.
pub const USR_BIN_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
/// Where macOS keeps each user's temp and cache directories.
pub const VAR_FOLDERS: &str = "/var/folders";
/// The socket macOS looks names up through.
pub const MDNS_RESPONDER: &str = "/private/var/run/mDNSResponder";
/// The kernel random source.
pub const DEV_URANDOM: &str = "/dev/urandom";
/// The process's standard input as a path.
pub const DEV_STDIN: &str = "/dev/stdin";
/// The tun/tap device a rootless container network is built on.
pub const DEV_NET_TUN: &str = "/dev/net/tun";
/// The system temp directory.
pub const TMP: &str = "/tmp";
/// The persistent temp directory.
pub const VAR_TMP: &str = "/var/tmp";
/// The system cache directory.
pub const VAR_CACHE: &str = "/var/cache";
/// The system configuration directory.
pub const ETC: &str = "/etc";
/// The user database.
pub const ETC_PASSWD: &str = "/etc/passwd";
/// The operator's system unit directory.
pub const ETC_SYSTEMD_SYSTEM: &str = "/etc/systemd/system";
/// The distribution's system unit directory.
pub const LIB_SYSTEMD_SYSTEM: &str = "/lib/systemd/system";
/// The distribution's system unit directory under /usr.
pub const USR_LIB_SYSTEMD_SYSTEM: &str = "/usr/lib/systemd/system";
/// The runtime-state directory.
pub const RUN: &str = "/run";
/// The per-user runtime parent directory.
pub const RUN_USER: &str = "/run/user";
/// The marker a podman container carries.
pub const RUN_CONTAINERENV: &str = "/run/.containerenv";
/// The marker a docker container carries.
pub const DOCKERENV: &str = "/.dockerenv";
/// The home-directory parent.
pub const HOME: &str = "/home";
/// Root's home directory.
pub const ROOT_HOME: &str = "/root";
/// The system binary directory.
pub const BIN: &str = "/bin";
/// The distribution binary directory.
pub const USR_BIN: &str = "/usr/bin";
/// The locally installed binary directory.
pub const USR_LOCAL_BIN: &str = "/usr/local/bin";
/// The POSIX shell.
pub const BIN_SH: &str = "/bin/sh";
/// Bash under /bin.
pub const BIN_BASH: &str = "/bin/bash";
/// Bash under /usr/bin.
pub const USR_BIN_BASH: &str = "/usr/bin/bash";
/// The true binary.
pub const BIN_TRUE: &str = "/bin/true";
/// The false binary.
pub const BIN_FALSE: &str = "/bin/false";
/// The echo binary.
pub const BIN_ECHO: &str = "/bin/echo";
/// The env binary.
pub const USR_BIN_ENV: &str = "/usr/bin/env";
/// The true binary under /usr/bin.
pub const USR_BIN_TRUE: &str = "/usr/bin/true";
/// The shell of an account that cannot log in.
pub const USR_SBIN_NOLOGIN: &str = "/usr/sbin/nologin";
/// A path that never exists.
pub const NONEXISTENT: &str = "/nonexistent";
/// The PATH of a spawned child on the host.
pub const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
/// The two-entry PATH of a minimal child.
pub const SYSTEM_PATH_MIN: &str = "/usr/bin:/bin";
/// A login shell's PATH.
pub const LOGIN_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// The I/O pressure-stall file.
pub const PSI_IO: &str = "/proc/pressure/io";
/// The CPU pressure-stall file.
pub const PSI_CPU: &str = "/proc/pressure/cpu";
/// The kernel's mount table, as this process sees it.
pub const PROC_SELF_MOUNTINFO: &str = "/proc/self/mountinfo";
/// The kernel's load averages.
pub const PROC_LOADAVG: &str = "/proc/loadavg";
/// The list of online cpus.
pub const SYS_CPU_ONLINE: &str = "/sys/devices/system/cpu/online";

//! Every real absolute system path the code names. Contract: DESIGN.md.

pub use spira_provider_sdk::paths::*;

/// The system lifecycle controller's socket.
pub const LC_SYSTEM_SOCKET: &str = "/run/spira-lc/sock";
/// The host's program and library tree.
pub const USR: &str = "/usr";
/// The nix store and its profiles.
pub const NIX: &str = "/nix";
/// The machine's nix configuration directory.
pub const ETC_NIX: &str = "/etc/nix";
/// The distribution's alternative-program links.
pub const ETC_ALTERNATIVES: &str = "/etc/alternatives";
/// The system's certificate store.
pub const ETC_SSL: &str = "/etc/ssl";
/// The network interfaces of this process's namespace.
pub const PROC_NET_DEV: &str = "/proc/net/dev";
/// `1` where AppArmor lets only profiled programs create user namespaces.
pub const APPARMOR_USERNS_RESTRICTION: &str =
    "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
/// How many inotify instances one user may hold.
pub const INOTIFY_MAX_USER_INSTANCES: &str = "/proc/sys/fs/inotify/max_user_instances";

/// Paths inside a boxed session: fixed, so nothing about the host's layout has to be there.
pub mod boxed {
    /// The work tree.
    pub const WORK: &str = "/work";
    /// The command a tool's pre-tool hook runs; the box's shell runs it as the tool's user, so
    /// that no command of the agent's can kill it.
    pub const HOOK_COMMAND: &str = "/spira/init box-hook";
    /// The socket that hook asks on, in the box's socket directories.
    pub const HOOK_SOCKET: &str = "hook.sock";
    /// Where `agy` takes config that runs programs or turns hooks off, under the work tree.
    pub const AGY_WORK_CONFIG: [&str; 4] = [".agents", "_agents", ".agent", "_agent"];
    /// The work tree's git pointer.
    pub const WORK_DOTGIT: &str = "/work/.git";
    /// `dwarf`, as the box's init and shell shim.
    pub const INIT: &str = "/spira/init";
    /// Where the real shells are once the shim stands in their place.
    pub const REAL_SHELLS: &str = "/spira/real";
    /// The only tool on the commands' PATH that speaks to Spira.
    pub const BIN: &str = "/spira/bin";
    /// `work` in it.
    pub const BIN_WORK: &str = "/spira/bin/work";
    /// The sign-in's parent, closed to all but the tool's user.
    pub const SIGNIN_DIR: &str = "/spira/signin";
    /// The sign-in, the tool's `HOME`.
    pub const SIGNIN: &str = "/spira/signin/home";
    /// What init reads and says, closed to all but the tool's user.
    pub const STATUS: &str = "/spira/status";
    /// The host's `tool-usage.d`, where the box keeps the sign-in's usage reading and its lock.
    pub const USAGE: &str = "/spira/usage";
    /// The sockets out of the box, closed to all but the tool's user.
    pub const SOCKETS: &str = "/spira/sock";
    /// The sockets the commands may connect to.
    pub const RUN: &str = "/spira/run";
    /// The box's own git directory.
    pub const GIT: &str = "/spira/git";
    /// The build directory a box leases, its commands' `CARGO_TARGET_DIR`.
    pub const TARGET: &str = "/spira/target";
    /// The host's objects, read-only.
    pub const OBJECTS: &str = "/spira/objects";
    /// The commands' `HOME`.
    pub const HOME: &str = "/spira/home";
    /// The release stand-in, holding the config registry and nothing else.
    pub const RELEASE: &str = "/spira/release";
    /// The box's own config.
    pub const CONFIG: &str = "/spira/config.toml";
    /// A copy of the host's test registry, as mounted in a boxed session's check containers.
    pub const TEST_REGISTRY_COPY: &str = "/spira/test-registry.sqlite";
    /// Where a check container copies that to, to open it.
    pub const TEST_REGISTRY: &str = "/tmp/test-registry.sqlite";
    /// The npm cache the host fetched, as mounted read-only in a boxed session's check containers.
    pub const PACKAGES: &str = "/spira/packages";
    /// Names it to the check's shell.
    pub const PACKAGES_ENV: &str = "WORK_PACKAGES";
    /// The box's system git config.
    pub const GITCONFIG: &str = "/etc/gitconfig";
    /// What waits for `work` to print.
    pub const MAIL: &str = "/spira/mail";
    /// Names, to `work`, the directory holding what waits for it; set in the box or outside one.
    pub const MAIL_ENV: &str = "WORK_MAIL_DIR";
    /// The repository's landing ref, told to `work review` in a box that has no registry entry.
    pub const LANDREF_ENV: &str = "WORK_LANDING_REF";
    /// What the host side of the door tells `work checks` of the box's toolchain.
    pub const TOOLBOX_ENV: &str = "WORK_BOX_TOOLBOX";
    /// The tool and model of a session, for its commits' `Spira-Tool` trailer: the variable, else
    /// the file of this name in the session's mail directory.
    pub const RAN_ENV: &str = "WORK_RAN";
    pub const RAN_FILE: &str = "spira-ran";
    /// The host's kept `deps-lint` answers, as mounted in a boxed session's check containers.
    pub const KEPT_ANSWERS: &str = "/spira/deps-lint";
    /// Set in those containers: `deps-lint` judges from the answers in the directory it names and
    /// reads no source itself.
    pub const KEPT_ANSWERS_ENV: &str = "WORK_KEPT_LINT_ANSWERS";
    /// Set to `1` in those containers, which can start none of their own: a check that needs one
    /// says it was not run and is left to the gate.
    pub const NO_CONTAINERS_ENV: &str = "WORK_NO_CONTAINERS";
    /// Present only in a box's root filesystem, which no host session can write.
    pub const MARKER: &str = "/spira/boxed";
}
/// The dovecot unit drop-in the mail host carries.
pub const DOVECOT_DROPIN: &str = "/etc/systemd/system/dovecot.service.d/spira-tailnet.conf";
/// The coding agent client's root-owned settings, which apply to every session on the host.
#[cfg(not(target_os = "macos"))]
pub const CLAUDE_MANAGED_SETTINGS: &str = "/etc/claude-code/managed-settings.json";
#[cfg(target_os = "macos")]
pub const CLAUDE_MANAGED_SETTINGS: &str =
    "/Library/Application Support/ClaudeCode/managed-settings.json";
/// A unit condition path that never exists, so the store stays frozen.
pub const FROZEN_CONDITION: &str = "/nonexistent/spira-store-frozen-thaw-with-world-thaw-store";

/// [`guest::VAR_CACHE_SPIRA_FOREIGN_TARGET`] as a literal, for `concat!` into a script.
#[macro_export]
macro_rules! foreign_cache_target {
    () => {
        "/var/cache/spira-foreign/target"
    };
}

/// [`guest::VAR_CACHE_SPIRA_FOREIGN_CARGO`] as a literal, for `concat!` into a script.
#[macro_export]
macro_rules! foreign_cache_cargo {
    () => {
        "/var/cache/spira-foreign/cargo"
    };
}

/// [`guest::FOREIGN_DENY_LIST`] as a literal, for `concat!` into a script.
#[macro_export]
macro_rules! foreign_deny_list {
    () => {
        "/run/spira-deny-list"
    };
}

/// The socket of the round image's rootless Docker daemon (`round-vm/ami-setup.sh`), as the
/// `unix://` endpoint a test reaches it by.
#[macro_export]
macro_rules! round_docker_host {
    () => {
        "unix:///var/lib/spira-docker/sock/spira-test-docker.sock"
    };
}

#[macro_export]
macro_rules! guest_user_home {
    () => {
        "/home/spirauser"
    };
}

/// Paths absolute inside a container or VM this code builds.
pub mod guest {
    /// The checkout mount in a container.
    pub const WORKSPACE: &str = "/workspace";
    /// The work mount in a guest.
    pub const WORK: &str = "/work";
    /// The source mount in a guest.
    pub const SRC: &str = "/src";
    /// The screenshot mount.
    pub const SHOTS: &str = "/shots";
    /// The mount of a linked source page's tree, for a render of it.
    pub const SOURCE_PAGE: &str = "/spira-source";
    /// The screenshot-script mount.
    pub const SPIRA_SHOTS: &str = "/spira-shots";
    /// Where a release's `bin/` is mounted to run it under another glibc.
    pub const RELEASE_BIN: &str = "/spira-bin";
    /// The container user's data directory.
    pub const USER_DATA: &str = concat!(crate::guest_user_home!(), "/.local/share");
    /// The cargo home in a container.
    pub const VAR_SPIRA_CARGO: &str = "/var/spira/cargo";
    /// The cargo target dir in a container.
    pub const VAR_SPIRA_CARGO_TARGET: &str = "/var/spira/cargo/target";
    /// The throwaway-instance root in a container.
    pub const TMP_SPIRA_TESTDB: &str = "/tmp/spira-testdb";
    /// The testdb template cache in a container.
    pub const VAR_CACHE_SPIRA_TESTDB_TEMPLATES: &str = "/var/cache/spira-testdb-templates";
    /// The foreign-build target cache.
    pub const VAR_CACHE_SPIRA_FOREIGN_TARGET: &str = crate::foreign_cache_target!();
    /// The foreign-build cargo cache.
    pub const VAR_CACHE_SPIRA_FOREIGN_CARGO: &str = crate::foreign_cache_cargo!();
    /// The deny list handed to a repository's own tiers and CI entry.
    pub const FOREIGN_DENY_LIST: &str = crate::foreign_deny_list!();
    /// The directory a policy check's fixtures are mounted under, read-only, one directory each.
    pub const FOREIGN_FIXTURES: &str = "/run/spira-fixtures";
    /// The sandbox's tree mount.
    pub const TMP_SANDBOX_TREE: &str = "/tmp/spira-sandbox-tree";
    /// The sandbox's target mount.
    pub const TMP_SANDBOX_TARGET: &str = "/tmp/spira-sandbox-target";
    /// The default testdb root on a host that keeps /tmp small.
    pub const VAR_TMP_SPIRA_TESTDB: &str = "/var/tmp/spira-testdb";
    /// The runtime dir of the container's user.
    pub const RUN_USER_1001: &str = "/run/user/1001";
    /// The tool PATH baked into the image.
    pub const IMAGE_TOOL_PATH: &str = "/usr/local/cargo/bin:/usr/local/sbin:/usr/sbin:/sbin";
    /// The template build directory.
    pub const ROOT_TEMPLATE_WORK: &str = "/root/template-work";
    /// The root block device of a round VM.
    pub const ROOT_DEVICE: &str = "/dev/sda1";
    /// The testenv runner copied into a container.
    pub const TESTENV_RUNNER: &str = "/workspace/target/.testenv-runner/testenv";
    /// The hypervisor's configuration mount.
    pub const ETC_PVE: &str = "/etc/pve";
    /// The firewall's configuration directory.
    pub const ETC_UFW: &str = "/etc/ufw";
}

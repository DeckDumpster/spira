//! The test sandbox on a Mac, where Seatbelt stands in for bubblewrap. It mounts nothing: a run
//! sees its tree and target where they are, and what bubblewrap covers with an empty directory
//! is refused instead. Home and the temp directory are a [`Scratch`]'s.
//!
//! A Mac has no process namespace to end with the run, so what a run leaves is found by the
//! policy the kernel holds it to, and killed.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use spira_provider_sdk::process;

use crate::sandbox::{odb_alternates, worktree_gitdir, Profile, GIT_IDENTITY};

/// The first argument of the subcommand [`around`] serves.
pub const AROUND_ARG: &str = "sandbox-around";
/// Names this program to `tools/test-sandbox/runner`, which a sandbox's `PATH` hides it from.
pub const PROGRAM_ENV: &str = "TEST_SANDBOX_PROGRAM";

const SCRATCH_PREFIX: &str = "spira-sandbox.";

/// The services a build and its tests look up. The keychain, Apple events and the pasteboard are
/// among those left out.
const SERVICES: [&str; 9] = [
    "com.apple.FSEvents",
    "com.apple.SystemConfiguration.configd",
    "com.apple.bsd.dirhelper",
    "com.apple.diagnosticd",
    "com.apple.logd",
    "com.apple.system.logger",
    "com.apple.system.notification_center",
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.opendirectoryd.membership",
];

/// What a run may reach of the directories hidden from it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grant {
    pub hidden: Vec<PathBuf>,
    pub readable: Vec<PathBuf>,
    pub writable: Vec<PathBuf>,
}

fn quoted(path: &Path) -> String {
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = real.to_string_lossy();
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Grant {
    /// The Seatbelt policy. The last rule that matches decides, so each refusal comes before what
    /// is given back beneath it.
    pub fn policy(&self) -> String {
        let subpaths = |paths: &[PathBuf]| -> String {
            paths
                .iter()
                .map(|p| format!(" (subpath {})", quoted(p)))
                .collect()
        };
        let services: String = SERVICES
            .iter()
            .map(|s| format!(" (global-name \"{s}\")"))
            .collect();
        let mut rules = vec![
            "(version 1)".to_string(),
            "(allow default)".into(),
            "(deny network*)".into(),
            "(allow network* (local unix) (remote unix))".into(),
            format!(
                "(deny network-outbound (literal \"{}\"))",
                system_paths::MDNS_RESPONDER
            ),
            "(allow network-bind network-inbound (local ip \"localhost:*\"))".into(),
            "(allow network-outbound (remote ip \"localhost:*\"))".into(),
            "(deny signal)".into(),
            "(allow signal (target same-sandbox))".into(),
            "(deny mach-lookup)".into(),
            format!("(allow mach-lookup{services})"),
            format!(
                "(deny process-exec (literal \"{}\"))",
                system_paths::BIN_LAUNCHCTL
            ),
            // It is setuid, which a sandbox never starts, and only reads.
            format!(
                "(allow process-exec (literal \"{}\") (with no-sandbox))",
                system_paths::BIN_PS
            ),
            "(deny file-write*)".into(),
            format!("(allow file-write* (subpath \"{}\"))", system_paths::DEV),
        ];
        if !self.hidden.is_empty() {
            rules.push(format!("(deny file-read*{})", subpaths(&self.hidden)));
            rules.push(format!(
                "(allow file-read-metadata{})",
                subpaths(&self.hidden)
            ));
        }
        let read = [self.readable.clone(), self.writable.clone()].concat();
        rules.push(format!("(allow file-read*{})", subpaths(&read)));
        rules.push(format!("(allow file-write*{})", subpaths(&self.writable)));
        // Every compiler and linker call goes through xcrun, which keeps its cache here whatever
        // TMPDIR says.
        rules.push("(allow file-read* file-write* (regex #\"^/private/var/folders/[^/]+/[^/]+/T/xcrun_db\"))".into());
        // A round's cache server keeps its socket and its port claims under these fixed names, which
        // a Mac cannot give a run a /tmp of its own for.
        rules.push(
            "(allow file-read* file-write* (regex #\"^/private/tmp/spira-sccache[-.]\"))".into(),
        );
        rules.join("\n")
    }

    /// `argv` under this policy with `env` as its whole environment.
    fn command(&self, env: &[(String, String)], argv: &[String]) -> Vec<String> {
        let mut c: Vec<String> = vec![
            system_paths::USR_BIN_SANDBOX_EXEC.into(),
            "-p".into(),
            self.policy(),
        ];
        c.extend(cleared(env, argv));
        c
    }
}

fn cleared(env: &[(String, String)], argv: &[String]) -> Vec<String> {
    let mut c: Vec<String> = vec![system_paths::USR_BIN_ENV.into(), "-i".into()];
    c.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
    c.extend_from_slice(argv);
    c
}

/// A run's own home and temp directory. Its path is short, for a socket's is at most 103 bytes.
pub struct Scratch {
    dir: PathBuf,
    _held: fs::File,
}

fn locked(dir: &Path) -> Option<fs::File> {
    let f = fs::File::open(dir).ok()?;
    // SAFETY: flock on a descriptor this frame owns.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

impl Scratch {
    /// Makes one, and clears those whose runs were killed before they could.
    pub fn new() -> io::Result<Scratch> {
        let tmp = fs::canonicalize(system_paths::TMP)?;
        for left in fs::read_dir(&tmp)?.flatten() {
            let ours = left
                .file_name()
                .to_string_lossy()
                .starts_with(SCRATCH_PREFIX);
            if !ours || !left.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            if let Some(held) = locked(&left.path()) {
                drop(Scratch {
                    dir: left.path(),
                    _held: held,
                });
            }
        }
        let template = CString::new(format!("{}/{SCRATCH_PREFIX}XXXXXX", tmp.display()))?;
        let raw = template.into_raw();
        // SAFETY: mkdtemp fills the NUL-terminated buffer in place; the CString is taken back.
        let (made, name) = unsafe {
            let made = !libc::mkdtemp(raw).is_null();
            (made, CString::from_raw(raw))
        };
        if !made {
            return Err(io::Error::last_os_error());
        }
        let dir = PathBuf::from(name.to_string_lossy().into_owned());
        let held = locked(&dir).ok_or_else(|| io::Error::other("a new scratch is held"))?;
        let scratch = Scratch { dir, _held: held };
        fs::create_dir(scratch.home())?;
        fs::create_dir(scratch.tmp())?;
        fs::write(scratch.gitconfig(), GIT_IDENTITY)?;
        Ok(scratch)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
    pub fn home(&self) -> PathBuf {
        self.dir.join("home")
    }
    pub fn tmp(&self) -> PathBuf {
        self.dir.join("t")
    }
    fn gitconfig(&self) -> PathBuf {
        self.dir.join("gitconfig")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        sweep(&self.dir);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

extern "C" {
    /// libsystem_sandbox's: 0 when the policy `pid` is held to allows `operation`.
    fn sandbox_check(
        pid: libc::pid_t,
        operation: *const libc::c_char,
        filter: libc::c_int,
        ...
    ) -> libc::c_int;
}

const FILTER_PATH: libc::c_int = 1;

fn write_check(pid: u32, path: &Path) -> Option<libc::c_int> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: NUL-terminated strings that outlive the call; the filter takes one path.
    Some(unsafe {
        sandbox_check(
            pid as libc::pid_t,
            c"file-write-data".as_ptr(),
            FILTER_PATH,
            path.as_ptr(),
        )
    })
}

/// The run whose scratch is `dir`, as its processes are told from every other. Both paths asked
/// about exist: of one that does not, the kernel says no process may write it.
struct Run<'a> {
    dir: &'a Path,
    around: &'a Path,
    began: u64,
}

impl Run<'_> {
    fn of(dir: &Path) -> Option<Run<'_>> {
        let made = fs::metadata(dir).and_then(|m| m.created()).ok()?;
        let began = made.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Run {
            dir,
            around: dir.parent()?,
            began: u64::try_from(began.as_micros()).ok()?,
        })
    }

    /// Held to this run's policy, which alone allows its scratch and refuses what is around it,
    /// and begun since the scratch was made.
    fn holds(&self, pid: u32) -> bool {
        write_check(pid, self.dir) == Some(0)
            && write_check(pid, self.around) == Some(1)
            && process::info(pid).is_some_and(|i| !i.ended && i.start >= self.began)
    }

    /// The run's processes; an error when a process known to be outside it would be taken for one.
    fn processes(&self) -> Result<Vec<u32>, String> {
        // SAFETY: getppid takes nothing.
        let parent = unsafe { libc::getppid() } as u32;
        let outside = [std::process::id(), parent, 1];
        if let Some(pid) = outside.into_iter().find(|p| {
            write_check(*p, self.dir) == Some(0) && write_check(*p, self.around) != Some(0)
        }) {
            return Err(format!(
                "process {pid} is outside the run and reads as in it"
            ));
        }
        let mut all = process::all();
        all.retain(|p| !outside.contains(p) && self.holds(*p));
        Ok(all)
    }
}

/// Kills what is left of the run whose scratch is `dir`, until a look finds nothing.
pub fn sweep(dir: &Path) {
    let Some(run) = Run::of(dir) else {
        return;
    };
    for _ in 0..50 {
        let left = match run.processes() {
            Ok(left) if left.is_empty() => return,
            Ok(left) => left,
            Err(e) => {
                eprintln!("testenv: nothing of {} was ended: {e}", dir.display());
                return;
            }
        };
        for pid in left.into_iter().filter(|p| run.holds(*p)) {
            // SAFETY: a signal to a process the kernel holds to this run's policy.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        std::thread::sleep(std::time::Duration::from_millis(10)); // clock-safe: a killed process takes a moment to go, and the looks are counted
    }
    eprintln!("testenv: processes of {} outlive SIGKILL", dir.display());
}

/// Ends the run with the process that asked for it, which on Linux the kernel does. The scratch
/// goes with this process's own, or when the next is made.
pub fn end_with_parent(dir: PathBuf) {
    // SAFETY: getppid takes nothing.
    let parent = unsafe { libc::getppid() };
    let gone = spira_provider_sdk::host::exit_fd(parent as u32);
    std::thread::spawn(move || {
        if let Ok(gone) = gone {
            let mut p = libc::pollfd {
                fd: gone.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd for the length of the call.
            while unsafe { libc::poll(&mut p, 1, -1) } < 1 {}
        }
        // With its command ended the supervisor returns. It may be starting it only now.
        loop {
            sweep(&dir);
            std::thread::sleep(std::time::Duration::from_millis(100)); // clock-safe: ends with this process
        }
    });
}

/// The command that runs `script` of `profile`'s tree in its sandbox.
pub fn unit_command(profile: &Profile, scratch: &Scratch, script: &Path) -> Vec<String> {
    let mut grant = Grant {
        hidden: hidden(&profile.home),
        readable: profile.ro_under_home.clone(),
        writable: profile.rw_under_home.clone(),
    };
    let mut program = std::env::current_exe().unwrap_or_default();
    if let Ok(real) = fs::canonicalize(&program) {
        program = real;
    }
    grant.readable.push(program.clone());
    grant.readable.extend(profile.gitdir.clone());
    grant.readable.extend(profile.odb_alternates.clone());
    grant
        .writable
        .extend(cargo_locks(&profile.home.join(".cargo")));
    grant
        .writable
        .extend(profile.cache.iter().map(|c| c.dir.clone()));
    grant.writable.extend([
        profile.tree.clone(),
        profile.target.clone(),
        scratch.path().to_path_buf(),
    ]);
    let mut env = profile.env();
    for (key, value) in [
        ("HOME", scratch.home()),
        ("TMPDIR", scratch.tmp()),
        ("CARGO_TARGET_DIR", profile.target.clone()),
        ("GIT_CONFIG_SYSTEM", scratch.gitconfig()),
        (PROGRAM_ENV, program),
    ] {
        set(&mut env, key, value.display().to_string());
    }
    grant.command(&env, &["bash".into(), script.display().to_string()])
}

fn set(env: &mut Vec<(String, String)>, key: &str, value: String) {
    env.retain(|(k, _)| k != key);
    env.push((key.into(), value));
}

/// The caller's home, the account's own when that is another, and where others' temp files are.
fn hidden(home: &Path) -> Vec<PathBuf> {
    let mut all = vec![
        home.to_path_buf(),
        system_paths::TMP.into(),
        system_paths::VAR_FOLDERS.into(),
    ];
    all.extend(account_home().filter(|h| h != home));
    all
}

fn account_home() -> Option<PathBuf> {
    // SAFETY: getpwuid returns null or a record valid until the next call, copied here before
    // this process has a second thread.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_dir.is_null() {
            return None;
        }
        let dir = std::ffi::CStr::from_ptr((*entry).pw_dir);
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
    }
}

fn cargo_locks(cargo_home: &Path) -> [PathBuf; 3] {
    [".package-cache", ".package-cache-mutate", ".global-cache"].map(|f| cargo_home.join(f))
}

/// Whether this process is in a sandbox that already hides the account's home and the network:
/// asked of the kernel, since a variable says only what a caller wrote.
fn held() -> bool {
    let refused = |r: io::Result<()>| r.is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
    let home = account_home().map(|h| fs::read_dir(h).map(drop));
    // A datagram socket's connect sends nothing; the address is one set aside for documents.
    let out = std::net::UdpSocket::bind(("127.0.0.1", 0)).map(|_| ());
    let away = std::net::UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|s| s.connect((std::net::Ipv4Addr::new(192, 0, 2, 1), 9)));
    home.is_some_and(refused) && out.is_ok() && refused(away)
}

/// What of the caller's environment a sandboxed command keeps, as `tools/test-sandbox/runner` has it.
fn kept(key: &str) -> bool {
    if key == "CARGO_REGISTRY_TOKEN" || key.starts_with("CARGO_REGISTRIES_") {
        return false;
    }
    ["CARGO_", "RUSTC_", "RUST_TEST_"]
        .iter()
        .any(|p| key.starts_with(p))
        || [
            "RUSTFLAGS",
            "RUSTDOCFLAGS",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "RUST_BACKTRACE",
            "RUST_LIB_BACKTRACE",
            "RUST_MIN_STACK",
            "RUST_LOG",
            "DEVELOPER_DIR",
            "SDKROOT",
        ]
        .contains(&key)
}

/// `testenv sandbox-around <workspace> <command>...`: `tools/test-sandbox/runner --around` on a
/// Mac. The command's exit code, or 2 when no sandbox could be made and nothing ran.
pub fn around(args: &[String]) -> i32 {
    match box_of(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("test-sandbox: {e}; refusing to run outside a sandbox");
            2
        }
    }
}

fn box_of(args: &[String]) -> Result<i32, String> {
    let [workspace, program, rest @ ..] = args else {
        return Err(format!(
            "usage: testenv {AROUND_ARG} <workspace> <command>..."
        ));
    };
    let real = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
    let workspace = real(Path::new(workspace))?;
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let home = real(Path::new(&var("HOME").ok_or("HOME is not set")?))?;
    if home == Path::new(system_paths::ROOT) {
        return Err("HOME is /, and hiding it would hide the root".into());
    }
    let cargo_home = var("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
    let rustup_home = var("RUSTUP_HOME").map_or_else(|| home.join(".rustup"), PathBuf::from);
    let mut argv = vec![program.clone()];
    argv.extend_from_slice(rest);

    let tools = home.join(".local/lib/spira-env");
    let beside = |p: &Path| p.parent().map(Path::to_path_buf);
    let path = std::env::join_paths(
        beside(Path::new(program))
            .into_iter()
            .chain(var("CARGO").and_then(|c| beside(Path::new(&c))))
            .chain([
                tools.join("bin"),
                cargo_home.join("bin"),
                system_paths::USR_LOCAL_BIN.into(),
                system_paths::USR_BIN.into(),
                system_paths::BIN.into(),
            ])
            // Inside a sandbox already, the caller's PATH holds nothing the outer one did not give.
            .chain(
                var("PATH")
                    .filter(|_| held())
                    .iter()
                    .flat_map(std::env::split_paths),
            ),
    )
    .map_err(|e| e.to_string())?;
    let mut env: Vec<(String, String)> = std::env::vars().filter(|(k, _)| kept(k)).collect();
    let own = std::env::current_exe().and_then(fs::canonicalize);
    let own = own.map_err(|e| format!("cannot find this program: {e}"))?;
    let text = |p: &Path| p.display().to_string();
    for (key, value) in [
        ("PATH", path.to_string_lossy().into_owned()),
        ("LANG", "C.UTF-8".into()),
        ("CARGO_HOME", text(&cargo_home)),
        ("RUSTUP_HOME", text(&rustup_home)),
        ("CARGO_NET_OFFLINE", "true".into()),
        ("CARGO_TERM_COLOR", "never".into()),
        ("RUSTC_WRAPPER", String::new()),
        (gate::real::HOME_ENV, text(&workspace.join("spira"))),
        (PROGRAM_ENV, text(&own)),
    ] {
        set(&mut env, key, value);
    }
    if held() {
        for key in ["HOME", "TMPDIR", "GIT_CONFIG_SYSTEM"] {
            if let Ok(v) = std::env::var(key) {
                set(&mut env, key, v);
            }
        }
        set(&mut env, "USER", std::env::var("USER").unwrap_or_default());
        let c = cleared(&env, &argv);
        let e = std::os::unix::process::CommandExt::exec(Command::new(&c[0]).args(&c[1..]));
        return Err(format!("cannot start {program}: {e}"));
    }

    let mut grant = Grant {
        hidden: hidden(&home),
        readable: vec![
            tools,
            cargo_home.join("bin"),
            cargo_home.join("config.toml"),
            cargo_home.join("config"),
            rustup_home,
            own,
        ],
        writable: vec![
            cargo_home.join("registry"),
            cargo_home.join("git"),
            workspace.clone(),
        ],
    };
    grant.writable.extend(cargo_locks(&cargo_home));
    if let Some(gitdir) = worktree_gitdir(&workspace) {
        grant.readable.push(real(&workspace.join(gitdir))?);
    }
    for lent in odb_alternates(&workspace) {
        grant.readable.push(real(&lent)?);
    }
    grant.readable.extend(
        argv.windows(2)
            .filter(|w| w[0] == "--config-file")
            .map(|w| PathBuf::from(&w[1])),
    );
    if let Some(target) = var("CARGO_TARGET_DIR") {
        grant.writable.push(real(Path::new(&target))?);
    }
    // The build directories a gate tree links out of its target.
    for entry in fs::read_dir(workspace.join("target")).into_iter().flatten() {
        let linked = entry.map(|e| e.path()).ok().filter(|p| p.is_symlink());
        grant
            .writable
            .extend(linked.and_then(|p| fs::canonicalize(p).ok()));
    }

    let scratch = Scratch::new().map_err(|e| format!("cannot make a scratch directory: {e}"))?;
    grant.writable.push(scratch.path().to_path_buf());
    for (key, value) in [
        ("HOME", scratch.home()),
        ("TMPDIR", scratch.tmp()),
        ("GIT_CONFIG_SYSTEM", scratch.gitconfig()),
    ] {
        set(&mut env, key, text(&value));
    }
    let user = home.file_name().unwrap_or_default().to_string_lossy();
    set(&mut env, "USER", user.into_owned());
    let mut supervised: Vec<String> = vec![system_paths::DEV_NULL.into(), text(scratch.path())];
    supervised.extend(grant.command(&env, &argv));
    Ok(crate::sandbox::supervise(&supervised))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Stdio};
    use std::time::{Duration, Instant};

    fn boxed(scratch: &Scratch, script: &str) -> Child {
        let grant = Grant {
            hidden: hidden(Path::new(&std::env::var("HOME").unwrap())),
            readable: Vec::new(),
            writable: vec![scratch.path().to_path_buf()],
        };
        let argv = [system_paths::BIN_SH.into(), "-c".into(), script.into()];
        let env = [("OUT".to_string(), scratch.path().display().to_string())];
        let c = grant.command(&env, &argv);
        // batch-job: a script of this file's, ended with its scratch
        Command::new(&c[0])
            .args(&c[1..])
            .current_dir(scratch.path())
            .stdin(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn said(scratch: &Scratch, name: &str) -> String {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            match fs::read_to_string(scratch.path().join(name)) {
                Ok(t) if t.ends_with('\n') => return t.trim().to_string(),
                _ => assert!(Instant::now() < until, "{name} never came"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn runs(pid: u32) -> bool {
        process::info(pid).is_some_and(|i| !i.ended)
    }

    fn no_sandbox() -> bool {
        crate::sandbox::usable(crate::sandbox::PROGRAM).is_err()
    }

    #[test_id(thddydn)]
    #[test]
    fn a_run_that_started_nothing_has_no_process_of_anyone_elses() {
        if no_sandbox() {
            return;
        }
        let scratch = Scratch::new().unwrap();
        let run = Run::of(scratch.path()).unwrap();
        assert_eq!(run.processes(), Ok(Vec::new()));
    }

    #[test_id(t09hbt5)]
    #[test]
    fn a_rule_that_takes_this_process_for_the_runs_ends_nothing() {
        if no_sandbox() {
            return;
        }
        let scratch = Scratch::new().unwrap();
        let missing = scratch.path().join("missing");
        let run = Run {
            around: &missing,
            ..Run::of(scratch.path()).unwrap()
        };
        assert!(run.processes().is_err());
    }

    #[test_id(tbt53yu)]
    #[test]
    fn only_the_runs_own_processes_end_with_it() {
        if no_sandbox() {
            return;
        }
        let (ours, other) = (Scratch::new().unwrap(), Scratch::new().unwrap());
        let mut bystander = Command::new("sleep").arg("60").spawn().unwrap();
        let left = "(sleep 60 & echo $! > $OUT/pid) & wait";
        let (mut a, mut b) = (boxed(&ours, left), boxed(&other, left));
        let [stray, theirs] = [&ours, &other].map(|s| said(s, "pid").parse::<u32>().unwrap());
        a.wait().unwrap();
        let found = Run::of(ours.path()).unwrap().processes();
        assert_eq!(found, Ok(vec![stray]));
        drop(ours);
        assert!(!runs(stray));
        assert!(runs(theirs) && runs(bystander.id()));
        drop(other);
        assert!(!runs(theirs) && runs(bystander.id()));
        b.wait().unwrap();
        bystander.kill().unwrap();
        bystander.wait().unwrap();
    }

    #[test_id(tqzz763)]
    #[test]
    fn a_run_reaches_its_scratch_and_loopback_and_nothing_of_the_hosts() {
        if no_sandbox() {
            return;
        }
        let scratch = Scratch::new().unwrap();
        let mut outside = Command::new("sleep").arg("60").spawn().unwrap();
        let home = account_home().unwrap();
        let script = format!(
            "can() {{ n=$1; shift; if \"$@\" >/dev/null 2>&1; then echo $n; fi; }}; {{
            can scratch touch $OUT/f; can home ls {home}; can beside touch $OUT.f; can tmp ls /tmp
            can signal kill -0 {pid}; can launchd /bin/launchctl list; can ps ps -p 1
            can away nc -z -G 1 192.0.2.1 9; can nest /usr/bin/sandbox-exec -p '(version 1)' true
            }} > $OUT/log; echo done > $OUT/end",
            home = home.display(),
            pid = outside.id()
        );
        boxed(&scratch, &script).wait().unwrap();
        said(&scratch, "end");
        let log = fs::read_to_string(scratch.path().join("log")).unwrap();
        outside.kill().unwrap();
        outside.wait().unwrap();
        assert_eq!(
            log.split_whitespace().collect::<Vec<_>>(),
            ["scratch", "ps"]
        );
    }
}

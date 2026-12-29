//! A builder's whole path on a machine it cannot read: every `statfs` fails, and so does every
//! open of `/proc/loadavg`, `/proc/meminfo` and `/proc/pressure`, for the session and all it starts.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use dwarf::conf::{Conf, Rune};
use dwarf::ledger::Ledger;
use dwarf::ports::{Bd, Env, Exec, Git, Seam};
use dwarf::run::{Deps, Mode, Run, State};
use dwarf::seam::Snapshot;
use dwarf::session::{Launcher, SessionSpec, Stop};
use dwarf::util::{Out, Sink};
use spira_provider_sdk::paths::{PROC, PROC_LOADAVG, PROC_PRESSURE};

// _IOWR('!', 0, seccomp_notif) and _IOWR('!', 1, seccomp_notif_resp).
const NOTIF_RECV: libc::c_ulong = 0xc050_2100;
const NOTIF_SEND: libc::c_ulong = 0xc018_2101;

fn proc(rest: impl AsRef<Path>) -> PathBuf {
    Path::new(PROC).join(rest)
}

fn forbidden(path: &Path) -> bool {
    path == Path::new(PROC_LOADAVG) || path == proc("meminfo") || path.starts_with(PROC_PRESSURE)
}

/// Filter this thread and everything it starts; the returned listener is asked about each open.
fn blind_this_thread() -> OwnedFd {
    let stmt = |code: u32, jt: u8, k: u32| libc::sock_filter {
        code: code as u16,
        jt,
        jf: 0,
        k,
    };
    let load_nr = stmt(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0);
    let jeq =
        |nr: libc::c_long, jt: u8| stmt(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, jt, nr as u32);
    let ret = |k: u32| stmt(libc::BPF_RET | libc::BPF_K, 0, k);
    let mut opens = vec![libc::SYS_openat, libc::SYS_openat2];
    #[cfg(target_arch = "x86_64")]
    opens.push(libc::SYS_open);
    // Layout: load, two statfs tests, the open tests, allow, errno, notify.
    let n = opens.len() as u8;
    let mut filter = vec![
        load_nr,
        jeq(libc::SYS_statfs, n + 2),
        jeq(libc::SYS_fstatfs, n + 1),
    ];
    for (i, nr) in opens.iter().enumerate() {
        filter.push(jeq(*nr, n - i as u8 + 1));
    }
    filter.push(ret(libc::SECCOMP_RET_ALLOW));
    filter.push(ret(libc::SECCOMP_RET_ERRNO | libc::EIO as u32));
    filter.push(ret(libc::SECCOMP_RET_USER_NOTIF));
    let prog = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the program outlives the call, which copies it; the descriptor returned is ours.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        let fd = libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
            &prog,
        );
        assert!(fd >= 0, "seccomp: {}", std::io::Error::last_os_error());
        OwnedFd::from_raw_fd(fd as i32)
    }
}

/// The path a filtered thread is opening; `None` when its memory cannot be read.
fn opening(req: &libc::seccomp_notif) -> Option<PathBuf> {
    let nr = libc::c_long::from(req.data.nr);
    #[cfg(target_arch = "x86_64")]
    let (dir, at) = if nr == libc::SYS_open {
        (libc::AT_FDCWD, req.data.args[0])
    } else {
        (req.data.args[0] as i32, req.data.args[1])
    };
    #[cfg(not(target_arch = "x86_64"))]
    let (dir, at) = (req.data.args[0] as i32, req.data.args[1]);
    let mem = std::fs::File::open(proc(format!("{}/mem", req.pid))).ok()?;
    let mut path = Vec::new();
    let mut byte = [0u8];
    while path.len() < libc::PATH_MAX as usize {
        mem.read_exact_at(&mut byte, at + path.len() as u64).ok()?;
        if byte[0] == 0 {
            break;
        }
        path.push(byte[0]);
    }
    let path = PathBuf::from(String::from_utf8_lossy(&path).into_owned());
    let path = if path.is_absolute() {
        path
    } else {
        let link = match dir {
            libc::AT_FDCWD => format!("{}/cwd", req.pid),
            fd => format!("{}/fd/{fd}", req.pid),
        };
        std::fs::read_link(proc(link)).ok()?.join(path)
    };
    Some(path.components().collect())
}

/// Answer the listener until `done`, noting in `seen` every open refused.
fn supervise(listener: &OwnedFd, done: &AtomicBool, seen: &Mutex<Vec<String>>) {
    let fd = listener.as_raw_fd();
    while !done.load(Ordering::SeqCst) {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd we own.
        if unsafe { libc::poll(&mut p, 1, 20) } <= 0 || p.revents & libc::POLLIN == 0 {
            continue;
        }
        // SAFETY: the kernel requires a zeroed request; both structs are plain data.
        let mut req: libc::seccomp_notif = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(fd, NOTIF_RECV as _, &mut req) } != 0 {
            continue;
        }
        let path = opening(&req);
        let refuse = path.as_deref().is_none_or(forbidden);
        if refuse {
            let who =
                std::fs::read_to_string(proc(format!("{}/comm", req.pid))).unwrap_or_default();
            let what = path.map_or_else(
                || "a path that could not be read".into(),
                |p| p.display().to_string(),
            );
            seen.lock().unwrap().push(format!("{}: {what}", who.trim()));
        }
        let resp = libc::seccomp_notif_resp {
            id: req.id,
            val: 0,
            error: if refuse { -libc::EACCES } else { 0 },
            flags: if refuse {
                0
            } else {
                libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32
            },
        };
        // SAFETY: a response struct we own; a caller that has since died makes this fail.
        unsafe { libc::ioctl(fd, NOTIF_SEND as _, &resp) };
    }
}

/// Run `f` on a blinded thread; answers its value and the opens refused while it ran.
fn blinded<T: Send>(f: impl FnOnce(&Mutex<Vec<String>>) -> T + Send) -> (T, Vec<String>) {
    let seen = Mutex::new(Vec::new());
    let done = AtomicBool::new(false);
    let (send, recv) = mpsc::channel::<OwnedFd>();
    let value = std::thread::scope(|s| {
        // Started before the filter exists, so it is not itself filtered.
        let (done_ref, seen_ref) = (&done, &seen);
        s.spawn(move || {
            if let Ok(listener) = recv.recv() {
                supervise(&listener, done_ref, seen_ref);
            }
        });
        let ran = s
            .spawn(|| {
                send.send(blind_this_thread()).unwrap();
                f(&seen)
            })
            .join();
        done.store(true, Ordering::SeqCst);
        ran.unwrap_or_else(|e| std::panic::resume_unwind(e))
    });
    (value, seen.into_inner().unwrap())
}

/// A builder that runs its verbs in the environment the session was launched with.
struct Builder {
    repo: PathBuf,
    env: Vec<(String, String)>,
    ran: Mutex<Vec<(&'static str, Option<i32>, String)>>,
    handed: Mutex<BTreeMap<String, String>>,
}

impl Launcher for Builder {
    fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
        *self.handed.lock().unwrap() = spec.env.clone();
        for verb in ["checks", "test", "submit"] {
            let o = Command::new(testkit::bin_exe("work"))
                .arg(verb)
                .current_dir(&self.repo)
                .env_clear()
                .envs(&spec.env)
                .envs(self.env.iter().map(|(k, v)| (k, v)))
                .output()
                .unwrap();
            let said = [o.stdout, o.stderr].concat();
            self.ran.lock().unwrap().push((
                verb,
                o.status.code(),
                String::from_utf8_lossy(&said).into_owned(),
            ));
        }
        0
    }
}

fn write(repo: &Path, rel: &str, body: &str) {
    let path = repo.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// A repository on the item's branch, one crate changed against `local/main`, with a cargo
/// check row and a fence of its own `gate.steps`.
fn repository(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    testkit::git(repo, &["init", "-q", "-b", "spira/sp-x"]);
    write(
        repo,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"tiny\"]\n",
    );
    write(
        repo,
        "tiny/Cargo.toml",
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(repo, "tiny/src/lib.rs", "#[test]\nfn it_runs() {}\n");
    write(repo, ".gitignore", "target\nCargo.lock\n");
    write(
        repo,
        ".spira/checks.toml",
        "[[check]]\nname = \"build\"\nrun = \"cargo build {affected}\"\nbudget_ms = 600000\n",
    );
    write(repo, "gate.steps", "step bash spira/tiny-fence.sh\n");
    write(
        repo,
        "spira/tiny-fence.sh",
        "echo 'fence: tiny-fence checked 1 file'\n",
    );
    std::fs::create_dir_all(repo.join("tools/test-sandbox")).unwrap();
    testkit::write_exe(
        repo.join("tools/test-sandbox/runner"),
        "#!/bin/sh\nshift\nexec \"$@\"\n",
    );
    testkit::git(repo, &["add", "-A"]);
    testkit::git(repo, &["commit", "-q", "-m", "base"]);
    testkit::git(repo, &["branch", "local/main"]);
    write(repo, "tiny/src/lib.rs", "#[test]\nfn it_still_runs() {}\n");
    testkit::git(repo, &["commit", "-q", "-a", "-m", "the work"]);
}

/// The store service: says `ok` to every request and keeps the request lines.
fn store(socket: &Path) -> Arc<Mutex<Vec<String>>> {
    let listener = UnixListener::bind(socket).unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = lines.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            kept.lock().unwrap().push(line);
            let _ = (&stream).write_all(b"{\"exit_code\":0,\"len\":2}\nok");
        }
    });
    lines
}

/// The ports the session does not exercise: each answers nothing.
struct Quiet(Mutex<Vec<String>>);

impl Bd for Quiet {
    fn bd(&self, _: &[String]) -> Out {
        Out::ok("[]")
    }
}
impl Seam for Quiet {
    fn call(&self, _: &str, _: &[String]) -> Out {
        Out::ok("")
    }
}
impl Exec for Quiet {
    fn exec(&self, _: &str, _: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
        Out::ok("")
    }
}
impl Git for Quiet {
    fn git(&self, _: &Path, _: &[&str]) -> Out {
        Out {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
        }
    }
}
impl Sink for Quiet {
    fn out(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
    fn err(&self, _: &str) {}
}

/// The configuration the dwarf resolves from `toml`.
fn vars_of(toml: &Path) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(toml).unwrap();
    let doc = spira_config::validate(&text).unwrap();
    spira_config::spira_string_map(&doc)
        .into_iter()
        .map(|(k, v)| match k.starts_with("COCKPIT_") {
            true => (k, v),
            false => (format!("SPIRA_{k}"), v),
        })
        .chain([("SPIRA_TOML".into(), toml.display().to_string())])
        .collect()
}

#[test_id(tb1m9qz)]
#[test]
fn a_builders_whole_path_reads_nothing_of_the_machine() {
    let t = testkit::TempDir::new("blind");
    let root = t.path().canonicalize().unwrap();
    let (repo, builds, run) = (root.join("house"), root.join("builds"), root.join("run"));
    let (release, socket) = (root.join("release"), root.join("lc.sock"));
    repository(&repo);
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(release.join("bin")).unwrap();
    std::fs::create_dir_all(release.join("spira")).unwrap();
    for bin in ["gate", "work"] {
        std::os::unix::fs::symlink(testkit::bin_exe(bin), release.join("bin").join(bin)).unwrap();
    }
    let requests = store(&socket);
    // What the host's sweep.pool task states before any session starts.
    spira_config::shares::publish(&builds, &spira_config::shares::Shares { jobs: 2, tests: 2 })
        .unwrap();

    let path = std::env::var("PATH").unwrap();
    let declared = [
        (
            spira_config::build_dir::BASE_ENV,
            builds.display().to_string(),
        ),
        ("SPIRA_RUN", run.display().to_string()),
        ("SPIRA_LC_SOCKET", socket.display().to_string()),
        ("SPIRA_PATH", path.clone()),
    ];
    let toml = spira_config::process::fixture_toml(
        &root,
        &declared
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect::<Vec<_>>(),
    );
    let mut text = std::fs::read_to_string(&toml).unwrap();
    text.push_str(&format!(
        "\n[repo.house]\npath = \"{}\"\nmode = \"hold\"\nbase = \"local/main\"\n",
        repo.display()
    ));
    std::fs::write(&toml, text).unwrap();

    let mut env: Vec<(String, String)> = declared
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    let home = spira_config::process::spira_home();
    env.extend([
        ("PATH".into(), path),
        ("SPIRA_HOME".into(), home.display().to_string()),
        ("SPIRA_TOML".into(), toml.display().to_string()),
        ("SPIRA_RELEASE".into(), release.display().to_string()),
        ("SPIRA_WORK_BEAD_ID".into(), "sp-x".into()),
        ("RUSTC_WRAPPER".into(), String::new()),
    ]);
    for k in ["HOME", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"] {
        if let Ok(v) = std::env::var(k) {
            env.push((k.into(), v));
        }
    }
    let builder = Builder {
        repo: repo.clone(),
        env,
        ran: Default::default(),
        handed: Default::default(),
    };

    // `session` reads the lease ceiling from the process's config: pin the fixture's.
    spira_config::process::config_with(&BTreeMap::from([
        ("SPIRA_HOME".into(), home.display().to_string()),
        ("SPIRA_TOML".into(), toml.display().to_string()),
    ]))
    .unwrap();
    let mut vars = vars_of(&toml);
    vars.insert("SPIRA_REPO".into(), "shared".into());
    let quiet = Quiet(Default::default());
    let cwd = std::env::current_dir().unwrap();
    let (session, refused) = blinded(|refused| {
        // The filter has to bite, in this process and in a child, before silence means anything.
        assert!(std::fs::read(PROC_LOADAVG).is_err());
        assert!(!Command::new("cat")
            .args([proc("meminfo"), Path::new(PROC_PRESSURE).join("memory")])
            .output()
            .unwrap()
            .status
            .success());
        let here = std::ffi::CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: statvfs into a zeroed struct we own, on a NUL-terminated path.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        assert_ne!(unsafe { libc::statvfs(here.as_ptr(), &mut st) }, 0);
        let planted = std::mem::take(&mut *refused.lock().unwrap());
        assert_eq!(planted.len(), 3, "{planted:?}");

        let original = vars.clone();
        let conf = Conf::new(
            &Snapshot {
                vars,
                ..Default::default()
            },
            Path::new("h/spira"),
        );
        let env = Env::new(original, Default::default());
        let mut r = Run {
            d: Deps {
                bd: &quiet,
                seam: &quiet,
                git: &quiet,
                exec: &quiet,
                launcher: &builder,
                sink: &quiet,
                env: &env,
                clock: &|| 0,
                sleep: &|_| {},
                readers: &dwarf::restrict::NoReaders,
            },
            ledger: Ledger {
                path: PathBuf::from("nonexistent/ledger"),
                dry: true,
            },
            conf,
            rune: Rune::from_vars("builder", &Default::default()),
            snap: Snapshot::default(),
            mode: Mode::DryRun,
            pid: 1,
            own_unit: String::new(),
            t0: 0,
            bus: spira_pub::report::Bus::Off,
            claim_bin: String::new(),
            stop: Arc::new(Stop::default()),
            hb_shutdown: Arc::new(AtomicBool::new(false)),
            hb_done: Arc::new(AtomicBool::new(false)),
            rune_file: PathBuf::new(),
            s: State {
                bead: "sp-x".into(),
                branch: "spira/sp-x".into(),
                repo: repo.clone(),
                repo_name: "house".into(),
                work: Some(repo.clone()),
                logf: Some(root.join("session.log")),
                lc_model_restricted: true,
                ..Default::default()
            },
        };
        r.rune.builds = true;
        let bin = root.join("model-bin");
        std::fs::create_dir_all(&bin).unwrap();
        testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
        r.d.env.set(
            spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
            &bin.display().to_string(),
        );
        let session = r.session(&repo).map_err(|a| format!("{a:?}"));
        r.release_build_dir();
        session
    });
    std::env::set_current_dir(cwd).unwrap();
    session.unwrap();

    let handed = builder.handed.into_inner().unwrap();
    assert_eq!(handed["CARGO_BUILD_JOBS"], "2");
    assert_eq!(handed["TESTENV_SUITES_AT_ONCE"], "2");
    assert!(Path::new(&handed["CARGO_TARGET_DIR"]).starts_with(&builds));

    let ran = builder.ran.into_inner().unwrap();
    for (verb, code, said) in &ran {
        assert_eq!(*code, Some(0), "work {verb}: {said}");
    }
    assert_eq!(ran.len(), 3);
    assert!(ran[0].2.contains("-- build: ok"), "{}", ran[0].2);
    assert!(ran[0].2.contains("-- fence-tiny-fence: ok"), "{}", ran[0].2);
    assert!(ran[1].2.contains("it_still_runs"), "{}", ran[1].2);
    let requests = requests.lock().unwrap();
    assert!(
        requests.iter().any(|l| l.contains("\"submit\"")),
        "{requests:?}"
    );
    let log = quiet.0.lock().unwrap();
    assert!(
        log.iter().any(|l| l.contains("released build directory")),
        "{log:?}"
    );
    assert_eq!(refused, Vec::<String>::new(), "the machine was read");
}

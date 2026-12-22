//! The scheduler's side of the listener, as far as these tests need it: the host that starts the
//! built program from its own declaration, the source that supervises it, and the journal that
//! answers each event the program publishes.

use std::io::{BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use testkit::Signal;

use runtime::ports::VirtualClock;
use runtime::programs::Programs;
use runtime_host::programs::{Child, Hosted, Spawn, Started};

pub const MAIL_ID: &str = "<one@spira>";
/// Stands for the loopback address this rig owns, which `Rig::start` makes.
const OWN: &str = "own";
const PROGRAM: &str = "source-submission";
const RELOAD: &str = "submission-provision.unit_restart";
/// The deadline on each thing the rig waits for.
const CAP: Duration = Duration::from_secs(30);

/// Where a test connects: a port on 127.0.0.1, or any address.
pub struct Target(SocketAddr);

impl From<u16> for Target {
    fn from(port: u16) -> Target {
        Target(SocketAddr::from(([127, 0, 0, 1], port)))
    }
}

impl From<SocketAddr> for Target {
    fn from(addr: SocketAddr) -> Target {
        Target(addr)
    }
}

struct Watched(std::process::Child);

impl Child for Watched {
    fn exited(&mut self) -> Option<String> {
        self.0.try_wait().ok().flatten().map(|s| s.to_string())
    }

    fn stop(&mut self, grace: std::time::Duration) -> String {
        let began = std::time::Instant::now(); // clock-safe: caps the wait for the process to be seen to exit
        while began.elapsed() < grace {
            if let Some(how) = self.exited() {
                return how;
            }
            std::thread::yield_now();
        }
        let _ = self.0.kill();
        self.0
            .wait()
            .map_or_else(|e| e.to_string(), |s| s.to_string())
    }
}

/// Starts the built program with the environment the rig names, counting starts and keeping pids.
struct Start {
    env: Vec<(String, String)>,
    starts: Arc<AtomicU64>,
    pids: Arc<Mutex<Vec<u32>>>,
    started: Arc<Signal<usize>>,
    said: Arc<Signal<Vec<String>>>,
    refuse: bool,
}

impl Spawn for Start {
    fn start(&self, program: &str) -> Result<Started, String> {
        if self.refuse {
            return Err("it is not running".into());
        }
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        let mut child = std::process::Command::new(testkit::bin_exe(program))
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
                theirs,
            )))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let stderr = std::io::BufReader::new(child.stderr.take().expect("piped"));
        let said = self.said.clone();
        std::thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                eprintln!("{line}");
                said.tell(|all| all.push(line));
            }
        });
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.pids.lock().unwrap().push(child.id());
        self.started.tell(|n| *n += 1);
        Ok(Started {
            socket: ours,
            child: Box::new(Watched(child)),
        })
    }
}

pub struct Rig {
    root: testkit::TempDir,
    at: SocketAddr,
    address: String,
    pub hosted: Arc<Hosted>,
    pub starts: Arc<AtomicU64>,
    pids: Arc<Mutex<Vec<u32>>>,
    started: Arc<Signal<usize>>,
    /// What the program wrote to its stderr, a line each.
    said: Arc<Signal<Vec<String>>>,
    /// Whether the journal accepts what the program publishes.
    pub journals: Arc<AtomicBool>,
    seen: Arc<Signal<Vec<(String, String)>>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    scheduler: Option<std::thread::JoinHandle<()>>,
    env: Vec<(String, String)>,
}

fn fixture(name: &str) -> PathBuf {
    testkit::manifest_dir()
        .join("../spira-submission/tests/fixtures")
        .join(name)
}

impl Rig {
    pub fn serving() -> Rig {
        Rig::start(OWN, None, false)
    }

    pub fn on_address(at: SocketAddr) -> Rig {
        Rig::start(OWN, Some(at), false)
    }

    pub fn with_address(address: &str) -> Rig {
        Rig::start(address, None, false)
    }

    /// A host whose program cannot be started.
    pub fn never_started() -> Rig {
        Rig::start(OWN, None, true)
    }

    fn start(address: &str, given: Option<SocketAddr>, refuse: bool) -> Rig {
        let root = testkit::TempDir::new("submission-program");
        let at = given.unwrap_or_else(testkit::own_loopback);
        let address = if address == OWN {
            at.ip().to_string()
        } else {
            address.to_string()
        };
        let address = address.as_str();
        let port = at.port();
        std::fs::create_dir_all(root.path().join("run")).unwrap();
        std::fs::create_dir_all(root.path().join("mail")).unwrap();
        let password = root.path().join("password");
        std::fs::write(&password, "hunter2\n").unwrap();
        std::fs::set_permissions(
            &password,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        let toml = write_config(root.path(), address, port);
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let env = vec![
            (
                spira_config::process::TOML_ENV.to_string(),
                toml.to_string_lossy().into_owned(),
            ),
            ("SPIRA_HOME".into(), home.to_string_lossy().into_owned()),
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ];
        let starts = Arc::new(AtomicU64::new(0));
        let pids = Arc::new(Mutex::new(vec![]));
        let (started, said) = (Arc::new(Signal::new(0)), Arc::new(Signal::default()));
        let declared = runtime::programs::declared(&testkit::manifest_dir().join(".."))
            .unwrap()
            .into_iter()
            .find(|d| d.program == PROGRAM)
            .expect("the program declares itself");
        let hosted = Arc::new(
            Hosted::new(
                [],
                Arc::new(Start {
                    env: env.clone(),
                    starts: starts.clone(),
                    pids: pids.clone(),
                    started: started.clone(),
                    said: said.clone(),
                    refuse,
                }),
            )
            .resident(
                PROGRAM,
                declared.resident.as_deref().expect("it is resident"),
                declared.effects,
            )
            .on_virtual_clock(VirtualClock::new(0)),
        );
        let journals = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Signal::default());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let scheduler = {
            let (hosted, journals, seen) = (hosted.clone(), journals.clone(), seen.clone());
            std::thread::spawn(move || scheduler(hosted, journals, seen, stopped))
        };
        let rig = Rig {
            root,
            at,
            address: address.into(),
            hosted,
            starts,
            pids,
            started,
            said,
            journals,
            seen,
            stop: Some(stop),
            scheduler: Some(scheduler),
            env,
        };
        if !refuse && address == at.ip().to_string() && given.is_none() {
            rig.wait_for_listeners(1);
        }
        rig
    }

    pub fn at(&self) -> SocketAddr {
        self.at
    }

    pub fn port(&self) -> u16 {
        self.at.port()
    }

    pub fn configure(&self, address: &str, port: u16) {
        write_config(self.root.path(), address, port);
    }

    pub fn configure_address(&self, address: &str) {
        write_config(self.root.path(), address, self.port());
    }

    pub fn wait_for_said(&self, what: &str) {
        self.said.wait(CAP, |said| {
            said.iter()
                .any(|l| l.contains(what))
                .then_some(())
                .ok_or_else(|| format!("the program never said {what}: {said:?}"))
        });
    }

    pub fn wait_for_program_up(&self) {
        self.started.wait(CAP, |n| {
            (*n > 0)
                .then_some(())
                .ok_or_else(|| "the program never started".into())
        });
    }

    /// Returns once the program has said `times` over its life that it listens on the rig's port,
    /// and the listener there answers.
    pub fn wait_for_listeners(&self, times: usize) {
        let listening = format!("\"listening\":\"{}\"", self.at);
        self.said.wait(CAP, |said| {
            (said.iter().filter(|l| l.contains(&listening)).count() >= times)
                .then_some(())
                .ok_or_else(|| {
                    format!("the program never said {listening} {times} time(s): {said:?}")
                })
        });
        assert!(speaks_smtp(self.at), "the listener on {} answers", self.at);
    }

    pub fn program_env(&self) -> Vec<(String, String)> {
        self.env.clone()
    }

    pub fn program_pid(&self) -> u32 {
        *self.pids.lock().unwrap().last().expect("a program started")
    }

    pub fn kill_program(&self) {
        // SAFETY: signals a process this rig started.
        unsafe { libc::kill(self.program_pid() as i32, libc::SIGKILL) };
    }

    pub fn stop_scheduler(mut self) {
        self.shut();
    }

    fn shut(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.scheduler.take() {
            let _ = t.join();
        }
    }

    pub fn journal(&self) -> Vec<(String, String)> {
        self.seen.read().clone()
    }

    pub fn wait_for_journal(&self, kind: &str) {
        self.seen.wait(CAP, |seen| {
            seen.iter()
                .any(|(k, _)| k == kind)
                .then_some(())
                .ok_or_else(|| format!("{kind} was never journaled: {seen:?}"))
        });
    }

    fn mail_files(&self) -> Vec<PathBuf> {
        let mut found = vec![];
        let mut dirs = vec![self.root.path().join("mail")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path
                    .parent()
                    .is_some_and(|p| p.file_name().is_some_and(|n| n == "new" || n == "cur"))
                {
                    found.push(path);
                }
            }
        }
        found
    }

    pub fn copies(&self, id: &str) -> usize {
        let bare = id.trim_matches(|c| c == '<' || c == '>');
        self.mail_files()
            .iter()
            .filter(|p| std::fs::read_to_string(p).is_ok_and(|t| t.contains(bare)))
            .count()
    }

    pub fn in_mailbox(&self, id: &str) -> bool {
        self.copies(id) > 0
    }

    /// A release directory holding the built program and its declaration.
    pub fn release_of_the_binary(&self) -> testkit::TempDir {
        let release = testkit::TempDir::new("submission-release");
        std::fs::create_dir_all(release.path().join("bin")).unwrap();
        std::fs::create_dir_all(release.path().join(PROGRAM)).unwrap();
        std::fs::copy(
            testkit::manifest_dir().join("program.json"),
            release.path().join(PROGRAM).join("program.json"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            testkit::bin_exe(PROGRAM),
            release.path().join("bin").join(PROGRAM),
        )
        .unwrap();
        release
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.shut();
        for pid in self.pids.lock().unwrap().iter() {
            // SAFETY: signals a process this rig started.
            unsafe { libc::kill(*pid as i32, libc::SIGKILL) };
        }
    }
}

fn write_config(root: &std::path::Path, address: &str, port: u16) -> PathBuf {
    let path = |p: &str| root.join(p).to_string_lossy().into_owned();
    spira_config::process::fixture_toml(
        root,
        &[
            ("SPIRA_SUBMISSION_ADDR", address),
            ("SPIRA_SUBMISSION_PORT", &port.to_string()),
            (
                "SPIRA_SUBMISSION_CERT",
                &fixture("test-cert.pem").to_string_lossy(),
            ),
            (
                "SPIRA_SUBMISSION_KEY",
                &fixture("test-key.pem").to_string_lossy(),
            ),
            ("SPIRA_SUBMISSION_PASSWORD_FILE", &path("password")),
            ("SPIRA_SUBMISSION_FROM", "me@example.org"),
            ("SPIRA_SUBMISSION_USER", "operator"),
            ("SPIRA_SUBMISSION_RCPT_DOMAIN", "spira"),
            ("SPIRA_MAIL", &path("mail")),
            ("SPIRA_RUN", &path("run")),
            ("SPIRA_METRICS_ENDPOINT", ""),
        ],
    )
}

/// The scheduler's loop as far as the program meets it: sources started on a channel, and each
/// event on it recorded and answered as the journal is set to.
fn scheduler(
    hosted: Arc<Hosted>,
    journals: Arc<AtomicBool>,
    seen: Arc<Signal<Vec<(String, String)>>>,
    stopped: tokio::sync::oneshot::Receiver<()>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<runtime::host::Submit>(16);
        let running: Vec<_> = hosted
            .sources()
            .into_iter()
            .map(|s| tokio::spawn(s.run(tx.clone())))
            .collect();
        drop(tx);
        tokio::pin!(stopped);
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                Some(submit) = rx.recv() => {
                    seen.tell(|all| all.push((submit.kind.tag.clone(), submit.kind.body.clone())));
                    if let Some(reply) = submit.reply {
                        let _ = reply.send(if journals.load(Ordering::SeqCst) {
                            Ok(())
                        } else {
                            Err("the journal is refusing".into())
                        });
                    }
                }
            }
        }
        drop(rx);
        for source in running {
            let _ = source.await;
        }
    });
}

/// The reload `submission-provision` asks for, through the route the scheduler's effects take.
pub fn ask_reload(hosted: &Hosted) -> Result<String, String> {
    runtime_host::programs::ask(
        Some(hosted as &dyn Programs),
        &runtime::EffectSpec::keyed(RELOAD, "restart/2026-12-09", "submission", 30_000),
    )
}

fn tls(at: impl Into<Target>) -> Result<spira_submission::TlsClient, String> {
    spira_submission::connect_tls(at.into().0)
}

/// Whether anything accepts a connection on `port`.
pub fn connects(at: impl Into<Target>) -> bool {
    TcpStream::connect_timeout(&at.into().0, std::time::Duration::from_secs(2)).is_ok()
}

/// Whether the listener on `port` is the submission listener: it says its banner.
pub fn speaks_smtp(at: impl Into<Target>) -> bool {
    spira_submission::health(at.into().0).is_ok()
}

fn message(id: &str) -> String {
    format!("From: Operator <me@example.org>\r\nTo: concierge@spira\r\nMessage-ID: {id}\r\nSubject: hello\r\n\r\nNoted.\r\n")
}

fn script(password: &str, id: &str) -> String {
    let b64 = spira_submission::smtp::b64_encode;
    format!(
        "AUTH PLAIN {}\r\nMAIL FROM:<me@example.org>\r\nRCPT TO:<concierge@spira>\r\nDATA\r\n{}.\r\nQUIT\r\n",
        b64(&format!("\0operator\0{password}")),
        message(id)
    )
}

fn read_all(mut s: spira_submission::TlsClient) -> String {
    let mut said = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => said.extend_from_slice(&chunk[..n]),
        }
    }
    String::from_utf8_lossy(&said).into_owned()
}

/// A whole session: the server's words for `password` and a message `id`.
pub fn client(at: impl Into<Target>, password: &str, id: &str) -> String {
    let mut s = tls(at).expect("the listener accepts");
    s.write_all(script(password, id).as_bytes()).unwrap();
    read_all(s)
}

/// A session left open between its login and its message.
pub struct Session(spira_submission::TlsClient);

impl Session {
    pub fn begin(at: impl Into<Target>) -> Session {
        let mut s = tls(at).expect("the listener accepts");
        let mut banner = [0u8; 256];
        let _ = s.read(&mut banner).unwrap();
        Session(s)
    }

    pub fn send_message(&mut self, password: &str, id: &str) -> String {
        self.0.write_all(script(password, id).as_bytes()).unwrap();
        let mut said = Vec::new();
        let mut chunk = [0u8; 1024];
        while !String::from_utf8_lossy(&said).contains("221") {
            match self.0.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => said.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8_lossy(&said).into_owned()
    }
}

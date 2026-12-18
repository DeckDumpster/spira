//! The production side of the ports: real programs, the user manager over D-Bus, tmux, and the
//! kernel's own events (inotify, pidfd) in place of looking again after a pause.

use std::io::Write as _;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runtime::units::{UnitCompletions, UnitHandle, UnitProps, UnitSpec, Units, Wake};
use spira_config::bounded::bounded_for;

use super::conf::Conf;
use super::ports::*;

fn secs(d: Duration) -> String {
    format!("{}s", d.as_secs().max(1))
}

pub struct RealCmds {
    pub release: PathBuf,
    pub toml: String,
}

impl Cmds for RealCmds {
    fn run(&self, cmd: &Cmd) -> Out {
        let mut c = bounded_for(&cmd.program, &secs(cmd.deadline));
        let path = std::env::var("PATH").unwrap_or_default();
        let r = self.release.display();
        c.args(&cmd.args)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env(spira_config::RELEASE_ENV, &self.release)
            .env(spira_config::process::TOML_ENV, &self.toml)
            .env("PATH", format!("{r}/bin:{r}/spira:{path}"))
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .stdin(if cmd.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let Ok(mut child) = c.spawn() else {
            return Out::default();
        };
        if let (Some(mut pipe), Some(text)) = (child.stdin.take(), &cmd.stdin) {
            let _ = pipe.write_all(text.as_bytes());
        }
        match child.wait_with_output() {
            Ok(o) => Out {
                code: o.status.code(),
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            },
            Err(_) => Out::default(),
        }
    }
}

type Bus = (Arc<dyn Units>, Arc<dyn UnitCompletions>);

/// The user manager's connection, opened on first use: a mode that never asks it (`--help`, a
/// refusal) does not need one, and one that does says why it could not.
pub struct RealSysd {
    bus: std::sync::OnceLock<Result<Bus, String>>,
}

impl Default for RealSysd {
    fn default() -> Self {
        Self::new()
    }
}

impl RealSysd {
    pub fn new() -> RealSysd {
        RealSysd {
            bus: std::sync::OnceLock::new(),
        }
    }

    fn bus(&self) -> Result<&Bus, String> {
        self.bus
            .get_or_init(|| {
                let backend = runtime::units::for_host(
                    Arc::new(runtime::ports::WallClock),
                    std::env::var(runtime::units::UNITS_KEY).ok().as_deref(),
                    None,
                )
                .map_err(|e| format!("unit manager unreachable: {e}"))?;
                Ok((backend.units(), backend.completions()))
            })
            .as_ref()
            .map_err(String::clone)
    }
}

fn running(s: UnitState) -> bool {
    matches!(
        s,
        UnitState::Active | UnitState::Activating | UnitState::Deactivating
    )
}

fn poll_one(fd: i32, max: Duration) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = max.as_millis().min(i32::MAX as u128) as i32;
    unsafe { libc::poll(&mut p, 1, ms) > 0 }
}

impl Sysd for RealSysd {
    fn state(&self, unit: &str) -> Result<UnitState, String> {
        self.bus()?
            .0
            .facts(&UnitHandle::named(unit))
            .map(|f| f.state)
            .map_err(|e| e.to_string())
    }

    fn processes(&self, unit: &str) -> Result<Vec<UnitProcess>, String> {
        self.bus()?
            .0
            .processes(&UnitHandle::named(unit))
            .map_err(|e| e.to_string())
    }

    fn wait_end(&self, unit: &str, max: Duration) -> Result<bool, String> {
        let (units, completions) = self.bus()?;
        let until = Instant::now() + max;
        let h = UnitHandle::named(unit);
        completions
            .follow(&[unit.to_string()])
            .map_err(|e| e.to_string())?;
        let Some(Wake::Bus(wake)) = completions.wake().map_err(|e| e.to_string())? else {
            return Err("the unit manager gives no event to wait on".into());
        };
        loop {
            let ended = completions.ran().map_err(|e| e.to_string())?;
            if ended.iter().any(|r| r.handle.name == unit)
                || !running(units.facts(&h).map_err(|e| e.to_string())?.state)
            {
                return Ok(true);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || !poll_one(wake.fd.as_raw_fd(), left) {
                return Ok(false);
            }
        }
    }

    fn main_process(&self, unit: &str) -> Result<MainProcess, String> {
        let d = self
            .bus()?
            .0
            .detail(&UnitHandle::named(unit))
            .map_err(|e| e.to_string())?;
        Ok(match d.main_pid {
            _ if !running(d.state) => MainProcess::Gone,
            Some(pid) => MainProcess::Running(pid),
            None => MainProcess::Unnamed,
        })
    }

    fn start_detached(&self, unit: &str, spec: &Detached) -> Result<(), String> {
        let (task, key) = runtime::units::parse_unit_name(unit)
            .ok_or_else(|| format!("{unit} is not a unit this program names"))?;
        let unit_spec = UnitSpec {
            task,
            key,
            argv: spec.argv.clone(),
            env: spec.env.clone(),
            cwd: Some(spec.cwd.clone()),
        };
        let props = UnitProps {
            output_append: Some(spec.log.clone()),
            ..UnitProps::default()
        };
        let handle = self
            .bus()?
            .0
            .start_with(&unit_spec, &props)
            .map_err(|e| e.to_string())?;
        if handle.name != unit {
            return Err(format!("started {} where {unit} was meant", handle.name));
        }
        Ok(())
    }
}

pub struct RealEvents;

/// A pidfd, readable once the process has exited; `None` when there is no such process.
fn pidfd(pid: u32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_int, 0) } as i32;
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Events for RealEvents {
    fn wait_until(&self, dirs: &[PathBuf], max: Duration, ready: &dyn Fn() -> bool) -> bool {
        self.wait_until_or_exit(dirs, &|| MainProcess::Unnamed, max, ready) == Waited::Ready
    }

    fn wait_until_or_exit(
        &self,
        dirs: &[PathBuf],
        process: &dyn Fn() -> MainProcess,
        max: Duration,
        ready: &dyn Fn() -> bool,
    ) -> Waited {
        let until = Instant::now() + max;
        let last = |other| if ready() { Waited::Ready } else { other };
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return last(Waited::TimedOut);
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let mask = libc::IN_CREATE | libc::IN_MODIFY | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE;
        for d in dirs {
            if let Ok(c) = std::ffi::CString::new(d.as_os_str().as_encoded_bytes()) {
                unsafe { libc::inotify_add_watch(fd, c.as_ptr(), mask) };
            }
        }
        let mut exit: Option<OwnedFd> = None;
        let mut buf = [0u8; 4096];
        loop {
            if ready() {
                return Waited::Ready;
            }
            if exit.is_none() {
                match process() {
                    MainProcess::Running(pid) => match pidfd(pid) {
                        Some(f) => exit = Some(f),
                        None => return last(Waited::Exited),
                    },
                    MainProcess::Unnamed => {}
                    MainProcess::Gone => return last(Waited::Exited),
                }
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return last(Waited::TimedOut);
            }
            // poll ignores a negative descriptor.
            let mut p = [
                owned.as_raw_fd(),
                exit.as_ref().map_or(-1, |f| f.as_raw_fd()),
            ]
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let ms = left.as_millis().min(i32::MAX as u128) as i32;
            if unsafe { libc::poll(p.as_mut_ptr(), 2, ms) } <= 0 {
                return last(Waited::TimedOut);
            }
            if p[1].revents != 0 {
                return last(Waited::Exited);
            }
            while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        }
    }

    fn pid_gone(&self, pid: u32, max: Duration) -> bool {
        pidfd(pid).is_none_or(|fd| poll_one(fd.as_raw_fd(), max))
    }
}

pub struct RealPanes {
    pub socket: String,
    pub session: String,
    pub dash: String,
    /// Arguments that select the cockpit's tmux server, ahead of every command to it.
    pub layout_args: Vec<String>,
}

const ATTACH_CHANNEL: &str = "spira-ensure-cockpit-attached";
const ATTACH_HOOK: &str = "client-attached[91]";

impl RealPanes {
    fn tmux(&self, concierge: bool, args: &[&str]) -> Option<String> {
        let mut c = bounded_for("tmux", "20s");
        if concierge {
            c.args(["-L", &self.socket]);
        } else {
            c.args(&self.layout_args);
        }
        let o = c
            .args(args)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }
}

fn ppid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("{}/{pid}/stat", system_paths::PROC)).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

impl Panes for RealPanes {
    fn profile_pane(&self, name: &str) -> Result<Option<ProfilePane>, String> {
        let Some(rows) = self.tmux(
            false,
            &[
                "list-panes",
                "-s",
                "-t",
                &self.dash,
                "-F",
                "#{@cockpit_profile}|#{pane_id}|#{pane_dead}",
            ],
        ) else {
            return Err(format!(
                "the cockpit's tmux server cannot be read for {}",
                self.dash
            ));
        };
        Ok(rows.lines().find_map(|l| {
            let mut f = l.split('|');
            (f.next() == Some(name)).then(|| ProfilePane {
                id: f.next().unwrap_or_default().to_string(),
                dead: f.next() == Some("1"),
            })
        }))
    }

    fn show_profile(&self, name: &str, attach: &str, replace: bool) -> Result<String, String> {
        let kept = self.profile_pane(name)?;
        if let Some(p) = kept {
            if !replace && !p.dead {
                return Ok(p.id);
            }
            self.tmux(false, &["respawn-pane", "-k", "-t", &p.id, attach])
                .ok_or_else(|| format!("could not respawn the pane {} of profile {name}", p.id))?;
            return Ok(p.id);
        }
        let window = format!("profile-{name}");
        let id = self
            .tmux(
                false,
                &[
                    "new-window",
                    "-d",
                    "-P",
                    "-F",
                    "#{pane_id}",
                    "-t",
                    &format!("{}:", self.dash),
                    "-n",
                    &window,
                    attach,
                ],
            )
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("could not open a pane for profile {name}"))?;
        let _ = self.tmux(
            false,
            &["set-option", "-p", "-t", &id, "@cockpit_profile", name],
        );
        let _ = self.tmux(
            false,
            &["set-option", "-w", "-t", &id, "remain-on-exit", "on"],
        );
        let _ = self.tmux(
            false,
            &[
                "link-window",
                "-d",
                "-s",
                &format!("{}:{window}", self.dash),
                "-t",
                "cockpit:",
            ],
        );
        Ok(id)
    }

    fn concierge(&self) -> Result<ConciergePane, String> {
        let Some(out) = self.tmux(
            true,
            &["list-panes", "-t", &self.session, "-F", "#{pane_dead}"],
        ) else {
            return Ok(ConciergePane::NoSession);
        };
        match out.lines().next().map(str::trim) {
            Some("0") => Ok(ConciergePane::Live),
            Some("1") => {
                let shown = self
                    .tmux(
                        true,
                        &["capture-pane", "-t", &self.session, "-p", "-S", "-200"],
                    )
                    .unwrap_or_default();
                let lines: Vec<String> = shown
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| l.chars().take(300).collect())
                    .collect();
                let from = lines.len().saturating_sub(15);
                Ok(ConciergePane::Dead {
                    printed: lines[from..].to_vec(),
                })
            }
            other => Err(format!(
                "tmux gave no pane state for {}: {other:?}",
                self.session
            )),
        }
    }

    fn session_pane_attached(&self) -> Result<bool, String> {
        let target = format!("{}:0", self.dash);
        let Some(panes) = self.tmux(
            false,
            &["list-panes", "-t", &target, "-F", "#{@cockpit}|#{pane_pid}"],
        ) else {
            return Ok(false);
        };
        let Some(pane) = panes
            .lines()
            .filter_map(|l| l.split_once('|'))
            .find(|(tag, _)| tag.is_empty())
            .and_then(|(_, pid)| pid.trim().parse::<u32>().ok())
        else {
            return Ok(false);
        };
        let clients = self
            .tmux(true, &["list-clients", "-F", "#{client_pid}"])
            .unwrap_or_default();
        Ok(clients
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok())
            .any(|c| c == pane || ppid(c) == Some(pane)))
    }

    fn wait_attached(&self, max: Duration) -> Result<bool, String> {
        let hook = format!("wait-for -S {ATTACH_CHANNEL}");
        self.tmux(true, &["set-hook", "-g", ATTACH_HOOK, &hook])
            .ok_or("could not set the client-attached hook on the Concierge's tmux server")?;
        let attached = if self.session_pane_attached()? {
            true
        } else {
            let woke = bounded_for("tmux", &secs(max))
                .args(["-L", &self.socket, "wait-for", ATTACH_CHANNEL])
                .env_remove("TMUX")
                .stdin(Stdio::null())
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            woke && self.session_pane_attached()?
        };
        let _ = self.tmux(true, &["set-hook", "-gu", ATTACH_HOOK]);
        Ok(attached)
    }

    fn attach_operator(&self, caller_tmux: Option<&str>) -> Result<(), String> {
        use std::os::unix::process::CommandExt;
        let layout = self
            .tmux(
                false,
                &["display-message", "-p", "-t", "=cockpit", "#{socket_path}"],
            )
            .map(|s| s.trim().to_string());
        // batch-job: exec replaces this process with the operator's tmux client
        let mut c = std::process::Command::new("tmux");
        match (caller_tmux, layout) {
            (Some(t), Some(l)) if t.split(',').next() == Some(l.as_str()) => {
                c.env("TMUX", t).args(["switch-client", "-t", "=cockpit"]);
            }
            _ => {
                c.env_remove("TMUX").args(["attach", "-t", "=cockpit"]);
            }
        }
        Err(c.exec().to_string())
    }
}

pub fn host(conf: &Conf) -> Host {
    Host {
        cmds: Box::new(RealCmds {
            release: conf.release.clone(),
            toml: conf.toml.clone(),
        }),
        sysd: Box::new(RealSysd::new()),
        panes: Box::new(RealPanes {
            socket: conf.socket.clone(),
            session: conf.session.clone(),
            dash: conf.dash_session.clone(),
            layout_args: Vec::new(),
        }),
        events: Box::new(RealEvents),
        now_unix: Box::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        }),
    }
}

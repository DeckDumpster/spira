//! What the config-resolve alarm counts: a failed resolve of the installed production config,
//! with the file, the caller and the verb's own first error line.

use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};

pub use crate::process::TOML_ENV;
pub const BEAD_ENV: &str = spira_provider_sdk::env_names::WORK_BEAD_ID;

/// The config spec a verb's arguments name, or `None` when the arguments are refused before any
/// file is read (or read none: stdin, `--running`, `env-bootstrap`). `ambient` is `SPIRA_TOML`.
pub fn target(args: &[String], ambient: Option<&str>) -> Option<String> {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let named = |file: Option<&str>| match file {
        Some("-") => None,
        Some(f) => Some(f.to_string()),
        None => ambient.filter(|a| !a.is_empty()).map(str::to_string),
    };
    match arg(0)? {
        "validate" => named(arg(1)),
        "get" => match arg(1)? {
            "--running" => None,
            _ => named(arg(2)),
        },
        "export" if arg(1) == Some("--sh") => named(arg(2)),
        "resolve" if matches!(arg(1), Some("--sh" | "--sh-all")) => {
            let mut file = None;
            let mut rest = args[2..].iter();
            while let Some(a) = rest.next() {
                if a == "--conf-d" {
                    rest.next()?;
                } else {
                    file = Some(a.as_str());
                }
            }
            named(file)
        }
        _ => None,
    }
}

/// The `SPIRA_TOML` values the unit files in `unit_dir` that run `spira-runtime serve` declare.
pub fn production_tomls(unit_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(unit_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().is_none_or(|x| x != "service") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !text.lines().any(runs_the_scheduler) {
            continue;
        }
        found.extend(text.lines().filter_map(|l| {
            let v = l
                .trim()
                .strip_prefix("Environment=")?
                .strip_prefix(TOML_ENV)?
                .strip_prefix('=')?;
            (!v.is_empty()).then(|| v.to_string())
        }));
    }
    found
}

fn runs_the_scheduler(line: &str) -> bool {
    let Some(command) = line.trim().strip_prefix("ExecStart=") else {
        return false;
    };
    let mut words = command.split_whitespace();
    words.next().is_some_and(|exe| {
        Path::new(exe)
            .file_name()
            .is_some_and(|n| n == "spira-runtime")
    }) && words.next() == Some("serve")
}

pub fn unit_dir(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let set = |v: Option<&str>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
    set(xdg_config_home)
        .map(|x| x.join("systemd/user"))
        .or_else(|| set(home).map(|h| h.join(".config/systemd/user")))
}

pub fn is_production(spec: &str, production: &[String]) -> bool {
    let same = |a: &str, b: &str| {
        a == b
            || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
    };
    production.iter().any(|p| same(spec, p))
}

/// The unit this process runs under, from its own cgroup.
pub fn unit_of(cgroup: &str) -> Option<String> {
    cgroup
        .lines()
        .filter_map(|l| l.rsplit('/').next())
        .find(|leaf| leaf.ends_with(".service") && !leaf.starts_with("user@"))
        .map(str::to_string)
}

/// The unit, else the session's bead id, else the parent's command name.
pub fn caller(cgroup: &str, bead: Option<&str>, parent_comm: Option<&str>) -> String {
    unit_of(cgroup)
        .or_else(|| bead.filter(|b| !b.is_empty()).map(str::to_string))
        .or_else(|| {
            parent_comm
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// This process's caller, read from its own cgroup and its one parent.
pub fn caller_of_process() -> String {
    let cgroup = std::fs::read_to_string(Path::new(system_paths::PROC_SELF).join("cgroup"))
        .unwrap_or_default();
    let bead = std::env::var(BEAD_ENV).ok();
    // SAFETY: getppid has no preconditions.
    let ppid = unsafe { libc::getppid() };
    let comm = std::fs::read_to_string(
        Path::new(system_paths::PROC)
            .join(ppid.to_string())
            .join("comm"),
    )
    .ok();
    caller(&cgroup, bead.as_deref(), comm.as_deref())
}

pub const UNSET: &str = "<unset>";

/// The first word of a `/proc/<pid>/cmdline`: the program as it was run.
pub fn program_of(cmdline: &[u8]) -> Option<String> {
    let first = cmdline
        .split(|b| *b == 0)
        .next()
        .filter(|a| !a.is_empty())?;
    Some(String::from_utf8_lossy(first).into_owned())
}

/// What names the failing process: its program, pid, its parent's program, and the two
/// variables it resolved with; a variable that is not set reads `<unset>`.
pub fn process_labels() -> Vec<(&'static str, String)> {
    let program_at = |pid: &str| {
        std::fs::read(Path::new(system_paths::PROC).join(pid).join("cmdline"))
            .ok()
            .and_then(|c| program_of(&c))
            .unwrap_or_else(|| UNSET.to_string())
    };
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| UNSET.to_string());
    // SAFETY: getpid and getppid have no preconditions.
    let (pid, ppid) = unsafe { (libc::getpid(), libc::getppid()) };
    vec![
        (
            "program",
            std::env::args().next().unwrap_or_else(|| UNSET.to_string()),
        ),
        ("pid", pid.to_string()),
        ("parent_program", program_at(&ppid.to_string())),
        (
            "spira_home",
            Some(crate::process::spira_home().display().to_string())
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| UNSET.to_string()),
        ),
        ("spira_toml", var(TOML_ENV)),
    ]
}

/// Passes this process's stderr through while keeping its first line.
pub struct StderrTee {
    target: i32,
    saved: i32,
    reader: Option<std::thread::JoinHandle<Option<String>>>,
}

impl StderrTee {
    pub fn start() -> Option<StderrTee> {
        Self::on(2)
    }

    fn on(target: i32) -> Option<StderrTee> {
        let mut fds = [0i32; 2];
        // SAFETY: plain fd plumbing on descriptors this function creates and owns.
        unsafe {
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                return None;
            }
            let saved = libc::dup(target);
            if saved < 0 || libc::dup2(fds[1], target) < 0 {
                libc::close(fds[0]);
                libc::close(fds[1]);
                return None;
            }
            libc::close(fds[1]);
            let (read_end, out) = (fds[0], libc::dup(saved));
            let reader = std::thread::spawn(move || {
                let mut input = std::fs::File::from_raw_fd(read_end);
                let mut output = std::fs::File::from_raw_fd(out);
                let (mut first, mut line_done) = (Vec::new(), false);
                let mut buf = [0u8; 4096];
                while let Ok(n) = input.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let _ = output.write_all(&buf[..n]);
                    if !line_done {
                        match buf[..n].iter().position(|b| *b == b'\n') {
                            Some(i) => {
                                first.extend_from_slice(&buf[..i]);
                                line_done = true;
                            }
                            None => first.extend_from_slice(&buf[..n]),
                        }
                    }
                }
                (!first.is_empty()).then(|| String::from_utf8_lossy(&first).into_owned())
            });
            Some(StderrTee {
                target,
                saved,
                reader: Some(reader),
            })
        }
    }

    /// Restores stderr and returns the first line written to it.
    pub fn finish(mut self) -> Option<String> {
        // SAFETY: puts the saved descriptor back as stderr, closing the pipe's write end.
        unsafe {
            libc::dup2(self.saved, self.target);
            libc::close(self.saved);
        }
        self.reader.take()?.join().ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tlp0h9w)]
    #[test]
    fn a_verb_names_the_file_it_reads_and_a_refused_one_names_none() {
        let amb = Some("amb.toml");
        assert_eq!(target(&v(&["validate"]), amb).as_deref(), Some("amb.toml"));
        assert_eq!(target(&v(&["validate", "f"]), amb).as_deref(), Some("f"));
        assert_eq!(target(&v(&["validate", "-"]), amb), None);
        assert_eq!(
            target(&v(&["get", "a.b"]), amb).as_deref(),
            Some("amb.toml")
        );
        assert_eq!(target(&v(&["get", "a.b", "f"]), None).as_deref(), Some("f"));
        assert_eq!(target(&v(&["get"]), amb), None);
        assert_eq!(target(&v(&["get", "--running", "k"]), amb), None);
        assert_eq!(target(&v(&["export"]), amb), None);
        assert_eq!(
            target(&v(&["export", "--sh", "f"]), amb).as_deref(),
            Some("f")
        );
        assert_eq!(target(&v(&["resolve", "--bad"]), amb), None);
        assert_eq!(
            target(&v(&["resolve", "--sh-all", "--conf-d", "d", "f"]), amb).as_deref(),
            Some("f")
        );
        assert_eq!(target(&v(&["resolve", "--sh", "--conf-d"]), amb), None);
        assert_eq!(target(&v(&["env-bootstrap", "--sh"]), amb), None);
    }

    #[test_id(tpg7a2q)]
    #[test]
    fn a_program_is_the_first_word_of_its_cmdline() {
        assert_eq!(
            program_of(b"rel/bin/spira-config\0get\0x\0").as_deref(),
            Some("rel/bin/spira-config")
        );
        assert_eq!(program_of(b""), None);
        assert_eq!(program_of(b"\0a"), None);
    }

    #[test_id(tlih96k)]
    #[test]
    fn the_caller_is_the_unit_then_the_bead_then_the_parent() {
        let cg =
            "0::user.slice/user-1000.slice/user@1000.service/app.slice/spira-loom-prod.service\n";
        assert_eq!(
            caller(cg, Some("sp-1"), Some("bash\n")),
            "spira-loom-prod.service"
        );
        assert_eq!(
            caller(
                "0::user.slice/user@1000.service/app.slice/x.scope",
                Some("sp-1"),
                Some("bash")
            ),
            "sp-1"
        );
        assert_eq!(caller("", None, Some("bash\n")), "bash");
        assert_eq!(caller("", Some(""), None), "unknown");
    }

    #[test_id(tsad6w1)]
    #[test]
    fn the_production_config_is_what_the_scheduler_unit_declares() {
        let tmp = testkit::TempDir::new("resolve-alarm-units");
        std::fs::write(
            tmp.path().join("spira-runtime-prod.service"),
            "[Service]\nEnvironment=SPIRA_TOML=p/prod.toml\nExecStart=r/bin/spira-runtime serve\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("other.service"),
            "[Service]\nEnvironment=SPIRA_TOML=q.toml\nExecStart=true\n",
        )
        .unwrap();
        assert_eq!(
            production_tomls(tmp.path()),
            vec!["p/prod.toml".to_string()]
        );
        assert!(is_production("p/prod.toml", &["p/prod.toml".into()]));
        assert!(!is_production("q.toml", &["p/prod.toml".into()]));
    }

    #[test_id(t145bfp)]
    #[test]
    fn the_tee_passes_every_byte_through_and_keeps_only_the_first_line() {
        for (written, first) in [
            ("one\ntwo\nthree\n".to_string(), Some("one".to_string())),
            ("no newline".to_string(), Some("no newline".to_string())),
            ("x".repeat(10_000) + "\nrest\n", Some("x".repeat(10_000))),
            (String::new(), None),
        ] {
            let mut out = [0i32; 2];
            // SAFETY: a pipe this test owns, read back through the same descriptors.
            unsafe { assert_eq!(libc::pipe(out.as_mut_ptr()), 0) };
            let tee = StderrTee::on(out[1]).unwrap();
            // SAFETY: out[1] is the open write end; the tee has put its pipe on it.
            unsafe { libc::write(out[1], written.as_ptr().cast(), written.len()) };
            assert_eq!(tee.finish(), first);
            // SAFETY: closing the write end ends the read below.
            unsafe { libc::close(out[1]) };
            let mut seen = String::new();
            // SAFETY: out[0] is the open read end, owned from here.
            std::fs::File::from(unsafe { std::os::fd::OwnedFd::from_raw_fd(out[0]) })
                .read_to_string(&mut seen)
                .unwrap();
            assert_eq!(seen, written);
        }
    }
}

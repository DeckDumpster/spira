//! The oldest glibc a release supports, and `release smoke`'s check that the installed
//! release's own binaries run on it: by what their bytes ask for, and by running two of them
//! under it, whatever the smoke host's glibc is.

use super::{whole, Cmd, Out, Smoke};
use crate::symbols::version_needs;
use std::fs;
use std::path::Path;

/// The supported minimum; `release/README.md` states it.
pub const MIN_GLIBC: (u32, u32) = (2, 35);

/// The distribution image whose glibc is `MIN_GLIBC`, by digest; the check asks it which it has.
const IMAGE: &str =
    "docker.io/library/ubuntu@sha256:b682e31336cc8e0a73ed91ab32b7a95e32591c5ff09994490a20accf9b3600f9";

/// Where the release's `bin/` is inside the image.
const MOUNT: &str = system_paths::guest::RELEASE_BIN;

const LOADER_MARKS: [&str; 5] = [
    "not found (required by",
    "error while loading shared libraries",
    "symbol lookup error",
    "no version information available",
    "ld.so:",
];

fn floor() -> String {
    format!("{}.{}", MIN_GLIBC.0, MIN_GLIBC.1)
}

/// Whether a version need asks more than `MIN_GLIBC` provides. A `GLIBC_` name that is not a
/// number (`GLIBC_ABI_*`, `GLIBC_PRIVATE`) is refused: nothing says the minimum has it.
fn too_new(need: &str) -> bool {
    let Some(v) = need.strip_prefix("GLIBC_") else {
        return false;
    };
    let mut parts = v.split('.').map(str::parse::<u32>);
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor) > MIN_GLIBC,
        _ => true,
    }
}

fn stderr_of(o: &Out) -> &str {
    o.text.strip_prefix(o.out.as_str()).unwrap_or(&o.text)
}

fn contract(o: &Out) -> Option<&str> {
    o.out
        .lines()
        .find_map(|l| l.strip_prefix("contract="))
        .map(str::trim)
        .filter(|c| !c.is_empty())
}

fn ran(c: &Cmd, o: &Out) -> String {
    format!("`{}` {}", c.line(), whole(o))
}

/// Every ELF file of `bin` that needs more than `MIN_GLIBC`, one line each. Symlinks are
/// other names of the files already read.
fn binary_problems(bin: &Path) -> Vec<String> {
    let entries = match fs::read_dir(bin) {
        Ok(e) => e,
        Err(e) => return vec![format!("cannot read {}: {e}", bin.display())],
    };
    let mut paths: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    let (mut problems, mut binaries) = (Vec::new(), 0);
    for p in paths {
        if !p.symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let bytes = match fs::read(&p) {
            Ok(b) => b,
            Err(e) => {
                problems.push(format!("bin/{name}: cannot read: {e}"));
                continue;
            }
        };
        if !bytes.starts_with(b"\x7fELF") {
            continue;
        }
        binaries += 1;
        match version_needs(&bytes) {
            Err(e) => problems.push(format!("bin/{name}: {e}")),
            Ok(needs) => {
                let over: Vec<&str> = needs
                    .iter()
                    .map(String::as_str)
                    .filter(|n| too_new(n))
                    .collect();
                if !over.is_empty() {
                    problems.push(format!(
                        "bin/{name} needs {}, above glibc {}",
                        over.join(", "),
                        floor()
                    ));
                }
            }
        }
    }
    if binaries == 0 {
        problems.push(format!("no ELF binary in {}", bin.display()));
    }
    problems
}

impl Smoke<'_> {
    fn podman(&self) -> Cmd {
        self.tool("podman").arg("--log-level=error")
    }

    fn under_floor(&self, argv: &[&str]) -> Cmd {
        let volume = format!("{}:{MOUNT}:ro", Self::s(&self.o.current().join("bin")));
        self.podman()
            .args(["run", "--rm", "--pull=never", "--network=none", "-v"])
            .arg(volume)
            .arg(IMAGE)
            .args(argv.iter().copied())
    }

    fn run_problems(&self) -> Vec<String> {
        let pull = self.podman().args(["pull", "--quiet", IMAGE]);
        let got = self.h.run(&pull);
        if got.rc != 0 {
            return vec![ran(&pull, &got)];
        }
        let ask = self.under_floor(&["getconf", "GNU_LIBC_VERSION"]);
        let got = self.h.run(&ask);
        if got.rc != 0 || got.out.trim() != format!("glibc {}", floor()) {
            return vec![format!(
                "the image is not glibc {}: {}",
                floor(),
                ran(&ask, &got)
            )];
        }

        let mut problems = Vec::new();
        let native_cmd =
            Cmd::new(Self::s(&self.o.current().join("bin/round-vm"))).envs(&self.launcher_env());
        let native_cmd = native_cmd.arg("driver");
        let native = self.h.run(&native_cmd);
        let driver_cmd = self.under_floor(&[&format!("{MOUNT}/round-vm"), "driver"]);
        let driver = self.h.run(&driver_cmd);
        if driver.rc != 0 || !stderr_of(&driver).is_empty() {
            problems.push(ran(&driver_cmd, &driver));
        }
        match (contract(&native), contract(&driver)) {
            _ if native.rc != 0 => problems.push(ran(&native_cmd, &native)),
            (Some(a), Some(b)) if a == b => {}
            (a, b) => problems.push(format!(
                "the driver contract differs: {} on this host, {} under glibc {}\n{}\n{}",
                a.unwrap_or("no contract= line"),
                b.unwrap_or("no contract= line"),
                floor(),
                ran(&native_cmd, &native),
                ran(&driver_cmd, &driver),
            )),
        }

        // `prime` prints the manual: it needs no store, socket or configuration.
        let work_cmd = self.under_floor(&[&format!("{MOUNT}/work"), "prime"]);
        let work = self.h.run(&work_cmd);
        let loader = stderr_of(&work)
            .lines()
            .any(|l| LOADER_MARKS.iter().any(|m| l.contains(m)));
        if work.rc != 0 || work.out.trim().is_empty() || loader {
            problems.push(ran(&work_cmd, &work));
        }
        problems
    }

    /// Reports every problem at once. It does not block the later checks: what the item loop
    /// does on this host is still worth knowing.
    pub(super) fn glibc(&mut self) {
        let name = "glibc";
        if !self.begin(name) {
            return;
        }
        let mut problems = binary_problems(&self.o.current().join("bin"));
        problems.extend(self.run_problems());
        if problems.is_empty() {
            self.ok(name);
        } else {
            self.fail += 1;
            self.emit(format!("  FAIL  {name}: {}", problems.join("\n")));
        }
    }
}

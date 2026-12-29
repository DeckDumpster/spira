//! Holds a process's own code in memory: once a page of it is used it is never evicted, so a
//! starved disk cannot stall the process on a page it has run before. Linux holds a page from its
//! first use on, so nothing here reads one in; macOS can only read all of it in and hold it.

use std::fmt::Write as _;

/// What kind of code a region is, in the order the step holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    ProgramText,
    ProgramRodata,
    LibraryText,
    LibraryRodata,
}

impl Kind {
    pub const ALL: [Kind; 4] = [
        Kind::ProgramText,
        Kind::ProgramRodata,
        Kind::LibraryText,
        Kind::LibraryRodata,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::ProgramText => "program-text",
            Kind::ProgramRodata => "program-rodata",
            Kind::LibraryText => "library-text",
            Kind::LibraryRodata => "library-rodata",
        }
    }
}

/// A page-aligned range of the process's address space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub start: usize,
    pub len: usize,
    pub kind: Kind,
}

/// What the step found and what the kernel says it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub bytes: u64,
    pub held_bytes: u64,
    pub held_through: Option<Kind>,
    pub short_by: Option<String>,
    pub errors: Vec<String>,
}

impl Record {
    /// The record's wide-event fields, `code.held_short_by` only when short.
    pub fn fields(&self) -> Vec<(&'static str, FieldValue)> {
        let mut out = vec![
            ("code.bytes", FieldValue::Int(self.bytes)),
            ("code.held_bytes", FieldValue::Int(self.held_bytes)),
            (
                "code.held_through",
                FieldValue::Str(self.held_through.map_or("none", Kind::name).to_string()),
            ),
        ];
        if let Some(short) = &self.short_by {
            out.push(("code.held_short_by", FieldValue::Str(short.clone())));
        }
        if !self.errors.is_empty() {
            out.push(("code.hold_error", FieldValue::Str(self.errors.join("; "))));
        }
        out
    }

    pub fn line(&self) -> String {
        let mut line = String::new();
        for (k, v) in self.fields() {
            if !line.is_empty() {
                line.push(' ');
            }
            let _ = match v {
                FieldValue::Int(n) => write!(line, "{k}={n}"),
                FieldValue::Str(s) => write!(line, "{k}={s:?}"),
            };
        }
        line
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldValue {
    Int(u64),
    Str(String),
}

/// The regions of code in `maps` (the text of `/proc/self/maps`) for the program at `exe`.
/// Code is a file-backed mapping that is not writable: executable or read-only, of the program or of a shared library.
pub fn regions_of(maps: &str, exe: &str) -> Vec<Region> {
    maps.lines().filter_map(|l| region_of(l, exe)).collect()
}

fn region_of(line: &str, exe: &str) -> Option<Region> {
    let mut f = line.split_whitespace();
    let range = f.next()?;
    let perms = f.next()?.as_bytes();
    let first = f.nth(3)?;
    let path = std::iter::once(first)
        .chain(f)
        .collect::<Vec<_>>()
        .join(" ");
    let path = path.as_str();
    if perms.len() < 3 || perms[0] != b'r' || perms[1] != b'-' || !path.starts_with('/') {
        return None;
    }
    let exec = perms[2] == b'x';
    let kind = if path == exe {
        if exec {
            Kind::ProgramText
        } else {
            Kind::ProgramRodata
        }
    } else if is_library(path) {
        if exec {
            Kind::LibraryText
        } else {
            Kind::LibraryRodata
        }
    } else {
        return None;
    };
    let (a, b) = range.split_once('-')?;
    let (start, end) = (
        usize::from_str_radix(a, 16).ok()?,
        usize::from_str_radix(b, 16).ok()?,
    );
    Some(Region {
        start,
        len: end.checked_sub(start)?,
        kind,
    })
}

fn is_library(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.ends_with(".so") || name.contains(".so.")
}

/// The slices to hold within `budget` bytes: by kind, then address; the one that does not wholly
/// fit is cut to whole pages from its start, and nothing follows it.
pub fn plan(regions: &[Region], budget: u64, page: usize) -> Vec<Region> {
    let mut ordered = regions.to_vec();
    ordered.sort_by_key(|r| (r.kind, r.start));
    let mut left = budget;
    let mut out = Vec::new();
    for r in ordered {
        if r.len as u64 <= left {
            left -= r.len as u64;
            out.push(r);
            continue;
        }
        let fit = (left / page as u64) as usize * page;
        if fit > 0 {
            out.push(Region { len: fit, ..r });
        }
        break;
    }
    out
}

/// The last kind held in full: every kind up to it, and each region of it, is wholly in `held`.
pub fn held_through(regions: &[Region], held: &[Region]) -> Option<Kind> {
    let mut through = None;
    for kind in Kind::ALL {
        let want: usize = regions
            .iter()
            .filter(|r| r.kind == kind)
            .map(|r| r.len)
            .sum();
        let got: usize = held.iter().filter(|r| r.kind == kind).map(|r| r.len).sum();
        if got < want {
            break;
        }
        if want > 0 {
            through = Some(kind);
        }
    }
    through
}

#[cfg(target_os = "macos")]
mod mac;

const INFINITY: u64 = libc::RLIM_INFINITY;

fn errno_text(call: &str) -> String {
    format!("{call}: {}", std::io::Error::last_os_error())
}

fn memlock() -> Result<libc::rlimit, String> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid out-pointer for the call.
    if unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut lim) } != 0 {
        return Err(errno_text("getrlimit(RLIMIT_MEMLOCK)"));
    }
    Ok(lim)
}

/// The kernel's count of this process's locked memory, in bytes.
#[cfg(target_os = "macos")]
pub fn vm_lck() -> Result<u64, String> {
    mac::locked(0, usize::MAX)
}

/// How much of the `len` bytes at `start` the kernel counts as locked.
#[cfg(target_os = "macos")]
pub fn vm_lck_of(start: usize, len: usize) -> Result<u64, String> {
    mac::locked(start, len)
}

/// `VmLck` of `/proc/self/status`, in bytes: the kernel's count of locked memory.
#[cfg(target_os = "linux")]
pub fn vm_lck() -> Result<u64, String> {
    let status = std::fs::read_to_string(format!("{}/status", system_paths::PROC_SELF))
        .map_err(|e| format!("read /proc/self/status: {e}"))?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmLck:"))
        .and_then(|v| v.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .ok_or_else(|| "no VmLck in /proc/self/status".to_string())
}

/// Holds this process's own code: see [`hold`].
#[cfg(target_os = "macos")]
pub fn hold_process() -> Record {
    let mut errors = Vec::new();
    let mut r = hold(&mac::regions(&mut errors));
    r.errors.extend(errors);
    r
}

/// Holds this process's own code: see [`hold`].
#[cfg(target_os = "linux")]
pub fn hold_process() -> Record {
    let maps = std::fs::read_to_string(format!("{}/maps", system_paths::PROC_SELF));
    let exe = std::fs::read_link(format!("{}/exe", system_paths::PROC_SELF));
    match (maps, exe) {
        (Ok(maps), Ok(exe)) => hold(&regions_of(&maps, &exe.to_string_lossy())),
        (Err(e), _) | (_, Err(e)) => {
            let mut r = hold(&[]);
            r.errors.push(format!("read the process's mappings: {e}"));
            r
        }
    }
}

#[cfg(target_os = "linux")]
unsafe fn lock_when_used(start: usize, len: usize) -> libc::c_long {
    libc::syscall(libc::SYS_mlock2, start, len, libc::MLOCK_ONFAULT)
}

#[cfg(target_os = "macos")]
unsafe fn lock_when_used(start: usize, len: usize) -> libc::c_int {
    libc::mlock(start as *const libc::c_void, len)
}

/// Raises the soft locked-memory limit to the hard one, then holds `regions` in order up to the
/// limit. On Linux a page already resident is held now and any other when first used.
/// Failures go in the record; the caller carries on.
pub fn hold(regions: &[Region]) -> Record {
    let mut errors = Vec::new();
    let bytes: u64 = regions.iter().map(|r| r.len as u64).sum();
    let mut hard = INFINITY;
    match memlock() {
        Ok(mut lim) => {
            hard = lim.rlim_max;
            if lim.rlim_cur != lim.rlim_max {
                lim.rlim_cur = lim.rlim_max;
                // SAFETY: `lim` is a valid rlimit.
                if unsafe { libc::setrlimit(libc::RLIMIT_MEMLOCK, &lim) } != 0 {
                    errors.push(errno_text("setrlimit(RLIMIT_MEMLOCK)"));
                }
            }
        }
        Err(e) => errors.push(e),
    }
    // SAFETY: sysconf has no preconditions.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
        .ok()
        .filter(|p| *p > 0)
        .unwrap_or(4096);
    let prior = vm_lck().unwrap_or_else(|e| {
        errors.push(e);
        0
    });
    let budget = if hard == INFINITY {
        u64::MAX
    } else {
        hard.saturating_sub(prior)
    };
    let mut held = Vec::new();
    for slice in plan(regions, budget, page) {
        // SAFETY: a lock only changes the residency policy of a range of this process's own mappings.
        let rc = unsafe { lock_when_used(slice.start, slice.len) };
        if rc != 0 {
            errors.push(errno_text(&format!(
                "mlock({:#x}, {})",
                slice.start, slice.len
            )));
            break;
        }
        held.push(slice);
    }
    let held_bytes = vm_lck().unwrap_or_else(|e| {
        errors.push(e);
        0
    });
    let short_by = (held_bytes < bytes && errors.is_empty()).then(|| {
        if hard == INFINITY {
            "RLIMIT_MEMLOCK hard=unlimited".to_string()
        } else {
            format!("RLIMIT_MEMLOCK hard={hard}")
        }
    });
    Record {
        bytes,
        held_bytes,
        held_through: held_through(regions, &held),
        short_by,
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/opt/spira/bin/prog"; // not a path: a name the fixture maps lines carry

    fn maps() -> String {
        [
            "55d0-55e0 r--p 00000000 08:01 1 /opt/spira/bin/prog",
            "55e0-5600 r-xp 00010000 08:01 1 /opt/spira/bin/prog",
            "5600-5700 rw-p 00030000 08:01 1 /opt/spira/bin/prog",
            "7f00-7f40 r-xp 00000000 08:01 2 /usr/lib/libc.so.6",
            "7f40-7f50 r--p 00040000 08:01 2 /usr/lib/libc.so.6",
            "7f50-7f60 rw-p 00050000 08:01 2 /usr/lib/libc.so.6",
            "7f60-7f70 r--s 00000000 08:01 3 /var/db/store.sqlite",
            "7f70-7f80 ---p 00000000 08:01 2 /usr/lib/libc.so.6",
            "7f80-7f90 r-xp 00000000 00:00 0 [vdso]",
            "7fa0-7fb0 rw-p 00000000 00:00 0",
        ]
        .join("\n")
    }

    #[test_id(tp423gn)]
    #[test]
    fn code_is_the_unwritable_file_mappings_of_the_program_and_its_libraries_only() {
        let got: Vec<(usize, Kind)> = regions_of(&maps(), EXE)
            .iter()
            .map(|r| (r.start, r.kind))
            .collect();
        assert_eq!(
            got,
            vec![
                (0x55d0, Kind::ProgramRodata),
                (0x55e0, Kind::ProgramText),
                (0x7f00, Kind::LibraryText),
                (0x7f40, Kind::LibraryRodata),
            ]
        );
    }

    fn r(start: usize, len: usize, kind: Kind) -> Region {
        Region { start, len, kind }
    }

    #[test_id(t50wk9f)]
    #[test]
    fn the_plan_goes_by_kind_then_address_and_cuts_the_mapping_that_does_not_fit_from_its_start() {
        let regions = [
            r(0x9000, 0x2000, Kind::ProgramRodata),
            r(0x8000, 0x2000, Kind::ProgramText),
            r(0x1000, 0x2000, Kind::ProgramText),
        ];
        assert_eq!(
            plan(&regions, 0x5000 + 123, 0x1000),
            vec![
                r(0x1000, 0x2000, Kind::ProgramText),
                r(0x8000, 0x2000, Kind::ProgramText),
                r(0x9000, 0x1000, Kind::ProgramRodata)
            ]
        );
        assert_eq!(plan(&regions, 0xfff, 0x1000), vec![]);
        assert_eq!(plan(&regions, u64::MAX, 0x1000).len(), 3);
    }

    #[test_id(t8f5ixy)]
    #[test]
    fn held_through_is_the_last_kind_held_in_full_after_every_kind_before_it() {
        let regions = [
            r(0, 10, Kind::ProgramText),
            r(20, 10, Kind::ProgramRodata),
            r(40, 10, Kind::LibraryRodata),
        ];
        assert_eq!(held_through(&regions, &regions), Some(Kind::LibraryRodata));
        assert_eq!(
            held_through(&regions, &regions[..1]),
            Some(Kind::ProgramText)
        );
        assert_eq!(held_through(&regions, &[r(0, 5, Kind::ProgramText)]), None);
    }

    #[test_id(tqfbv9y)]
    #[test]
    fn the_record_names_the_short_limit_only_when_short() {
        let mut rec = Record {
            bytes: 10,
            held_bytes: 10,
            held_through: Some(Kind::LibraryRodata),
            short_by: None,
            errors: vec![],
        };
        assert!(!rec.line().contains("held_short_by"));
        rec.held_bytes = 4;
        rec.short_by = Some("RLIMIT_MEMLOCK hard=4".into());
        assert!(rec
            .line()
            .contains(r#"code.held_short_by="RLIMIT_MEMLOCK hard=4""#));
    }
}

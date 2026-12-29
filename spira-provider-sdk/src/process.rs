//! What the kernel says of a process, by pid: `/proc` on Linux, `sysctl` and libproc on macOS.

use std::io;

/// One process, as it stands now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub parent: u32,
    /// Its process group.
    pub group: u32,
    /// Ended and not reaped yet.
    pub ended: bool,
    /// Has begun to exit, or ended.
    pub exiting: bool,
    /// When it started, in the kernel's own unit: with the pid it names the process across reuse
    /// of the pid. [`age_secs`] and [`started_epoch`] read it.
    pub start: u64,
}

/// `None` when no such process is left.
pub fn info(pid: u32) -> Option<Info> {
    sys::info(pid)
}

/// SIGKILL to every process of `group`; an error when it has none. A Mac signals the
/// members one after another, so one being forked meanwhile is missed: there it is sent again
/// until no live member is left.
pub fn kill_group(group: libc::pid_t) -> std::io::Result<()> {
    if group <= 1 {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: a negative pid names that process group; no memory is touched.
    let kill = || unsafe { libc::kill(-group, libc::SIGKILL) } == 0;
    if !kill() {
        return Err(std::io::Error::last_os_error());
    }
    #[cfg(target_os = "macos")]
    for _ in 0..200 {
        // waits-on: the killed members' exit; cap 200ms
        std::thread::sleep(std::time::Duration::from_millis(1));
        if !kill() {
            break;
        }
    }
    Ok(())
}

/// Whether `pid` names a process, ended ones that are not reaped included.
pub fn exists(pid: u32) -> bool {
    info(pid).is_some()
}

/// [`exists`] for a pid as a pidfile holds it; false for text that is no pid.
pub fn exists_named(pid: &str) -> bool {
    !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && pid.parse().is_ok_and(exists)
}

/// Every pid there is.
pub fn all() -> Vec<u32> {
    sys::all()
}

/// The arguments `pid` was started with, each ended by a NUL.
pub fn cmdline(pid: u32) -> io::Result<Vec<u8>> {
    sys::cmdline(pid)
}

/// The variables `pid` was started with, each ended by a NUL. Another user's are refused.
pub fn environ(pid: u32) -> io::Result<Vec<u8>> {
    sys::environ(pid)
}

/// [`cmdline`] of every process whose own can be read.
pub fn cmdlines() -> Vec<(u32, Vec<u8>)> {
    let read = |pid| Some((pid, cmdline(pid).ok()?));
    all().into_iter().filter_map(read).collect()
}

/// The program file `pid` runs.
pub fn exe(pid: u32) -> Option<std::path::PathBuf> {
    sys::exe(pid)
}

/// The directory `pid` works in.
pub fn cwd(pid: u32) -> Option<std::path::PathBuf> {
    sys::cwd(pid)
}

/// A socket a process accepts connections on.
#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listening {
    Tcp(u16),
    Unix(std::path::PathBuf),
}

/// Every socket `pid` accepts connections on; none when they cannot be read.
#[cfg(target_os = "macos")]
pub fn listening(pid: u32) -> Vec<Listening> {
    sys::listening(pid)
}

/// The coalition `pid` belongs to. launchd gives every job one of its own, and what a job starts
/// stays in it, a process that left its parent and its session included.
#[cfg(target_os = "macos")]
pub fn coalition(pid: u32) -> Option<u64> {
    sys::coalition(pid)
}

/// CPU spent by all that is or was in `coalition`, in microseconds.
#[cfg(target_os = "macos")]
pub fn coalition_cpu_usec(coalition: u64) -> Option<u64> {
    sys::coalition_cpu_usec(coalition)
}

/// Pages `pid` has waited for the disk to read in.
#[cfg(target_os = "macos")]
pub fn page_ins(pid: u32) -> Option<u64> {
    sys::page_ins(pid)
}

#[cfg(target_os = "linux")]
pub(crate) fn stat_fields(pid: u32) -> Option<Vec<String>> {
    let stat = sys::text(&format!("{pid}/stat"))?;
    Some(
        sys::fields(&stat)?
            .into_iter()
            .map(str::to_string)
            .collect(),
    )
}

/// Times this thread has asked the kernel about a process, which on Linux is a read of `/proc`.
#[cfg(target_os = "macos")]
pub fn asked() -> u64 {
    sys::asked()
}

/// Counts one more question in [`asked`].
#[cfg(target_os = "macos")]
pub(crate) fn asking() {
    sys::asking();
}

/// The kernel's short name for the program `pid` runs, cut to its fixed length.
pub fn name(pid: u32) -> Option<String> {
    sys::name(pid)
}

/// CPU `pid` has spent, in hundredths of a second.
pub fn cpu_ticks(pid: u32) -> Option<u64> {
    sys::cpu_ticks(pid)
}

/// How long the threads of `pid` have stood ready to run, waiting for a CPU. Linux says it of each
/// thread, in `/proc`.
#[cfg(target_os = "macos")]
pub fn cpu_wait(pid: u32) -> Option<std::time::Duration> {
    sys::cpu_wait(pid)
}

/// A count that rises as `pid` writes. On Linux, every byte to files, pipes and sockets. macOS
/// counts only bytes to files, so the CPU it spends is added, in microseconds, which even one line
/// to a pipe takes: there a busy process that writes nothing reads as writing, which spares it, and
/// never the reverse.
pub fn written(pid: u32) -> Option<u64> {
    sys::written(pid)
}

/// The paths of the files `pid` holds open; an error when they cannot be read.
pub fn open_files(pid: u32) -> io::Result<Vec<std::path::PathBuf>> {
    sys::open_files(pid)
}

/// The epoch second a process with this [`Info::start`] began.
pub fn started_epoch(start: u64) -> Option<i64> {
    sys::started_epoch(start)
}

/// Whole seconds since a process with this [`Info::start`] began.
pub fn age_secs(start: u64) -> Option<i64> {
    sys::age_secs(start)
}

/// Memory the host could give a new process, in KiB.
pub fn memory_available_kib() -> Option<u64> {
    sys::memory_available_kib()
}

/// This process's resident memory, in KiB.
pub fn resident_kib() -> Option<u64> {
    sys::resident_kib()
}

/// The one-minute load average.
pub fn load_average() -> Option<f64> {
    let mut avg = [0f64; 1];
    // SAFETY: writes one double this frame owns.
    (unsafe { libc::getloadavg(avg.as_mut_ptr(), 1) } == 1).then_some(avg[0])
}

/// An id that is new at every boot of the host.
pub fn boot_id() -> Option<String> {
    sys::boot_id()
}

#[cfg(target_os = "linux")]
mod sys {
    use super::Info;
    use crate::paths::PROC;
    use std::io;
    use std::path::Path;

    pub(super) fn text(rest: &str) -> Option<String> {
        std::fs::read_to_string(Path::new(PROC).join(rest)).ok()
    }

    /// The fields of `stat` after the command name, which may hold spaces and parens: from field
    /// 3, the state.
    pub(super) fn fields(stat: &str) -> Option<Vec<&str>> {
        Some(stat[stat.rfind(')')? + 1..].split_whitespace().collect())
    }

    pub fn info(pid: u32) -> Option<Info> {
        info_of(&text(&format!("{pid}/stat"))?)
    }

    pub(super) fn info_of(stat: &str) -> Option<Info> {
        const PF_EXITING: u64 = 0x4;
        let f = fields(stat)?;
        let ended = matches!(*f.first()?, "Z" | "X");
        Some(Info {
            parent: f.get(1)?.parse().ok()?,
            group: f.get(2)?.parse().ok()?,
            ended,
            exiting: ended || f.get(6)?.parse::<u64>().ok()? & PF_EXITING != 0,
            start: f.get(19)?.parse().ok()?,
        })
    }

    pub fn all() -> Vec<u32> {
        let entries = std::fs::read_dir(PROC).into_iter().flatten().flatten();
        entries
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect()
    }

    pub fn cmdline(pid: u32) -> io::Result<Vec<u8>> {
        std::fs::read(format!("{PROC}/{pid}/cmdline"))
    }

    pub fn environ(pid: u32) -> io::Result<Vec<u8>> {
        std::fs::read(format!("{PROC}/{pid}/environ"))
    }

    pub fn name(pid: u32) -> Option<String> {
        Some(text(&format!("{pid}/comm"))?.trim().to_string())
    }

    pub fn cpu_ticks(pid: u32) -> Option<u64> {
        Some(ticks_of(&text(&format!("{pid}/stat"))?)? * 100 / hz()?)
    }

    pub(super) fn ticks_of(stat: &str) -> Option<u64> {
        let f = fields(stat)?;
        Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
    }

    pub fn exe(pid: u32) -> Option<std::path::PathBuf> {
        std::fs::read_link(format!("{PROC}/{pid}/exe")).ok()
    }

    pub fn cwd(pid: u32) -> Option<std::path::PathBuf> {
        std::fs::read_link(format!("{PROC}/{pid}/cwd")).ok()
    }

    pub fn written(pid: u32) -> Option<u64> {
        text(&format!("{pid}/io"))?
            .lines()
            .find_map(|l| l.strip_prefix("wchar:")?.trim().parse().ok())
    }

    pub fn open_files(pid: u32) -> io::Result<Vec<std::path::PathBuf>> {
        Ok(std::fs::read_dir(format!("{PROC}/{pid}/fd"))?
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .collect())
    }

    fn hz() -> Option<u64> {
        // SAFETY: sysconf reads a constant.
        u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
            .ok()
            .filter(|h| *h > 0)
    }

    pub fn started_epoch(start: u64) -> Option<i64> {
        epoch_of(&text("stat")?, start, hz()?)
    }

    pub(super) fn epoch_of(system: &str, start: u64, hz: u64) -> Option<i64> {
        let boot: i64 = system
            .lines()
            .find_map(|l| l.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        Some(boot + i64::try_from(start / hz).ok()?)
    }

    pub fn age_secs(start: u64) -> Option<i64> {
        age_of(&text("uptime")?, start, hz()?)
    }

    pub(super) fn age_of(uptime: &str, start: u64, hz: u64) -> Option<i64> {
        let up = uptime.split_whitespace().next()?.parse::<f64>().ok()? as i64;
        Some((up - i64::try_from(start.checked_div(hz)?).ok()?).max(0))
    }

    pub fn memory_available_kib() -> Option<u64> {
        text("meminfo")?
            .lines()
            .find_map(|l| l.strip_prefix("MemAvailable:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }

    pub fn resident_kib() -> Option<u64> {
        let pages: u64 = text("self/statm")?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        // SAFETY: sysconf reads a constant.
        let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        Some(pages * page / 1024)
    }

    pub fn boot_id() -> Option<String> {
        let id = text("sys/kernel/random/boot_id")?;
        Some(id.trim().to_string())
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use super::{Info, Listening};
    use std::io;
    use std::os::unix::ffi::OsStringExt;

    /// `struct kinfo_proc` of `<sys/sysctl.h>`, a fixed part of the kernel's interface: its size
    /// and where the fields read here stand in it.
    mod kinfo {
        pub const SIZE: usize = 648;
        pub const START_SEC: usize = 0;
        pub const START_USEC: usize = 8;
        pub const FLAGS: usize = 32;
        pub const STATE: usize = 36;
        pub const PID: usize = 40;
        pub const NAME: std::ops::Range<usize> = 243..260;
        pub const PARENT: usize = 560;
        pub const GROUP: usize = 564;
        pub const EXITING: i32 = 0x2000;
        pub const ZOMBIE: u8 = 5;
    }

    thread_local! {
        static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    pub fn asked() -> u64 {
        ASKED.with(std::cell::Cell::get)
    }

    pub(super) fn asking() {
        ASKED.with(|n| n.set(n.get() + 1));
    }

    fn sysctl(mib: &mut [libc::c_int], out: &mut [u8]) -> io::Result<usize> {
        asking();
        let mut len = out.len();
        // SAFETY: both pointers and lengths are those of slices this call borrows.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as libc::c_uint,
                out.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        match rc {
            0 => Ok(len),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn sysctl_named(name: &std::ffi::CStr, out: &mut [u8]) -> Option<usize> {
        let mut len = out.len();
        // SAFETY: a NUL-terminated name, and the pointer and length of `out`.
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                out.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0).then_some(len)
    }

    fn kinfo(pid: u32) -> Option<[u8; kinfo::SIZE]> {
        let pid = libc::c_int::try_from(pid).ok()?;
        let mut out = [0u8; kinfo::SIZE];
        let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
        let len = sysctl(&mut mib, &mut out).ok()?;
        // A pid nobody has is answered with nothing.
        (len == kinfo::SIZE && int(&out, kinfo::PID) == pid).then_some(out)
    }

    fn int(b: &[u8], at: usize) -> i32 {
        let mut four = [0; 4];
        four.copy_from_slice(&b[at..at + 4]);
        i32::from_ne_bytes(four)
    }

    fn long(b: &[u8], at: usize) -> i64 {
        let mut eight = [0; 8];
        eight.copy_from_slice(&b[at..at + 8]);
        i64::from_ne_bytes(eight)
    }

    pub fn info(pid: u32) -> Option<Info> {
        let k = kinfo(pid)?;
        let secs = u64::try_from(long(&k, kinfo::START_SEC)).ok()?;
        let usecs = u64::try_from(int(&k, kinfo::START_USEC)).ok()?;
        Some(Info {
            parent: u32::try_from(int(&k, kinfo::PARENT)).ok()?,
            group: u32::try_from(int(&k, kinfo::GROUP)).ok()?,
            ended: k[kinfo::STATE] == kinfo::ZOMBIE,
            exiting: k[kinfo::STATE] == kinfo::ZOMBIE
                || int(&k, kinfo::FLAGS) & kinfo::EXITING != 0,
            start: secs * 1_000_000 + usecs,
        })
    }

    pub fn all() -> Vec<u32> {
        asking();
        // SAFETY: a null buffer only asks how many there are.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let mut pids = vec![0 as libc::pid_t; usize::try_from(n).unwrap_or(0) + 256];
        let bytes = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
        // SAFETY: the pointer and byte length are those of `pids`.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        pids.truncate(usize::try_from(n).unwrap_or(0));
        pids.into_iter()
            .filter_map(|p| u32::try_from(p).ok())
            .collect()
    }

    /// The arguments, then the variables, each ended by a NUL.
    fn started_with(pid: u32) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let gone = || io::Error::from(io::ErrorKind::NotFound);
        let pid = libc::c_int::try_from(pid).map_err(|_| gone())?;
        let mut most = [0u8; 4];
        sysctl(&mut [libc::CTL_KERN, libc::KERN_ARGMAX], &mut most)?;
        let mut raw = vec![0u8; usize::try_from(i32::from_ne_bytes(most)).unwrap_or(1 << 20)];
        let len = sysctl(&mut [libc::CTL_KERN, libc::KERN_PROCARGS2, pid], &mut raw)?;
        raw.truncate(len);
        split_args(&raw).ok_or_else(gone)
    }

    /// The count of arguments, the program's path, NULs up to a boundary, then the arguments and
    /// the variables.
    pub(super) fn split_args(raw: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        let count = usize::try_from(i32::from_ne_bytes(raw.get(..4)?.try_into().ok()?)).ok()?;
        let after = &raw[4..];
        let path = after.iter().position(|b| *b == 0)?;
        let pad = after[path..].iter().position(|b| *b != 0)?;
        let strings = &after[path + pad..];
        let mut at = 0;
        for _ in 0..count {
            at += strings.get(at..)?.iter().position(|b| *b == 0)? + 1;
        }
        let (args, rest) = strings.split_at(at);
        let mut vars = Vec::new();
        for var in rest.split(|b| *b == 0).take_while(|v| !v.is_empty()) {
            vars.extend_from_slice(var);
            vars.push(0);
        }
        Some((args.to_vec(), vars))
    }

    pub fn cmdline(pid: u32) -> io::Result<Vec<u8>> {
        started_with(pid).map(|(args, _)| args)
    }

    pub fn environ(pid: u32) -> io::Result<Vec<u8>> {
        started_with(pid).map(|(_, vars)| vars)
    }

    pub fn name(pid: u32) -> Option<String> {
        let k = kinfo(pid)?;
        let name = k[kinfo::NAME].split(|b| *b == 0).next()?;
        Some(String::from_utf8_lossy(name).into_owned())
    }

    pub fn page_ins(pid: u32) -> Option<u64> {
        usage(pid).map(|u| u.ri_pageins)
    }

    fn usage(pid: u32) -> Option<libc::rusage_info_v4> {
        asking();
        // SAFETY: plain data, valid zeroed.
        let mut u: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: the flavor names the struct the pointer is to.
        let rc = unsafe {
            libc::proc_pid_rusage(
                libc::c_int::try_from(pid).ok()?,
                libc::RUSAGE_INFO_V4,
                (&mut u as *mut libc::rusage_info_v4).cast(),
            )
        };
        (rc == 0).then_some(u)
    }

    /// Nanoseconds in `spent` of the kernel's own clock units.
    fn nanos(spent: u128) -> Option<u128> {
        #[repr(C)]
        struct Timebase {
            numer: u32,
            denom: u32,
        }
        extern "C" {
            fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
        }
        let mut base = Timebase { numer: 0, denom: 0 };
        // SAFETY: writes the two integers this frame owns.
        if unsafe { mach_timebase_info(&mut base) } != 0 || base.denom == 0 {
            return None;
        }
        Some(spent * u128::from(base.numer) / u128::from(base.denom))
    }

    pub fn cpu_ticks(pid: u32) -> Option<u64> {
        let u = usage(pid)?;
        let nanos = nanos(u128::from(u.ri_user_time) + u128::from(u.ri_system_time))?;
        u64::try_from(nanos / 10_000_000).ok()
    }

    /// The kernel's runnable time takes in the time spent running.
    pub fn cpu_wait(pid: u32) -> Option<std::time::Duration> {
        let u = usage(pid)?;
        let waited = u
            .ri_runnable_time
            .saturating_sub(u.ri_user_time + u.ri_system_time);
        let waited = u64::try_from(nanos(u128::from(waited))?).ok()?;
        Some(std::time::Duration::from_nanos(waited))
    }

    pub fn written(pid: u32) -> Option<u64> {
        let u = usage(pid)?;
        let spent = nanos(u128::from(u.ri_user_time) + u128::from(u.ri_system_time))?;
        Some(u.ri_logical_writes + (spent / 1000) as u64)
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Fd {
        fd: i32,
        kind: u32,
    }

    /// `<sys/proc_info.h>`: what is asked of a descriptor, the size of the answer, and where the
    /// fields read here stand in it.
    mod fdinfo {
        pub const LIST: libc::c_int = 1;
        pub const FILE: u32 = 1;
        pub const FILE_PATH: libc::c_int = 2;
        pub const FILE_SIZE: usize = 1200;
        pub const FILE_PATH_AT: usize = 176;
        pub const SOCKET: u32 = 2;
        pub const SOCKET_INFO: libc::c_int = 3;
        pub const SOCKET_SIZE: usize = 792;
        pub const OPTIONS: usize = 188;
        pub const ACCEPTS: i32 = 0x2;
        pub const FAMILY: usize = 256;
        pub const TCP: i32 = 2;
        pub const UNIX: i32 = 3;
        pub const PORT: usize = 268;
        pub const TCP_STATE: usize = 344;
        pub const TCP_LISTEN: i32 = 1;
        pub const UNIX_PATH_AT: usize = 282;
        pub const DIRS: libc::c_int = 9;
        pub const DIRS_SIZE: usize = 2352;
        pub const CWD_AT: usize = 152;
    }

    extern "C" {
        fn proc_pidfdinfo(
            pid: libc::c_int,
            fd: libc::c_int,
            flavor: libc::c_int,
            out: *mut libc::c_void,
            size: libc::c_int,
        ) -> libc::c_int;
    }

    fn fds(pid: libc::c_int) -> io::Result<Vec<Fd>> {
        asking();
        const WIDTH: usize = std::mem::size_of::<Fd>();
        let mut fds = vec![Fd::default(); 256];
        loop {
            let room = (fds.len() * WIDTH) as libc::c_int;
            // SAFETY: the pointer and byte length are those of `fds`.
            let got =
                unsafe { libc::proc_pidinfo(pid, fdinfo::LIST, 0, fds.as_mut_ptr().cast(), room) };
            if got <= 0 {
                return Err(io::Error::last_os_error());
            }
            if got < room {
                fds.truncate(got as usize / WIDTH);
                return Ok(fds);
            }
            // A full buffer may have left some out.
            fds.resize(fds.len() * 4, Fd::default());
        }
    }

    fn ask<const N: usize>(pid: libc::c_int, fd: i32, flavor: libc::c_int) -> Option<[u8; N]> {
        asking();
        let mut out = [0u8; N];
        // SAFETY: the pointer and length are those of `out`.
        let got =
            unsafe { proc_pidfdinfo(pid, fd, flavor, out.as_mut_ptr().cast(), N as libc::c_int) };
        (got == N as libc::c_int).then_some(out)
    }

    fn path_at(b: &[u8], at: usize) -> std::path::PathBuf {
        let path = b[at..].split(|c| *c == 0).next().unwrap_or_default();
        std::ffi::OsString::from_vec(path.to_vec()).into()
    }

    pub fn open_files(pid: u32) -> io::Result<Vec<std::path::PathBuf>> {
        let pid = libc::c_int::try_from(pid).map_err(io::Error::other)?;
        let files = fds(pid)?.into_iter().filter(|f| f.kind == fdinfo::FILE);
        Ok(files
            .filter_map(|f| ask::<{ fdinfo::FILE_SIZE }>(pid, f.fd, fdinfo::FILE_PATH))
            .map(|i| path_at(&i, fdinfo::FILE_PATH_AT))
            .collect())
    }

    pub fn listening(pid: u32) -> Vec<Listening> {
        let Ok(pid) = libc::c_int::try_from(pid) else {
            return Vec::new();
        };
        let sockets = fds(pid).unwrap_or_default().into_iter();
        sockets
            .filter(|f| f.kind == fdinfo::SOCKET)
            .filter_map(|f| ask::<{ fdinfo::SOCKET_SIZE }>(pid, f.fd, fdinfo::SOCKET_INFO))
            .filter_map(|s| match int(&s, fdinfo::FAMILY) {
                fdinfo::TCP if int(&s, fdinfo::TCP_STATE) == fdinfo::TCP_LISTEN => {
                    let port = [s[fdinfo::PORT], s[fdinfo::PORT + 1]];
                    Some(Listening::Tcp(u16::from_be_bytes(port)))
                }
                fdinfo::UNIX if short(&s, fdinfo::OPTIONS) & fdinfo::ACCEPTS != 0 => {
                    Some(Listening::Unix(path_at(&s, fdinfo::UNIX_PATH_AT)))
                }
                _ => None,
            })
            .collect()
    }

    fn short(b: &[u8], at: usize) -> i32 {
        i32::from(i16::from_ne_bytes([b[at], b[at + 1]]))
    }

    pub fn exe(pid: u32) -> Option<std::path::PathBuf> {
        asking();
        let mut out = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the pointer and length are those of `out`.
        let got = unsafe {
            libc::proc_pidpath(
                libc::c_int::try_from(pid).ok()?,
                out.as_mut_ptr().cast(),
                out.len() as u32,
            )
        };
        (got > 0).then(|| path_at(&out, 0))
    }

    pub fn cwd(pid: u32) -> Option<std::path::PathBuf> {
        asking();
        let mut out = [0u8; fdinfo::DIRS_SIZE];
        let size = fdinfo::DIRS_SIZE as libc::c_int;
        let pid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: the pointer and length are those of `out`.
        let got =
            unsafe { libc::proc_pidinfo(pid, fdinfo::DIRS, 0, out.as_mut_ptr().cast(), size) };
        (got == size).then(|| path_at(&out, fdinfo::CWD_AT))
    }

    pub fn coalition(pid: u32) -> Option<u64> {
        asking();
        const FLAVOR: libc::c_int = 20;
        let mut out = [0u64; 5];
        let size = std::mem::size_of_val(&out) as libc::c_int;
        let pid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: the pointer and length are those of `out`.
        let got = unsafe { libc::proc_pidinfo(pid, FLAVOR, 0, out.as_mut_ptr().cast(), size) };
        (got == size && out[0] != 0).then_some(out[0])
    }

    extern "C" {
        fn coalition_info_resource_usage(id: u64, out: *mut u64, size: usize) -> libc::c_int;
    }

    pub fn coalition_cpu_usec(coalition: u64) -> Option<u64> {
        /// Of the kernel's `coalition_resource_usage`: started, exited, time not empty, CPU.
        const CPU: usize = 3;
        let mut out = [0u64; CPU + 1];
        let size = std::mem::size_of_val(&out);
        // SAFETY: the pointer and length are those of `out`; the kernel fills no more.
        let rc = unsafe { coalition_info_resource_usage(coalition, out.as_mut_ptr(), size) };
        (rc == 0)
            .then(|| nanos(out[CPU].into()))?
            .map(|n| (n / 1000) as u64)
    }

    pub fn started_epoch(start: u64) -> Option<i64> {
        i64::try_from(start / 1_000_000).ok()
    }

    pub fn age_secs(start: u64) -> Option<i64> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some((i64::try_from(now.as_secs()).ok()? - started_epoch(start)?).max(0))
    }

    pub fn memory_available_kib() -> Option<u64> {
        let (mut total, mut level) = ([0u8; 8], [0u8; 4]);
        sysctl_named(c"hw.memsize", &mut total)?;
        // The share of memory, in percent, the kernel counts as not under pressure.
        sysctl_named(c"kern.memorystatus_level", &mut level)?;
        let free = u64::from(u32::from_ne_bytes(level)).min(100);
        Some(u64::from_ne_bytes(total) / 1024 / 100 * free)
    }

    pub fn resident_kib() -> Option<u64> {
        Some(usage(std::process::id())?.ri_resident_size / 1024)
    }

    pub fn boot_id() -> Option<String> {
        let mut out = [0u8; 64];
        let len = sysctl_named(c"kern.bootsessionuuid", &mut out)?;
        let id = out[..len].split(|b| *b == 0).next()?;
        Some(String::from_utf8_lossy(id).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    struct Held(std::process::Child);

    impl Drop for Held {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn cat() -> Held {
        let mut c = Command::new("cat");
        c.args(["-", "a b"]).env_clear().env("HELD", "yes");
        c.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Held(c.spawn().unwrap())
    }

    #[test_id(t9mss7b)]
    #[test]
    fn a_child_is_seen_whole_and_a_pid_nobody_has_is_not() {
        let began = std::time::Instant::now();
        let child = cat();
        let pid = child.0.id();
        let seen = info(pid).unwrap();
        assert_eq!((seen.parent, seen.exiting), (std::process::id(), false));
        // SAFETY: getpgrp has no preconditions.
        assert_eq!(seen.group as i32, unsafe { libc::getpgrp() });
        assert_eq!(exe(pid).unwrap().file_name().unwrap(), "cat");
        assert_eq!(
            cwd(pid),
            std::env::current_dir().unwrap().canonicalize().ok()
        );
        assert!(cmdlines().contains(&(pid, b"cat\0-\0a b\0".to_vec())));
        assert_eq!(info(pid).unwrap().start, seen.start);
        assert_eq!(cmdline(pid).unwrap(), b"cat\0-\0a b\0");
        assert_eq!(name(pid).as_deref(), Some("cat"));
        assert!(all().contains(&pid) && exists_named(&pid.to_string()));
        assert!(age_secs(seen.start).unwrap() <= began.elapsed().as_secs() as i64 + 1);
        let gone = u32::try_from(i32::MAX).unwrap() - 1;
        assert!(info(gone).is_none() && !exists(gone) && cmdline(gone).is_err());
        assert!(!exists_named("") && !exists_named("12x") && !exists_named("-1"));
    }

    #[test_id(toxi0z2)]
    #[test]
    fn a_process_of_another_user_exists_and_names_its_parent() {
        let first = info(1).unwrap();
        assert!(!first.ended && first.parent == 0);
        assert!(started_epoch(first.start).unwrap() > 0);
    }

    #[test_id(ty8zh1r)]
    #[test]
    fn an_ended_child_exists_until_it_is_reaped_and_reads_as_ended() {
        let mut child = Command::new("true").spawn().unwrap();
        let fd = crate::exit_fd::exit_fd(child.id()).unwrap();
        let mut p = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&fd),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd for the length of the call.
        assert_eq!(unsafe { libc::poll(&mut p, 1, 10_000) }, 1);
        let seen = info(child.id()).unwrap();
        assert!(seen.ended && seen.exiting);
        child.wait().unwrap();
        assert!(!exists(child.id()));
    }

    #[test_id(tz4gj63)]
    #[test]
    fn a_file_held_open_is_named() {
        let dir = testkit::TempDir::new("process-open");
        let path = dir.join("held");
        let held = std::fs::File::create(&path).unwrap();
        let real = std::fs::canonicalize(&path).unwrap();
        assert!(open_files(std::process::id()).unwrap().contains(&real));
        drop(held);
        assert!(!open_files(std::process::id()).unwrap().contains(&real));
        std::fs::remove_file(path).unwrap();
    }

    #[test_id(t8u1b3l)]
    #[test]
    fn cpu_and_writes_rise_with_work() {
        let me = std::process::id();
        let (cpu, wrote) = (cpu_ticks(me).unwrap(), written(me).unwrap());
        let dir = testkit::TempDir::new("process-write");
        let path = dir.join("write");
        let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
        while std::time::Instant::now() < until {
            std::fs::write(&path, [1u8; 65536]).unwrap();
        }
        std::fs::remove_file(path).unwrap();
        assert!(cpu_ticks(me).unwrap() > cpu && written(me).unwrap() > wrote);
    }

    #[test_id(tdkccw1)]
    #[test]
    fn the_host_answers_for_itself() {
        assert!(memory_available_kib().unwrap() > 1024);
        assert!(resident_kib().unwrap() > 256);
        assert!(load_average().unwrap() >= 0.0);
        assert_eq!(boot_id().unwrap().len(), 36);
    }

    #[test_id(tz5admp)]
    #[test]
    fn a_killed_group_keeps_no_member_that_was_being_forked_meanwhile() {
        use std::os::unix::process::CommandExt;
        for _ in 0..20 {
            let mut child = std::process::Command::new("sh")
                .args(["-c", "for i in 1 2 3 4 5 6 7 8 9; do for j in 1 2 3 4 5 6 7 8 9; do sleep 5 & done; done; wait"])
                .process_group(0)
                .spawn()
                .unwrap();
            let group = child.id() as libc::pid_t;
            std::thread::sleep(std::time::Duration::from_millis(5));
            kill_group(group).unwrap();
            child.wait().unwrap();
            let left = || {
                all()
                    .into_iter()
                    .filter_map(info)
                    .any(|i| i.group == group as u32 && !i.ended && !i.exiting)
            };
            // A member takes a moment to act on its signal; one that missed it sleeps for 5 s.
            let end = std::time::Instant::now() + std::time::Duration::from_secs(2); // clock-safe: a survivor outlasts it
            while left() {
                assert!(
                    std::time::Instant::now() < end, // clock-safe: the same cap
                    "a member of the killed group {group} runs on"
                );
                std::thread::yield_now();
            }
        }
        assert!(kill_group(1).is_err() && kill_group(0).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test_id(tdtrv9q)]
    #[test]
    fn threads_that_share_too_few_cpus_have_waited_and_a_sleeping_process_has_not() {
        let cpus = std::thread::available_parallelism().unwrap().get();
        let own = std::process::id();
        let before = cpu_wait(own).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_millis(200);
        std::thread::scope(|s| {
            for _ in 0..cpus * 3 {
                s.spawn(|| while std::time::Instant::now() < end {});
            }
        });
        let waited = cpu_wait(own).unwrap() - before;
        assert!(waited > std::time::Duration::from_millis(200), "{waited:?}");
        let mut idle = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let waited = cpu_wait(idle.id()).unwrap();
        idle.kill().unwrap();
        idle.wait().unwrap();
        assert!(waited < std::time::Duration::from_millis(100), "{waited:?}");
    }

    #[cfg(target_os = "macos")]
    #[test_id(tsg7s7a)]
    #[test]
    fn the_sockets_a_process_accepts_on_are_named_and_a_connected_one_is_not() {
        let me = std::process::id();
        let dir = testkit::TempDir::new("process-listen");
        let path = dir.join("listen");
        let unix = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let seen = listening(me);
        let has = |l: Listening| seen.contains(&l);
        assert!(has(Listening::Unix(path.clone())) && has(Listening::Tcp(port)));
        assert!(!has(Listening::Tcp(client.local_addr().unwrap().port())));
        drop(unix);
        assert!(!listening(me).contains(&Listening::Unix(path.clone())));
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test_id(terd30x)]
    #[test]
    fn stat_is_read_past_a_name_with_spaces_and_parens() {
        let stat = "123 (a (weird) name) S 1 77 123 0 -1 4 100 0 0 0 250 50 0 0 20 0 12 0 99 1 2";
        let seen = Info {
            parent: 1,
            group: 77,
            ended: false,
            exiting: true,
            start: 99,
        };
        assert_eq!(sys::info_of(stat), Some(seen));
        for state in ["Z", "X"] {
            let ended = stat.replace(") S", &format!(") {state}"));
            assert!(sys::info_of(&ended).unwrap().ended);
        }
        assert_eq!(sys::ticks_of(stat), Some(300));
        assert_eq!(sys::info_of("garbage"), None);
        let system = "cpu 1 2\nbtime 1800000000\n";
        assert_eq!(sys::epoch_of(system, 50_000, 100), Some(1_800_000_500));
        assert_eq!(sys::epoch_of("cpu 1 2\n", 50_000, 100), None);
    }

    #[cfg(target_os = "linux")]
    #[test_id(t09i5ag)]
    #[test]
    fn an_age_is_uptime_less_the_start_and_unreadable_uptime_is_no_age() {
        assert_eq!(sys::age_of("5000.75 9000.00\n", 200_000, 100), Some(3000));
        assert_eq!(sys::age_of("10.00 1.00", 200_000, 100), Some(0));
        assert_eq!(sys::age_of("", 200_000, 100), None);
        assert_eq!(sys::age_of("5000.75", 200_000, 0), None);
    }

    #[cfg(target_os = "macos")]
    #[test_id(t1iynv8)]
    #[test]
    fn the_arguments_end_where_the_variables_begin() {
        let mut raw = 2i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"bin/x\0\0\0\0x\0one two\0A=1\0B=2\0\0apple=hidden\0");
        let (args, vars) = sys::split_args(&raw).unwrap();
        assert_eq!(
            (&args[..], &vars[..]),
            (&b"x\0one two\0"[..], &b"A=1\0B=2\0"[..])
        );
    }

    #[cfg(target_os = "macos")]
    #[test_id(tai72b6)]
    #[test]
    fn a_coalition_is_charged_the_cpu_of_what_is_in_it_and_of_what_has_left() {
        let own = coalition(std::process::id()).unwrap();
        let (before, began) = (coalition_cpu_usec(own).unwrap(), std::time::Instant::now());
        let burn = "ulimit -t 1; while :; do :; done";
        assert!(!Command::new("sh")
            .args(["-c", burn])
            .status()
            .unwrap()
            .success());
        let spent = coalition_cpu_usec(own).unwrap() - before;
        let cores = std::thread::available_parallelism().unwrap().get() as u128;
        assert!(spent >= 900_000, "{spent}");
        assert!(
            u128::from(spent) <= began.elapsed().as_micros() * cores,
            "{spent}"
        );
        assert_eq!(coalition_cpu_usec(u64::MAX), None);
    }

    #[test_id(t9zmw3z)]
    #[test]
    fn one_line_to_a_pipe_counts_as_written_and_waiting_does_not() {
        use std::io::{BufRead, Write};
        let mut child = std::process::Command::new("sh")
            .args(["-c", "while read _; do echo said; done"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut ask = child.stdin.take().unwrap();
        let mut said = std::io::BufReader::new(child.stdout.take().unwrap());
        // Its count once it waits for the next line: two equal looks in a row.
        let mut settled = |line: &mut String| {
            ask.write_all(b"\n").unwrap();
            said.read_line(line).unwrap();
            let mut last = written(child.id()).unwrap();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(20)); // clock-safe: a waiting process stays as it is however long this takes
                match written(child.id()).unwrap() {
                    now if now == last => return now,
                    now => last = now,
                }
            }
        };
        let mut line = String::new();
        let first = settled(&mut line);
        let second = settled(&mut line);
        assert_eq!(line, "said\nsaid\n");
        assert!(second > first, "{first} then {second}");
        drop(ask);
        child.wait().unwrap();
    }
}

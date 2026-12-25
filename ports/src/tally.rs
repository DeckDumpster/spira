//! The programs this process starts, counted by whichever spawn path starts them: the counting
//! itself is the provider SDK's, so one total serves `SysProc`, `spira_config::bounded` and a
//! provider built on the SDK.

use std::io::Read;
use std::path::Path;

pub use spira_provider_sdk::tally::*;

/// User plus system CPU this thread has spent, in microseconds; `None` where it cannot be read.
#[cfg(not(target_os = "linux"))]
pub fn thread_cpu_us() -> Option<u64> {
    // SAFETY: writes one timespec this frame owns.
    let mut spent: libc::timespec = unsafe { std::mem::zeroed() };
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut spent) } != 0 {
        return None;
    }
    Some(spent.tv_sec as u64 * 1_000_000 + spent.tv_nsec as u64 / 1000)
}

/// User plus system CPU this thread has spent, in microseconds; `None` where it cannot be read.
#[cfg(target_os = "linux")]
pub fn thread_cpu_us() -> Option<u64> {
    // SAFETY: `rusage` is plain data, valid zeroed, and `getrusage` writes only into it.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) } != 0 {
        return None;
    }
    let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    Some(us(usage.ru_utime) + us(usage.ru_stime))
}

/// Read calls this thread has made; `None` where they cannot be read.
pub fn thread_read_calls() -> Option<u64> {
    // One read takes the whole file, so a sample adds exactly one call to the next.
    let mut buf = [0u8; 512];
    let io = Path::new(system_paths::PROC).join("thread-self/io");
    let n = std::fs::File::open(io).ok()?.read(&mut buf).ok()?;
    std::str::from_utf8(&buf[..n])
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("syscr: "))?
        .parse()
        .ok()
}

/// Read calls this thread has made since `before`, a [`thread_read_calls`] sample, whose own read is left out.
pub fn read_calls_since(before: u64) -> Option<u64> {
    Some(thread_read_calls()?.saturating_sub(before + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test_id(tfhbfyn)]
    #[test]
    fn the_threads_read_calls_rise_with_each_read_and_a_sample_does_not_count_itself() {
        const READS: u64 = 50;
        let d = testkit::TempDir::new("read-calls");
        let file = d.path().join("small");
        std::fs::write(&file, "x").unwrap();
        let idle = thread_read_calls().unwrap();
        assert_eq!(read_calls_since(idle), Some(0));
        let before = thread_read_calls().unwrap();
        for _ in 0..READS {
            std::fs::read(&file).unwrap();
        }
        assert!(thread_read_calls().unwrap() - before >= READS);
        let before = thread_read_calls().unwrap();
        for _ in 0..READS {
            std::fs::read(&file).unwrap();
        }
        assert!(read_calls_since(before).unwrap() >= READS);
    }
}

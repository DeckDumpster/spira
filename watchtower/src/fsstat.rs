//! A filesystem's size, free space and use, from `statvfs(3)` — what `df --output=avail,pcent,size
//! -BM` printed, without the `df` process — and whether it is a tmpfs.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// Space available to an unprivileged writer, MiB rounded up (df -BM).
    pub avail_mib: i64,
    pub size_mib: i64,
    /// df's Use%: used ÷ (used + available), rounded up.
    pub used_pct: i64,
    /// The space used is memory (and swap), not disk.
    pub tmpfs: bool,
}

const MIB: u128 = 1 << 20;

/// df's arithmetic on raw block counts of `frsize` bytes; counts alone name no filesystem type.
pub fn from_counts(blocks: u64, bfree: u64, bavail: u64, frsize: u64) -> Usage {
    let mib = |n: u64| (n as u128 * frsize as u128).div_ceil(MIB) as i64;
    let used = blocks.saturating_sub(bfree) as u128;
    let denom = used + bavail as u128;
    let used_pct = if denom == 0 {
        0
    } else {
        (used * 100).div_ceil(denom) as i64
    };
    Usage {
        avail_mib: mib(bavail),
        size_mib: mib(blocks),
        used_pct,
        tmpfs: false,
    }
}

/// `None` when the path cannot be read.
pub fn usage(path: &str) -> Option<Usage> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let counts = from_counts(
        st.f_blocks as u64,
        st.f_bfree as u64,
        st.f_bavail as u64,
        st.f_frsize as u64,
    );
    Some(Usage {
        tmpfs: spira_config::build::on_tmpfs(std::path::Path::new(path)),
        ..counts
    })
}

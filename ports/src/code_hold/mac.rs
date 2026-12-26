//! The process's code as the dynamic linker mapped it, and what of its memory is locked.

use super::{Kind, Region};
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr, OsStr};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// `struct proc_regioninfo` of `<sys/proc_info.h>`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RegionInfo {
    protection: [u32; 4],
    offset: u64,
    behavior: u32,
    user_wired_count: u32,
    counts: [u32; 12],
    address: u64,
    size: u64,
}

const REGION_INFO: c_int = 7;

extern "C" {
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_name(index: u32) -> *const c_char;
    fn _dyld_get_image_header(index: u32) -> *const c_void;
    fn _dyld_shared_cache_contains_path(path: *const c_char) -> bool;
    fn getsegmentdata(image: *const c_void, segment: *const c_char, size: *mut c_ulong) -> *mut u8;
}

/// The `__TEXT` of the program and of each library that came with it, which holds the read-only
/// data too, each mapped a second time from its file: the kernel lets nobody lock the mapping
/// that runs, and both are the same pages of memory. The system's own libraries are one mapping
/// every process shares, and not ours.
pub fn regions(errors: &mut Vec<String>) -> Vec<Region> {
    let mut out = Vec::new();
    // SAFETY: the linker's own list; an index past its end is answered with null, and an image
    // of this program is never unloaded.
    for i in 0..unsafe { _dyld_image_count() } {
        // SAFETY: as above.
        let (name, image) = unsafe { (_dyld_get_image_name(i), _dyld_get_image_header(i)) };
        // SAFETY: a C string of the linker's.
        if name.is_null() || image.is_null() || unsafe { _dyld_shared_cache_contains_path(name) } {
            continue;
        }
        let mut size: c_ulong = 0;
        // SAFETY: an image's header, a C string and a valid out-pointer.
        let text = unsafe { getsegmentdata(image, c"__TEXT".as_ptr(), &mut size) };
        if text.is_null() {
            continue;
        }
        // SAFETY: a C string of the linker's.
        let path = unsafe { CStr::from_ptr(name) };
        // SAFETY: the segment is mapped readable for as long as the process runs.
        let running = unsafe { std::slice::from_raw_parts(text, size as usize) };
        match mapped_again(Path::new(OsStr::from_bytes(path.to_bytes())), running) {
            Ok(start) => out.push(Region {
                start,
                len: running.len(),
                kind: if i == 0 {
                    Kind::ProgramText
                } else {
                    Kind::LibraryText
                },
            }),
            Err(e) => errors.push(format!("map {} again: {e}", path.to_string_lossy())),
        }
    }
    out
}

/// Where the file at `path`, whose first bytes are the segment `running`, is now mapped too.
fn mapped_again(path: &Path, running: &[u8]) -> io::Result<usize> {
    let file = std::fs::File::open(path)?;
    let mut head = vec![0; running.len().min(4096)];
    file.read_exact_at(&mut head, 0)?;
    // The name may be another build's by now, and a file of several architectures starts otherwise.
    if head != running[..head.len()] {
        return Err(io::Error::other("the file is not what runs"));
    }
    // SAFETY: a new private read-only mapping of an open file, never unmapped.
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            running.len(),
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    if at == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(at as usize)
}

/// Bytes locked of the `len` at `start`.
pub fn locked(start: usize, len: usize) -> Result<u64, String> {
    let (start, end) = (start as u64, start.saturating_add(len) as u64);
    let (mut at, mut locked, mut seen) = (start, 0, false);
    let pid = std::process::id() as c_int;
    let size = std::mem::size_of::<RegionInfo>() as c_int;
    loop {
        let mut r = RegionInfo::default();
        let out = (&mut r as *mut RegionInfo).cast::<c_void>();
        // SAFETY: the pointer and length are those of `r`.
        if unsafe { libc::proc_pidinfo(pid, REGION_INFO, at, out, size) } != size {
            let why = io::Error::last_os_error();
            // The address past the last region is refused.
            return if seen {
                Ok(locked)
            } else {
                Err(format!("list the process's memory: {why}"))
            };
        }
        seen = true;
        let after = r.address + r.size;
        if r.address >= end {
            return Ok(locked);
        }
        if r.user_wired_count > 0 {
            locked += after.min(end) - r.address.max(start);
        }
        at = after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t972rcp)]
    #[test]
    fn holding_the_second_mapping_keeps_every_page_of_the_running_one_in_memory() {
        let mut size: c_ulong = 0;
        // SAFETY: the program's own header, a C string and a valid out-pointer.
        let text =
            unsafe { getsegmentdata(_dyld_get_image_header(0), c"__TEXT".as_ptr(), &mut size) };
        let record = crate::code_hold::hold_process();
        assert!(record.errors.is_empty(), "{record:?}");
        assert_eq!(record.held_bytes, record.bytes);
        assert!(record.bytes >= size, "{record:?}");
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let mut resident = vec![0 as c_char; size as usize / page];
        // SAFETY: the segment's own range, and a byte for each of its pages.
        let rc = unsafe { libc::mincore(text.cast(), size as usize, resident.as_mut_ptr()) };
        assert_eq!(rc, 0);
        assert!(resident.iter().all(|r| *r as c_int & 1 == 1));
    }
}

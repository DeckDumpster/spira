//! POSIX ACLs as the kernel's extended attributes, for tests of who may read a file.

use std::ffi::CStr;
#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub const ACCESS: &CStr = c"system.posix_acl_access";
pub const DEFAULT: &CStr = c"system.posix_acl_default";

/// `u::rw-, u:<self>:r--, g::---, m::r--, o::---`, which shows as mode 0640. The named user
/// is the caller: a sandbox's user namespace maps no other.
pub fn named_user() -> Vec<u8> {
    let none = u32::MAX;
    // SAFETY: getuid cannot fail.
    let own = unsafe { libc::getuid() };
    let mut v = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (0x01u16, 6u16, none),
        (0x02, 4, own),
        (0x04, 0, none),
        (0x10, 4, none),
        (0x20, 0, none),
    ] {
        v.extend(tag.to_le_bytes());
        v.extend(perm.to_le_bytes());
        v.extend(id.to_le_bytes());
    }
    v
}

#[cfg(target_os = "linux")]
fn c_path(p: &Path) -> CString {
    CString::new(p.as_os_str().as_bytes()).unwrap()
}

/// False, having said that nothing was checked, when the filesystem refuses the ACL.
#[cfg(not(target_os = "linux"))]
pub fn set(path: &Path, _: &CStr, _: &[u8]) -> bool {
    eprintln!("NOT CHECKED: {}: POSIX ACLs are Linux only", path.display());
    false
}

/// False, having said that nothing was checked, when the filesystem refuses the ACL.
#[cfg(target_os = "linux")]
pub fn set(path: &Path, which: &CStr, acl: &[u8]) -> bool {
    // SAFETY: NUL-terminated strings and a value of the stated length.
    let rc = unsafe {
        libc::setxattr(
            c_path(path).as_ptr(),
            which.as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    if rc != 0 {
        eprintln!(
            "NOT CHECKED: {} refuses a POSIX ACL: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }
    rc == 0
}

/// The access ACL on `path`, if it has one.
#[cfg(not(target_os = "linux"))]
pub fn access(_: &Path) -> Option<Vec<u8>> {
    None
}

/// The access ACL on `path`, if it has one.
#[cfg(target_os = "linux")]
pub fn access(path: &Path) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 1024];
    // SAFETY: NUL-terminated strings and a buffer of the stated length.
    let n = unsafe {
        libc::getxattr(
            c_path(path).as_ptr(),
            ACCESS.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    buf.truncate(usize::try_from(n).ok()?);
    Some(buf)
}

//! Who may read a file: its permission bits and its POSIX access ACL.

#[cfg(target_os = "linux")]
use std::ffi::{CStr, CString};
use std::fs::{File, Metadata, Permissions};
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

#[cfg(target_os = "linux")]
const ACL: &CStr = c"system.posix_acl_access";
#[cfg(target_os = "linux")]
const XATTR_SIZE_MAX: usize = 65536;

/// Gives `to` the permission bits in `meta` and the access ACL of `from`, which `meta`
/// describes. A `from` without an ACL leaves `to` without one, whatever its directory's
/// default ACL gave it.
pub(crate) fn copy(from: &Path, meta: &Metadata, to: &File) -> io::Result<()> {
    let failed = |what: &str, e: io::Error| {
        io::Error::new(
            e.kind(),
            format!(
                "cannot copy the {what} of {} to its replacement: {e}",
                from.display()
            ),
        )
    };
    read_acl(from)
        .and_then(|acl| set_acl(to, acl.as_deref()))
        .map_err(|e| failed("POSIX access ACL", e))?;
    to.set_permissions(Permissions::from_mode(meta.mode() & 0o7777))
        .map_err(|e| failed("permission bits", e))
}

/// `Ok` for the errors that mean there is no ACL: none set, or none on this filesystem.
#[cfg(target_os = "linux")]
fn none_there(e: io::Error) -> io::Result<()> {
    match e.raw_os_error() {
        Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(()),
        _ => Err(e),
    }
}

/// A POSIX ACL is Linux's: elsewhere no file has one.
#[cfg(not(target_os = "linux"))]
fn read_acl(_: &Path) -> io::Result<Option<Vec<u8>>> {
    Ok(None)
}

#[cfg(not(target_os = "linux"))]
fn set_acl(_: &File, acl: Option<&[u8]>) -> io::Result<()> {
    match acl {
        Some(_) => Err(io::ErrorKind::Unsupported.into()),
        None => Ok(()),
    }
}

#[cfg(target_os = "linux")]
fn read_acl(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut value = vec![0u8; XATTR_SIZE_MAX];
    // SAFETY: NUL-terminated strings and a buffer of the stated length.
    let n = unsafe {
        libc::getxattr(
            path.as_ptr(),
            ACL.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    let Ok(n) = usize::try_from(n) else {
        return none_there(io::Error::last_os_error()).map(|()| None);
    };
    value.truncate(n);
    Ok(Some(value))
}

#[cfg(target_os = "linux")]
fn set_acl(file: &File, acl: Option<&[u8]>) -> io::Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: an open descriptor, a NUL-terminated name and a value of the stated length.
    let rc = unsafe {
        match acl {
            Some(v) => libc::fsetxattr(fd, ACL.as_ptr(), v.as_ptr().cast(), v.len(), 0),
            None => libc::fremovexattr(fd, ACL.as_ptr()),
        }
    };
    if rc == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    match acl {
        Some(_) => Err(e),
        None => none_there(e),
    }
}

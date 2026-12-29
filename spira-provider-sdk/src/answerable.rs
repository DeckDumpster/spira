//! Which processes a program answers for on a Mac. The kernel notes a responsible process for
//! each one, and what it starts inherits the note: leaving the session or losing its parent does
//! not change it. Linux has the child subreaper for this.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;

extern "C" {
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
    fn responsibility_spawnattrs_setdisclaim(
        attrs: *mut libc::posix_spawnattr_t,
        disclaim: libc::c_int,
    ) -> libc::c_int;
}

/// The process that answers for `pid`; itself when it answers for itself.
pub fn answers_for(pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: takes and returns integers.
    u32::try_from(unsafe { responsibility_get_pid_responsible_for_pid(pid) }).ok()
}

/// Makes this process answer for itself and for all it starts from here on, by running its own
/// program again in its place with the same arguments and environment. Returns once that is so.
pub fn answer_for_self() -> io::Result<()> {
    if answers_for(std::process::id()) == Some(std::process::id()) {
        return Ok(());
    }
    let c = |s: &std::ffi::OsStr| CString::new(s.as_bytes()).map_err(io::Error::from);
    let program = c(std::env::current_exe()?.as_os_str())?;
    let args: Vec<CString> = std::env::args_os()
        .map(|a| c(&a))
        .collect::<Result<_, _>>()?;
    let mut argv: Vec<*mut libc::c_char> = args.iter().map(|a| a.as_ptr().cast_mut()).collect();
    argv.push(std::ptr::null_mut());
    let failed = |rc: libc::c_int| match rc {
        0 => Ok(()),
        rc => Err(io::Error::from_raw_os_error(rc)),
    };
    // SAFETY: the attributes are set up before use, and every string outlives the call, which
    // returns only when it could not replace this process.
    unsafe {
        let mut attrs: libc::posix_spawnattr_t = std::mem::zeroed();
        failed(libc::posix_spawnattr_init(&mut attrs))?;
        failed(libc::posix_spawnattr_setflags(
            &mut attrs,
            libc::POSIX_SPAWN_SETEXEC as libc::c_short,
        ))?;
        failed(responsibility_spawnattrs_setdisclaim(&mut attrs, 1))?;
        failed(libc::posix_spawn(
            std::ptr::null_mut(),
            program.as_ptr(),
            std::ptr::null(),
            &attrs,
            argv.as_ptr(),
            *libc::_NSGetEnviron(),
        ))
    }
}

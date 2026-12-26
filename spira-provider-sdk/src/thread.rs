//! The threads of this process, by the ids the kernel gives them.

use std::io;

/// The calling thread's id.
pub fn own_id() -> Option<u64> {
    sys::own_id()
}

/// The name of this process's thread `id`, cut to what the kernel keeps.
pub fn name(id: u64) -> io::Result<String> {
    sys::name(id)
}

/// The names of all this process's threads. One that ends meanwhile may be left out.
pub fn names() -> io::Result<Vec<String>> {
    sys::names()
}

#[cfg(target_os = "macos")]
pub use sys::{status, Status};

#[cfg(target_os = "linux")]
mod sys {
    use crate::paths::{PROC, PROC_SELF};
    use std::io;
    use std::path::Path;

    /// From the `<pid>/task/<tid>` that `thread-self` links to.
    pub fn own_id() -> Option<u64> {
        let link = std::fs::read_link(Path::new(PROC).join("thread-self")).ok()?;
        link.file_name()?.to_str()?.parse().ok()
    }

    pub fn name(id: u64) -> io::Result<String> {
        let comm = std::fs::read_to_string(format!("{PROC_SELF}/task/{id}/comm"))?;
        Ok(comm.trim().to_string())
    }

    pub fn names() -> io::Result<Vec<String>> {
        Ok(std::fs::read_dir(format!("{PROC_SELF}/task"))?
            .flatten()
            .filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok())
            .map(|n| n.trim().to_string())
            .collect())
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::io;

    /// `<sys/proc_info.h>`: the threads of a process, one thread by its handle in that list, and
    /// one by its id.
    const LIST: libc::c_int = 6;
    const BY_HANDLE: libc::c_int = 5;
    const BY_ID: libc::c_int = 15;
    /// `TH_STATE_RUNNING` and `TH_STATE_UNINTERRUPTIBLE` of `<mach/thread_info.h>`.
    const RUNNING: i32 = 1;
    const UNINTERRUPTIBLE: i32 = 4;

    /// What one thread is doing.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Status {
        pub running: bool,
        /// In a wait no signal ends, which is what a wait for the disk is.
        pub uninterruptible: bool,
        /// CPU it has spent, in hundredths of a second.
        pub cpu_ticks: u64,
    }

    pub fn own_id() -> Option<u64> {
        let mut id = 0;
        // SAFETY: 0 names the calling thread; writes one integer this frame owns.
        (unsafe { libc::pthread_threadid_np(0, &mut id) } == 0).then_some(id)
    }

    fn pid() -> libc::c_int {
        std::process::id() as libc::c_int
    }

    fn info(flavor: libc::c_int, thread: u64) -> io::Result<libc::proc_threadinfo> {
        // SAFETY: plain data, valid zeroed.
        let mut info: libc::proc_threadinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as libc::c_int;
        let out = (&mut info as *mut libc::proc_threadinfo).cast();
        // SAFETY: the pointer and length are those of `info`.
        match unsafe { libc::proc_pidinfo(pid(), flavor, thread, out, size) } {
            n if n == size => Ok(info),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn name_in(info: &libc::proc_threadinfo) -> String {
        let bytes: Vec<u8> = info
            .pth_name
            .iter()
            .map(|c| *c as u8)
            .take_while(|b| *b != 0)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn name(id: u64) -> io::Result<String> {
        info(BY_ID, id).map(|i| name_in(&i))
    }

    pub fn names() -> io::Result<Vec<String>> {
        const WIDTH: usize = std::mem::size_of::<u64>();
        let mut handles = vec![0u64; 256];
        loop {
            let room = (handles.len() * WIDTH) as libc::c_int;
            // SAFETY: the pointer and byte length are those of `handles`.
            let got =
                unsafe { libc::proc_pidinfo(pid(), LIST, 0, handles.as_mut_ptr().cast(), room) };
            if got <= 0 {
                return Err(io::Error::last_os_error());
            }
            if got < room {
                handles.truncate(got as usize / WIDTH);
                break;
            }
            handles.resize(handles.len() * 2, 0);
        }
        Ok(handles
            .into_iter()
            .filter_map(|h| info(BY_HANDLE, h).ok())
            .map(|i| name_in(&i))
            .collect())
    }

    pub fn status(id: u64) -> Option<Status> {
        const TICK_NS: u64 = 10_000_000;
        let i = info(BY_ID, id).ok()?;
        Some(Status {
            running: i.pth_run_state == RUNNING,
            uninterruptible: i.pth_run_state == UNINTERRUPTIBLE,
            cpu_ticks: (i.pth_user_time + i.pth_system_time) / TICK_NS,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tuodwf9)]
    #[test]
    fn a_named_thread_is_found_by_its_id_and_in_the_list_and_not_once_it_has_ended() {
        let id = std::thread::Builder::new()
            .name("sdk-named".into())
            .spawn(|| {
                let id = own_id().unwrap();
                assert_eq!(name(id).unwrap(), "sdk-named");
                assert!(names().unwrap().contains(&"sdk-named".to_string()));
                id
            })
            .unwrap()
            .join()
            .unwrap();
        assert_ne!(Some(id), own_id());
        assert!(!names().unwrap().contains(&"sdk-named".to_string()));
    }
}

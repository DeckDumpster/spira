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

/// The ids of all this process's threads, those that ended meanwhile left out.
pub fn ids() -> io::Result<Vec<u64>> {
    sys::ids()
}

/// The names of all this process's threads. One that ends meanwhile may be left out.
pub fn names() -> io::Result<Vec<String>> {
    sys::names()
}

#[cfg(target_os = "macos")]
pub use sys::{of, status, Status};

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

    pub fn ids() -> io::Result<Vec<u64>> {
        Ok(std::fs::read_dir(format!("{PROC_SELF}/task"))?
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect())
    }

    pub fn names() -> io::Result<Vec<String>> {
        Ok(ids()?.into_iter().filter_map(|id| name(id).ok()).collect())
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::io;

    /// `<sys/proc_info.h>` and its private half: the ids of a process's threads, and one by its id.
    const LIST: libc::c_int = 28;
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

    fn own() -> u32 {
        std::process::id()
    }

    fn info(pid: u32, id: u64) -> io::Result<libc::proc_threadinfo> {
        // SAFETY: plain data, valid zeroed.
        let mut info: libc::proc_threadinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as libc::c_int;
        let out = (&mut info as *mut libc::proc_threadinfo).cast();
        // SAFETY: the pointer and length are those of `info`.
        match unsafe { libc::proc_pidinfo(pid as libc::c_int, BY_ID, id, out, size) } {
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
        info(own(), id).map(|i| name_in(&i))
    }

    pub fn ids() -> io::Result<Vec<u64>> {
        ids_of(own())
    }

    fn ids_of(pid: u32) -> io::Result<Vec<u64>> {
        const WIDTH: usize = std::mem::size_of::<u64>();
        let mut ids = vec![0u64; 256];
        loop {
            let room = (ids.len() * WIDTH) as libc::c_int;
            // SAFETY: the pointer and byte length are those of `ids`.
            let got = unsafe {
                libc::proc_pidinfo(pid as libc::c_int, LIST, 0, ids.as_mut_ptr().cast(), room)
            };
            if got <= 0 {
                return Err(io::Error::last_os_error());
            }
            if got < room {
                ids.truncate(got as usize / WIDTH);
                return Ok(ids);
            }
            ids.resize(ids.len() * 2, 0);
        }
    }

    pub fn names() -> io::Result<Vec<String>> {
        Ok(ids()?.into_iter().filter_map(|id| name(id).ok()).collect())
    }

    /// The threads of process `pid` that have not ended meanwhile: each one's id, its name and
    /// what it is doing.
    pub fn of(pid: u32) -> io::Result<Vec<(u64, String, &'static str)>> {
        let doing = |state| match state {
            RUNNING => "running",
            2 => "stopped",
            3 => "waiting",
            UNINTERRUPTIBLE => "waiting, and no signal ends it",
            5 => "halted",
            _ => "unknown",
        };
        let seen = |id| Some((id, info(pid, id).ok()?));
        Ok(ids_of(pid)?
            .into_iter()
            .filter_map(seen)
            .map(|(id, i)| (id, name_in(&i), doing(i.pth_run_state)))
            .collect())
    }

    pub fn status(id: u64) -> Option<Status> {
        const TICK_NS: u64 = 10_000_000;
        let i = info(own(), id).ok()?;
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
                assert!(ids().unwrap().contains(&id));
                id
            })
            .unwrap()
            .join()
            .unwrap();
        assert_ne!(Some(id), own_id());
        // The kernel lets go of a joined thread a moment after its last act.
        // waits-on: that moment; the test's own deadline ends a wait that never ends.
        while ids().unwrap().contains(&id) {
            std::thread::yield_now();
        }
        assert!(!names().unwrap().contains(&"sdk-named".to_string()));
    }

    #[cfg(target_os = "macos")]
    #[test_id(tktgq62)]
    #[test]
    fn another_processs_threads_are_told_with_what_each_does_and_an_ended_ones_are_not() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        // waits-on: the child's own program to sleep; the test's deadline ends a wait that never ends.
        let seen = loop {
            let seen = of(child.id()).unwrap();
            if seen.iter().any(|(_, _, doing)| *doing == "waiting") {
                break seen;
            }
            std::thread::yield_now();
        };
        assert_eq!(seen.len(), 1, "{seen:?}");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(of(child.id()).is_err());
    }
}

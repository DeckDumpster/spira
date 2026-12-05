    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::fs::File;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::ffi::OsStringExt;

    #[test_id(ttb7fhc)]
    #[test]
    fn the_program_is_the_callers_direct_child() {
        let out = bounded("sh").args(["-c", "echo $PPID"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), std::process::id().to_string());
    }

    #[test_id(tglv5z1)]
    #[test]
    fn get_program_names_the_real_program() {
        assert_eq!(bounded("git").get_program(), "git");
    }

    #[test_id(tunxd7c)]
    #[test]
    fn a_deadline_hit_reads_124() {
        let mk = || {
            let mut b = bounded_for("sleep", "0.05");
            b.arg("5");
            b
        };
        assert_eq!(mk().status().unwrap().code(), Some(124));
        assert_eq!(mk().output().unwrap().status.code(), Some(124));
        let child = mk().spawn().unwrap();
        assert_eq!(child.wait_with_output().unwrap().status.code(), Some(124));
    }

    #[test_id(tzihn38)]
    #[test]
    fn expiry_kills_the_process_group() {
        let pid = expire_when_ready("sleep 300 & echo $!; wait", false);
        let gone = testkit::gone(pid.parse().expect("the script printed a pid"));
        assert!(gone, "backgrounded sleep {pid} survived the group kill");
    }

    #[test_id(t1i7rzk)]
    #[test]
    fn a_child_killed_by_a_signal_reads_128_plus_n() {
        let out = bounded("sh").args(["-c", "kill -9 $$"]).output().unwrap();
        assert_eq!(out.status.code(), Some(137));
    }

    #[test_id(t6d1tw1)]
    #[test]
    fn a_missing_program_reads_127() {
        let out = bounded("nonexistent/spira-no-such-program").output().unwrap();
        assert_eq!(out.status.code(), Some(127));
    }

    #[test_id(t7kzokr)]
    #[test]
    fn a_program_that_cannot_execute_reads_126() {
        let out = bounded(system_paths::ETC_PASSWD).output().unwrap();
        assert_eq!(out.status.code(), Some(126));
    }

    #[test_id(ta4ilqq)]
    #[test]
    fn a_blocked_stdin_write_is_released_by_the_deadline() {
        let mut child = bounded_for("sleep", "0.05").arg("5").stdin(Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        assert!(stdin.write_all(&vec![0u8; 1 << 20]).is_err());
        assert_eq!(child.wait().unwrap().code(), Some(124));
    }

    #[test_id(tb85lhd)]
    #[test]
    fn the_duration_grammar_is_timeouts() {
        let secs = Duration::from_secs;
        assert_eq!(parse_deadline("5"), Ok(Some(secs(5))));
        assert_eq!(parse_deadline("0.5"), Ok(Some(Duration::from_millis(500))));
        assert_eq!(parse_deadline("2m"), Ok(Some(secs(120))));
        assert_eq!(parse_deadline("1h"), Ok(Some(secs(3600))));
        assert_eq!(parse_deadline("0"), Ok(None));
        assert_eq!(bounded_for("true", "x").status().unwrap().code(), Some(125));
        assert_eq!(bounded_for("true", "x").output().unwrap().status.code(), Some(125));
        assert_eq!(bounded_for("true", "x").spawn().err().unwrap().kind(), io::ErrorKind::InvalidInput);
    }

    /// Runs `script`, waits for the pid it prints once its processes are in place, then expires it.
    fn expire_when_ready(script: &str, tree: bool) -> String {
        let mut child = bounded_for("sh", "0").args(["-c", script]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        // One line only: the sleepers hold the pipe open, so reading to EOF would wait for them.
        // Each sleeps 300 s to outlast the 30 s poll caps, so only a kill can end it in time.
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let pid = line.trim().to_string();
        assert!(!pid.is_empty(), "the child exited without printing its readiness pid");
        expire(child.id() as libc::pid_t, tree);
        assert_eq!(child.wait().unwrap().code(), Some(137));
        pid
    }

    // These tests spawn `sh` because a session and group kill is only provable on real processes
    // (law-a-unit-test-calls-no-binary's written exception).
    fn setsid_grandchild(kill_tree: bool) -> (String, bool) {
        let pid = expire_when_ready("setsid sh -c 'echo $$; exec sleep 300' & sleep 300", kill_tree);
        let id: u32 = pid.parse().expect("the grandchild printed its pid");
        let gone = if kill_tree {
            testkit::gone(id)
        } else {
            let mut died = false;
            for _ in 0..2000 {
                if !testkit::alive(id) {
                    died = true;
                    break;
                }
                std::thread::yield_now();
            }
            died
        };
        if !gone {
            unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
        }
        (pid, gone)
    }

    #[test_id(ta8fb56)]
    #[test]
    fn kill_tree_kills_a_grandchild_that_took_its_own_session() {
        let (pid, gone) = setsid_grandchild(true);
        assert!(gone, "grandchild {pid} survived kill_tree");
    }

    #[test_id(tf8e0f2)]
    #[test]
    fn without_kill_tree_a_grandchild_in_its_own_session_survives() {
        let (pid, gone) = setsid_grandchild(false);
        assert!(!gone, "grandchild {pid} died without kill_tree: the opt-in is not pinned");
    }

    // The tree is built in the pre_exec hook: spawn returns only once both processes have exec'd,
    // so it is in place before the deadline starts counting.
    #[test_id(t3pflkd)]
    #[test]
    fn the_deadline_watchdog_kills_the_tree_when_kill_tree_is_set() {
        let sleep = std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|d| d.join("sleep")).find(|p| p.is_file()).expect("no sleep on PATH");
        let sleep = CString::new(sleep.into_os_string().into_vec()).unwrap();
        let (name, secs) = (CString::new("sleep").unwrap(), CString::new("300").unwrap());
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let (read, write) = unsafe { (File::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let (r, w) = (read.as_raw_fd(), write.as_raw_fd());
        // Only async-signal-safe calls and no allocation after the fork.
        let hook = move || unsafe {
            match libc::fork() {
                -1 => Err(io::Error::last_os_error()),
                0 => {
                    libc::setsid();
                    let me = libc::getpid().to_ne_bytes();
                    libc::write(w, me.as_ptr().cast(), me.len());
                    let argv = [name.as_ptr(), secs.as_ptr(), std::ptr::null()];
                    libc::execv(sleep.as_ptr(), argv.as_ptr());
                    libc::_exit(127)
                }
                _ => {
                    let mut p = libc::pollfd { fd: r, events: libc::POLLIN, revents: 0 };
                    match libc::poll(&mut p, 1, 30_000) { // clock-safe: cap on a grandchild that never reports
                        1 => Ok(()),
                        _ => Err(io::ErrorKind::TimedOut.into()),
                    }
                }
            }
        };
        let mut cmd = bounded_for("sleep", "0.05");
        cmd.arg("300").kill_tree().stdout(Stdio::null()).stderr(Stdio::null());
        unsafe { cmd.pre_exec(hook) };
        let mut child = cmd.spawn().unwrap();
        drop(write);
        let mut pid = [0; 4];
        (&read).read_exact(&mut pid).unwrap();
        let pid = libc::pid_t::from_ne_bytes(pid);
        let gone = testkit::gone(pid as u32);
        if !gone {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(gone, "grandchild {pid} survived the deadline: the watchdog did not kill, or kill_tree was lost");
        assert_eq!(child.wait().unwrap().code(), Some(124));
    }

#[test_id(tfr35id)]
#[test]
fn started_counts_each_child_this_process_starts() {
    let before = started();
    bounded("true").status().unwrap();
    assert!(started() > before);
}

#[test_id(tpopfef)]
#[test]
fn counting_names_each_program_started_on_this_thread_and_on_carried_threads() {
    let (_, outside) = counting(|| ());
    assert!(outside.is_empty());
    bounded("true").status().unwrap();
    let (_, got) = counting(|| {
        bounded("true").status().unwrap();
        bounded("true").output().unwrap();
        let t = tally();
        std::thread::spawn(move || in_tally(t, || bounded("true").status().unwrap())).join().unwrap();
        std::thread::spawn(|| bounded("true").status().unwrap()).join().unwrap();
    });
    assert_eq!(got, BTreeMap::from([("true".to_string(), 3)]));
}

    // Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
    #[test_id(tw9nm62)]
    #[test]
    fn the_containment_checks_remote_listing_counts_each_git_it_starts() {
        let d = testkit::TempDir::new("bounded-containment");
        testkit::git(d.path(), &["init", "-q"]);
        let (_, got) = counting(|| crate::containment::fetch_remotes(&d.path().to_string_lossy()));
        assert_eq!(got, BTreeMap::from([("git".to_string(), 2)]));
    }

    /// Held by each test that takes the process's untallied starts, so neither takes the other's.
    static TAKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test_id(t3ze6n2)]
    #[test]
    fn a_start_after_its_tally_is_closed_is_held_under_the_starting_threads_name() {
        let _taking = TAKING.lock().unwrap_or_else(|e| e.into_inner());
        const THREAD: &str = "outlived-its-effect";
        let tally = Tally::default();
        let late = tally.clone();
        assert!(tally.close().is_empty());
        std::thread::Builder::new().name(THREAD.into()).spawn(move || in_tally(Some(late), || count_start("late-program".as_ref()))).unwrap().join().unwrap();
        assert_eq!(take_untallied().get(&(THREAD.to_string(), String::new(), "late-program".to_string())), Some(&1));
    }

    #[test_id(taq9b50)]
    #[test]
    fn a_start_after_an_effects_tally_is_closed_stays_with_its_task_and_effect() {
        let _taking = TAKING.lock().unwrap_or_else(|e| e.into_inner());
        let tally = Tally::for_effect("late-task", "late-effect");
        assert!(tally.close().is_empty());
        std::thread::Builder::new().name("offload-late".into()).spawn(move || in_tally(Some(tally), || count_start("late-program".as_ref()))).unwrap().join().unwrap();
        assert_eq!(take_untallied().get(&("late-task".to_string(), "late-effect".to_string(), "late-program".to_string())), Some(&1));
    }

    // Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
    #[test_id(tey8pdn)]
    #[test]
    fn a_plain_command_run_through_runnable_is_counted_once_each_time() {
        fn both(cmd: &mut impl Runnable) {
            cmd.output().unwrap();
            cmd.status().unwrap();
        }
        let ((), got) = counting(|| both(&mut std::process::Command::new("true")));
        assert_eq!(got, BTreeMap::from([("true".to_string(), 2)]));
    }

    // Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
    #[test_id(tmycjad)]
    #[test]
    fn the_git_remotes_fallback_is_counted_in_the_callers_tally() {
        let d = testkit::TempDir::new("bounded-remotes");
        assert!(crate::git_refs::remotes(d.path()).is_none(), "the fallback is what runs");
        let (_, got) = counting(|| crate::repos::git_remotes(&d.path().to_string_lossy()));
        assert_eq!(got, BTreeMap::from([("git".to_string(), 1)]));
    }

#[test_id(tulexdl)]
#[test]
fn children_in_joins_every_threads_children_list_and_a_missing_pid_has_none() {
    let d = testkit::TempDir::new("bounded-children");
    for (tid, body) in [(10, "11 12 "), (13, "14")] {
        let t = d.path().join("10/task").join(tid.to_string());
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(t.join("children"), body).unwrap();
    }
    assert_eq!(children_in(d.path(), 10), vec![11, 12, 14]);
    assert_eq!(children_in(d.path(), 99), Vec::<u32>::new());
}

#[test_id(tlz82we)]
#[test]
fn children_reads_only_its_own_task_files_not_the_process_table() {
    let tasks = std::fs::read_dir(format!("{}/self/task", system_paths::PROC)).unwrap().count() as u64;
    let before = ports::thread_read_calls().expect("syscr is readable");
    let _ = children(std::process::id());
    let reads = ports::read_calls_since(before).unwrap();
    assert!(reads <= 2 * tasks, "{reads} reads for {tasks} tasks: a walk of the process table reads every pid");
}

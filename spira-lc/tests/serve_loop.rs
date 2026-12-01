//! `spira-lc serve --loop-socket`: the loop socket answers `show` and `list --live` as the main
//! socket does. This spawns the binary because the thing compared is a running server's two
//! listeners and its threads, which no in-process call can see (law-a-unit-test-calls-no-binary).

#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use state_store_sqlite::{Options, SqliteBackend};

const CLIENTS: usize = 50;
const PINNED_NOW: &str = "1800000000";

/// Each thread's id and name.
fn threads(pid: u32) -> std::collections::BTreeMap<String, String> {
    let tasks = std::path::Path::new(system_paths::PROC).join(pid.to_string()).join("task");
    std::fs::read_dir(tasks).expect("the server is alive").flatten().filter_map(|t| Some((t.file_name().to_string_lossy().into_owned(), std::fs::read_to_string(t.path().join("comm")).ok()?.trim().to_string()))).collect()
}

fn sorted_names<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut names: Vec<String> = names.cloned().collect();
    names.sort();
    names
}

struct Server {
    child: std::process::Child,
    socket: std::path::PathBuf,
    loop_socket: std::path::PathBuf,
    pid: u32,
    toml: std::path::PathBuf,
    home: std::path::PathBuf,
    _dir: testkit::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server() -> Server {
    start_server_with(&[])
}

/// [`start_server`] with `keys` laid over the fixture's config.
fn start_server_with(keys: &[(&str, &str)]) -> Server {
    let dir = testkit::TempDir::new("spira-lc-serve-loop");
    let run_dir = dir.join("run");
    std::fs::create_dir_all(&run_dir).unwrap();
    let store = dir.join("control.db");
    drop(SqliteBackend::open(&store, Options { max_read_ms: testkit::LOADED_HOST_MAX_READ_MS, ..Options::default() }).unwrap());
    let (socket, loop_socket) = (dir.join("lc.sock"), dir.join("loop.sock"));
    let (d, r, s, sock) = (dir.display().to_string(), run_dir.display().to_string(), store.display().to_string(), socket.display().to_string());
    let mut declared = vec![("SPIRA_WORKSPACES", d.as_str()), ("SPIRA_RUN", &r), ("SPIRA_LC_STORE_PATH", &s), ("SPIRA_LC_SOCKET", &sock), ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9")];
    declared.extend_from_slice(keys);
    let toml = spira_config::process::fixture_toml(&dir, &declared);
    std::fs::create_dir_all(dir.join("release/bin")).unwrap();
    let home = spira_config::resolve::locate_home_for_process().expect("SPIRA_HOME names the harness tree");
    let mut child = Command::new(testkit::bin_exe("spira-lc"))
        .arg("serve")
        .arg("--loop-socket")
        .arg(&loop_socket)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", &home)
        .env("SPIRA_NOW", PINNED_NOW)
        .env("SPIRA_RELEASE", dir.join("release"))
        .env("HOME", dir.join("home"))
        .stderr(Stdio::piped())
        .spawn()
        .expect("spira-lc serve runs");
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    let mut said = String::new();
    while !line.contains(" ready after ") {
        line.clear();
        assert!(stderr.read_line(&mut line).unwrap() > 0, "the server stopped before it said ready: {said}");
        said.push_str(&line);
    }
    std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let pid = child.id();
    Server { child, socket, loop_socket, pid, toml, home, _dir: dir }
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

/// Everything the server writes to `request` before it closes the connection.
fn raw(socket: &std::path::Path, request: &[u8]) -> Vec<u8> {
    let mut stream = UnixStream::connect(socket).expect("the socket accepts");
    stream.write_all(request).unwrap();
    let mut got = Vec::new();
    stream.read_to_end(&mut got).expect("the server answers");
    got
}

fn with_a_bead() -> Server {
    let server = start_server();
    let made = spira_store::lc_call::exchange_once(spira_store::lc_call::connect(&server.socket).unwrap(), &argv(&["create-bead", "sp-loopa1", "--ready"]), None).expect("create-bead answers");
    assert_eq!(made.code, 0, "{}", made.text());
    server
}

#[test_id(tuhznce)]
#[test]
fn both_sockets_give_identical_bytes_for_show_found_show_absent_list_live_and_a_malformed_line() {
    let server = with_a_bead();
    let requests: [(&str, &[u8]); 4] = [
        ("show found", b"[\"show\",\"sp-loopa1\"]\n"),
        ("show absent", b"[\"show\",\"sp-absent9\"]\n"),
        ("list --live", b"[\"list\",\"--live\"]\n"),
        ("a malformed line", b"this is not json\n"),
    ];
    for (name, request) in requests {
        let (main, looped) = (raw(&server.socket, request), raw(&server.loop_socket, request));
        assert!(!main.is_empty(), "{name}: the main socket said nothing");
        assert_eq!(String::from_utf8_lossy(&looped), String::from_utf8_lossy(&main), "{name}: the loop socket answered differently");
    }
    let found = String::from_utf8(raw(&server.loop_socket, requests[0].1)).unwrap();
    assert!(found.starts_with("{\"exit_code\":0") && found.contains("sp-loopa1"), "show found must find the bead: {found}");
    let absent = String::from_utf8(raw(&server.loop_socket, requests[1].1)).unwrap();
    assert!(!absent.starts_with("{\"exit_code\":0"), "show absent must not succeed: {absent}");
}

#[test_id(tv1g8nf)]
#[test]
fn a_verb_the_loop_does_not_serve_is_answered_cannot_tell_naming_the_two_it_does() {
    let server = start_server();
    let reply = spira_store::lc_call::exchange_once(spira_store::lc_call::connect(&server.loop_socket).unwrap(), &argv(&["history", "sp-loopa1"]), None).expect("the loop answers");
    assert_eq!((reply.code, reply.out.as_str()), (2, "cannot tell: the loop serves show and list --live"));
}

#[test_id(tm1a9x4)]
#[test]
fn fifty_concurrent_loop_clients_leave_the_thread_names_as_they_were_at_ready() {
    let server = with_a_bead();
    let ready_threads = threads(server.pid);
    let at_ready = sorted_names(ready_threads.values());
    assert!(at_ready.iter().any(|n| n == "lc-loop"), "no lc-loop thread at ready: {}", at_ready.join(", "));
    std::thread::scope(|scope| {
        for c in 0..CLIENTS {
            let socket = &server.loop_socket;
            scope.spawn(move || {
                for n in 0..5 {
                    let words: Vec<String> = if (c + n) % 2 == 0 { argv(&["show", "sp-loopa1"]) } else { argv(&["list", "--live"]) };
                    let stream = spira_store::lc_call::connect_within(socket, Duration::from_secs(30)).unwrap_or_else(|_| panic!("connect {c}/{n}"));
                    spira_store::lc_call::exchange_once(stream, &words, None).unwrap_or_else(|_| panic!("no answer to {words:?}"));
                }
            });
        }
    });
    let after_threads = threads(server.pid);
    let after = sorted_names(after_threads.values());
    // A std thread names itself once it first runs, so one spawned just before ready can still
    // carry the binary's name then: a surviving thread is judged by the name it has settled on.
    let at_ready = sorted_names(ready_threads.iter().map(|(tid, name)| after_threads.get(tid).unwrap_or(name)));
    // An unnamed thread takes the binary's name, and the server's one-shot helpers (dwell
    // priming, a republish push) are unnamed and may exit during the clients: those may fall, never rise.
    let split = |names: &[String]| (names.iter().filter(|n| *n != "spira-lc").cloned().collect::<Vec<_>>(), names.iter().filter(|n| *n == "spira-lc").count());
    let ((named_after, unnamed_after), (named_at_ready, unnamed_at_ready)) = (split(&after), split(&at_ready));
    assert_eq!(named_after, named_at_ready, "the loop's clients changed the server's named threads");
    assert!(unnamed_after <= unnamed_at_ready, "the loop's clients left {} unnamed threads where ready had {unnamed_at_ready}", unnamed_after);
}


#[test_id(t1ct6bp)]
#[test]
fn serve_bench_reports_both_servers_answers_per_second_and_p99_as_json() {
    let server = with_a_bead();
    let out = Command::new(testkit::bin_exe("spira-lc"))
        .args(["serve-bench", "--socket"])
        .arg(&server.socket)
        .arg("--loop-socket")
        .arg(&server.loop_socket)
        .args(["--clients", "2", "--secs", "1"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", &server.toml)
        .env("SPIRA_HOME", &server.home)
        .env("SPIRA_RELEASE", server._dir.join("release"))
        .env("HOME", server._dir.join("home"))
        .output()
        .expect("serve-bench runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("one JSON document");
    assert_eq!(report["beads"], 1);
    for label in ["server", "loop"] {
        assert!(report[label]["answers"].as_u64().unwrap() > 0, "{label}: {report}");
        assert_eq!(report[label]["failures"], 0, "{label}: {report}");
        assert!(report[label]["per_sec"].as_f64().unwrap() > 0.0 && report[label]["p99_ms"].as_f64().unwrap() > 0.0, "{label}: {report}");
    }
}

/// A repository with nothing waiting reads no content, so this needs no content store.
#[test_id(tdqt5pw)]
#[test]
fn serve_bench_with_open_items_drives_that_verb_alone_on_the_main_socket() {
    let server = start_server_with(&[("SPIRA_SLOW_QUERY_MS", "0")]);
    let out = Command::new(testkit::bin_exe("spira-lc"))
        .args(["serve-bench", "--socket"])
        .arg(&server.socket)
        .args(["--clients", "2", "--secs", "1", "--open-items", "spira"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", &server.toml)
        .env("SPIRA_HOME", &server.home)
        .env("SPIRA_RELEASE", server._dir.join("release"))
        .env("HOME", server._dir.join("home"))
        .output()
        .expect("serve-bench runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("one JSON document");
    assert!(report["server"]["answers"].as_u64().unwrap() > 0, "{report}");
    assert_eq!(report["server"]["failures"], 0, "{report}");
    assert!(report.get("loop").is_none() && report.get("beads").is_none(), "{report}");
    let log = server._dir.join("run/slow-queries.log");
    let mut polls = 0;
    let requests = loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let requests: Vec<String> = text.lines().filter(|l| l.ends_with("\tREQUEST")).map(str::to_string).collect();
        if !requests.is_empty() {
            break requests;
        }
        polls += 1;
        assert!(polls < 3_000, "no request line in {}", log.display());
        std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls the slow log, the signal waited on
    };
    assert!(requests.iter().all(|l| l.split('\t').nth(1) == Some("work:open-items")), "{requests:?}");
}

#[test_id(tpu3tyn)]
#[test]
fn on_sigterm_the_server_ends_and_takes_the_loop_socket_away() {
    let mut server = start_server();
    assert!(server.loop_socket.exists());
    // SAFETY: a signal to the child this test started.
    assert_eq!(unsafe { libc::kill(server.pid as i32, libc::SIGTERM) }, 0);
    let status = server.child.wait().expect("the server ends");
    assert!(status.success(), "{status}");
    assert!(!server.loop_socket.exists(), "the loop socket was left behind");
}

#[test_id(tugi85r)]
#[test]
fn a_serving_process_with_a_destination_answers_ship_status_with_the_oldest_unshipped_revision() {
    let off = testkit::TempDir::new("spira-lc-serve-ship");
    let url = format!("file://{}", off.path().display());
    let server = start_server_with(&[("SPIRA_LC_BACKUP_URL", &url)]);
    let ask = |words: &[&str]| {
        let reply = spira_store::lc_call::exchange_once(spira_store::lc_call::connect(&server.socket).unwrap(), &argv(words), None).expect("the server answers");
        assert_eq!(reply.code, 0, "{words:?}: {}", reply.text());
        reply.out
    };
    let said = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
    ask(&["create-bead", "sp-shipa1", "--ready"]);
    let status = said(ask(&["ship-status"]));
    let (rev, since) = (status["oldest_unshipped"]["rev"].as_u64(), status["oldest_unshipped"]["since_ms"].as_u64());
    assert!(rev.is_some_and(|r| r <= status["head"].as_u64().unwrap()) && since.is_some_and(|t| t > 0), "nothing drains, so the commit waits: {status}");
    ask(&["create-bead", "sp-shipb2", "--ready"]);
    assert_eq!(said(ask(&["ship-status"]))["oldest_unshipped"], status["oldest_unshipped"], "the wait keeps its start while the head moves");
}


/// The shipper's `shipped` mark is made a FIFO nobody writes to, so the tick that reads it stays
/// inside the shipper's lock for as long as the writing end is held open.
#[test_id(tgrc8uv)]
#[test]
fn ship_status_answers_inside_its_deadline_while_a_tick_holds_the_shippers_lock() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let off = testkit::TempDir::new("spira-lc-serve-ship-held");
    let ship = off.path().join("lc-ship");
    let url = format!("file://{}", off.path().join("off").display());
    let server = start_server_with(&[("SPIRA_LC_BACKUP_URL", &url), ("SPIRA_LC_SHIP_DIR", ship.to_str().unwrap()), ("SPIRA_LC_SHIP_SECS", "1"), ("SPIRA_LC_REQUEST_DEADLINE_MS", "1000")]);
    let ask = |words: &[&str]| spira_store::lc_call::exchange_once(spira_store::lc_call::connect(&server.socket).unwrap(), &argv(words), None).expect("the server answers");
    let mark = ship.join("shipped");
    let name = std::ffi::CString::new(mark.as_os_str().as_bytes()).unwrap();
    // SAFETY: a NUL-terminated path this test owns.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "{}", std::io::Error::last_os_error());
    let mut polls = 0;
    let _held = loop {
        // A non-blocking open for writing succeeds only once a reader is in its own open.
        match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&mark) {
            Ok(writer) => break writer,
            Err(e) => assert_eq!(e.raw_os_error(), Some(libc::ENXIO), "{e}"),
        }
        polls += 1;
        assert!(polls < 3_000, "no tick read {}", mark.display());
        std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls for the tick's open, the signal waited on
    };
    let made = ask(&["create-bead", "sp-shipc3", "--ready"]);
    assert_eq!(made.code, 0, "{}", made.text());
    let reply = ask(&["ship-status"]);
    assert_eq!(reply.code, 0, "{}", reply.text());
    let status: serde_json::Value = serde_json::from_str(&reply.out).unwrap();
    assert!(status["oldest_unshipped"]["rev"].as_u64().is_some(), "a commit no tick has seen still waits: {status}");
}

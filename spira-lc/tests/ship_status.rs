//! `ship-status` asked of a running server whose shipper has a destination. This spawns the
//! binary because the shipper and its thread exist only in a serving process
//! (law-a-unit-test-calls-no-binary).

#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Duration;

use state_store_sqlite::{Options, SqliteBackend};

const PINNED_NOW: &str = "1800000000";

struct Server {
    child: std::process::Child,
    socket: std::path::PathBuf,
    _dir: testkit::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `spira-lc serve` on a fresh store, with `keys` laid over the fixture's config, once it has
/// said ready.
fn start_server_with(keys: &[(&str, &str)]) -> Server {
    let dir = testkit::TempDir::new("spira-lc-ship-status");
    let run_dir = dir.join("run");
    std::fs::create_dir_all(&run_dir).unwrap();
    let store = dir.join("control.db");
    drop(
        SqliteBackend::open(
            &store,
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap(),
    );
    let socket = dir.join("lc.sock");
    let (d, r, s, sock) = (
        dir.display().to_string(),
        run_dir.display().to_string(),
        store.display().to_string(),
        socket.display().to_string(),
    );
    let mut declared = vec![
        ("SPIRA_WORKSPACES", d.as_str()),
        ("SPIRA_RUN", &r),
        ("SPIRA_LC_STORE_PATH", &s),
        ("SPIRA_LC_SOCKET", &sock),
        ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
    ];
    declared.extend_from_slice(keys);
    let toml = spira_config::process::fixture_toml(&dir, &declared);
    std::fs::create_dir_all(dir.join("release/bin")).unwrap();
    let home = spira_config::resolve::locate_home_for_process()
        .expect("SPIRA_HOME names the harness tree");
    let mut child = Command::new(testkit::bin_exe("spira-lc"))
        .arg("serve")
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
        assert!(
            stderr.read_line(&mut line).unwrap() > 0,
            "the server stopped before it said ready: {said}"
        );
        said.push_str(&line);
    }
    std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    Server {
        child,
        socket,
        _dir: dir,
    }
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test_id(tugi85r)]
#[test]
fn a_serving_process_with_a_destination_answers_ship_status_with_the_oldest_unshipped_revision() {
    let off = testkit::TempDir::new("spira-lc-serve-ship");
    let url = format!("file://{}", off.path().display());
    let server = start_server_with(&[("SPIRA_LC_BACKUP_URL", &url)]);
    let ask = |words: &[&str]| {
        let reply = spira_store::lc_call::exchange_once(
            spira_store::lc_call::connect(&server.socket).unwrap(),
            &argv(words),
            None,
        )
        .expect("the server answers");
        assert_eq!(reply.code, 0, "{words:?}: {}", reply.text());
        reply.out
    };
    let said = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
    ask(&["create-bead", "sp-shipa1", "--ready"]);
    let status = said(ask(&["ship-status"]));
    let (rev, since) = (
        status["oldest_unshipped"]["rev"].as_u64(),
        status["oldest_unshipped"]["since_ms"].as_u64(),
    );
    assert!(
        rev.is_some_and(|r| r <= status["head"].as_u64().unwrap()) && since.is_some_and(|t| t > 0),
        "nothing drains, so the commit waits: {status}"
    );
    ask(&["create-bead", "sp-shipb2", "--ready"]);
    assert_eq!(
        said(ask(&["ship-status"]))["oldest_unshipped"],
        status["oldest_unshipped"],
        "the wait keeps its start while the head moves"
    );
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
    let server = start_server_with(&[
        ("SPIRA_LC_BACKUP_URL", &url),
        ("SPIRA_LC_SHIP_DIR", ship.to_str().unwrap()),
        ("SPIRA_LC_SHIP_SECS", "1"),
        ("SPIRA_LC_REQUEST_DEADLINE_MS", "1000"),
    ]);
    let ask = |words: &[&str]| {
        spira_store::lc_call::exchange_once(
            spira_store::lc_call::connect(&server.socket).unwrap(),
            &argv(words),
            None,
        )
        .expect("the server answers")
    };
    let mark = ship.join("shipped");
    let name = std::ffi::CString::new(mark.as_os_str().as_bytes()).unwrap();
    // SAFETY: a NUL-terminated path this test owns.
    assert_eq!(
        unsafe { libc::mkfifo(name.as_ptr(), 0o600) },
        0,
        "{}",
        std::io::Error::last_os_error()
    );
    let mut polls = 0;
    let _held = loop {
        // A non-blocking open for writing succeeds only once a reader is in its own open.
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&mark)
        {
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
    assert!(
        status["oldest_unshipped"]["rev"].as_u64().is_some(),
        "a commit no tick has seen still waits: {status}"
    );
}

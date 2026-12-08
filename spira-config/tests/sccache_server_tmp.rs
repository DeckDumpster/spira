#[macro_use]
extern crate spira_test_id;
use spira_config::build::{find_on, server_unit_args, Store, Wrapper};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command};

/// Past any runner's slow timeout, so load never reaches it; it ends a hang where there is none.
const HUNG_SECS: i32 = 600;

/// sccache's `Response::Compile(CompileResponse::CompileStarted)`: two zero variant tags.
const COMPILE_STARTED: [u8; 8] = [0; 8];

/// Blocks until `event` is readable or `child` exits, and says whether the event came.
fn woken_before_exit(event: &impl AsRawFd, child: &Child) -> bool {
    // SAFETY: pidfd_open takes a pid and flags; the fd it returns is owned here alone.
    let pidfd =
        unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) } as libc::c_int;
    assert!(
        pidfd >= 0,
        "pidfd_open: {}",
        std::io::Error::last_os_error()
    );
    let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
    let mut fds = [event.as_raw_fd(), pidfd.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    // SAFETY: `fds` holds two valid entries.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, HUNG_SECS * 1000) };
    assert!(
        n != 0,
        "neither the event nor the exit of pid {} came in {HUNG_SECS}s",
        child.id()
    );
    assert!(n > 0, "poll: {}", std::io::Error::last_os_error());
    fds[0].revents & libc::POLLIN != 0
}

/// The server in the foreground, returned once it has reported its own startup on the socket
/// sccache's `--start-server` listens on.
fn serving(mut server: Command, dir: &Path, port: &str) -> Child {
    let notify = dir.join("up.sock");
    let listener = UnixListener::bind(&notify).unwrap();
    let child = server
        .env("SCCACHE_STARTUP_NOTIFY", &notify)
        .spawn()
        .unwrap();
    assert!(
        woken_before_exit(&listener, &child),
        "the server never answered: it exited without reporting its startup"
    );
    let mut report = Vec::new();
    listener
        .accept()
        .unwrap()
        .0
        .read_to_end(&mut report)
        .unwrap();
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).is_ok(),
        "the server never answered: it reported {:?}",
        String::from_utf8_lossy(&report)
    );
    child
}

/// One length-prefixed sccache message, or `None` if `child` exits or `from` closes first.
fn frame(from: &mut TcpStream, child: &Child) -> Option<Vec<u8>> {
    if !woken_before_exit(from, child) {
        return None;
    }
    let mut message = vec![0; 4];
    from.read_exact(&mut message).ok()?;
    let len = u32::from_be_bytes(message[..4].try_into().unwrap()) as usize;
    message.resize(4 + len, 0);
    from.read_exact(&mut message[4..]).ok()?;
    Some(message)
}

/// Relays `client`'s compile request from `relay` to the server on `port`, and the server's first
/// reply back. Nothing after that reply is passed on, so the compile cannot finish remotely.
fn first_reply(relay: &TcpListener, port: &str, client: &Child) -> Option<(TcpStream, Vec<u8>)> {
    if !woken_before_exit(relay, client) {
        return None;
    }
    let mut down = relay.accept().unwrap().0;
    let mut up = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
    up.write_all(&frame(&mut down, client)?).unwrap();
    let reply = frame(&mut up, client)?;
    down.write_all(&reply).unwrap();
    Some((down, reply[4..].to_vec()))
}

#[test_id(tmeglch)]
#[test]
fn a_session_tmpdir_removed_under_the_server_does_not_break_a_compile() {
    let Some(sccache) = find_on(&std::env::var("PATH").unwrap_or_default(), "sccache") else {
        assert!(std::env::var_os("SPIRA_ALLOW_NO_SCCACHE").is_some(), "sccache is not on PATH: this test runs the real server and cannot run without it (set SPIRA_ALLOW_NO_SCCACHE=1 to skip)");
        return;
    };
    let t = testkit::TempDir::new("sccache-server-tmp");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let (cache, session, server_tmp) = (
        t.path().join("cache"),
        t.path().join("session-tmp-1"),
        t.path().join("run/sccache-server/tmp"),
    );
    for d in [&session, &server_tmp] {
        std::fs::create_dir_all(d).unwrap();
    }
    let sc = sccache.to_str().unwrap();
    let base: Vec<(&str, &str)> = vec![
        ("SCCACHE_DIR", cache.to_str().unwrap()),
        ("SCCACHE_SERVER_PORT", &port),
        ("SCCACHE_WEBDAV_ENDPOINT", ""),
    ];
    let store = Store {
        endpoint: "http://127.0.0.1:1".into(),
        key_prefix: "/".into(),
    };

    let mut server = Command::new(sc);
    server.envs(base.iter().cloned()).env("TMPDIR", &session);
    for a in server_unit_args(&sccache, &store, &server_tmp) {
        if let Some((k, v)) = a
            .strip_prefix("--setenv=")
            .and_then(|kv| kv.split_once('='))
        {
            if !k.starts_with("SCCACHE_WEBDAV") {
                server.env(k, v);
            }
        }
    }
    let mut child = serving(server, t.path(), &port);
    std::fs::remove_dir_all(&session).unwrap();

    let src = t.path().join("one.rs");
    std::fs::write(&src, "fn main() {}\n").unwrap();
    std::fs::create_dir_all(t.path().join("out")).unwrap();
    let o = Command::new(sc)
        .arg("rustc")
        .envs(base.iter().cloned())
        .env_remove("TMPDIR")
        .current_dir(t.path())
        .args([
            "--edition=2021",
            "--crate-name",
            "one",
            "--crate-type",
            "lib",
            "--emit=dep-info,link",
            "--out-dir",
        ])
        .arg(t.path().join("out"))
        .arg(&src)
        .output()
        .unwrap();
    let _ = Command::new(sc)
        .arg("--stop-server")
        .envs(base.iter().cloned())
        .output();
    let _ = child.wait();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test_id(tq3x7vn)]
#[test]
fn a_compile_under_way_when_the_server_is_killed_still_exits_zero() {
    let Some(sccache) = find_on(&std::env::var("PATH").unwrap_or_default(), "sccache") else {
        assert!(std::env::var_os("SPIRA_ALLOW_NO_SCCACHE").is_some(), "sccache is not on PATH: this test runs the real server and cannot run without it (set SPIRA_ALLOW_NO_SCCACHE=1 to skip)");
        return;
    };
    let t = testkit::TempDir::new("sccache-server-killed");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let (cache, server_tmp) = (
        t.path().join("cache"),
        t.path().join("run/sccache-server/tmp"),
    );
    std::fs::create_dir_all(&server_tmp).unwrap();
    let sc = sccache.to_str().unwrap();
    let base: Vec<(&str, &str)> = vec![
        ("SCCACHE_DIR", cache.to_str().unwrap()),
        ("SCCACHE_SERVER_PORT", &port),
        ("SCCACHE_WEBDAV_ENDPOINT", ""),
    ];
    let store = Store {
        endpoint: "http://127.0.0.1:1".into(),
        key_prefix: "/".into(),
    };

    let mut server = Command::new(sc);
    server.envs(base.iter().cloned());
    for a in server_unit_args(&sccache, &store, &server_tmp) {
        if let Some((k, v)) = a
            .strip_prefix("--setenv=")
            .and_then(|kv| kv.split_once('='))
        {
            if !k.starts_with("SCCACHE_WEBDAV") {
                server.env(k, v);
            }
        }
    }
    let mut child = serving(server, t.path(), &port);

    let src = t.path().join("big.rs");
    let body: String = (0..20000)
        .map(|i| {
            format!("pub fn f{i}(x: u64) -> u64 {{ x.wrapping_mul({i}).rotate_left(3) ^ {i} }}\n")
        })
        .collect();
    std::fs::write(&src, body).unwrap();
    std::fs::create_dir_all(t.path().join("out")).unwrap();
    let relay = TcpListener::bind("127.0.0.1:0").unwrap();
    let relay_port = relay.local_addr().unwrap().port().to_string();
    let mut client = Command::new("timeout");
    client
        .arg(HUNG_SECS.to_string())
        .arg(sc)
        .arg("rustc")
        .envs(base.iter().cloned())
        .env("SCCACHE_SERVER_PORT", &relay_port)
        .envs(
            Wrapper::Sccache(sccache.clone())
                .env(None)
                .into_iter()
                .filter(|(k, _)| k != "RUSTC_WRAPPER"),
        );
    let client = client
        .current_dir(t.path())
        .args([
            "--edition=2021",
            "--crate-name",
            "big",
            "--crate-type",
            "lib",
            "-Copt-level=1",
            "--emit=dep-info,link",
            "--out-dir",
        ])
        .arg(t.path().join("out"))
        .arg(&src)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let started = first_reply(&relay, &port, &client);
    child.kill().unwrap();
    let _ = child.wait();
    // The client's connection closes only once the server is dead: that is the loss it sees.
    let first = started.map(|(_connection, message)| message);
    let o = client.wait_with_output().unwrap();
    let _ = Command::new(sc)
        .arg("--stop-server")
        .envs(base.iter().cloned())
        .output();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(
        first.as_deref(),
        Some(&COMPILE_STARTED[..]),
        "the compile never started on the server: {stderr}"
    );
    assert!(o.status.success(), "{stderr}");
    let library = t.path().join("out/libbig.rlib");
    assert!(
        std::fs::metadata(&library).is_ok_and(|m| m.len() > 0),
        "the client exited zero but wrote no library at {}",
        library.display()
    );
}

//! A call made while the content store refuses connections is carried across the outage. The
//! store is a real dolt behind a port this test closes and opens; the event the server waits on
//! is the creation of the store's unix socket, as the unit's start makes it.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};

use testkit::filing_store::FilingStore;

#[derive(Default)]
struct Up {
    listener: Option<(Arc<TcpListener>, std::thread::JoinHandle<()>)>,
    streams: Vec<TcpStream>,
    socket: Option<UnixListener>,
}

/// The content store's address: forwards to dolt while up, refuses connections while down.
#[derive(Clone)]
struct Store {
    port: u16,
    dolt: u16,
    unit_socket: PathBuf,
    state: Arc<Mutex<Up>>,
}

impl Store {
    fn start(dolt: u16, unit_socket: PathBuf) -> Store {
        let first = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = first.local_addr().unwrap().port();
        let store = Store {
            port,
            dolt,
            unit_socket,
            state: Default::default(),
        };
        store.listen(first);
        store
    }

    fn listen(&self, listener: TcpListener) {
        let listener = Arc::new(listener);
        let (accepting, dolt, state) = (listener.clone(), self.dolt, self.state.clone());
        let handle = std::thread::spawn(move || {
            for client in accepting.incoming() {
                let Ok(client) = client else { return };
                let server = TcpStream::connect(("127.0.0.1", dolt)).expect("dolt answers");
                let mut up = state.lock().unwrap();
                for s in [&client, &server] {
                    up.streams.push(s.try_clone().unwrap());
                }
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap()),
                    (server, client),
                ] {
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        let mut up = self.state.lock().unwrap();
        up.listener = Some((listener, handle));
        // Bound last, as dolt binds it: its creation says the port is listening.
        up.socket = Some(UnixListener::bind(&self.unit_socket).expect("the unit socket"));
    }

    /// Stops the store: every open connection ends and a new one is refused.
    fn down(&self) {
        let (listener, streams) = {
            let mut up = self.state.lock().unwrap();
            up.socket = None;
            std::fs::remove_file(&self.unit_socket).expect("the unit socket");
            (up.listener.take(), std::mem::take(&mut up.streams))
        };
        let (listener, handle) = listener.expect("the store is up");
        // SAFETY: shutdown on a descriptor `listener` owns; it ends the blocked accept.
        unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR) };
        handle.join().expect("the accept thread ends");
        drop(listener);
        for s in streams {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    fn up(&self) {
        self.listen(TcpListener::bind(("127.0.0.1", self.port)).expect("the port again"));
    }
}

/// A socket in front of the served one that brings the store back when a caller starts waiting
/// for it, and keeps every request head.
fn relay(path: &Path, served: PathBuf, store: Option<Store>) -> Arc<Mutex<Vec<String>>> {
    let listener = UnixListener::bind(path).expect("the relay socket");
    let heads = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = heads.clone();
    let brought_up = Arc::new(Mutex::new(false));
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (served, store, seen, brought_up) = (
                served.clone(),
                store.clone(),
                seen.clone(),
                brought_up.clone(),
            );
            std::thread::spawn(move || {
                let mut from = BufReader::new(client.try_clone().unwrap());
                let mut head = String::new();
                if from.read_line(&mut head).unwrap_or(0) == 0 {
                    return;
                }
                seen.lock().unwrap().push(head.clone());
                if let (true, Some(store)) = (head.contains("\"store-await\""), &store) {
                    let mut done = brought_up.lock().unwrap();
                    if !*done {
                        store.up();
                        *done = true;
                    }
                }
                let mut to = UnixStream::connect(&served).expect("the served socket");
                to.write_all(head.as_bytes()).unwrap();
                let body = serde_json::from_str::<serde_json::Value>(&head)
                    .ok()
                    .and_then(|v| v.get("len").and_then(|l| l.as_u64()))
                    .unwrap_or(0);
                let mut rest = vec![0; body as usize];
                std::io::Read::read_exact(&mut from, &mut rest).unwrap();
                to.write_all(&rest).unwrap();
                let mut client = client;
                let _ = std::io::copy(&mut to, &mut client);
            });
        }
    });
    heads
}

struct Outage {
    fixture: FilingStore,
    store: Store,
    bead: String,
}

fn outage(tag: &str) -> Outage {
    let mut fixture = FilingStore::serving(tag, &[]);
    let made = fixture.ok(&[
        "content",
        "create",
        "Carried",
        "--silent",
        "-d",
        "the thing",
    ]);
    let bead = made.lines().last().expect("an id").trim().to_string();
    fixture.ok(&["create-bead", &bead, "--ready"]);
    let unit_socket = fixture.dir().join("unit.sock");
    let store = Store::start(fixture.database().1, unit_socket.clone());
    std::fs::write(
        fixture.dir().join("run/dolt-beads.yaml"),
        format!("listener:\n  socket: {}\n", unit_socket.display()),
    )
    .unwrap();
    fixture.redeclare("SPIRA_BEADS_SQL_PORT", &store.port.to_string());
    Outage {
        fixture,
        store,
        bead,
    }
}

impl Outage {
    fn run(&self, program: &str, args: &[&str], socket: &Path) -> Output {
        self.run_declaring(program, args, socket, &[])
    }

    fn run_declaring(
        &self,
        program: &str,
        args: &[&str],
        socket: &Path,
        declared: &[(&str, &str)],
    ) -> Output {
        self.fixture
            .command_via(&testkit::bin_exe(program), socket, declared)
            .args(args)
            .env("SPIRA_WORK_BEAD_ID", &self.bead)
            .env("SPIRA_RUNE", "builder")
            .output()
            .expect("the client runs")
    }
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test_id(tzroj0s)]
#[test]
fn a_work_note_made_while_the_store_refuses_connections_is_stored_once_it_answers() {
    let o = outage("store-outage-write");
    let socket = o.fixture.dir().join("relay.sock");
    let heads = relay(
        &socket,
        o.fixture.socket().to_path_buf(),
        Some(o.store.clone()),
    );

    o.store.down();
    let out = o.run("work", &["note", "carried-note"], &socket);

    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    let row = o.fixture.ok(&["content", "show", &o.bead]);
    assert_eq!(row.matches("carried-note").count(), 1, "{row}");
    let heads = heads.lock().unwrap();
    assert!(
        heads.iter().any(|h| h.contains("\"store-await\"")),
        "{heads:?}"
    );
}

#[test_id(t7d09pr)]
#[test]
fn a_content_read_made_while_the_store_refuses_connections_answers_with_the_row() {
    let o = outage("store-outage-read");
    let socket = o.fixture.dir().join("relay.sock");
    relay(
        &socket,
        o.fixture.socket().to_path_buf(),
        Some(o.store.clone()),
    );

    o.store.down();
    let out = o.run("spira-lc", &["content", "show", &o.bead], &socket);

    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(said(&out).contains("Carried"), "{}", said(&out));
}

#[test_id(tz3o7qb)]
#[test]
fn a_store_that_stays_down_past_its_unit_bound_fails_the_call_saying_nothing_was_sent() {
    let o = outage("store-outage-bound");
    let socket = o.fixture.dir().join("relay.sock");
    let heads = relay(&socket, o.fixture.socket().to_path_buf(), None);

    o.store.down();
    let out = o.run_declaring(
        "work",
        &["note", "never-stored"],
        &socket,
        &[(
            "SPIRA_RESTART_DOWNTIME_UNIT_BOUNDS_S",
            "dolt-beads.service=2",
        )],
    );

    let said = said(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        said.contains("content store not reachable")
            && said.contains("nothing was sent to it")
            && said.contains("attempt(s) over"),
        "{said}"
    );
    let sends = heads
        .lock()
        .unwrap()
        .iter()
        .filter(|h| h.contains("never-stored"))
        .count();
    assert!(sends >= 1, "{sends}");
    o.store.up();
    let row = o.fixture.ok(&["content", "show", &o.bead]);
    assert_eq!(row.matches("never-stored").count(), 0, "{row}");
}

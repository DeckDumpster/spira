//! A call made while the content store refuses connections is carried across the outage. The
//! store is a real dolt behind a port this test closes and opens; the event the server waits on
//! is the creation of the store's unix socket, as the unit's start makes it.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use testkit::filing_store::FilingStore;

/// Where a connection through the relay is ended on purpose: at its accept, before a statement
/// reaches the store, or after the store has answered it and before the client hears.
enum Cut {
    Connect,
    Before(&'static str),
    AfterReply(&'static str),
}

#[derive(Default)]
struct Up {
    listener: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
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
    cuts: Arc<Mutex<std::collections::VecDeque<Cut>>>,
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
            cuts: Default::default(),
        };
        store.listen(first);
        store
    }

    /// A cut at a connect ends the open connections too, so the next statement has to make one.
    fn cut(&self, at: Cut) {
        let connecting = matches!(at, Cut::Connect);
        self.cuts.lock().unwrap().push_back(at);
        if connecting {
            for s in std::mem::take(&mut self.state.lock().unwrap().streams) {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }

    fn cuts_left(&self) -> usize {
        self.cuts.lock().unwrap().len()
    }

    fn listen(&self, listener: TcpListener) {
        let stopping = Arc::new(AtomicBool::new(false));
        let (stopped, dolt, state, cuts) = (
            stopping.clone(),
            self.dolt,
            self.state.clone(),
            self.cuts.clone(),
        );
        let handle = std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let mut up = state.lock().unwrap();
                let at_accept = {
                    let mut cuts = cuts.lock().unwrap();
                    matches!(cuts.front(), Some(Cut::Connect)) && cuts.pop_front().is_some()
                };
                if at_accept {
                    let _ = client.shutdown(Shutdown::Both);
                    continue;
                }
                let server = TcpStream::connect(("127.0.0.1", dolt)).expect("dolt answers");
                for s in [&client, &server] {
                    up.streams.push(s.try_clone().unwrap());
                }
                drop(up);
                let swallow = Arc::new(AtomicBool::new(false));
                let (mut from, mut to) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                let (cuts, held) = (cuts.clone(), swallow.clone());
                std::thread::spawn(move || {
                    pump_statements(&mut from, &mut to, &cuts, &held);
                    let _ = to.shutdown(Shutdown::Both);
                    let _ = from.shutdown(Shutdown::Both);
                });
                let (mut from, mut to) = (server, client);
                std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = std::io::Read::read(&mut from, &mut buf) {
                        if n == 0 || swallow.load(Ordering::SeqCst) {
                            break;
                        }
                        if to.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(Shutdown::Both);
                    let _ = from.shutdown(Shutdown::Both);
                });
            }
        });
        let mut up = self.state.lock().unwrap();
        up.listener = Some((stopping, handle));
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
        let (stopping, handle) = listener.expect("the store is up");
        stopping.store(true, Ordering::SeqCst);
        // A connection wakes the blocked accept, whose thread closes the port as it leaves.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        handle.join().expect("the accept thread ends");
        for s in streams {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    fn up(&self) {
        self.listen(TcpListener::bind(("127.0.0.1", self.port)).expect("the port again"));
    }
}

/// Copies the client's packets to the store; a COM_QUERY the next cut names is ended here.
fn pump_statements(
    from: &mut TcpStream,
    to: &mut TcpStream,
    cuts: &Mutex<std::collections::VecDeque<Cut>>,
    swallow: &AtomicBool,
) {
    loop {
        let mut head = [0u8; 4];
        if std::io::Read::read_exact(from, &mut head).is_err() {
            return;
        }
        let len = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
        let mut body = vec![0; len];
        if std::io::Read::read_exact(from, &mut body).is_err() {
            return;
        }
        if body.first() == Some(&3) {
            let text = String::from_utf8_lossy(&body[1..]).into_owned();
            let mut cuts = cuts.lock().unwrap();
            let hit = match cuts.front() {
                Some(Cut::Before(p)) => text.starts_with(p).then_some(true),
                Some(Cut::AfterReply(p)) => text.starts_with(p).then_some(false),
                _ => None,
            };
            if let Some(before) = hit {
                cuts.pop_front();
                if before {
                    return;
                }
                swallow.store(true, Ordering::SeqCst);
            }
        }
        if to
            .write_all(&head)
            .and_then(|_| to.write_all(&body))
            .is_err()
        {
            return;
        }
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

type Step = (&'static str, fn() -> Vec<Cut>);

const CUTS: [Step; 5] = [
    ("connecting", || {
        vec![Cut::Connect, Cut::Connect, Cut::Connect, Cut::Connect]
    }),
    ("sending the first statement", || vec![Cut::Before("BEGIN")]),
    ("sending a statement in the transaction", || {
        vec![Cut::Before("REPLACE INTO")]
    }),
    ("sending the commit", || vec![Cut::Before("COMMIT")]),
    ("waiting for the commit's reply", || {
        vec![Cut::AfterReply("COMMIT")]
    }),
];

fn cut_outage(tag: &str) -> (Outage, PathBuf) {
    let o = outage(tag);
    let socket = o.fixture.dir().join("relay.sock");
    relay(&socket, o.fixture.socket().to_path_buf(), None);
    (o, socket)
}

#[test_id(t4mujvd)]
#[test]
fn a_work_note_whose_store_connection_is_cut_at_any_step_is_stored_once() {
    let (o, socket) = cut_outage("store-cut-note");
    for (n, (step, cuts)) in CUTS.iter().enumerate() {
        let note = format!("cut-note-{n}");
        for c in cuts() {
            o.store.cut(c);
        }
        let out = o.run("work", &["note", &note], &socket);
        assert_eq!(out.status.code(), Some(0), "{step}: {}", said(&out));
        assert_eq!(o.store.cuts_left(), 0, "{step}: the cut was not made");
        let row = o.fixture.ok(&["content", "show", &o.bead]);
        assert_eq!(row.matches(&note).count(), 1, "{step}: {row}");
    }
}

#[test_id(te5n203)]
#[test]
fn a_content_create_whose_store_connection_is_cut_at_any_step_files_one_bead() {
    let (o, socket) = cut_outage("store-cut-create");
    for (n, (step, cuts)) in CUTS.iter().enumerate() {
        let title = format!("Cut-create-{n}");
        for c in cuts() {
            o.store.cut(c);
        }
        let out = o.run(
            "spira-lc",
            &[
                "content",
                "create",
                &title,
                "--silent",
                "-d",
                "made across a cut",
            ],
            &socket,
        );
        assert_eq!(out.status.code(), Some(0), "{step}: {}", said(&out));
        assert_eq!(o.store.cuts_left(), 0, "{step}: the cut was not made");
        let all = o.fixture.ok(&["content", "list", "--all", "--json"]);
        assert_eq!(all.matches(&title).count(), 1, "{step}: {all}");
    }
}

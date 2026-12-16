//! The scheduler's committed turn, pushed as `spira_scheduler_turn_at`, through the engine's own
//! turn path and the production sink against the metrics fixture.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use runtime::event::{Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection};
use runtime::ports::VirtualClock;
use runtime::{Engine, Executor, FaultyJournal, MemJournal, Registration};
use runtime_host::sink::{OtlpSink, SCHEDULER_TURN_AT};
use spira_otel::logs::LogSink;
use spira_otel::metrics::fixture::{Capture, Sample};
use spira_otel::metrics::MetricsSink;

const FAILSAFE: Duration = Duration::from_secs(30);
const START_MS: u64 = 1_700_000_000_000;

struct Writes;

impl Handler for Writes {
    fn interests(&self) -> &[EventKindTag] {
        &["ping"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        vec![Command::Schedule {
            at: ev.at + 100,
            kind: EventKind::new("later", ""),
        }]
    }
}

struct Rig {
    engine: Engine,
    journal: Arc<FaultyJournal>,
    clock: VirtualClock,
}

fn rig(sink_addr: &str) -> Rig {
    let clock = VirtualClock::new(START_MS);
    let journal = FaultyJournal::new(MemJournal::new());
    let metrics = MetricsSink::new(Some(sink_addr), "rt", Duration::from_millis(500));
    let sink = OtlpSink::with_metrics(LogSink::new("", ""), 64, metrics, false);
    let engine = Engine::open(
        journal.clone(),
        Arc::new(clock.clone()),
        vec![Registration::new("t", Writes)],
        1,
    )
    .unwrap()
    .with_sink(Arc::new(sink));
    Rig {
        engine,
        journal,
        clock,
    }
}

impl Rig {
    fn turn(&mut self, id: &str, advance_ms: u64) {
        self.clock.advance(advance_ms);
        self.engine
            .submit(id, id, EventKind::new("ping", ""))
            .unwrap();
        self.engine.run_slice(1_000).unwrap();
    }
}

fn turn_times(cap: &Capture, n: usize) -> Vec<f64> {
    let (held, samples) = cap.wait_until(|all| turn_samples(all).len() >= n, FAILSAFE);
    assert!(held, "{samples:?}");
    turn_samples(&samples)
}

fn turn_samples(all: &[Sample]) -> Vec<f64> {
    all.iter()
        .filter(|s| s.name == SCHEDULER_TURN_AT)
        .map(|s| s.value)
        .collect()
}

#[test_id(tt7k2mx)]
#[test]
fn a_committed_turn_pushes_its_clock_time_in_epoch_seconds() {
    let cap = Capture::start();
    let mut r = rig(&cap.addr);
    r.turn("a", 5_000);
    assert_eq!(turn_times(&cap, 1), [(START_MS + 5_000) as f64 / 1e3]);
}

#[test_id(tt7k2my)]
#[test]
fn a_turn_whose_commit_is_refused_pushes_nothing() {
    let cap = Capture::start();
    let mut r = rig(&cap.addr);
    r.journal.refuse_next("commit");
    r.turn("refused", 5_000);
    r.turn("accepted", 7_000);
    assert_eq!(
        turn_times(&cap, 1),
        [(START_MS + 12_000) as f64 / 1e3],
        "only the committed turn, and the pushes are in order"
    );
}

/// One whole HTTP request as the pusher wrote it.
fn read_request(c: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = c.read(&mut chunk).unwrap();
        buf.extend_from_slice(&chunk[..n]);
        let Some(head) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let text = String::from_utf8_lossy(&buf[..head]).to_lowercase();
        let len: usize = text
            .split("content-length: ")
            .nth(1)
            .and_then(|r| r.split("\r\n").next())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if n == 0 || buf.len() >= head + 4 + len {
            return buf;
        }
    }
}

/// Forwards each push to `to`, except the first of the turn series, which it closes unanswered.
fn drops_the_first_turn_push(to: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let mut dropped = false;
        for client in listener.incoming() {
            let Ok(mut client) = client else { break };
            let request = read_request(&mut client);
            let is_turn = String::from_utf8_lossy(&request).contains(SCHEDULER_TURN_AT);
            if is_turn && !std::mem::replace(&mut dropped, true) {
                continue;
            }
            let mut upstream = TcpStream::connect(&to).unwrap();
            upstream.write_all(&request).unwrap();
            let mut reply = Vec::new();
            upstream.read_to_end(&mut reply).unwrap();
            client.write_all(&reply).unwrap();
        }
    });
    addr
}

#[test_id(tt7k2mz)]
#[test]
fn after_a_push_the_sink_failed_the_next_committed_turn_pushes_its_own_time() {
    let cap = Capture::start();
    let mut r = rig(&drops_the_first_turn_push(cap.addr.clone()));
    r.turn("lost", 5_000);
    r.turn("next", 7_000);
    assert_eq!(turn_times(&cap, 1), [(START_MS + 12_000) as f64 / 1e3]);
}

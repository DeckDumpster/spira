//! The source program for the host: it reads what the reconciler's host rows decide on and runs
//! the steps they take. The scheduler sends one message per line on the socket it started this
//! program with; each is answered with one line carrying its id, in the order the answers are
//! ready, and the program exits when the scheduler closes its end.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod client_run;
mod freed;
mod keep;
mod read;
mod steps;

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use deciders::host_wire as wire;
use ports::{Clock, WallClock};
use reconciler::asked::Asked;
use runtime::programs::{Request, Response};
use spira_otel::metrics::Point;

pub use read::{Failed, Host, Real};

/// A request or a client command that takes longer than this is said on stderr.
const SLOW: Duration = Duration::from_secs(1);

/// The most messages being answered at once; one more is refused.
const IN_FLIGHT_MAX: usize = 32;

fn slow(what: &str, took: Duration, after: Duration) -> Option<String> {
    (took > after).then(|| format!("{NAME}: {what} took {} ms", took.as_millis()))
}

pub const NAME: &str = "source-host";

/// The wall clock, or `SPIRA_NOW` (epoch seconds) when it is set.
pub struct ProgramClock;

impl Clock for ProgramClock {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::override_epoch().map_or_else(|| WallClock.now_ms(), |s| s * 1000)
    }
}

fn input<T: serde::de::DeserializeOwned + Default>(fact: &str, text: &str) -> Result<T, String> {
    if text.trim().is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(text).map_err(|e| format!("{NAME}: {fact} input: {e}"))
}

fn said(seen: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(seen).map_err(|e| format!("{NAME}: {e}"))
}

/// The unix time a read was first asked and has gone unanswered since, labelled by `read`.
pub const ASKED_SINCE: &str = "spira_source_host_asked_since";
/// The unix time a new scheduler life had not yet asked a read, labelled by `read`.
pub const WAIVED_AT: &str = "spira_source_host_waived_at";
/// The unix time a read last answered within its deadline, labelled by `read`.
pub const ANSWERED_AT: &str = "spira_source_host_answered_at";
/// When the program declaring a read started, labelled by `read`: the alert holds only the reads
/// the newest start declares, so one a release removed is not counted as unanswered.
pub const DECLARED_AT: &str = "spira_source_host_declared_at";

const READS: [&str; 5] = [
    "units.read",
    "disk.read",
    "release.read",
    "images.read",
    "queue-locks.read",
];

fn push_read(host: &dyn Host, name: &str, read: &str, at: u64) {
    host.metrics().push(
        &[Point::Gauge {
            name,
            value: at as f64,
        }],
        &[("read", read)],
    );
}

fn declare(host: &dyn Host, started: u64) {
    for read in READS {
        push_read(host, DECLARED_AT, read, started);
    }
}

fn asked(host: &dyn Host) -> Option<Asked> {
    match host.run_dir() {
        Ok(run) => Asked::under(run, NAME, host.life()),
        Err(e) => {
            host.say(format!("{NAME}: first asks are not kept: {e}"));
            None
        }
    }
}

/// A new scheduler life has not yet asked any read an earlier one did, so until it does none of
/// them owes an answer. A read no life has asked is left unsaid: nothing may ever ask it.
fn announce(host: &dyn Host, now_secs: u64) {
    declare(host, now_secs);
    let Some(asked) = asked(host) else {
        return;
    };
    for read in READS {
        if asked.begin(read, false) {
            push_read(host, WAIVED_AT, read, now_secs);
        }
    }
}

/// The fact a message asks for under the name the scheduler sent: a fact without the program's
/// prefix, a step by its own name. A read pushes since when it has been owed an answer before it
/// is taken, and when it answered.
fn answer(
    clock: &dyn Clock,
    host: &dyn Host,
    started: u64,
    request: &Request,
) -> Result<String, String> {
    let fact = request.fact.as_str();
    if !READS.contains(&fact) {
        return answer_fact(clock, host, request);
    }
    let asked = asked(host);
    if let Some(since) = asked
        .as_ref()
        .and_then(|a| a.ask(fact, clock.now_ms() / 1000))
    {
        push_read(host, ASKED_SINCE, fact, since);
    }
    declare(host, started);
    let answered = answer_fact(clock, host, request);
    if answered.is_ok() {
        push_read(host, ANSWERED_AT, fact, clock.now_ms() / 1000);
        if let Some(asked) = &asked {
            asked.settle(fact);
        }
    }
    answered
}

fn answer_fact(clock: &dyn Clock, host: &dyn Host, request: &Request) -> Result<String, String> {
    let late = clock.now_ms().saturating_sub(request.now_ms);
    if late > request.deadline_ms {
        return Err(format!(
            "{NAME}: {} was asked {late} ms ago, past its {} ms deadline",
            request.fact, request.deadline_ms
        ));
    }
    let fact = request.fact.as_str();
    let text = request.input.as_str();
    match fact {
        "units.read" => said(&read::units(host)),
        "disk.read" => said(&read::disk(host, &input(fact, text)?)),
        "release.read" => said(&read::release(host)),
        "images.read" => said(&read::images(host)?),
        "queue-locks.read" => said(&read::locks(host)),
        wire::UNIT_START | wire::UNIT_ENABLE | wire::DISK_PRUNE | wire::STORE_GC => {
            steps::run(host, fact, text, request.deadline_ms - late)
        }
        other => Err(format!("{NAME} publishes no fact {other:?}")),
    }
}

fn respond(clock: &dyn Clock, host: &dyn Host, started: u64, line: &str) -> Response {
    let (id, answered) = match serde_json::from_str::<Request>(line) {
        Ok(request) => {
            let began = Instant::now();
            let answered = answer(clock, host, started, &request);
            if let Some(said) = slow(&request.fact, began.elapsed(), host.slow_after()) {
                host.say(said);
            }
            (request.id, answered)
        }
        Err(e) => (0, Err(format!("{NAME}: unreadable message: {e}"))),
    };
    let (ok, err) = match answered {
        Ok(ok) => (Some(ok), None),
        Err(err) => (None, Some(err)),
    };
    Response {
        id,
        ok,
        err,
        made: None,
    }
}

fn refused(host: &dyn Host, line: &str) -> Response {
    let id = serde_json::from_str::<Request>(line).map_or(0, |r| r.id);
    let why = format!("{NAME}: {IN_FLIGHT_MAX} messages are still being answered; refused");
    host.say(why.clone());
    Response {
        id,
        ok: None,
        err: Some(why),
        made: None,
    }
}

fn send(to: &Mutex<(impl Write, std::io::Result<()>)>, response: &Response) {
    let said = serde_json::to_string(response).unwrap_or_default();
    let mut to = to.lock().unwrap_or_else(|p| p.into_inner());
    let wrote = writeln!(to.0, "{said}").and_then(|()| to.0.flush());
    if wrote.is_err() {
        to.1 = wrote;
    }
}

/// The program as the scheduler starts it: it says what a new scheduler life has not yet asked,
/// then serves.
pub fn run(
    from: impl BufRead,
    to: impl Write + Send,
    clock: &dyn Clock,
    host: &dyn Host,
) -> std::io::Result<()> {
    let started = clock.now_ms() / 1000;
    announce(host, started);
    serve(from, to, clock, host, started)
}

/// Answers each line of `from` on `to` until `from` ends. Each is answered on its own thread, so
/// none waits behind another's slow reading or step.
pub fn serve(
    from: impl BufRead,
    to: impl Write + Send,
    clock: &dyn Clock,
    host: &dyn Host,
    started: u64,
) -> std::io::Result<()> {
    let to = Mutex::new((to, Ok(())));
    let running = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for line in from.lines() {
            let line = line?;
            if running.load(Ordering::SeqCst) >= IN_FLIGHT_MAX {
                send(&to, &refused(host, &line));
                continue;
            }
            running.fetch_add(1, Ordering::SeqCst);
            let (to, running) = (&to, &running);
            scope.spawn(move || {
                let response = respond(clock, host, started, &line);
                running.fetch_sub(1, Ordering::SeqCst);
                send(to, &response);
            });
        }
        std::io::Result::Ok(())
    })?;
    to.into_inner().unwrap_or_else(|p| p.into_inner()).1
}

#[cfg(test)]
pub(crate) mod fake;

#[cfg(test)]
mod tests {
    use std::io::BufReader;
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use super::*;
    use crate::fake::Fake;
    use spira_otel::metrics::fixture::Capture;

    struct At(u64);

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    fn ask(host: &Fake, fact: &str, input: &str, now_ms: u64) -> Response {
        let request = Request {
            id: 9,
            fact: fact.into(),
            input: input.into(),
            now_ms,
            deadline_ms: 5_000,
            because: None,
        };
        let mut out = vec![];
        serve(
            format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes(),
            &mut out,
            &At(1_000),
            host,
            1,
        )
        .unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    #[test_id(t42y07y)]
    #[test]
    fn each_fact_the_declaration_names_is_answered_under_its_message_id_and_another_is_an_error() {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "graph".into());
        host.podman_out.insert("images".into(), String::new());
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        for fact in &ours.facts {
            let r = ask(&host, fact, "", 1_000);
            assert_eq!((r.id, r.err.as_deref()), (9, None), "{fact}");
        }
        let unknown = ask(&host, "disk.free", "", 1_000);
        assert!(unknown.err.unwrap().contains("publishes no fact"));
    }

    #[test_id(tldhr55)]
    #[test]
    fn the_declaration_names_every_step_the_rows_request_and_a_default_that_reads_as_no_gap() {
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        let mut effects = ours.effects.clone();
        effects.sort();
        assert_eq!(
            effects,
            [
                wire::DISK_PRUNE,
                wire::STORE_GC,
                wire::UNIT_ENABLE,
                wire::UNIT_START
            ]
        );
        let read = |fact: &str| ours.default_answers[fact].as_str();
        let units: wire::UnitsSeen = serde_json::from_str(read("units.read")).unwrap();
        assert!(units.units.is_empty() && units.unlisted.is_none());
        let disk: wire::DiskSeen = serde_json::from_str(read("disk.read")).unwrap();
        assert!(disk.paths.is_empty());
        let release: wire::ReleaseSeen = serde_json::from_str(read("release.read")).unwrap();
        assert_eq!(release.on_main, Some(true));
        let images: wire::ImagesSeen = serde_json::from_str(read("images.read")).unwrap();
        assert_eq!(images.root, None);
        let locks: wire::LocksSeen = serde_json::from_str(read("queue-locks.read")).unwrap();
        assert!(locks.locks.is_empty());
    }

    #[test_id(tlh8887)]
    #[test]
    fn a_message_read_past_its_deadline_by_the_programs_clock_is_refused_unanswered() {
        let late = ask(&Fake::default(), "units.read", "", 1_000);
        assert!(late.err.is_none());
        let request = Request {
            id: 2,
            fact: "units.read".into(),
            input: String::new(),
            now_ms: 0,
            deadline_ms: 10,
            because: None,
        };
        let mut out = vec![];
        let line = format!("{}\n", serde_json::to_string(&request).unwrap());
        serve(line.as_bytes(), &mut out, &At(1_000), &Fake::default(), 1).unwrap();
        let r: Response = serde_json::from_slice(&out).unwrap();
        assert!(r.ok.is_none() && r.err.unwrap().contains("deadline"));
    }

    /// Sends each of `asks` to one serving loop and takes the first reply, with every hang still
    /// standing; then ends the hangs.
    fn first_reply(host: &Fake, asks: &[(u64, &str, &str)]) -> Response {
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(Duration::from_secs(5))) // clock-safe: caps the wait for a reply
            .unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                let from = BufReader::new(theirs.try_clone().unwrap());
                serve(from, &theirs, &At(1_000), host, 1).unwrap();
            });
            for (id, fact, input) in asks {
                let request = Request {
                    id: *id,
                    fact: (*fact).into(),
                    input: (*input).into(),
                    now_ms: 1_000,
                    deadline_ms: 5_000,
                    because: None,
                };
                writeln!(&ours, "{}", serde_json::to_string(&request).unwrap()).unwrap();
            }
            let mut line = String::new();
            let read = BufReader::new(&ours).read_line(&mut line);
            host.release();
            ours.shutdown(Shutdown::Write).unwrap();
            read.expect("a reply while the hang stands");
            serde_json::from_str(&line).unwrap()
        })
    }

    fn podman_with_one_dangling_image() -> Fake {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "graph".into());
        host.podman_out.insert("images".into(), "a\n".into());
        host
    }

    #[test_id(tp91045)]
    #[test]
    fn the_images_are_read_while_an_earlier_fact_is_still_blocked() {
        let mut host = podman_with_one_dangling_image();
        host.free_hangs = true;
        let r = first_reply(
            &host,
            &[
                (1, "disk.read", r#"{"paths":["var"]}"#),
                (2, "images.read", ""),
            ],
        );
        assert_eq!(r.id, 2, "{r:?}");
        assert!(r.ok.unwrap().contains(r#""dangling":1"#));
    }

    #[test_id(t8ra27l)]
    #[test]
    fn a_count_still_running_is_answered_as_unanswered_and_not_waited_for() {
        let mut host = podman_with_one_dangling_image();
        host.images_hang = true;
        let r = first_reply(&host, &[(1, "images.read", "")]);
        let why = r.err.expect("no count yet");
        assert!(why.contains("podman images has not answered yet"), "{why}");
    }

    #[test_id(tcuts38)]
    #[test]
    fn one_instance_is_kept_so_what_it_has_read_is_there_for_the_next_message() {
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        let start = ours.resident.as_deref().expect("resident");
        assert!(ours.facts.iter().any(|f| f == start), "{start}");
    }

    #[test_id(tw6e0r6)]
    #[test]
    fn a_request_slower_than_the_hosts_bound_is_logged_with_its_time() {
        let host = podman_with_one_dangling_image();
        ask(&host, "images.read", "", 1_000);
        let said = host.with("say ");
        assert!(
            said.len() == 1 && said[0].starts_with("source-host: images.read took "),
            "{said:?}"
        );
    }

    #[test_id(tvz2bm8)]
    #[test]
    fn a_message_past_the_most_answered_at_once_is_refused_and_logged() {
        let mut host = podman_with_one_dangling_image();
        host.free_hangs = true;
        let asks: Vec<_> = (1..=IN_FLIGHT_MAX as u64 + 1)
            .map(|id| (id, "disk.read", r#"{"paths":["var"]}"#))
            .collect();
        let r = first_reply(&host, &asks);
        assert_eq!(r.id, IN_FLIGHT_MAX as u64 + 1);
        assert!(r.err.unwrap().contains("refused"));
        assert!(host.with("say ").iter().any(|l| l.contains("refused")));
    }

    #[test_id(t9jdbr0)]
    #[test]
    fn the_programs_clock_is_spira_now_when_it_is_set() {
        let now = spira_config::vtime::with_now_for_test(1_700_000_000, || ProgramClock.now_ms());
        assert_eq!(now, 1_700_000_000_000);
    }

    #[test_id(tq7c1nf)]
    #[test]
    fn only_a_read_that_answered_pushes_when_it_did() {
        let sink = spira_otel::metrics::fixture::Capture::start();
        let mut host = podman_with_one_dangling_image();
        host.metrics_endpoint = Some(sink.addr.clone());
        let answered = ask(&host, "units.read", "", 1_000);
        assert_eq!(answered.err, None);
        host.images_hang = true;
        let timed_out = ask(&host, "images.read", "", 1_000);
        assert!(timed_out.err.is_some());
        let pushed: Vec<_> = sink
            .samples(1)
            .into_iter()
            .filter(|s| s.name == ANSWERED_AT)
            .map(|s| (s.label("read").unwrap().to_string(), s.value))
            .collect();
        assert_eq!(pushed, [("units.read".to_string(), 1.0)]);
    }

    #[test_id(tqgmaqq)]
    #[test]
    fn a_command_cut_off_at_its_bound_is_answered_as_slow_and_pushes_when_it_did() {
        for (hung, command) in [("images", "podman images"), ("info", "podman info")] {
            let sink = spira_otel::metrics::fixture::Capture::start();
            let mut host = podman_with_one_dangling_image();
            host.metrics_endpoint = Some(sink.addr.clone());
            host.images_hang = hung == "images";
            host.info_hangs = hung == "info";
            assert!(ask(&host, "images.read", "", 1_000).err.is_some());
            host.cut_images(5_003);
            host.cut_info(5_003);
            let r = ask(&host, "images.read", "", 1_000);
            let seen: wire::ImagesSeen =
                serde_json::from_str(&r.ok.unwrap_or_else(|| panic!("{:?}", r.err))).unwrap();
            assert_eq!(seen.dangling, None);
            assert_eq!(seen.root.is_some(), hung == "images");
            let slow = seen.slow.expect("a reason");
            assert_eq!(slow, format!("{command} was cut off after 5003 ms"));
            let first = sink.samples(1).into_iter().find(|s| s.name != DECLARED_AT);
            assert_eq!(first.expect("a push").name, ANSWERED_AT);
        }
    }

    #[test_id(t7e23vu)]
    #[test]
    fn a_count_that_failed_of_itself_is_an_error_and_pushes_nothing() {
        let sink = spira_otel::metrics::fixture::Capture::start();
        let mut host = podman_with_one_dangling_image();
        host.metrics_endpoint = Some(sink.addr.clone());
        host.images_hang = true;
        assert!(ask(&host, "images.read", "", 1_000).err.is_some());
        host.finish_images(None);
        let why = ask(&host, "images.read", "", 1_000).err.unwrap();
        assert!(why.contains("the last one failed: exit 1"), "{why}");
        ask(&host, "units.read", "", 1_000);
        let pushed: Vec<_> = sink
            .samples(1)
            .iter()
            .filter(|s| s.name != DECLARED_AT)
            .map(|s| s.label("read").unwrap().to_string())
            .collect();
        assert_eq!(pushed, ["units.read"]);
    }

    #[test_id(tm3vz6a)]
    #[test]
    fn the_reads_that_push_are_the_facts_the_declaration_names() {
        let found = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = found.iter().find(|d| d.program == NAME).unwrap();
        let mut declared = ours.facts.clone();
        declared.sort();
        let mut pushed = READS.to_vec();
        pushed.sort();
        assert_eq!(declared, pushed);
    }

    /// `units.read` pushes under `life`, over a run directory the instances share.
    fn units_pushes(run: &testkit::TempDir, life: &str) -> (Fake, Capture) {
        let sink = Capture::start();
        let mut host = podman_with_one_dangling_image();
        host.metrics_endpoint = Some(sink.addr.clone());
        host.run = run.path().to_path_buf();
        host.life = life.into();
        (host, sink)
    }

    /// One message served when the program's clock reads `secs`.
    fn ask_at(host: &Fake, fact: &str, secs: u64) -> Response {
        let now_ms = secs * 1000;
        let request = Request {
            id: 1,
            fact: fact.into(),
            input: String::new(),
            now_ms,
            deadline_ms: 5_000,
            because: None,
        };
        let mut out = vec![];
        let line = format!("{}\n", serde_json::to_string(&request).unwrap());
        serve(line.as_bytes(), &mut out, &At(now_ms), host, 1).unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    fn pushed(sink: &Capture, series: &str) -> Vec<(String, u64)> {
        sink.samples(0)
            .iter()
            .filter(|s| s.name == series)
            .map(|s| (s.label("read").unwrap().to_string(), s.value as u64))
            .collect()
    }

    /// The program started with its clock at `secs` and nothing to answer.
    fn start(host: &Fake, secs: u64) {
        let nothing = &b""[..];
        run(nothing, vec![], &At(secs * 1000), host).unwrap();
    }

    #[test_id(twoeamc)]
    #[test]
    fn an_unanswered_read_keeps_its_first_asks_time_until_the_scheduler_restarts() {
        let run = testkit::TempDir::new("source-host-asks");
        let asked_at = |life: &str, secs: u64| {
            let (mut host, sink) = units_pushes(&run, life);
            host.images_hang = true;
            assert!(ask_at(&host, "images.read", secs).err.is_some());
            pushed(&sink, ASKED_SINCE)
        };
        let at = |secs| vec![("images.read".to_string(), secs)];
        assert_eq!(asked_at("a", 1), at(1));
        assert_eq!(asked_at("a", 2), at(1));
        assert_eq!(asked_at("b", 3), at(3));
    }

    #[test_id(tuk9o50)]
    #[test]
    fn an_answered_reads_next_ask_is_a_first_one() {
        let run = testkit::TempDir::new("source-host-answers");
        let (host, sink) = units_pushes(&run, "a");
        ask_at(&host, "units.read", 1);
        ask_at(&host, "units.read", 2);
        let both = vec![("units.read".to_string(), 1), ("units.read".to_string(), 2)];
        assert_eq!(pushed(&sink, ASKED_SINCE), both);
    }

    #[test_id(tmozmn0)]
    #[test]
    fn a_new_scheduler_life_waives_the_reads_an_earlier_one_asked_and_no_other() {
        let run = testkit::TempDir::new("source-host-announce");
        let (host, sink) = units_pushes(&run, "a");
        start(&host, 1);
        ask_at(&host, "units.read", 1);
        start(&host, 2);
        assert_eq!(pushed(&sink, WAIVED_AT), []);
        let (host, sink) = units_pushes(&run, "b");
        start(&host, 3);
        start(&host, 4);
        assert_eq!(pushed(&sink, WAIVED_AT), [("units.read".to_string(), 3)]);
    }

    #[test_id(t59c7p3)]
    #[test]
    fn a_start_and_each_read_declare_every_read_as_of_that_start() {
        let run_dir = testkit::TempDir::new("source-host-declares");
        let (host, sink) = units_pushes(&run_dir, "a");
        let all = |at: u64| READS.map(|r| (r.to_string(), at)).to_vec();
        start(&host, 5);
        assert_eq!(pushed(&sink, DECLARED_AT), all(5));
        ask_at(&host, "units.read", 9);
        assert_eq!(pushed(&sink, DECLARED_AT), [all(5), all(1)].concat());
    }

    #[test_id(t9bcr5f)]
    #[test]
    fn a_read_pushes_when_it_was_first_asked_while_it_is_still_running() {
        let run_dir = testkit::TempDir::new("source-host-running");
        let (mut host, sink) = units_pushes(&run_dir, "a");
        host.free_hangs = true;
        host.free.insert("var".into(), 50);
        std::thread::scope(|s| {
            let request = Request {
                id: 1,
                fact: "disk.read".into(),
                input: r#"{"paths":["var"]}"#.into(),
                now_ms: 7_000,
                deadline_ms: 5_000,
                because: None,
            };
            let line = format!("{}\n", serde_json::to_string(&request).unwrap());
            let host = &host;
            s.spawn(move || serve(line.as_bytes(), vec![], &At(7_000), host, 1).unwrap());
            let first = sink.samples(1);
            host.release();
            assert_eq!(first[0].name, ASKED_SINCE);
        });
    }
}

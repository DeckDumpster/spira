//! The `unit-run` program's verbs.

use crate::store_unit;
use crate::timers;
use crate::watch;
use crate::{
    accounting_dropin_path, ensure_io_accounting, io_controller_available, own_controllers_file,
    written_ids, Backlog, Proc, Record, Triggers, FAMILY,
};
use spira_pub::costs::{Costs, Used};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::Duration;

struct Spawn;
impl Proc for Spawn {
    fn run(&self, argv: &[&str]) -> Result<String, String> {
        let out = spira_config::bounded::bounded(argv[0])
            .args(&argv[1..])
            .output()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        if !out.status.success() {
            return Err(format!(
                "{}: {}",
                argv[0],
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

fn push_metrics(sink: &spira_otel::metrics::MetricsSink, r: &Record) {
    use spira_otel::metrics::Point;
    let unit = watch::metric_unit(&r.unit);
    let mut points = vec![Point::Count {
        name: "spira_unit_runs",
        value: 1,
    }];
    if let Some(s) = r.started_us.filter(|_| r.result != watch::UNKNOWN) {
        points.push(Point::Seconds {
            name: "spira_unit_run_seconds",
            value: r.ended_us.saturating_sub(s) as f64 / 1e6,
        });
    }
    sink.push(&points, &[("unit", &unit), ("result", &r.result)]);
}

/// How far back a restarted listener looks for the invocations it already stored and the run it
/// last saw end. Longer than any catch-up overlap, short enough to export in one read.
const RESUME_SECS: u64 = 2 * 3600;
const RETRY: Duration = Duration::from_secs(10);
const BACKLOG_MAX: usize = 20_000;

/// The family's recent rows from the store. The listener does not start without them: a resume
/// read that failed would store every overlapping run twice.
fn resume_rows(endpoint: Option<&str>, family: &str, now: u64) -> Vec<serde_json::Value> {
    loop {
        let read = tsd::store::Reader::new(endpoint)
            .and_then(|r| r.rows_or_empty(family, now.saturating_sub(RESUME_SECS)));
        match read {
            Ok(rows) => return rows,
            Err(e) => {
                eprintln!(
                    "unit-run watch: resume read refused: {e}; retrying in {}s",
                    RETRY.as_secs()
                );
                std::thread::sleep(RETRY);
            }
        }
    }
}

const POLL: Duration = Duration::from_secs(15);
const MARK_REFRESH_SECS: u64 = RESUME_SECS / 2;

fn start_fields(m: &watch::Started, instance: &str) -> Vec<(String, serde_json::Value)> {
    vec![
        ("unit".into(), m.unit.clone().into()),
        ("invocation_id".into(), m.invocation_id.clone().into()),
        (
            "started_at".into(),
            tsd::iso_utc(m.started_us / 1_000_000).into(),
        ),
        ("instance".into(), instance.into()),
    ]
}

/// How long the broker has to take the ends just published before they are offered again.
const TAKEN_WITHIN: Duration = Duration::from_secs(2);

/// How many of the owed values go to the broker before it is waited on; under the publisher's
/// queue, which a backlog of clearings would overrun.
const BATCH: usize = 256;
/// The most each retained value takes to arrive when they are read back.
const READ_WITHIN: Duration = Duration::from_secs(5);

/// Each unit's last end, published retained and cleared once a one-off unit is gone; `bus` of
/// `None` publishes nothing.
#[derive(Default)]
struct Ends {
    bus: Option<spira_pub::Publisher>,
    /// Ends (`None`: a clearing) the broker has not taken, by topic.
    owed: BTreeMap<String, Option<spira_pub::units::Ran>>,
    /// The start of the newest run said of each unit, so an older run recorded late does not
    /// replace it.
    newest: HashMap<String, u64>,
}

impl Ends {
    fn new(bus: Option<spira_pub::Publisher>) -> Ends {
        Ends {
            bus,
            ..Ends::default()
        }
    }

    fn hear(&mut self, r: &Record) {
        let ran = spira_pub::units::Ran {
            unit: r.unit.clone(),
            result: r.result.clone(),
            exit_code: r.exit_code.clone(),
            exit_status: r.exit_status,
            ended_at: crate::stamp(r.ended_us),
            invocation_id: r.invocation_id.clone(),
        };
        self.owe(r.started_us.unwrap_or(r.ended_us), ran);
    }

    /// Owes again what the store holds: an end the broker never took outlives no listener.
    fn recall(&mut self, rows: &[serde_json::Value]) {
        for row in rows {
            if let Some((started_us, ran)) = stored_end(row) {
                self.owe(started_us, ran);
            }
        }
    }

    fn owe(&mut self, started_us: u64, ran: spira_pub::units::Ran) {
        if self.newest.get(&ran.unit).is_some_and(|n| *n > started_us) {
            return;
        }
        let kept_us = u64::from(spira_pub::units::KEPT_SECS) * 1_000_000;
        self.newest.retain(|_, n| *n + kept_us > started_us);
        self.newest.insert(ran.unit.clone(), started_us);
        self.owed
            .insert(spira_pub::units::topic(&ran.unit), Some(ran));
    }

    /// Owes the clearing of a unit that is gone, if its name will never be said again.
    fn withdraw(&mut self, unit: &str) {
        if spira_pub::units::one_off(unit) {
            self.owed.insert(spira_pub::units::topic(unit), None);
        }
    }

    /// Owes the clearing of every retained end of a one-off unit that `loaded` does not list.
    /// The values are read before the manager is asked, so a unit that ends in between is listed
    /// or has no value yet.
    fn sweep(
        &mut self,
        loaded: impl FnOnce() -> Result<Vec<watch::Loaded>, String>,
    ) -> Result<(), String> {
        let Some(bus) = self.bus.as_ref() else {
            return Ok(());
        };
        let client_id = format!("unit-run-sweep-{}", std::process::id());
        let held = spira_pub::snapshot(bus.socket(), "unit/+/ran", &client_id, READ_WITHIN)?;
        let listed: BTreeSet<String> = loaded()?
            .iter()
            .map(|u| spira_pub::units::topic(&u.name))
            .collect();
        for topic in held.keys().filter(|t| !listed.contains(*t)) {
            if let Some(unit) = spira_pub::units::unit_of(topic) {
                self.withdraw(unit);
            }
        }
        Ok(())
    }

    /// A broker that does not take it is offered the whole again at the next end.
    fn say_costs(&self, costs: &Costs) {
        if let Some(bus) = self.bus.as_ref() {
            let payload = serde_json::json!(costs);
            // A publisher logs its own failures.
            let _ = bus.publish(
                spira_pub::Class::State,
                spira_pub::topics::UNIT_COSTS,
                &payload,
            );
        }
    }

    /// Publishes what is owed, keeping each value until the broker has taken it.
    fn say(&mut self) {
        let Some(bus) = self.bus.as_ref() else {
            return;
        };
        while !self.owed.is_empty() {
            let batch: Vec<String> = self.owed.keys().take(BATCH).cloned().collect();
            // A publisher logs its own failures.
            let queued = batch.iter().try_for_each(|topic| match &self.owed[topic] {
                Some(ran) => {
                    let payload = serde_json::json!(ran);
                    let kept = spira_pub::units::KEPT_SECS;
                    bus.publish_expiring(spira_pub::Class::State, topic, &payload, kept)
                }
                None => bus.clear(topic),
            });
            if queued.and(bus.flush(TAKEN_WITHIN)).is_err() {
                return;
            }
            for topic in &batch {
                self.owed.remove(topic);
            }
        }
    }
}

fn since_epoch(us: u64) -> i64 {
    i64::try_from(us / 1_000_000).unwrap_or(i64::MAX)
}

fn stored_cost(row: &serde_json::Value) -> Option<(String, i64, Used)> {
    let count = |k: &str| row.get(k).and_then(|v| v.as_u64());
    let ended = tsd::parse_ts(row.get("ended_at")?.as_str()?)?;
    Some((
        row.get("unit")?.as_str()?.to_string(),
        i64::try_from(ended).ok()?,
        Used::of(
            count("cpu_usec"),
            count("io_read_bytes"),
            count("io_write_bytes"),
        ),
    ))
}

fn stored_end(row: &serde_json::Value) -> Option<(u64, spira_pub::units::Ran)> {
    let text = |k: &str| row.get(k).and_then(|v| v.as_str()).map(String::from);
    let us = |k: &str| tsd::parse_ts(&text(k)?).map(|s| s.saturating_mul(1_000_000));
    let ran = spira_pub::units::Ran {
        unit: text("unit")?,
        result: text("result")?,
        exit_code: text("exit_code"),
        exit_status: row.get("exit_status").and_then(|v| v.as_i64()),
        ended_at: text("ended_at")?,
        invocation_id: text("invocation_id")?,
    };
    Some((us("started_at").or_else(|| us("ended_at"))?, ran))
}

/// The listener's state: what it has stored, what the store still owes, and the manager it reads.
struct Watcher {
    conn: crate::dbus::Conn,
    tracker: watch::Tracker,
    seen: std::collections::BTreeSet<String>,
    store: tsd::store::Pusher,
    family: String,
    rows: Backlog,
    marks: Backlog,
    triggers: Triggers<'static>,
    metrics: spira_otel::metrics::MetricsSink,
    instance: String,
    store_unit: String,
    marked_at: u64,
    ends: Ends,
    costs: Costs,
    /// The installed timers whose next elapse is pushed on each run end.
    timers: [String; 3],
    clock: fn() -> timers::Now,
    /// Whether the ends left retained for units already gone are still to be cleared.
    sweep_due: bool,
}

impl Watcher {
    /// Arms on the manager and records what happened while nobody listened: runs still going are
    /// adopted, runs the manager still lists as ended are recorded, and runs stored as started
    /// that the manager has dropped are recorded with the end it can observe.
    fn begin(
        conn: crate::dbus::Conn,
        endpoint: Option<&str>,
        family: &str,
        (instance, store_unit): (&str, &str),
        (resume, marks): (&[serde_json::Value], &[serde_json::Value]),
        proc: &'static dyn Proc,
        ends: Ends,
    ) -> Result<Watcher, String> {
        let mut conn = conn;
        watch::arm(&mut conn)?;
        let now_us = || spira_config::vtime::now_epoch().saturating_mul(1_000_000);
        let since = watch::last_ended_us(resume)
            .unwrap_or_else(|| now_us().saturating_sub(RESUME_SECS * 1_000_000));
        let mut w = Watcher {
            conn,
            tracker: watch::Tracker::new(since),
            seen: written_ids(resume),
            store: tsd::store::Pusher::new(endpoint.map(String::from)),
            family: family.into(),
            rows: Backlog::new(BACKLOG_MAX),
            marks: Backlog::new(BACKLOG_MAX),
            triggers: Triggers::new(proc),
            metrics: spira_otel::metrics::MetricsSink::new(
                endpoint,
                "spira-unit-run",
                Duration::from_secs(2),
            ),
            instance: instance.into(),
            store_unit: store_unit.into(),
            marked_at: spira_config::vtime::now_epoch(),
            ends,
            costs: Costs::listening_since(since_epoch(
                now_us().saturating_sub(RESUME_SECS * 1_000_000),
            )),
            timers: spira_config::unit::shipped_timers(instance),
            clock: timers::now,
            sweep_due: true,
        };
        w.ends.recall(resume);
        for row in resume {
            if let Some((unit, ended, used)) = stored_cost(row) {
                w.costs.add(&unit, ended, used);
            }
        }
        w.ends.say_costs(&w.costs);
        let caught = watch::catch_up(&mut w.conn, &mut w.tracker, now_us)?;
        w.record_all(caught);
        let gone = watch::orphans(marks, &w.seen, &w.tracker.live_invocations(), now_us());
        w.record_all(gone);
        w.mark_starts();
        w.flush();
        w.push_state();
        Ok(w)
    }

    fn record_all(&mut self, records: Vec<Record>) {
        let mut recorded = false;
        for r in records {
            if !self.seen.insert(r.invocation_id.clone()) {
                continue;
            }
            recorded = true;
            self.ends.hear(&r);
            self.ends.say();
            self.costs.add(
                &r.unit,
                since_epoch(r.ended_us),
                Used::of(r.cpu_usec, r.io_read_bytes, r.io_write_bytes),
            );
            let trig = self.triggers.of(&r.unit);
            let fields = crate::record_fields(&r, trig.as_deref(), &self.instance);
            let (dropped, stored) = self.rows.offer(
                &self.store,
                &self.family,
                tsd::iso_utc(spira_config::vtime::now_epoch()),
                fields,
            );
            if dropped {
                eprintln!("unit-run watch: backlog full ({BACKLOG_MAX}) while the store refuses rows; dropped the oldest");
            }
            if let Err(e) = stored {
                eprintln!("unit-run watch: {} row(s) held: {e}", self.rows.len());
            }
            push_metrics(&self.metrics, &r);
        }
        // Once a batch: a catch-up of many runs would push the same reading many times.
        if recorded {
            self.ends.say_costs(&self.costs);
            self.push_state();
        }
    }

    /// One post, so a stalled store costs one deadline however many series there are.
    fn push_state(&mut self) {
        let at = std::time::SystemTime::now();
        let mut series: Vec<_> = timers::next_elapses(&mut self.conn, &self.timers, (self.clock)())
            .into_iter()
            .map(|(unit, value)| spira_otel::metrics::Series {
                name: "spira_timer_next_elapse_at".into(),
                value,
                labels: vec![("unit".into(), unit.into())],
                at,
            })
            .collect();
        if let Some(r) = store_unit::read(&mut self.conn, &self.store_unit) {
            series.extend(store_unit::series(&self.store_unit, &r, at));
        }
        if !series.is_empty() {
            // Fire-and-forget: the next push reads the state anew and sends it again.
            let _ = self.metrics.try_push_series(&series);
        }
    }

    fn mark_starts(&mut self) {
        for m in self.tracker.take_started() {
            let fields = start_fields(&m, &self.instance);
            let (_, stored) = self.marks.offer(
                &self.store,
                &started_family(&self.family),
                tsd::iso_utc(spira_config::vtime::now_epoch()),
                fields,
            );
            if let Err(e) = stored {
                eprintln!(
                    "unit-run watch: {} start marker(s) held: {e}",
                    self.marks.len()
                );
            }
        }
    }

    /// Clears, once per start, what nobody cleared: it follows the stored ends, so none of them
    /// is published over a clearing.
    fn sweep(&mut self) {
        if !self.sweep_due || !self.ends.owed.is_empty() {
            return;
        }
        match self.ends.sweep(|| watch::loaded_units(&mut self.conn)) {
            Ok(()) => {
                self.sweep_due = false;
                self.ends.say();
            }
            Err(e) => eprintln!("unit-run watch: gone units' ends not yet cleared: {e}"),
        }
    }

    fn flush(&mut self) {
        self.ends.say();
        self.sweep();
        for (b, family) in [
            (&mut self.marks, started_family(&self.family)),
            (&mut self.rows, self.family.clone()),
        ] {
            if let Err(e) = b.flush(&self.store, &family) {
                eprintln!("unit-run watch: {} held: {e}", b.len());
            }
        }
    }

    fn pump(&mut self, timeout: Duration) -> Result<(), String> {
        let now_us = || spira_config::vtime::now_epoch().saturating_mul(1_000_000);
        let stepped = watch::step(&mut self.conn, &mut self.tracker, now_us, timeout)?;
        self.record_all(stepped.ended);
        if let Some(unit) = stepped.gone {
            self.ends.withdraw(&unit);
        }
        if stepped.active_changed.as_deref() == Some(self.store_unit.as_str()) {
            self.push_state();
        }
        let now = spira_config::vtime::now_epoch();
        if now.saturating_sub(self.marked_at) >= MARK_REFRESH_SECS {
            self.tracker.reannounce();
            self.marked_at = now;
        }
        self.mark_starts();
        self.flush();
        Ok(())
    }
}

fn started_family(family: &str) -> String {
    format!("{family}-started")
}

fn watch_cmd(family: &str) -> Result<(), String> {
    let instance = spira_config::process::cfg("SPIRA_INSTANCE")?;
    let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
        .ok()
        .filter(|e| !e.trim().is_empty());
    let now = spira_config::vtime::now_epoch();
    let resume = resume_rows(endpoint.as_deref(), family, now);
    let marks = resume_rows(endpoint.as_deref(), &started_family(family), now);
    let store_unit = spira_config::process::cfg("SPIRA_DOLT_UNIT")?;
    let conn = crate::dbus::Conn::connect(&crate::dbus::bus_path()?)?;
    let bus = spira_pub::Publisher::new("unit-run").map_err(|e| e.to_string())?;
    let mut w = Watcher::begin(
        conn,
        endpoint.as_deref(),
        family,
        (&instance, &store_unit),
        (&resume, &marks),
        &Spawn,
        Ends::new(Some(bus)),
    )?;
    eprintln!(
        "unit-run watch: armed on the user manager; storing {family} rows in the metrics store"
    );
    loop {
        w.pump(POLL)?;
    }
}

fn ensure_accounting(dir: Option<String>) -> Result<(), String> {
    let home = match dir {
        Some(d) => PathBuf::from(d),
        None => std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .ok_or("neither XDG_CONFIG_HOME nor HOME is set")?,
    };
    if ensure_io_accounting(&home)? {
        eprintln!(
            "unit-run: wrote {} — re-executing the user manager to apply it",
            accounting_dropin_path(&home).display()
        );
        Spawn.run(&["systemctl", "--user", "daemon-reexec"])?;
    }
    if !own_controllers_file().is_some_and(|f| io_controller_available(&f)) {
        eprintln!("unit-run: the io cgroup controller is not delegated to the user manager, so no record can carry io bytes; set Delegate=io in a user@.service drop-in (root) and restart the user manager");
    }
    Ok(())
}

/// Every config key `watch` reads.
const KEYS: &[&str] = &[
    "SPIRA_INSTANCE",
    "SPIRA_DOLT_UNIT",
    "SPIRA_METRICS_ENDPOINT",
    "SPIRA_RUN",
    "SPIRA_BROKER_SOCKET",
    "SPIRA_PUB_CONNECT_DEADLINE_MS",
    "SPIRA_SEED",
];

/// The `unit-run` program; returns its exit code.
pub fn run_cli() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("check-config") => return spira_config::process::check_config_verb("unit-run", KEYS),
        Some("watch") => {
            if let Err(e) = spira_config::process::check_config(KEYS) {
                eprintln!("unit-run: {e}");
                return 1;
            }
            watch_cmd(
                args.iter()
                    .position(|a| a == "--family")
                    .and_then(|i| args.get(i + 1))
                    .map_or(FAMILY, String::as_str),
            )
        }
        Some("ensure-accounting") => ensure_accounting(
            args.iter()
                .position(|a| a == "--dir")
                .and_then(|i| args.get(i + 1))
                .cloned(),
        ),
        _ => {
            eprintln!(
                "usage: unit-run <watch [--family F]|ensure-accounting [--dir DIR]|check-config>"
            );
            return 2;
        }
    };
    if let Err(e) = r {
        eprintln!("unit-run: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakebus::{serve, Bus, Timer};
    use spira_otel::fixture::{FakeStore, Sink};
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};

    struct NoSystemctl;
    impl Proc for NoSystemctl {
        fn run(&self, _: &[&str]) -> Result<String, String> {
            Err("no systemctl in a test".into())
        }
    }
    static NO_SYSTEMCTL: NoSystemctl = NoSystemctl;

    const FAMILY: &str = "unit-run-dbus";
    const STORE_UNIT: &str = "store.service";

    fn rows(store: &FakeStore, family: &str) -> Vec<serde_json::Value> {
        tsd::store::Reader::new(Some(store.addr()))
            .unwrap()
            .rows_or_empty(family, 0)
            .unwrap()
    }

    /// One watcher life: start against `bus` with what the store holds, then stop.
    fn life(store: &FakeStore, bus: &Arc<Mutex<Bus>>) -> Watcher {
        life_saying(store, bus, Ends::default())
    }

    fn life_saying(store: &FakeStore, bus: &Arc<Mutex<Bus>>, ends: Ends) -> Watcher {
        let (a, b) = UnixStream::pair().unwrap();
        serve(b, bus.clone());
        let (resume, marks) = (rows(store, FAMILY), rows(store, &started_family(FAMILY)));
        Watcher::begin(
            crate::dbus::Conn::over(a),
            Some(store.addr()),
            FAMILY,
            ("test-instance", STORE_UNIT),
            (&resume, &marks),
            &NO_SYSTEMCTL,
            ends,
        )
        .unwrap()
    }

    fn publisher(socket: &std::path::Path, deadline: Duration) -> spira_pub::Publisher {
        let mut options = spira_pub::Options::new(
            socket,
            Arc::new(ports::VirtualClock::new(0)),
            Box::new(ports::SeededRng::new(1)),
        );
        options.connect_deadline = deadline;
        spira_pub::Publisher::with("unit-run", options).unwrap()
    }

    fn saying(broker: &testkit::broker::Broker) -> Ends {
        let wait = Duration::from_secs(3600);
        Ends::new(Some(publisher(broker.socket(), wait)))
    }

    fn ran(invocation: &str, started_us: u64) -> Record {
        Record {
            invocation_id: invocation.into(),
            unit: "x.service".into(),
            started_us: Some(started_us),
            ended_us: started_us + 1_000_000,
            result: "success".into(),
            exit_code: None,
            exit_status: None,
            cpu_usec: None,
            memory_peak: None,
            io_read_bytes: None,
            io_write_bytes: None,
        }
    }

    fn said_invocation(broker: &testkit::broker::Broker) -> Vec<String> {
        broker
            .retained("unit/+/ran")
            .iter()
            .map(|(_, p)| {
                let ran: spira_pub::units::Ran = serde_json::from_str(p).unwrap();
                ran.invocation_id
            })
            .collect()
    }

    #[test_id(ttauez0)]
    #[test]
    fn an_end_the_broker_did_not_take_is_published_by_a_later_pass() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        let nowhere = broker.socket().with_extension("absent");
        let deaf = Ends::new(Some(publisher(&nowhere, Duration::from_millis(100))));
        let mut w = life_saying(&store, &bus(None, false), deaf);
        w.record_all(vec![ran("kept", 5_000_000)]);
        w.ends.bus = saying(&broker).bus;
        w.flush();
        assert_eq!(said_invocation(&broker), ["kept"]);
    }

    #[test_id(ts45io1)]
    #[test]
    fn a_run_recorded_late_does_not_replace_the_end_of_a_newer_one() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        let mut w = life_saying(&store, &bus(None, false), saying(&broker));
        w.record_all(vec![ran("newer", 9_000_000)]);
        w.record_all(vec![ran("older", 5_000_000)]);
        assert_eq!(said_invocation(&broker), ["newer"]);
    }

    #[test_id(tx17plk)]
    #[test]
    fn a_restarted_listener_publishes_the_ends_it_had_stored() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        drop(life(&store, &bus(Some("active"), false)));
        drop(life(&store, &bus(None, false)));
        let stored = rows(&store, FAMILY);
        assert_eq!(stored.len(), 1);
        drop(life_saying(&store, &bus(None, false), saying(&broker)));
        assert_eq!(
            said_invocation(&broker),
            [stored[0]["invocation_id"].as_str().unwrap()]
        );
    }

    // covers: UC-cockpit-observability-56
    #[test_id(tf6twvg)]
    #[test]
    fn an_ends_counters_are_retained_as_costs_and_a_restart_keeps_them() {
        let store = FakeStore::start();
        let said = |broker: &testkit::broker::Broker| -> Vec<spira_pub::costs::Minute> {
            let held = broker.retained(spira_pub::topics::UNIT_COSTS);
            let costs: Costs = serde_json::from_str(&held[0].1).unwrap();
            costs.minutes
        };
        let broker = testkit::broker::Broker::up();
        let mut w = life_saying(&store, &bus(None, false), saying(&broker));
        w.record_all(vec![Record {
            unit: LANDING.into(),
            cpu_usec: Some(7),
            ..ran("counted", spira_config::vtime::now_epoch() * 1_000_000)
        }]);
        let first = said(&broker);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].used.cpu_usec, 7);
        assert_eq!(first[0].used.disk_unread, 1);
        w.flush();
        drop(w);
        let later = testkit::broker::Broker::up();
        drop(life_saying(&store, &bus(None, false), saying(&later)));
        assert_eq!(said(&later), first);
    }

    #[test_id(tdmsglh)]
    #[test]
    fn a_published_end_is_one_the_broker_drops_after_a_while() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        let mut w = life_saying(&store, &bus(None, false), saying(&broker));
        w.record_all(vec![ran("brief", 5_000_000)]);
        let mut late = testkit::broker::Subscriber::to_v5(broker.socket(), &["unit/+/ran"]);
        let left = late.recv().expires_in_s.expect("an expiry");
        assert!(left > 0 && left <= spira_pub::units::KEPT_SECS, "{left}");
    }

    fn bus(listed: Option<&'static str>, props_ended: bool) -> Arc<Mutex<Bus>> {
        let now = spira_config::vtime::now_epoch();
        Arc::new(Mutex::new(Bus {
            listed,
            props_ended,
            started_us: (now - 60) * 1_000_000,
            ended_us: (now - 30) * 1_000_000,
            others: vec![],
            matches: vec![],
            timers: vec![],
            store: None,
            manager_started_us: 1_000_000,
        }))
    }

    #[test_id(tn7c4wd)]
    #[test]
    fn a_unit_seen_live_that_ends_while_the_watcher_is_down_is_recorded_complete_on_the_next_start()
    {
        let store = FakeStore::start();
        let manager = bus(Some("active"), false);
        drop(life(&store, &manager));
        assert_eq!(
            rows(&store, &started_family(FAMILY)).len(),
            1,
            "the start is stored while the run is going"
        );
        assert!(rows(&store, FAMILY).is_empty());
        *manager.lock().unwrap() = Bus {
            listed: None,
            props_ended: false,
            started_us: 0,
            ended_us: 0,
            others: vec![],
            matches: vec![],
            timers: vec![],
            store: None,
            manager_started_us: 1_000_000,
        };
        drop(life(&store, &manager));
        let stored = rows(&store, FAMILY);
        assert_eq!(stored.len(), 1, "{stored:?}");
        assert_eq!(
            stored[0]["invocation_id"],
            "07070707070707070707070707070707"
        );
        assert!(
            stored[0].get("started_at").is_some() && stored[0].get("ended_at").is_some(),
            "{stored:?}"
        );
    }

    #[test_id(t5qh2ra)]
    #[test]
    fn a_failed_unit_that_started_and_ended_while_the_watcher_was_down_is_recorded_once_with_an_empty_store(
    ) {
        let store = FakeStore::start();
        let manager = bus(None, false);
        drop(life(&store, &manager));
        *manager.lock().unwrap() = Bus {
            listed: Some("failed"),
            ..Arc::try_unwrap(bus(None, true))
                .ok()
                .unwrap()
                .into_inner()
                .unwrap()
        };
        drop(life(&store, &manager));
        drop(life(&store, &manager));
        let stored = rows(&store, FAMILY);
        assert_eq!(stored.len(), 1, "{stored:?}");
        assert_eq!(stored[0]["duration_ms"], 30_000);
    }

    #[test_id(tq3vz8m)]
    #[test]
    fn restarting_twice_with_no_unit_activity_writes_nothing_new() {
        let store = FakeStore::start();
        let manager = bus(Some("active"), false);
        drop(life(&store, &manager));
        *manager.lock().unwrap() = Bus {
            listed: None,
            props_ended: false,
            started_us: 0,
            ended_us: 0,
            others: vec![],
            matches: vec![],
            timers: vec![],
            ..Bus::default()
        };
        drop(life(&store, &manager));
        let before = (rows(&store, FAMILY), rows(&store, &started_family(FAMILY)));
        drop(life(&store, &manager));
        drop(life(&store, &manager));
        assert_eq!(
            (rows(&store, FAMILY), rows(&store, &started_family(FAMILY))),
            before
        );
        assert_eq!(before.0.len(), 1);
    }

    #[test_id(tf8m1xk)]
    #[test]
    fn a_start_signal_seen_by_a_running_watcher_stores_the_marker_that_a_later_start_records_from()
    {
        use crate::dbus::encode_signal;
        use std::io::Write;
        let store = FakeStore::start();
        let manager = bus(None, false);
        let (a, b) = UnixStream::pair().unwrap();
        let mut signals = b.try_clone().unwrap();
        serve(b, manager.clone());
        let mut w = Watcher::begin(
            crate::dbus::Conn::over(a),
            Some(store.addr()),
            FAMILY,
            ("test-instance", STORE_UNIT),
            (&[], &[]),
            &NO_SYSTEMCTL,
            Ends::default(),
        )
        .unwrap();
        *manager.lock().unwrap() = Arc::try_unwrap(bus(Some("active"), false))
            .ok()
            .unwrap()
            .into_inner()
            .unwrap();
        let mut body = Vec::new();
        crate::fakebus::str_(&mut body, crate::fakebus::UNIT_IFACE);
        crate::fakebus::array(&mut body, 8, |b| {
            crate::fakebus::entry(b, "ActiveState", "s", |b| crate::fakebus::str_(b, "active"))
        });
        crate::fakebus::array(&mut body, 4, |_| {});
        signals
            .write_all(&encode_signal(
                5,
                crate::fakebus::P,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                "sa{sv}as",
                &body,
            ))
            .unwrap();
        w.pump(Duration::from_secs(5)).unwrap();
        assert_eq!(rows(&store, &started_family(FAMILY)).len(), 1);
        drop(w);
        *manager.lock().unwrap() = Arc::try_unwrap(bus(None, false))
            .ok()
            .unwrap()
            .into_inner()
            .unwrap();
        drop(life(&store, &manager));
        assert_eq!(rows(&store, FAMILY).len(), 1);
    }

    /// A `PropertiesChanged` of the scripted unit's `iface`.
    fn changed(iface: &str, fill: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut body = Vec::new();
        crate::fakebus::str_(&mut body, iface);
        crate::fakebus::array(&mut body, 8, fill);
        crate::fakebus::array(&mut body, 4, |_| {});
        crate::dbus::encode_signal(
            5,
            crate::fakebus::P,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            "sa{sv}as",
            &body,
        )
    }

    #[test_id(thjr5js)]
    #[test]
    fn a_units_end_is_published_retained_with_its_result_exit_status_end_time_and_invocation() {
        use crate::fakebus::{entry, str_, u32_, UNIT_IFACE};
        use std::io::Write;
        let broker = testkit::broker::Broker::up();
        let mut options = spira_pub::Options::new(
            broker.socket(),
            Arc::new(ports::VirtualClock::new(0)),
            Box::new(ports::SeededRng::new(1)),
        );
        options.connect_deadline = Duration::from_secs(3600);
        let ends = Ends::new(Some(
            spira_pub::Publisher::with("unit-run", options).unwrap(),
        ));
        let store = FakeStore::start();
        let manager = bus(None, false);
        let (a, b) = UnixStream::pair().unwrap();
        let mut signals = b.try_clone().unwrap();
        serve(b, manager.clone());
        let mut w = Watcher::begin(
            crate::dbus::Conn::over(a),
            Some(store.addr()),
            FAMILY,
            ("test-instance", STORE_UNIT),
            (&[], &[]),
            &NO_SYSTEMCTL,
            ends,
        )
        .unwrap();
        let state = |s: &'static str| {
            changed(UNIT_IFACE, move |b| {
                entry(b, "ActiveState", "s", |b| str_(b, s))
            })
        };
        let ended_us = manager.lock().unwrap().ended_us;
        *manager.lock().unwrap() = Bus {
            listed: Some("active"),
            ..Arc::try_unwrap(bus(None, false))
                .ok()
                .unwrap()
                .into_inner()
                .unwrap()
        };
        signals.write_all(&state("active")).unwrap();
        w.pump(Duration::from_secs(5)).unwrap();
        {
            let mut m = manager.lock().unwrap();
            (m.props_ended, m.ended_us) = (true, ended_us);
        }
        signals
            .write_all(&changed("org.freedesktop.systemd1.Service", |b| {
                entry(b, "Result", "s", |b| str_(b, "exit-code"));
                entry(b, "ExecMainCode", "i", |b| u32_(b, 1));
                entry(b, "ExecMainStatus", "i", |b| u32_(b, 3));
            }))
            .unwrap();
        signals.write_all(&state("failed")).unwrap();
        w.pump(Duration::from_secs(5)).unwrap();
        w.pump(Duration::from_secs(5)).unwrap();
        drop(w);

        let held: Vec<(String, serde_json::Value)> = broker
            .retained("unit/+/ran")
            .into_iter()
            .map(|(t, p)| (t, serde_json::from_str(&p).unwrap()))
            .collect();
        assert_eq!(
            held,
            [(
                "unit/job-x.service/ran".to_string(),
                serde_json::json!({
                    "unit": "job-x.service",
                    "result": "exit-code",
                    "exit_code": "exited",
                    "exit_status": 3,
                    "ended_at": tsd::iso_utc(ended_us / 1_000_000),
                    "invocation_id": "07070707070707070707070707070707",
                })
            )]
        );
    }

    const ONE_OFF: &str = "spira-run-sentinel_2dcall-builder_2d42.service";
    const LANDING: &str = "spira-run-landing_2dstart-landing.service";

    /// A running watcher over `manager`, and the stream its signals are written to.
    fn watching(store: &FakeStore, manager: &Arc<Mutex<Bus>>, ends: Ends) -> (Watcher, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        let signals = b.try_clone().unwrap();
        serve(b, manager.clone());
        let w = Watcher::begin(
            crate::dbus::Conn::over(a),
            Some(store.addr()),
            FAMILY,
            ("test-instance", STORE_UNIT),
            (&[], &[]),
            &NO_SYSTEMCTL,
            ends,
        )
        .unwrap();
        (w, signals)
    }

    /// The manager saying it has unloaded `unit`.
    fn report_gone(w: &mut Watcher, signals: &mut UnixStream, unit: &str) {
        use std::io::Write;
        let mut body = Vec::new();
        crate::fakebus::str_(&mut body, unit);
        crate::fakebus::str_(&mut body, crate::fakebus::P);
        signals
            .write_all(&crate::dbus::encode_signal(
                6,
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                "UnitRemoved",
                "so",
                &body,
            ))
            .unwrap();
        w.pump(Duration::from_secs(5)).unwrap();
    }

    fn ran_of(unit: &str, invocation: &str) -> Record {
        Record {
            unit: unit.into(),
            ..ran(invocation, 5_000_000)
        }
    }

    fn retained_units(broker: &testkit::broker::Broker) -> Vec<String> {
        let mut units: Vec<String> = broker
            .retained("unit/+/ran")
            .into_iter()
            .map(|(t, _)| spira_pub::units::unit_of(&t).unwrap().to_string())
            .collect();
        units.sort();
        units
    }

    #[test_id(tpfk4w0)]
    #[test]
    fn a_one_off_units_end_is_cleared_once_the_manager_reports_it_gone() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        let manager = bus(None, false);
        let (mut w, mut signals) = watching(&store, &manager, saying(&broker));
        let armed = manager.lock().unwrap().matches.clone();
        assert!(
            armed.iter().any(|r| r.contains("member='UnitRemoved'")),
            "a real bus delivers only what is matched: {armed:?}"
        );
        w.record_all(vec![ran_of(ONE_OFF, "one")]);
        assert_eq!(retained_units(&broker), [ONE_OFF]);
        report_gone(&mut w, &mut signals, ONE_OFF);
        assert_eq!(retained_units(&broker), Vec::<String>::new());
    }

    #[test_id(tl81k8y)]
    #[test]
    fn a_long_lived_units_end_and_a_reused_names_outlive_the_unit() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        let (mut w, mut signals) = watching(&store, &bus(None, false), saying(&broker));
        let kept = ["spira-broker-prod.service", LANDING];
        w.record_all(vec![ran_of(kept[0], "a"), ran_of(kept[1], "b")]);
        for unit in kept {
            report_gone(&mut w, &mut signals, unit);
        }
        let mut late = testkit::broker::Subscriber::to_v5(broker.socket(), &["unit/+/ran"]);
        for _ in kept {
            let held = late.recv();
            assert!(!held.payload.is_empty(), "{held:?}");
            assert!(held.expires_in_s.is_some(), "{held:?}");
        }
    }

    #[test_id(t2rcvd4)]
    #[test]
    fn a_start_clears_only_the_retained_ends_of_one_off_units_that_are_gone() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        let listed = "spira-run-sentinel_2dcall-skuld_2d7.service";
        let held =
            [ONE_OFF, listed, LANDING].map(|u| (spira_pub::units::topic(u), "an end".to_string()));
        testkit::broker::retain(broker.socket(), &held);
        let manager = bus(None, false);
        manager.lock().unwrap().others = vec![listed];
        drop(watching(&store, &manager, saying(&broker)));
        assert_eq!(retained_units(&broker), [LANDING, listed]);
    }

    #[test_id(tf506qy)]
    #[test]
    fn a_start_clears_a_backlog_longer_than_the_publishers_queue() {
        let broker = testkit::broker::Broker::up();
        let store = FakeStore::start();
        let held: Vec<(String, String)> = (0..1500)
            .map(|n| (format!("unit/libpod-{n}.scope/ran"), "an end".to_string()))
            .collect();
        testkit::broker::retain(broker.socket(), &held);
        drop(watching(&store, &bus(None, false), saying(&broker)));
        assert_eq!(retained_units(&broker), Vec::<String>::new());
    }

    const NOW_S: u64 = 1_800_000_000;

    fn timer(name: &str, state: &'static str, next: Option<(u64, u64)>) -> Timer {
        Timer {
            name: name.into(),
            state,
            next,
        }
    }

    /// A watcher over a manager holding `timers`, its metrics going to the sink returned.
    fn timing(store: &FakeStore, timers: Vec<Timer>) -> (Watcher, Sink) {
        let manager = bus(None, false);
        manager.lock().unwrap().timers = timers;
        let (mut w, _) = watching(store, &manager, Ends::default());
        let sink = Sink::start();
        w.metrics = spira_otel::metrics::MetricsSink::new(
            Some(sink.addr()),
            "spira-unit-run",
            Duration::from_secs(2),
        );
        (w, sink)
    }

    fn elapses(sink: &Sink) -> Vec<(String, f64)> {
        sink.received(Duration::ZERO)
            .iter()
            .filter(|s| s.name == "spira_timer_next_elapse_at")
            .map(|s| (s.label("unit").unwrap().to_string(), s.value))
            .collect()
    }

    #[test_id(t840toj)]
    #[test]
    fn a_run_end_pushes_each_active_shipped_timers_next_elapse_and_zero_for_none() {
        let store = FakeStore::start();
        let next = (NOW_S + 600) * 1_000_000;
        let (mut w, sink) = timing(
            &store,
            vec![
                timer("lc-backup.timer", "active", Some((next, 0))),
                timer("lc-backup-drill.timer", "active", Some((0, u64::MAX))),
                timer(
                    "spira-watchdog-test-instance.timer",
                    "inactive",
                    Some((next, 0)),
                ),
            ],
        );
        w.record_all(vec![ran("done", 5_000_000)]);
        assert_eq!(
            elapses(&sink),
            [
                ("lc-backup.timer".to_string(), (NOW_S + 600) as f64),
                ("lc-backup-drill.timer".to_string(), 0.0),
            ]
        );
    }

    #[test_id(t0vqwqh)]
    #[test]
    fn a_timer_with_only_a_monotonic_next_elapse_is_pushed_at_its_wall_clock_time() {
        let store = FakeStore::start();
        let (mut w, sink) = timing(
            &store,
            vec![timer(
                "spira-watchdog-test-instance.timer",
                "active",
                Some((0, 620 * 1_000_000)),
            )],
        );
        w.clock = || timers::Now {
            realtime_us: NOW_S * 1_000_000,
            monotonic_us: 500 * 1_000_000,
        };
        w.record_all(vec![ran("done", 5_000_000)]);
        assert_eq!(
            elapses(&sink),
            [(
                "spira-watchdog-test-instance.timer".to_string(),
                (NOW_S + 120) as f64
            )]
        );
    }

    #[test_id(trfpk9b)]
    #[test]
    fn a_timer_that_cannot_be_read_pushes_nothing_and_the_run_end_is_still_recorded() {
        let store = FakeStore::start();
        let (mut w, sink) = timing(
            &store,
            vec![
                timer("lc-backup.timer", "active", None),
                timer("lc-backup-drill.timer", "active", Some((0, 0))),
            ],
        );
        w.record_all(vec![ran("done", 5_000_000)]);
        assert_eq!(rows(&store, FAMILY).len(), 1);
        assert!(sink
            .received(Duration::ZERO)
            .iter()
            .any(|s| s.name == "spira_unit_runs"));
        assert_eq!(elapses(&sink), [("lc-backup-drill.timer".to_string(), 0.0)]);
    }

    const WENT_DOWN_S: u64 = NOW_S - 100;

    fn store_unit_in(
        state: &'static str,
        left_active_us: u64,
    ) -> Option<crate::fakebus::StoreUnit> {
        Some(crate::fakebus::StoreUnit {
            name: STORE_UNIT.into(),
            state,
            left_active_us,
        })
    }

    /// A watcher begun against a manager holding the store unit in `state`, its metrics going to the sink returned.
    fn storing(
        store: Option<crate::fakebus::StoreUnit>,
    ) -> (Watcher, Arc<Mutex<Bus>>, UnixStream, Sink) {
        let sink = Sink::start();
        let manager = bus(None, false);
        manager.lock().unwrap().store = store;
        let (a, b) = UnixStream::pair().unwrap();
        let signals = b.try_clone().unwrap();
        serve(b, manager.clone());
        let w = Watcher::begin(
            crate::dbus::Conn::over(a),
            Some(sink.addr()),
            FAMILY,
            ("test-instance", STORE_UNIT),
            (&[], &[]),
            &NO_SYSTEMCTL,
            Ends::default(),
        )
        .unwrap();
        (w, manager, signals, sink)
    }

    /// `(down_since, stopped)` for each push of the store unit's state so far.
    fn pushed(sink: &Sink) -> Vec<(f64, f64)> {
        let seen = sink.received(Duration::ZERO);
        let of = |name: &str| -> Vec<f64> {
            seen.iter()
                .filter(|s| s.name == name && s.label("unit") == Some(STORE_UNIT))
                .map(|s| s.value)
                .collect()
        };
        of("spira_store_unit_down_since")
            .into_iter()
            .zip(of("spira_store_unit_stopped"))
            .collect()
    }

    /// The manager moving the store unit to `state`, announced as the signal it sends.
    fn move_store(
        w: &mut Watcher,
        manager: &Arc<Mutex<Bus>>,
        signals: &mut UnixStream,
        state: &'static str,
        left_active_us: u64,
    ) {
        use std::io::Write;
        manager.lock().unwrap().store = store_unit_in(state, left_active_us);
        let mut body = Vec::new();
        crate::fakebus::str_(&mut body, crate::fakebus::UNIT_IFACE);
        crate::fakebus::array(&mut body, 8, |b| {
            crate::fakebus::entry(b, "ActiveState", "s", |b| crate::fakebus::str_(b, state))
        });
        crate::fakebus::array(&mut body, 4, |_| {});
        signals
            .write_all(&crate::dbus::encode_signal(
                5,
                &crate::dbus::unit_object_path(STORE_UNIT),
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                "sa{sv}as",
                &body,
            ))
            .unwrap();
        w.pump(Duration::from_secs(5)).unwrap();
    }

    #[test_id(tq4n7zc)]
    #[test]
    fn the_store_units_time_out_of_active_holds_through_failed_starts_until_it_is_active_again() {
        let (mut w, manager, mut signals, sink) = storing(store_unit_in("active", 0));
        let down = (WENT_DOWN_S * 1_000_000, WENT_DOWN_S as f64);
        move_store(&mut w, &manager, &mut signals, "deactivating", down.0);
        for _ in 0..3 {
            move_store(&mut w, &manager, &mut signals, "activating", down.0);
        }
        move_store(&mut w, &manager, &mut signals, "failed", down.0);
        move_store(&mut w, &manager, &mut signals, "active", down.0);
        assert_eq!(
            pushed(&sink),
            [
                (0.0, 0.0),
                (down.1, 0.0),
                (down.1, 0.0),
                (down.1, 0.0),
                (down.1, 0.0),
                (down.1, 1.0),
                (0.0, 0.0),
            ]
        );
    }

    #[test_id(t8w2mfd)]
    #[test]
    fn a_run_end_of_another_unit_pushes_the_store_units_state_and_a_lost_push_is_made_good() {
        let (mut w, manager, mut signals, sink) =
            storing(store_unit_in("activating", WENT_DOWN_S * 1_000_000));
        let live = spira_otel::metrics::MetricsSink::new(
            Some(sink.addr()),
            "spira-unit-run",
            Duration::from_secs(2),
        );
        w.metrics = spira_otel::metrics::MetricsSink::new(
            Some("127.0.0.1:0"),
            "spira-unit-run",
            Duration::from_secs(2),
        );
        move_store(
            &mut w,
            &manager,
            &mut signals,
            "failed",
            WENT_DOWN_S * 1_000_000,
        );
        assert_eq!(pushed(&sink), [(WENT_DOWN_S as f64, 0.0)]);
        w.metrics = live;
        w.record_all(vec![ran("other", 5_000_000)]);
        assert_eq!(
            pushed(&sink),
            [(WENT_DOWN_S as f64, 0.0), (WENT_DOWN_S as f64, 1.0)]
        );
    }

    #[test_id(tj5r0ga)]
    #[test]
    fn a_listener_started_with_the_store_unit_down_pushes_when_it_left_active_or_the_managers_start(
    ) {
        let (_, _, _, sink) = storing(store_unit_in("activating", WENT_DOWN_S * 1_000_000));
        assert_eq!(pushed(&sink), [(WENT_DOWN_S as f64, 0.0)]);
        let (_, _, _, sink) = storing(store_unit_in("inactive", 0));
        assert_eq!(pushed(&sink), [(1.0, 1.0)]);
    }

    #[test_id(tz9d3ke)]
    #[test]
    fn an_install_without_a_store_unit_pushes_zero_and_zero() {
        let (mut w, _, _, sink) = storing(None);
        w.record_all(vec![ran("other", 5_000_000)]);
        assert_eq!(pushed(&sink), [(0.0, 0.0), (0.0, 0.0)]);
    }
}

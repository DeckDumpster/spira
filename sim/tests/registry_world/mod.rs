//! The journal that counts, and the quiet host, shared by the registry worlds.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use runtime::event::{Event, StreamKey};
use runtime::journal::{Boot, Journal, Poison, Turn};
use runtime::ports::{Clock, VirtualClock};
use runtime::MemJournal;
use sim::doubles::Doubles;

/// Counts what reaches the journal, and keeps what each commit held.
pub struct Counting {
    inner: Arc<MemJournal>,
    commits: AtomicU64,
    turns: Mutex<Vec<Turn>>,
}

impl Counting {
    pub fn new(inner: Arc<MemJournal>) -> Self {
        Counting {
            inner,
            commits: AtomicU64::new(0),
            turns: Mutex::default(),
        }
    }

    pub fn turns(&self) -> Vec<Turn> {
        self.turns.lock().unwrap().clone()
    }
}

impl Journal for Counting {
    fn record(&self, ev: &Event) {
        self.inner.record(ev)
    }
    fn boot(&self) -> runtime::Result<Boot> {
        self.inner.boot()
    }
    fn commit(&self, turn: &Turn) -> runtime::Result<()> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.turns.lock().unwrap().push(turn.clone());
        self.inner.commit(turn)
    }
    fn poison(&self, p: &Poison) -> runtime::Result<()> {
        self.inner.poison(p)
    }
    fn poisoned(&self, stream: &StreamKey) -> runtime::Result<Option<Poison>> {
        self.inner.poisoned(stream)
    }
    fn poisoned_all(&self) -> runtime::Result<Vec<Poison>> {
        self.inner.poisoned_all()
    }
}

/// What a committed turn held, one line per row, effect and bare mark, each naming its task.
pub fn said(turn: &Turn) -> Vec<String> {
    let mut out: Vec<String> = turn
        .state
        .iter()
        .map(|r| format!("{} row {} = {:.200}", r.task, r.skey, r.value))
        .collect();
    out.extend(turn.cleared.iter().map(|(t, k)| format!("{t} cleared {k}")));
    out.extend(
        turn.effects
            .iter()
            .map(|e| format!("{} effect {} {:.120}", e.task, e.spec.name, e.spec.input)),
    );
    if out.is_empty() {
        out.extend(
            turn.task_names()
                .into_iter()
                .map(|t| format!("{t} schedules/resolved/fired only")),
        );
    }
    out
}

/// What a task sees of a quiet host, for each row whose observe has to parse before its
/// `decide` runs: every answer says the same thing every time, except the ages and clocks that
/// move on any host.
pub fn idle_world(journal: Arc<Counting>, clock: VirtualClock) -> Doubles {
    let ticks = Arc::new(AtomicU64::new(0));
    let (head, now, sweeps, acks) = (journal.clone(), clock.clone(), ticks.clone(), ticks);
    let reading = r#"{"passes":0,"infra_incomplete_share":0.0,"over_cap_share":0.0,"slots_in_use":[["proxmox",0],["ec2",0]]}"#;
    sim::doubles::service()
        .double("watch.off_box.observe", move |_| {
            let head = 1_000 + head.commits.load(Ordering::SeqCst);
            Ok(format!(r#"{{"Seen":{{"head":{head},"oldest_unshipped":{{"rev":{head},"since_ms":{}}},"shipped":{},"shipped_at_ms":0,"last_error":null,"oldest_snapshot_ms":null}}}}"#, now.now_ms(), head - 1))
        })
        .double("roundvm.section.observe", move |_| Ok(reading.into()))
        .double("roundvm.section.publish", move |_| Ok(reading.into()))
        .double("lifecycle.section.publish", |_| Ok(r#"{"published":true,"reason":""}"#.into()))
        .double("content.close.observe", |input| Ok(format!(r#"{{"pass":"{}","through_seq":40}}"#, match input { "" => "head", "full" => "full", _ => "since" })))
        .double("sweep.archive.observe", |_| Ok(r#"{"sources":[],"index":{},"projects_dir_exists":true}"#.into()))
        .double("watch.tower.observe", move |_| Ok(format!(r#"{{"halted":false,"draining":false,"failed_units":[],"cpu_throttle":{{}},"counters":{{}},"working":[],"submitted":[],"gate_slow":false,"noverdict":{{}},"runes":{{}},"throttled":false,"lapsed":[],"snap_age_s":{},"filed_incidents":{{}}}}"#, 10 + sweeps.fetch_add(1, Ordering::SeqCst) % 7)))
        .double("concierge.ensure.observe", move |_| Ok(format!(r#"{{"obs":{{"record":null,"holder":{{"invocation":"aaa"}},"settings_mtime_ms":null,"release_target":null}},"unit_result":null,"reading":{{"state":"reading","since_ms":0,"last_ack_ms":{},"unacked":0}},"run_down":false}}"#, 100 + acks.fetch_add(1, Ordering::SeqCst))))
        .double("incident.probe.observe", |_| Ok(r#"{"last_probe":null}"#.into()))
}

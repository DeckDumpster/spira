//! The pilgrimage workflow: the recorded machine, its file store, the OTLP points each move
//! pushes, and the hand-off to the Concierge. Nothing records a move by hand: filing, the
//! pilgrim's launch, `work file-followup` and `work done` call [`Walks`], and the scheduler's
//! pass calls [`Walks::send_pending`] until the Concierge has the request.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod machine;
pub mod store;
pub mod tools;

use std::path::Path;

use machine::{Event, Pilgrimage, State};
use spira_otel::metrics::{MetricsSink, Point};
pub use store::FileStore;
pub use tools::{Mail, Tools};

pub const TRANSITIONS: &str = "spira_pilgrimage_transitions";
pub const STARTED: &str = "spira_pilgrimage_started";
pub const CLOSED: &str = "spira_pilgrimage_closed";
pub const DEFECTS_FILED: &str = "spira_pilgrimage_defects_filed";
pub const WALKS: &str = "spira_pilgrimage_walks";
pub const DEFECTS: &str = "spira_pilgrimage_defects";
pub const CLEAN_SECONDS: &str = "spira_pilgrimage_clean_seconds";
/// 1 while a walk's request is refused, 0 once it is sent; the alert reads it.
pub const REQUEST_REFUSED: &str = "spira_pilgrimage_request_refused";

/// Where a request for the Concierge's walk goes.
pub trait Concierge {
    /// The item's title: the feature that was walked.
    fn title(&self, id: &str) -> Result<String, String>;
    /// Sends the request; returns what names it.
    fn ask(&self, id: &str, subject: &str, body: &str, default: &str) -> Result<String, String>;
}

/// What a Concierge report does to the item.
pub trait Items {
    /// Ends the item as delivered.
    fn close(&self, id: &str, why: &str) -> Result<(), String>;
    /// Lifts the hold `work done` placed, so the item is claimable once nothing blocks it.
    fn release(&self, id: &str) -> Result<(), String>;
    /// Files a defect for a builder and returns its id; a repeat of the same title answers it.
    fn file(&self, repo: &str, title: &str, body_file: &str) -> Result<String, String>;
    fn block(&self, id: &str, on: &str) -> Result<(), String>;
}

/// How a finished walk leaves its item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Its defects block it; it is walked again when they land.
    Waits,
    /// The Concierge is owed a request, so no pilgrim takes it until the Concierge reports.
    Held,
}

/// The Concierge's answer to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Clean,
    Defect {
        repo: String,
        title: String,
        body_file: String,
    },
    /// The path was changed or the missing access given: the pilgrim walks again.
    Again,
}

pub struct Walks {
    store: FileStore,
    sink: MetricsSink,
    now: u64,
}

impl Walks {
    pub fn new(run_dir: &Path, sink: MetricsSink, now: u64) -> Walks {
        Walks {
            store: FileStore::new(run_dir.join("pilgrimage")),
            sink,
            now,
        }
    }

    /// Under the configured run directory and metrics endpoint.
    pub fn configured() -> Result<Walks, String> {
        let run = spira_config::process::cfg("SPIRA_RUN")?;
        if run.is_empty() {
            return Err("SPIRA_RUN is not set".into());
        }
        Ok(Walks::new(
            Path::new(&run),
            spira_config::process::metrics_sink("spira-pilgrimage"),
            spira_config::vtime::now_epoch(),
        ))
    }

    pub fn load(&self, id: &str) -> Option<Pilgrimage> {
        self.store.load(id)
    }

    pub fn all(&self) -> Vec<Pilgrimage> {
        self.store.all()
    }

    fn record(&self, id: &str, event: Event) -> Result<(), String> {
        let p = self.store.record(id, event.clone(), self.now)?;
        push(&self.sink, &p, &event);
        Ok(())
    }

    pub fn open(&self, id: &str) -> Result<(), String> {
        match self.store.load(id) {
            Some(_) => Ok(()),
            None => self.record(id, Event::Opened),
        }
    }

    /// A pilgrim is about to walk: `landed_at` is when the last thing it waited on landed. A
    /// walk already under way (a session that died) is carried on.
    pub fn start(&self, id: &str, landed_at: u64) -> Result<(), String> {
        self.open(id)?;
        let p = self.load(id).ok_or_else(|| format!("{id}: unreadable"))?;
        match p.state() {
            Some(State::Walking) => return Ok(()),
            Some(State::Waiting) => {}
            _ => self.record(id, Event::Waiting)?,
        }
        self.record(
            id,
            Event::WalkStarted {
                n: p.walks() + 1,
                landed_at,
            },
        )
    }

    fn ensure_walking(&self, id: &str) -> Result<(), String> {
        match self.load(id).and_then(|p| p.state()) {
            Some(State::Walking | State::DefectsFiled) => Ok(()),
            _ => self.start(id, self.now),
        }
    }

    /// The walk filed a defect its item now waits on.
    pub fn defect(&self, id: &str) -> Result<(), String> {
        self.ensure_walking(id)?;
        self.record(id, Event::DefectsFiled { count: 1 })
    }

    /// The pilgrim's session says it is over. Asked again, it answers the same.
    pub fn finish(&self, id: &str, missed: &[String]) -> Result<Finish, String> {
        if let Some(p) = self.load(id) {
            match p.events.as_slice() {
                [.., a, b]
                    if b.event == Event::Waiting
                        && matches!(a.event, Event::DefectsFiled { .. }) =>
                {
                    return Ok(Finish::Waits)
                }
                [.., last] if last.event.wants_concierge() => return Ok(Finish::Held),
                [.., last] if last.event.to() == State::ConciergeWalk => return Ok(Finish::Held),
                _ => {}
            }
        }
        self.ensure_walking(id)?;
        if self.load(id).and_then(|p| p.state()) == Some(State::DefectsFiled) {
            self.record(id, Event::Waiting)?;
            return Ok(Finish::Waits);
        }
        let event = match missed {
            [] => Event::Clean,
            steps => Event::StepsMissed {
                steps: steps.to_vec(),
            },
        };
        self.record(id, event)?;
        Ok(Finish::Held)
    }

    /// Whether the last session's walk was reported over, so its item's release is owed no charge.
    pub fn over(&self, id: &str) -> bool {
        self.load(id)
            .and_then(|p| p.last().cloned())
            .is_some_and(|e| {
                !matches!(
                    e,
                    Event::Opened | Event::WalkStarted { .. } | Event::DefectsFiled { .. }
                )
            })
    }

    /// Sends each request still owed. A send that fails leaves its record as it was, so the next
    /// call sends it; one that succeeded is recorded, so no second request follows.
    pub fn send_pending(&self, concierge: &dyn Concierge) -> Vec<Result<String, String>> {
        self.all()
            .into_iter()
            .filter(|p| p.last().is_some_and(Event::wants_concierge))
            .map(|p| {
                let sent = concierge.title(&p.id).and_then(|title| {
                    let (subject, body, default) = request(&p, &title);
                    concierge.ask(&p.id, &subject, &body, &default)
                });
                self.sink.push(
                    &[Point::Gauge {
                        name: REQUEST_REFUSED,
                        value: f64::from(u8::from(sent.is_err())),
                    }],
                    &[("pilgrimage", p.id.as_str())],
                );
                self.record(&p.id, Event::ConciergeWalkAsked { ask: sent? })?;
                Ok(p.id)
            })
            .collect()
    }

    pub fn report(&self, id: &str, report: Report, items: &dyn Items) -> Result<String, String> {
        let state = self.load(id).and_then(|p| p.state());
        if state != Some(State::ConciergeWalk) {
            return Err(format!(
                "{id} is {}; a report answers a request for the Concierge's walk",
                state.map_or("unrecorded", State::name)
            ));
        }
        match report {
            Report::Clean => {
                items.close(id, "walked clean by the pilgrim and the Concierge")?;
                self.record(id, Event::Done)?;
                Ok(format!("{id} done"))
            }
            Report::Defect {
                repo,
                title,
                body_file,
            } => {
                let new = items.file(&repo, &title, &body_file)?;
                items.block(id, &new)?;
                items.release(id)?;
                self.record(id, Event::DefectsFiled { count: 1 })?;
                self.record(id, Event::Waiting)?;
                Ok(format!("{id} waiting on {new}"))
            }
            Report::Again => {
                items.release(id)?;
                self.record(id, Event::Waiting)?;
                Ok(format!("{id} waiting; a pilgrim walks it again"))
            }
        }
    }
}

/// The subject, body and default of the request a finished walk owes.
fn request(p: &Pilgrimage, title: &str) -> (String, String, String) {
    // `mail` refuses the same question on one item for a day, so each walk's subject is its own.
    let (id, walk) = (&p.id, p.walks());
    // `mail` refuses a body line naming an item beside fewer than four other words.
    let report = format!(
        "Report it with one of:\n  pilgrimage report {id} clean   (the walk was clean: closes the item)\n  pilgrimage report {id} defect \"<title>\" --repo <name> --body-file <file>\n  pilgrimage report {id} again   (the path was changed or access given: the pilgrim walks it again)"
    );
    if let Some(Event::StepsMissed { steps }) = p.last() {
        let list: String = steps
            .iter()
            .flat_map(|s| s.lines())
            .map(|line| format!("- not done by the pilgrim: {line}\n"))
            .collect();
        return (
            format!("Concierge walk: {title} ({id}) walk {walk} left steps the pilgrim could not do"),
            format!("Feature walked: {title}\n\nPilgrimage {id} filed no defect but is not clean: these steps of its user path were not done.\n\n{list}\nChange the path, have the missing access given, or walk those steps yourself. It does not close until you report.\n\n{report}"),
            format!("Walk the missed steps yourself, then `pilgrimage report {id} clean`."),
        );
    }
    (
        format!("Concierge walk: {title} ({id}) walk {walk} was clean — walk it last, then tell the operator"),
        format!(
            "Feature walked: {title}\n\nPilgrimage {id} walked clean after {} walk(s) and {} defect(s) filed. Walk the same user path from the pilgrimage item on your own tenant; the pilgrim never touches the operator's.\n\n{report}",
            p.walks(),
            p.defects()
        ),
        format!("Walk the same user path on the concierge tenant; if it is clean, `pilgrimage report {id} clean` and tell the operator the feature is ready to use."),
    )
}

fn push(sink: &MetricsSink, p: &Pilgrimage, event: &Event) {
    let state = event.to().name();
    let labels = [
        ("pilgrimage", p.id.as_str()),
        ("event", event.kind()),
        ("state", state),
    ];
    let mut points = vec![
        Point::Count {
            name: TRANSITIONS,
            value: 1,
        },
        Point::Gauge {
            name: WALKS,
            value: f64::from(p.walks()),
        },
        Point::Gauge {
            name: DEFECTS,
            value: f64::from(p.defects()),
        },
    ];
    match event {
        Event::WalkStarted { n: 1, .. } => points.push(Point::Count {
            name: STARTED,
            value: 1,
        }),
        Event::DefectsFiled { count } => points.push(Point::Count {
            name: DEFECTS_FILED,
            value: u64::from(*count),
        }),
        Event::Done => points.push(Point::Count {
            name: CLOSED,
            value: 1,
        }),
        Event::Clean => {
            if let (Some(landed), Some(clean)) = (p.landed_at(), p.clean_at()) {
                points.push(Point::Seconds {
                    name: CLEAN_SECONDS,
                    value: clean.saturating_sub(landed) as f64,
                });
            }
        }
        _ => {}
    }
    sink.push(&points, &labels);
}

#[cfg(test)]
mod tests;

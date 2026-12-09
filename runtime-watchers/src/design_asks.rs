//! DESIGN WITHOUT ASK: a design page in draft or in-review that no open ask names. Each tick
//! asks the world for the pages and the text of every open ask.
//! Topic: a condition, retained on `watch/design-asks/all` while any page has no ask, or the
//! pages cannot be listed.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::carried;
use task_kernel::watch_topics::{self, Standing, Watched};

pub const STREAM: &str = "watch.design-asks";
pub const TICK: EventKindTag = "design-asks.tick";
pub const STATE: EventKindTag = "design-asks.state";
pub const LOOK: EventKindTag = "design-asks.look";
pub const OBSERVE: &str = "design-asks.observe";
pub const NAME: &str = "design-asks";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesignAsks {
    pub interval_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub rel: String,
    pub status: String,
    pub writer: String,
    pub urls: Vec<String>,
}

/// `failure` is set when the brain or the ask store could not be read; `asks` is then empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub failure: Option<String>,
    /// Epoch seconds at which the harness's restart of the ask store is over, when the read was refused inside one.
    #[serde(default)]
    pub restart_ends_at: Option<u64>,
    pub asks: String,
    pub pages: Vec<Page>,
}

/// Carried between ticks: what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watched,
}

fn asked(page: &Page, asks: &str) -> bool {
    let slug = page.rel.rsplit('/').next().unwrap_or("");
    let slug = slug.strip_suffix(".md").unwrap_or(slug);
    asks.contains(&page.rel)
        || asks.contains(slug)
        || page.urls.iter().any(|u| asks.contains(u.as_str()))
}

fn uncovered(snap: &Snapshot) -> impl Iterator<Item = &Page> {
    snap.pages
        .iter()
        .filter(|p| matches!(p.status.as_str(), "draft" | "in-review") && !asked(p, &snap.asks))
}

fn uncovered_line(p: &Page) -> String {
    let writer = if p.writer.is_empty() {
        "unknown"
    } else {
        p.writer.as_str()
    };
    format!("DESIGN WITHOUT ASK: {} is {} and no open ask names it (written by {writer}); post one with work ask --class design", p.rel, p.status)
}

fn failed_line(why: &str) -> String {
    format!("DESIGN-ASKS FAILED: {why}; designs without an ask cannot be listed")
}

const FAILED: &str = "failed/";

/// What the topic holds after this pass. A pass that cannot list the pages ends none of their
/// conditions.
fn standing(watch: &Watched, snap: &Snapshot) -> Vec<Standing> {
    if snap.restart_ends_at.is_some() {
        return watch.held.clone();
    }
    if let Some(why) = &snap.failure {
        let mut held: Vec<Standing> = watch
            .held
            .iter()
            .filter(|h| !h.id.starts_with(FAILED))
            .cloned()
            .collect();
        held.push(
            watch.kept(&task_kernel::watch_topics::digest_id(FAILED, why), "all", || {
                failed_line(why)
            }),
        );
        return held;
    }
    uncovered(snap)
        .map(|p| {
            watch.kept(&format!("{}/{}", p.rel, p.status), "all", || {
                uncovered_line(p)
            })
        })
        .collect()
}

impl DesignAsks {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("design-asks/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn carry(view: &Projection, stream: &StreamKey) -> Carry {
        view.events(stream)
            .iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .and_then(|e| serde_json::from_str(&e.kind.body).ok())
            .unwrap_or_default()
    }

    fn answers_observe(view: &Projection, ev: &Event) -> bool {
        let Some(cause) = &ev.cause else { return false };
        view.events(&ev.stream)
            .iter()
            .rev()
            .find(|e| &e.id == cause && e.kind.tag == EFFECT_REQUESTED)
            .and_then(|e| serde_json::from_str::<serde_json::Value>(&e.kind.body).ok())
            .is_some_and(|b| b["spec"]["name"] == OBSERVE)
    }
}

impl Handler for DesignAsks {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, LOOK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let probe = || {
            Command::Probe(EffectSpec::probe(
                OBSERVE,
                carried::<Carry>(view, &ev.stream, STATE).watch.input(NAME),
                DEADLINE_MS,
            ))
        };
        if ev.kind.tag == LOOK {
            return vec![probe()];
        }
        if ev.kind.tag == TICK {
            return vec![
                probe(),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if let Some(again) = watch_topics::again(
            view,
            ev,
            &carried::<Carry>(view, &ev.stream, STATE).watch.published,
        ) {
            return vec![Command::Effect(again)];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED || !Self::answers_observe(view, ev) {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let carry = Self::carry(view, &ev.stream);
        let mut next = carry.clone();
        let change = next.watch.pass(NAME, standing(&carry.watch, &snap), ev.at);
        ctx.event()
            .set("design_asks.held", next.watch.held.len() as u64);
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(change.map(Command::Effect));
        cmds.extend(snap.restart_ends_at.map(|end| Command::Timer {
            at: (end * 1000).max(ev.at + 1),
            kind: EventKind::new(LOOK, ""),
        }));
        cmds
    }
}

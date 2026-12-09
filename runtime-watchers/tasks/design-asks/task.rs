//! DESIGN WITHOUT ASK: a design page in draft or in-review that no open ask names. Each tick
//! asks the world for the pages and the text of every open ask.
//! Topic: a condition, retained on `watch/design-asks/all` while any page has no ask, or the
//! pages cannot be listed.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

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
        held.push(watch.kept(
            &task_kernel::watch_topics::digest_id(FAILED, why),
            "all",
            || failed_line(why),
        ));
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

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn design_asks_snapshot(&self) -> Result<String, String>;
}

/// What this task reads of the host's settings.
pub trait SettingsBinding: crate::Config {
    fn mail_root(&self) -> &std::path::Path;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::{self, *};
    use std::sync::{Arc, Mutex};

    fn row() -> Registration {
        DesignAsks {
            interval_ms: 60_000,
        }
        .registration()
    }

    fn page(rel: &str, status: &str) -> Page {
        Page {
            rel: rel.into(),
            status: status.into(),
            writer: String::new(),
            urls: vec![],
        }
    }

    fn world(snap: Snapshot) -> impl Fn() -> String + Send + Sync + 'static {
        move || serde_json::to_string(&snap).unwrap()
    }

    #[test_id(t2mc086)]
    #[test]
    fn a_draft_page_no_ask_names_is_held_with_its_writer_unknown() {
        let snap = Snapshot {
            pages: vec![page("designs/a.md", "draft")],
            ..Default::default()
        };
        let mut rig = watching(row(), OBSERVE, world(snap));
        tick(&mut rig, STREAM, TICK);
        let text = publishes(&rig)[0].to_string();
        assert!(text.contains("designs/a.md is draft"), "{text}");
        assert!(text.contains("written by unknown"), "{text}");
    }

    #[test_id(tfr48s3)]
    #[test]
    fn a_page_named_by_slug_or_url_in_an_ask_is_covered() {
        let mut by_url = page("designs/b.md", "in-review");
        by_url.urls = vec!["https://x/b".into()];
        let snap = Snapshot {
            asks: "review the a design and https://x/b".into(),
            pages: vec![page("designs/a.md", "draft"), by_url],
            ..Default::default()
        };
        let mut rig = watching(row(), OBSERVE, world(snap));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty(), "{:?}", publishes(&rig));
    }

    #[test_id(to13m0f)]
    #[test]
    fn an_approved_page_is_never_held() {
        let snap = Snapshot {
            pages: vec![page("designs/a.md", "approved")],
            ..Default::default()
        };
        let mut rig = watching(row(), OBSERVE, world(snap));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(tubvlwu)]
    #[test]
    fn an_unreadable_listing_is_held_as_failed() {
        let snap = Snapshot {
            failure: Some("brain down".into()),
            ..Default::default()
        };
        let mut rig = watching(row(), OBSERVE, world(snap));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig)[0]
            .to_string()
            .contains("DESIGN-ASKS FAILED: brain down"));
    }

    #[test_id(tkruwmz)]
    #[test]
    fn a_failed_pass_ends_no_page_condition() {
        let seen = Arc::new(Mutex::new(0));
        let s = seen.clone();
        let mut rig = watching(row(), OBSERVE, move || {
            let mut n = s.lock().unwrap();
            *n += 1;
            let snap = if *n == 1 {
                Snapshot {
                    pages: vec![page("designs/a.md", "draft")],
                    ..Default::default()
                }
            } else {
                Snapshot {
                    failure: Some("down".into()),
                    ..Default::default()
                }
            };
            serde_json::to_string(&snap).unwrap()
        });
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        assert!(
            publishes(&rig)
                .iter()
                .all(|p| p["clear"].as_array().is_none_or(|c| c.is_empty())),
            "{:?}",
            publishes(&rig)
        );
    }

    #[test_id(tpf510y)]
    #[test]
    fn a_page_gaining_an_ask_clears_its_condition() {
        let seen = Arc::new(Mutex::new(0));
        let s = seen.clone();
        let mut rig = watching(row(), OBSERVE, move || {
            let mut n = s.lock().unwrap();
            *n += 1;
            let asks = if *n == 1 { "" } else { "a" };
            serde_json::to_string(&Snapshot {
                asks: asks.into(),
                pages: vec![page("designs/a.md", "draft")],
                ..Default::default()
            })
            .unwrap()
        });
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        let all = publishes(&rig);
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[1]["clear"].as_array().map(Vec::len), Some(1));
    }

    #[test_id(ty4jzsk)]
    #[test]
    fn a_refused_read_inside_a_restart_looks_again_when_it_is_over() {
        let snap = Snapshot {
            failure: Some("restarting".into()),
            restart_ends_at: Some(90),
            ..Default::default()
        };
        let mut rig = watching(row(), OBSERVE, world(snap));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
        assert_eq!(rigs::asked(&rig, OBSERVE), 1);
        rig.advance(90_000).unwrap();
        assert_eq!(
            rigs::asked(&rig, OBSERVE),
            3,
            "tick at 60s and the look at 90s"
        );
    }

    #[test_id(t9xabpp)]
    #[test]
    fn each_tick_asks_for_one_observe_and_rearms_the_next_tick() {
        let mut rig = watching(row(), OBSERVE, world(Snapshot::default()));
        tick(&mut rig, STREAM, TICK);
        rig.advance(120_000).unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 3);
    }
}

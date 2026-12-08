//! DESIGN WITHOUT ASK: a design page in draft or in-review that no open ask names. Each tick
//! asks the world for the pages and the text of every open ask.
//! Topic: a condition, retained on `watch/design-asks/all` while any page has no ask, or the
//! pages cannot be listed.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::carried;
use crate::watch_topics::{self, Standing, Watched};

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
            watch.kept(&crate::watch_topics::digest_id(FAILED, why), "all", || {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DesignAsks {
        DesignAsks {
            interval_ms: 600_000,
        }
    }

    fn page(rel: &str, status: &str) -> Page {
        Page {
            rel: rel.into(),
            status: status.into(),
            writer: "sp-w".into(),
            urls: vec![],
        }
    }

    fn snap(pages: Vec<Page>, asks: &str) -> Snapshot {
        Snapshot {
            failure: None,
            restart_ends_at: None,
            asks: asks.into(),
            pages,
        }
    }

    const REL: &str = "wiki/projects/zed/designs/alpha.md";

    fn held(s: &Snapshot) -> Vec<String> {
        standing(&Watched::default(), s)
            .into_iter()
            .map(|c| c.line)
            .collect()
    }

    #[test_id(t3wrlbo)]
    #[test]
    fn an_uncovered_draft_is_held_with_the_ask_to_post() {
        assert_eq!(held(&snap(vec![page(REL, "draft")], "")), [format!("DESIGN WITHOUT ASK: {REL} is draft and no open ask names it (written by sp-w); post one with work ask --class design")]);
    }

    #[test_id(tz5t8f3)]
    #[test]
    fn a_page_is_covered_by_path_slug_or_artifact_url_and_only_draft_or_review_counts() {
        let mut with_url = page(REL, "in-review");
        with_url.urls = vec!["https://claude.ai/artifact/AAAA".into()];
        assert!(held(&snap(
            vec![with_url.clone()],
            "see https://claude.ai/artifact/AAAA"
        ))
        .is_empty());
        assert_eq!(
            held(&snap(vec![with_url], "https://claude.ai/artifact/BBBB")).len(),
            1
        );
        assert!(held(&snap(vec![page(REL, "draft")], &format!("approve {REL}"))).is_empty());
        assert!(held(&snap(vec![page(REL, "draft")], "approve alpha please")).is_empty());
        assert!(held(&snap(vec![page(REL, "approved")], "")).is_empty());
    }

    #[test_id(tjlfhvt)]
    #[test]
    fn a_failure_is_held_and_never_read_as_no_designs() {
        let mut watch = Watched::default();
        watch.pass(
            NAME,
            standing(&watch, &snap(vec![page(REL, "draft")], "")),
            1,
        );
        let bad = Snapshot {
            failure: Some("the brain is gone".into()),
            ..Snapshot::default()
        };
        let lines: Vec<String> = standing(&watch, &bad).into_iter().map(|c| c.line).collect();
        assert_eq!(
            lines.len(),
            2,
            "the page's condition does not end: {lines:?}"
        );
        assert!(
            lines.contains(
                &"DESIGN-ASKS FAILED: the brain is gone; designs without an ask cannot be listed"
                    .to_string()
            ),
            "{lines:?}"
        );
    }

    #[test_id(tueyxgb)]
    #[test]
    fn an_uncovered_draft_publishes_the_condition_on_its_topic() {
        let world = serde_json::to_string(&snap(vec![page(REL, "draft")], "")).unwrap();
        let mut rig = watch_topics::fired(cfg().registration(), DesignAsks::boot(), OBSERVE, world);
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["all"])
        );
        assert!(
            change.set["all"]
                .text
                .starts_with(&format!("DESIGN WITHOUT ASK: {REL} is draft")),
            "{change:?}"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    fn refused(restart_ends_at: Option<u64>) -> String {
        serde_json::to_string(&Snapshot {
            failure: Some(
                "the ask store could not be read: 127.0.0.1:3307 Connection refused".into(),
            ),
            restart_ends_at,
            ..Snapshot::default()
        })
        .unwrap()
    }

    fn looks(answers: Vec<String>) -> runtime::taskrig::TaskRig {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut rig = runtime::taskrig::TaskRig::new(1, cfg().registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                Ok(answers[next
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    .min(answers.len() - 1)]
                .clone())
            });
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig
    }

    #[test_id(tqx4k7m)]
    #[test]
    fn a_refusal_inside_a_harness_restart_raises_nothing_and_the_look_after_it_reports() {
        let clean = serde_json::to_string(&snap(vec![page(REL, "draft")], "")).unwrap();
        let mut rig = looks(vec![refused(Some(120)), clean]);
        assert!(
            watch_topics::asked(&rig).is_empty(),
            "no condition while the store restarts"
        );
        rig.advance(119_000).unwrap();
        assert!(watch_topics::asked(&rig).is_empty());
        rig.advance(2_000).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish after the restart ends")
        };
        assert!(
            change.set["all"].text.starts_with("DESIGN WITHOUT ASK:"),
            "{change:?}"
        );
    }

    #[test_id(tn8c2vd)]
    #[test]
    fn a_refusal_outside_a_restart_or_after_it_ended_publishes_the_failure() {
        let rig = looks(vec![refused(None)]);
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert!(
            change.set["all"]
                .text
                .starts_with("DESIGN-ASKS FAILED: the ask store could not be read: "),
            "{change:?}"
        );

        let mut rig = looks(vec![refused(Some(120)), refused(None)]);
        rig.advance(121_000).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert!(
            change.set["all"]
                .text
                .starts_with("DESIGN-ASKS FAILED: the ask store could not be read: "),
            "{change:?}"
        );
    }
}

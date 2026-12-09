//! CLAIMS: each live item at or past its 4th builder claim, with how each kept earlier builder
//! session ended, held on `watch/claim-count/<id>`. The watcher only reports; the count and the
//! end reasons are the lifecycle row's, read through the store's live list.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::carried;
use task_kernel::watch_topics::{self, Change, Published};

pub const STREAM: &str = "watch.claim-count";
pub const TICK: EventKindTag = "claim-count.tick";
pub const STATE: EventKindTag = "claim-count.state";
pub const OBSERVE: &str = "claim-count.observe";
pub const NAME: &str = "claim-count";
const ROW_PARTS: &[Part] = &[Part::Map {
    name: "published",
    drop: &[],
}];
const OBSERVE_DEADLINE_MS: u64 = 30_000;
/// How many session ends a row keeps (`lifecycle::bead::SESSION_ENDS_KEPT`).
const ENDS_KEPT: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimCount {
    pub interval_ms: u64,
    pub every: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    pub id: String,
    pub n: u32,
    pub ends: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub rows: Vec<Claims>,
}

/// Carried between ticks: what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub published: Published,
}

fn end_text(e: &serde_json::Value) -> String {
    let text = |k: &str| {
        e[k].as_str()
            .map(str::to_string)
            .or_else(|| e[k].as_u64().map(|n| n.to_string()))
    };
    format!(
        "#{} {} -> {}",
        text("claim").unwrap_or_else(|| "?".into()),
        text("left").unwrap_or_else(|| "?".into()),
        text("back").unwrap_or_else(|| "-".into())
    )
}

fn line(c: &Claims) -> String {
    let ends: Vec<String> = c.ends.iter().map(end_text).collect();
    let cut = if c.n.saturating_sub(1) > ENDS_KEPT {
        " (newest 8 kept)"
    } else {
        ""
    };
    format!(
        "CLAIMS {}: claimed by a builder {} times and not landed; earlier sessions: {}{cut}",
        c.id,
        c.n,
        ends.join("; ")
    )
}

/// The pass's topics: every live item with at least `every` claims holds its line.
pub fn topics(
    published: &Published,
    snap: &Snapshot,
    every: u32,
    now_ms: u64,
) -> (Published, Option<Change>) {
    let over = snap.rows.iter().filter(|r| r.n >= every.max(1));
    watch_topics::settle(
        NAME,
        published,
        over.map(|r| (r.id.clone(), line(r))).collect(),
        now_ms,
    )
}

impl ClaimCount {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("claim-count/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for ClaimCount {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            let held =
                watch_topics::carried(NAME, &carried::<Carry>(view, &ev.stream, STATE).published);
            return vec![
                Command::Probe(EffectSpec::probe(OBSERVE, held, OBSERVE_DEADLINE_MS)),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if ev.kind.tag == EFFECT_TIMED_OUT {
            let carry: Carry = carried(view, &ev.stream, STATE);
            return watch_topics::again(view, ev, &carry.published)
                .map(Command::Effect)
                .into_iter()
                .collect();
        }
        let observed = ev.cause.as_ref().is_some_and(|cause| {
            view.events(&ev.stream)
                .iter()
                .rev()
                .find(|e| &e.id == cause && e.kind.tag == EFFECT_REQUESTED)
                .and_then(|e| serde_json::from_str::<serde_json::Value>(&e.kind.body).ok())
                .is_some_and(|b| b["spec"]["name"] == OBSERVE)
        });
        if !observed {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let carry: Carry = carried(view, &ev.stream, STATE);
        let (published, change) = topics(&carry.published, &snap, self.every, ev.at);
        let next = Carry { published };
        ctx.event().set("claim_count.live", snap.rows.len() as u64);
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(change.map(|c| Command::Effect(watch_topics::effect(&c, ev.at))));
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::{self, *};

    fn claims(id: &str, n: u32) -> Claims {
        Claims {
            id: id.into(),
            n,
            ends: vec![serde_json::json!({"claim": 1, "left": "done", "back": "queue"})],
        }
    }

    fn row(every: u32) -> Registration {
        ClaimCount {
            interval_ms: 60_000,
            every,
        }
        .registration()
    }

    fn world(rows: Vec<Claims>) -> impl Fn() -> String + Send + Sync + 'static {
        move || serde_json::to_string(&Snapshot { rows: rows.clone() }).unwrap()
    }

    #[test_id(tbc38ao)]
    #[test]
    fn only_items_at_or_past_the_threshold_are_held() {
        let mut rig = watching(
            row(4),
            OBSERVE,
            world(vec![
                claims("sp-a", 3),
                claims("sp-b", 4),
                claims("sp-c", 7),
            ]),
        );
        tick(&mut rig, STREAM, TICK);
        assert_eq!(set_subjects(&rig).len(), 2, "{:?}", publishes(&rig));
        let text = publishes(&rig)[0].to_string();
        assert!(text.contains("CLAIMS sp-b: claimed by a builder 4 times"));
        assert!(!text.contains("sp-a"));
    }

    #[test_id(tb7g4l4)]
    #[test]
    fn a_line_names_each_earlier_session_end() {
        let line = line(&claims("sp-b", 2));
        assert!(
            line.ends_with("earlier sessions: #1 done -> queue"),
            "{line}"
        );
    }

    #[test_id(tjjv30s)]
    #[test]
    fn a_line_says_when_older_ends_were_cut() {
        assert!(line(&claims("sp-b", 10)).ends_with("(newest 8 kept)"));
        assert!(!line(&claims("sp-b", 9)).contains("newest 8"));
    }

    #[test_id(ti7g4ea)]
    #[test]
    fn an_item_that_lands_clears_its_topic() {
        let published = Published::new();
        let snap = Snapshot {
            rows: vec![claims("sp-b", 5)],
        };
        let (held, change) = topics(&published, &snap, 4, 1000);
        assert!(change.is_some());
        let (_, change) = topics(&held, &Snapshot::default(), 4, 2000);
        assert_eq!(change.expect("a clear").clear.len(), 1);
    }

    #[test_id(ts2gf2x)]
    #[test]
    fn an_unchanged_world_publishes_once() {
        let mut rig = watching(row(4), OBSERVE, world(vec![claims("sp-b", 5)]));
        tick(&mut rig, STREAM, TICK);
        rig.advance(120_000).unwrap();
        assert_eq!(publishes(&rig).len(), 1);
        assert_eq!(rigs::asked(&rig, OBSERVE), 3);
    }

    #[test_id(tz2h8ex)]
    #[test]
    fn a_threshold_of_zero_is_read_as_one() {
        let (_, change) = topics(
            &Published::new(),
            &Snapshot {
                rows: vec![claims("sp-b", 1)],
            },
            0,
            1000,
        );
        assert!(change.is_some());
    }
}

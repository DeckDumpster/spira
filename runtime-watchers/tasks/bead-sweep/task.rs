//! `bead-sweep`'s row: its decision is the `bead-sweep` decider's, called on the decider contract
//! with the store reads it declares; here are the runners that read its files and repair.

pub mod config;
mod reads;
mod row;
pub use deciders::bead_sweep::{claim_unset, content_argv, live_beads, repairable};
pub use deciders::bead_sweep::{
    store_part, terminal_of, unrowed, Bead, Carry, Decide, Files, Repair, Repaired, Reservation,
    Row, Snapshot, Stop, NAME, OBSERVE, REPAIR, STATE, STREAM, SWEPT_STATES, TICK,
};
pub use row::{TaskRow, CLASSES};

use decider::Decider;
use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

use super::{answers_observe, carried};

const PARTS: &[Part] = &[
    Part::Map {
        name: "published",
        drop: &[],
    },
    Part::Field("asking"),
];

/// The carry as rows: what is held by subject, the ids to read, and each finding's key as a row.
fn split(body: &str) -> std::collections::BTreeMap<String, String> {
    let carry: Carry = serde_json::from_str(body).unwrap_or_default();
    let mut rows = runtime::rows::split(body, PARTS);
    rows.extend(
        carry
            .seen
            .into_iter()
            .map(|l| (runtime::rows::entry_key("seen", &l), l)),
    );
    rows
}

fn join(rows: &std::collections::BTreeMap<String, String>) -> String {
    let mut carry: Carry =
        serde_json::from_str(&runtime::rows::join(rows, PARTS)).unwrap_or_default();
    carry.seen = rows
        .iter()
        .filter(|(k, _)| k.starts_with("seen/"))
        .map(|(_, l)| l.clone())
        .collect();
    serde_json::to_string(&carry).unwrap_or_default()
}

pub fn registration(config: deciders::bead_sweep::Config) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "bead-sweep.heard",
        source: None,
    };
    Registration::new(NAME, Annotated(Decides::new(decide, config, wiring)))
        .with_facts(&asks)
        .with_rows(RowCodec {
            stream: STREAM,
            also: &[],
            tag: STATE,
            split,
            join,
        })
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("bead-sweep/boot", STREAM, EventKind::new(TICK, ""))
}

/// Puts on a look's own wide event how many findings the row holds after it.
struct Annotated<H>(H);

impl<H: Handler> Handler for Annotated<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.0.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let cmds = self.0.handle(ctx, view, ev);
        if ev.stream.0 == STREAM
            && ev.kind.tag == EFFECT_SUCCEEDED
            && answers_observe(view, ev, OBSERVE)
        {
            let after = cmds
                .iter()
                .find_map(|c| match c {
                    Command::Emit(k) | Command::Note(k) if k.tag == STATE => {
                        serde_json::from_str::<Carry>(&k.body).ok()
                    }
                    _ => None,
                })
                .unwrap_or_else(|| carried(view, &ev.stream, STATE));
            ctx.event().set("bead-sweep.found", after.seen.len() as u64);
        }
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn sweep_files(&self) -> Result<String, String>;
    fn sweep_repair(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqf7b65)]
    #[test]
    fn the_carry_kept_as_rows_comes_back_whole() {
        let mut carry = Carry {
            asking: "sp-a,sp-b".into(),
            ..Carry::default()
        };
        carry.seen.insert("SUSPECT sp-a READY POISONED (x)".into());
        carry.published.insert(
            "sp-a".into(),
            decider::Condition {
                level: "P2".into(),
                text: "SUSPECT sp-a READY POISONED (x)".into(),
                since: 1,
                at: 2,
            },
        );
        let body = serde_json::to_string(&carry).unwrap();
        let back: Carry = serde_json::from_str(&join(&split(&body))).unwrap();
        assert_eq!(back, carry);
        let before: Carry = serde_json::from_str(&join(&Default::default())).unwrap();
        assert_eq!(
            before.asking, "none",
            "an earlier release's rows read the ids as none"
        );
    }

    #[test_id(tlbbuzv)]
    #[test]
    fn the_deciders_copies_answer_as_the_crates_they_were_taken_from() {
        let holds = vec!["manual".to_string()];
        for reason in [
            "review-by:2026-12-31 look again",
            "review-by:2026-02-29 not a day",
            "review-by:2026-12-31T23:59:59Z late",
            "review-by:2026-12-31T24:00:00Z no",
            "review-by:tomorrow",
            "plain words",
        ] {
            for raised in [None, Some("review-by:2027-01-01 raised")] {
                let ours = deciders::bead_sweep::hold_review_of(&holds, reason, raised);
                assert_eq!(
                    ours,
                    bead::hold_review::hold_review_of(&holds, reason, raised),
                    "{reason}"
                );
            }
        }
        let rows = r#"[{"bead_id":"a","state":"LANDED"},{"bead_id":"b","state":"SUPERSEDED"},
            {"bead_id":"c","state":"DROPPED"},{"bead_id":"d","state":"DONE"},
            {"bead_id":"e","state":"READY"}]"#;
        let terminal: Vec<String> = terminal_of(rows)
            .unwrap()
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        let theirs: Vec<&str> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .zip(["LANDED", "SUPERSEDED", "DROPPED", "DONE", "READY"])
            .filter(|(_, s)| spira_store::lc_state::is_terminal(s))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(terminal, theirs);
        for (flag, set) in [
            ("1", true),
            ("true", true),
            ("0", false),
            ("", false),
            ("false", false),
        ] {
            let listed = format!(r#"[{{"bead_id":"x","express":{flag:?}}}]"#);
            let rows = store_part("ask", &listed, &[]).unwrap();
            assert_eq!(rows[0].express, set, "{flag}");
            let theirs = spira_store::lc_state::express(Some(&serde_json::json!(flag)));
            assert_eq!(theirs, Ok(set));
        }
    }

    #[test_id(ttmlbet)]
    #[test]
    fn the_sentinel_call_named_is_the_task_whose_carry_the_scheduler_hands_over() {
        assert_eq!(
            deciders::bead_sweep::CALL,
            task_kernel::shape::SENTINEL_CALL_STREAM
                .strip_prefix("task.")
                .unwrap()
        );
    }

    #[test_id(tkico86)]
    #[test]
    fn a_live_beads_open_is_judged_by_the_non_work_scope_and_a_bead_with_no_id_is_skipped() {
        use spira_config::nonwork::{is_open, Kind};
        let printed = r#"[{"id":"a","status":"open","labels":["repo:x"],"priority":1,"title":"t"},
            {"id":"b","status":"in_progress"},{"id":"c","status":"blocked"},{"status":"open"}]"#;
        let beads = live_beads(printed).unwrap();
        let open: Vec<(&str, bool)> = beads.iter().map(|b| (b.id.as_str(), b.open)).collect();
        assert_eq!(open, [("a", true), ("b", false), ("c", false)]);
        for (b, status) in beads.iter().zip(["open", "in_progress", "blocked"]) {
            assert_eq!(b.open, is_open(Kind::Ask, status), "{status}");
        }
        assert_eq!((beads[0].priority, beads[1].priority), (1, 2));
        assert!(live_beads("{}").is_err());
    }
}

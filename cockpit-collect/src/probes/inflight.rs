//! `inflight_keys` — every running unit of work in one place, for the pane's WORK IN FLIGHT
//! section and its headline segment. Each kind is read from the component that owns it;
//! a kind that cannot be read is `?`, never zero, and the segment says so (`?rounds`).

use super::{push, Cfg, Kv};
use crate::io;
use crate::quoting::sanitize;
use spira_store::incoming_hold::Shown;
use std::path::Path;

const MAX_ROWS: usize = 12;
const KINDS: [(&str, &str); 2] = [("dwarf", "dwarves"), ("round", "rounds")];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub subject: String,
    pub detail: String,
    pub started: Option<i64>,
    pub progress: Option<(u64, Option<u64>)>,
    /// Why an attempt awaits its executor's confirmation, led by its phase; `None` on every other row.
    pub why: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum World {
    Running,
    Draining,
    Halted,
}

/// The incoming-hold switch as the store's typed `incoming-hold show` answer reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    Off,
    Held {
        owner: String,
        since: i64,
        review_by: String,
        overdue: bool,
        standing: usize,
    },
    Unread,
}

const MAX_HOLD_PAGES: usize = 200;

/// Every page of `incoming-hold show` as one `Incoming`; a page that cannot be read is `Unread`.
fn incoming(show: &dyn Fn(Option<&str>) -> Option<String>) -> Incoming {
    let page = |after: Option<&str>| -> Option<Shown> { serde_json::from_str(&show(after)?).ok() };
    let Some(mut all) = page(None) else {
        return Incoming::Unread;
    };
    for _ in 0..MAX_HOLD_PAGES {
        let Some(after) = all.next.take() else {
            return match all.on {
                None => Incoming::Off,
                Some(s) => Incoming::Held {
                    owner: s.owner,
                    since: s.since,
                    review_by: s.review_by,
                    overdue: all.overdue,
                    standing: all.standing,
                },
            };
        };
        let Some(more) = page(Some(&after)) else {
            return Incoming::Unread;
        };
        all.standing += more.standing;
        all.next = more.next;
    }
    Incoming::Unread
}

fn utc_minute(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60
    )
}

fn incoming_part(incoming: &Incoming) -> Option<String> {
    match incoming {
        Incoming::Off => None,
        Incoming::Unread => Some("?incoming".to_string()),
        Incoming::Held {
            owner,
            since,
            review_by,
            overdue,
            standing,
        } => Some(format!(
            "incoming held \u{b7} {standing} (by {}, since {}, review by {}{})",
            sanitize(owner).replace('|', "/"),
            utc_minute(*since),
            sanitize(review_by).replace('|', "/"),
            if *overdue { ", overdue" } else { "" }
        )),
    }
}

/// What the dwarf rows are read through.
struct Dwarves<'a> {
    /// The control store's `list-attempts` answer; `None` when it could not be read.
    attempts: &'a dyn Fn() -> Option<String>,
    /// The model a rune's persona resolves to, when one does.
    model: &'a dyn Fn(&str) -> Option<String>,
    /// `incoming-hold show [--after ID]`'s answer; `None` when it could not be read.
    hold: &'a dyn Fn(Option<&str>) -> Option<String>,
}

pub fn inflight_keys(_cfg: &Cfg) -> Kv {
    let spec = spira_config::process::spec().ok();
    let attempts = || super::lc::verb(&["list-attempts"]);
    let model = |rune: &str| persona_model(spec.as_deref(), rune);
    let hold = |after: Option<&str>| match after {
        None => super::lc::verb(&["incoming-hold", "show"]),
        Some(id) => super::lc::verb(&["incoming-hold", "show", "--after", id]),
    };
    let src = Dwarves {
        attempts: &attempts,
        model: &model,
        hold: &hold,
    };
    inflight_keys_with(&io::run_dir(), &src, round_rows)
}

/// `persona.<rune>.model` of the config `spec` names; `None` when it does not resolve.
fn persona_model(spec: Option<&str>, rune: &str) -> Option<String> {
    dwarf::conf::persona_model(rune, spec?).ok()
}

fn inflight_keys_with(run: &Path, src: &Dwarves, rounds: impl FnOnce() -> Option<Vec<Row>>) -> Kv {
    let sources = [dwarf_rows(src), rounds()];
    compose(&sources, world(run), &incoming(src.hold))
}

fn world(run: &Path) -> Option<World> {
    if run.join("world.halted").exists() {
        Some(World::Halted)
    } else if run.join("world.draining").exists() {
        Some(World::Draining)
    } else if run.is_dir() {
        Some(World::Running)
    } else {
        None
    }
}

/// One row for each non-terminal attempt; `None` when the records cannot be read.
fn dwarf_rows(src: &Dwarves) -> Option<Vec<Row>> {
    attempt_rows(&(src.attempts)()?, src.model)
}

/// The rows of a `list-attempts` answer; `model` is the persona's model, shown for an attempt
/// whose adapter reported no placement.
pub fn attempt_rows(answer: &str, model: &dyn Fn(&str) -> Option<String>) -> Option<Vec<Row>> {
    let answer: serde_json::Value = serde_json::from_str(answer).ok()?;
    let mut rows = Vec::new();
    for a in answer.get("attempts")?.as_array()? {
        let text = |k: &str| a.get(k).and_then(|v| v.as_str());
        let state = lifecycle::attempt::AttemptState::from_str(text("state")?)?;
        if state.is_terminal() {
            continue;
        }
        let rune = text("rune")?;
        let attempt_id = text("attempt_id");
        let awaiting = a
            .get("awaiting_since")
            .and_then(|v| v.as_i64())
            .filter(|t| *t > 0);
        let placement = a.get("placement").filter(|p| !p.is_null());
        let placed = |k: &str| placement?.get(k)?.as_str().filter(|v| !v.is_empty());
        let who = match placed("allocation") {
            Some(allocation) => allocation,
            None => text("executor")
                .filter(|e| !e.is_empty())
                .map_or_else(|| text("worker"), Some)?,
        };
        let phase = state.as_str().to_lowercase();
        let mut parts = vec![rune.to_string(), who.to_string(), text("slot")?.to_string()];
        match awaiting {
            Some(_) => {
                parts.push("awaiting confirmation".to_string());
                parts.push(attempt_id?.to_string());
            }
            None => parts.push(phase.clone()),
        }
        match (placement, placed("engine"), placed("model")) {
            (None, ..) => parts.extend(model(rune)),
            (Some(_), Some(engine), Some(m)) => parts.push(format!("{engine}/{m}")),
            (Some(_), ..) => {}
        }
        let why = awaiting.map(|_| match text("awaiting_why").filter(|w| !w.is_empty()) {
            Some(w) => format!("{phase}: {w}"),
            None => phase.clone(),
        });
        rows.push(Row {
            subject: text("bead").unwrap_or(attempt_id?).to_string(),
            detail: parts.join(" "),
            started: awaiting.or_else(|| {
                a.get("reserved_at")
                    .and_then(|v| v.as_i64())
                    .filter(|t| *t > 0)
            }),
            progress: None,
            why,
        });
    }
    rows.sort_by(|a, b| a.subject.cmp(&b.subject));
    Some(rows)
}

fn round_rows() -> Option<Vec<Row>> {
    let batches = super::round::parse_batches(&super::round::list_batches()?)?;
    Some(
        batches
            .iter()
            .filter(|b| !super::round::terminal(&b.state) && b.state != "DISCARDED")
            .map(|b| Row {
                subject: format!("{}/{}", b.repo, b.id),
                detail: super::round::phase(&b.state).to_string(),
                started: Some(b.opened_at).filter(|t| *t > 0),
                progress: b
                    .progress
                    .as_ref()
                    .map(|p| (p.done as u64, p.total.map(|t| t as u64))),
                why: None,
            })
            .collect(),
    )
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The compact headline text. Same facts as the keys, composed once so the pane and Loom
/// cannot disagree about what is running.
pub fn segment(sources: &[Option<Vec<Row>>], world: Option<World>, incoming: &Incoming) -> String {
    let mut parts = Vec::new();
    for (i, (one, many)) in KINDS.iter().enumerate() {
        match &sources[i] {
            None => parts.push(format!("?{many}")),
            Some(rows) if rows.is_empty() => {}
            Some(rows) => {
                let mut s = plural(rows.len(), one, many);
                let prog: Vec<(u64, Option<u64>)> =
                    rows.iter().filter_map(|r| r.progress).collect();
                if !prog.is_empty() {
                    let done: u64 = prog.iter().map(|p| p.0).sum();
                    let total = if prog.iter().all(|p| p.1.is_some()) {
                        prog.iter()
                            .map(|p| p.1.unwrap_or(0))
                            .sum::<u64>()
                            .to_string()
                    } else {
                        "?".to_string()
                    };
                    s.push_str(&format!(" ({done}/{total})"));
                }
                parts.push(s);
            }
        }
    }
    let busy = parts.iter().any(|p| !p.starts_with('?'));
    let work_parts = parts.len();
    parts.extend(incoming_part(incoming));
    let tail = match (world, busy) {
        (Some(World::Halted), _) => "halted",
        (Some(World::Draining), true) => "draining",
        (Some(World::Draining), false) => "drained",
        (None, _) => "?world",
        (Some(World::Running), true) => "",
        (Some(World::Running), false) if work_parts == 0 => "idle",
        (Some(World::Running), false) => "",
    };
    if !tail.is_empty() {
        parts.push(tail.to_string());
    }
    format!("\u{2699} {}", parts.join(" \u{b7} "))
}

pub fn compose(sources: &[Option<Vec<Row>>; 2], world: Option<World>, incoming: &Incoming) -> Kv {
    let mut out = Kv::new();
    let mut total = 0;
    for (i, (one, _)) in KINDS.iter().enumerate() {
        let key = format!("SP_INFLIGHT_{}_N", one.to_uppercase());
        match &sources[i] {
            Some(rows) => {
                push(&mut out, &key, rows.len().to_string());
                for r in rows {
                    if total >= MAX_ROWS {
                        break;
                    }
                    let (d, t) = r.progress.map_or((String::new(), String::new()), |(d, t)| {
                        (d.to_string(), t.map_or("?".to_string(), |t| t.to_string()))
                    });
                    let started = r.started.map_or("?".to_string(), |s| s.to_string());
                    let why = r.why.as_ref().map_or(String::new(), |w| {
                        format!("|{}", sanitize(w).replace('|', "/"))
                    });
                    push(
                        &mut out,
                        &format!("SP_INFLIGHT_ROW{total}"),
                        format!(
                            "{one}|{}|{}|{started}|{d}|{t}{why}",
                            sanitize(&r.subject).replace('|', "/"),
                            sanitize(&r.detail).replace('|', "/")
                        ),
                    );
                    total += 1;
                }
            }
            None => push(&mut out, &key, "?"),
        }
    }
    let w = match world {
        Some(World::Running) => "running",
        Some(World::Draining) => "draining",
        Some(World::Halted) => "halted",
        None => "?",
    };
    push(&mut out, "SP_INFLIGHT_WORLD", w);
    push(
        &mut out,
        "SP_INFLIGHT_SEG",
        segment(sources, world, incoming),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(s: &str, d: &str, p: Option<(u64, Option<u64>)>) -> Row {
        Row {
            subject: s.into(),
            detail: d.into(),
            started: Some(100),
            progress: p,
            why: None,
        }
    }
    fn get<'a>(kv: &'a Kv, k: &str) -> &'a str {
        kv.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("<absent>")
    }

    fn attempt(id: &str, rune: &str, slot: &str, state: &str, bead: Option<&str>) -> String {
        serde_json::json!({
            "attempt_id": id, "rune": rune, "worker": "w-9", "slot": slot, "bead": bead,
            "state": state, "reserved_at": 700,
        })
        .to_string()
    }

    fn placed_attempt(id: &str, slot: &str, state: &str, p: (&str, &str, &str)) -> String {
        serde_json::json!({
            "attempt_id": id, "rune": "builder", "worker": "w-9", "slot": slot, "bead": id,
            "state": state, "executor": "far", "reserved_at": 700,
            "placement": {"allocation": p.0, "engine": p.1, "model": p.2},
        })
        .to_string()
    }

    #[test_id(t9xs8xy)]
    #[test]
    fn an_attempt_with_a_placement_shows_its_allocation_and_engine_model_not_the_adapter_or_persona(
    ) {
        let f = Fixture::new(
            "inflight-placed",
            Some(answer(&[
                placed_attempt("sp-a", "slot-a", "RUNNING", ("ws-a", "claude", "m-1")),
                placed_attempt("sp-b", "slot-b", "RUNNING", ("ws-b", "codex", "m-2")),
            ])),
        );
        let kv = f.pass();
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW0"),
            "dwarf|sp-a|builder ws-a slot-a running claude/m-1|700||"
        );
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW1"),
            "dwarf|sp-b|builder ws-b slot-b running codex/m-2|700||"
        );
    }

    #[test_id(tfuobn4)]
    #[test]
    fn an_awaiting_attempt_with_a_placement_keeps_the_awaiting_form_with_the_placement() {
        let mut a: serde_json::Value = serde_json::from_str(&placed_attempt(
            "sp-a",
            "slot-a",
            "CANCELLING",
            ("ws-a", "claude", "m-1"),
        ))
        .unwrap();
        a["awaiting_since"] = 800.into();
        a["awaiting_why"] = "stop sent".into();
        let rows = attempt_rows(&answer(&[a.to_string()]), &|_| Some("claude-x".into())).unwrap();
        assert_eq!(
            rows[0].detail,
            "builder ws-a slot-a awaiting confirmation sp-a claude/m-1"
        );
        assert_eq!(rows[0].why.as_deref(), Some("cancelling: stop sent"));
    }

    #[test_id(t4sd8xz)]
    #[test]
    fn an_incomplete_placement_shows_no_persona_model_beside_the_reported_allocation() {
        let mut a: serde_json::Value = serde_json::from_str(&placed_attempt(
            "sp-a",
            "slot-a",
            "RUNNING",
            ("ws-a", "claude", ""),
        ))
        .unwrap();
        a["placement"]["engine"] = "claude".into();
        let rows = attempt_rows(&answer(&[a.to_string()]), &|_| Some("claude-x".into())).unwrap();
        assert_eq!(rows[0].detail, "builder ws-a slot-a running");
    }

    fn answer(attempts: &[String]) -> String {
        format!("{{\"attempts\":[{}]}}", attempts.join(","))
    }

    /// A run directory, the attempt records the store answers and the models its personas resolve to.
    struct Fixture {
        dir: testkit::TempDir,
        attempts: Option<String>,
    }

    impl Fixture {
        fn new(name: &str, attempts: Option<String>) -> Fixture {
            Fixture {
                dir: testkit::TempDir::new(name),
                attempts,
            }
        }

        fn pass(&self) -> Kv {
            let attempts = || self.attempts.clone();
            let model = |rune: &str| (rune == "builder").then(|| "claude-x".to_string());
            let src = Dwarves {
                attempts: &attempts,
                model: &model,
                hold: &|_| {
                    Some(r#"{"on":null,"overdue":false,"standing":0,"marked":[]}"#.to_string())
                },
            };
            inflight_keys_with(self.dir.path(), &src, || Some(Vec::new()))
        }
    }

    #[test_id(t6y9k31)]
    #[test]
    fn one_dwarf_one_round_all_show_with_progress() {
        let src = [
            Some(vec![row("sp-1", "mender", None)]),
            Some(vec![row("spira/b1", "certifying", Some((412, Some(475))))]),
        ];
        let kv = compose(&src, Some(World::Running), &Incoming::Off);
        assert_eq!(
            get(&kv, "SP_INFLIGHT_SEG"),
            "\u{2699} 1 dwarf \u{b7} 1 round (412/475)"
        );
        assert_eq!(get(&kv, "SP_INFLIGHT_ROUND_N"), "1");
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW1"),
            "round|spira/b1|certifying|100|412|475"
        );
    }

    #[test_id(t5ppfxr)]
    #[test]
    fn everything_stopped_is_idle() {
        let src = [Some(vec![]), Some(vec![])];
        assert_eq!(
            get(
                &compose(&src, Some(World::Running), &Incoming::Off),
                "SP_INFLIGHT_SEG"
            ),
            "\u{2699} idle"
        );
    }

    #[test_id(t9aqgqp)]
    #[test]
    fn an_unreadable_source_is_a_question_mark_never_idle() {
        let src = [Some(vec![]), None];
        let kv = compose(&src, Some(World::Running), &Incoming::Off);
        assert_eq!(get(&kv, "SP_INFLIGHT_SEG"), "\u{2699} ?rounds");
        assert_eq!(get(&kv, "SP_INFLIGHT_ROUND_N"), "?");
        let all_dark = [None, None];
        assert!(!get(
            &compose(&all_dark, Some(World::Running), &Incoming::Off),
            "SP_INFLIGHT_SEG"
        )
        .contains("idle"));
        assert!(get(&compose(&src, None, &Incoming::Off), "SP_INFLIGHT_SEG").contains("?world"));
    }

    #[test_id(tjjsrzp)]
    #[test]
    fn drain_reads_draining_with_work_and_drained_without() {
        let busy = [Some(vec![row("sp-1", "g", None)]), Some(vec![])];
        assert_eq!(
            get(
                &compose(&busy, Some(World::Draining), &Incoming::Off),
                "SP_INFLIGHT_SEG"
            ),
            "\u{2699} 1 dwarf \u{b7} draining"
        );
        let idle = [Some(vec![]), Some(vec![])];
        assert_eq!(
            get(
                &compose(&idle, Some(World::Draining), &Incoming::Off),
                "SP_INFLIGHT_SEG"
            ),
            "\u{2699} drained"
        );
    }

    #[test_id(tdat93j)]
    #[test]
    fn each_non_terminal_attempt_is_one_row_with_its_rune_worker_slot_phase_and_model() {
        let open = [
            attempt("a1", "builder", "slot-1", "RESERVED", None),
            attempt("a2", "builder", "slot-2", "STARTED", Some("sp-two")),
            attempt("a3", "mender", "slot-3", "RUNNING", Some("sp-three")),
            attempt("a4", "builder", "slot-4", "CANCELLING", Some("sp-four")),
            attempt("a5", "builder", "slot-5", "COMPLETED", Some("sp-done")),
        ];
        let kv = Fixture::new("inflight-attempts", Some(answer(&open))).pass();

        assert_eq!(get(&kv, "SP_INFLIGHT_DWARF_N"), "4");
        let rows: Vec<&str> = (0..4)
            .map(|i| get(&kv, &format!("SP_INFLIGHT_ROW{i}")))
            .collect();
        assert_eq!(
            rows,
            [
                "dwarf|a1|builder w-9 slot-1 reserved claude-x|700||",
                "dwarf|sp-four|builder w-9 slot-4 cancelling claude-x|700||",
                "dwarf|sp-three|mender w-9 slot-3 running|700||",
                "dwarf|sp-two|builder w-9 slot-2 started claude-x|700||",
            ]
        );
        assert!(!kv.iter().any(|(_, v)| v.contains("sp-done")), "{kv:?}");
    }

    #[test_id(tjsm9a9)]
    #[test]
    fn an_attempt_awaiting_its_executor_shows_the_executor_and_counts_from_when_it_began() {
        let mk = |state: &str| {
            serde_json::json!({
                "attempt_id": "a9", "rune": "builder", "worker": "local", "slot": "slot-9",
                "bead": null, "state": state, "reserved_at": 700, "executor": "far",
                "awaiting_since": 900, "awaiting_why": "no confirmation",
            })
            .to_string()
        };
        for state in ["CANCELLING", "RUNNING"] {
            let kv = Fixture::new("inflight-awaiting", Some(answer(&[mk(state)]))).pass();
            let phase = state.to_lowercase();
            assert_eq!(
                get(&kv, "SP_INFLIGHT_ROW0"),
                format!(
                    "dwarf|a9|builder far slot-9 awaiting confirmation a9 claude-x|900|||{phase}: no confirmation"
                )
            );
        }
    }

    #[test_id(tzil9wd)]
    #[test]
    fn an_attempt_with_an_executor_that_is_not_awaiting_shows_it_in_place_of_the_worker() {
        let a = serde_json::json!({
            "attempt_id": "a8", "rune": "mender", "worker": "local", "slot": "s", "bead": "sp-x",
            "state": "RUNNING", "reserved_at": 700, "executor": "far",
        })
        .to_string();
        let kv = Fixture::new("inflight-executor", Some(answer(&[a]))).pass();
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW0"),
            "dwarf|sp-x|mender far s running|700||"
        );
    }

    #[test_id(t72n31d)]
    #[test]
    fn awaiting_without_a_reason_has_the_phase_alone_and_a_plain_attempt_is_todays_row() {
        let waiting = serde_json::json!({
            "attempt_id": "a6", "rune": "mender", "worker": "local", "slot": "s", "bead": "sp-w",
            "state": "RUNNING", "reserved_at": 700, "executor": "far", "awaiting_since": 800,
        })
        .to_string();
        let plain = attempt("a5", "mender", "s", "RUNNING", Some("sp-p"));
        let kv = Fixture::new("inflight-plain", Some(answer(&[waiting, plain]))).pass();
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW0"),
            "dwarf|sp-p|mender w-9 s running|700||"
        );
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW1"),
            "dwarf|sp-w|mender far s awaiting confirmation a6|800|||running"
        );
    }

    #[test_id(tk7ihfm)]
    #[test]
    fn an_attempt_recovered_after_a_restart_is_one_row_in_its_recovered_phase() {
        let recovered = attempt("a7", "builder", "slot-7", "RUNNING", Some("sp-lost"));
        let kv = Fixture::new("inflight-recovered", Some(answer(&[recovered]))).pass();
        assert_eq!(get(&kv, "SP_INFLIGHT_DWARF_N"), "1");
        assert_eq!(
            get(&kv, "SP_INFLIGHT_ROW0"),
            "dwarf|sp-lost|builder w-9 slot-7 running claude-x|700||"
        );
    }

    #[test_id(tpm4k2x)]
    #[test]
    fn the_model_is_the_personas_resolved_model_and_absent_without_a_config() {
        let dir = testkit::TempDir::new("inflight-model");
        let spec = dir.path().join("config.toml");
        std::fs::write(
            &spec,
            "[persona.builder]\nmodel = \"claude-z\"\n[persona.mender]\nmodel = \"\"\n",
        )
        .unwrap();
        let spec = spec.to_str();
        assert_eq!(persona_model(spec, "builder").as_deref(), Some("claude-z"));
        let shipped = spira_config::registry::for_process().unwrap();
        assert_eq!(
            persona_model(spec, "mender").as_ref(),
            Some(&shipped.models.others)
        );
        assert_eq!(persona_model(None, "builder"), None);
    }

    #[test_id(tm1f0ed)]
    #[test]
    fn one_malformed_attempt_record_makes_the_dwarves_a_question_mark_not_fewer() {
        let good = attempt("a1", "builder", "slot-1", "RUNNING", Some("sp-one"));
        let bad = attempt("a2", "builder", "slot-2", "LIMBO", Some("sp-two"));
        let kv = Fixture::new("inflight-malformed", Some(answer(&[good, bad]))).pass();
        assert_eq!(get(&kv, "SP_INFLIGHT_DWARF_N"), "?");
    }

    #[test_id(tt0p4m4)]
    #[test]
    fn dwarves_whose_attempt_records_cannot_be_read_are_a_question_mark() {
        for unread in [None, Some("not json".to_string())] {
            let kv = Fixture::new("inflight-unread", unread).pass();
            assert_eq!(get(&kv, "SP_INFLIGHT_DWARF_N"), "?");
            assert!(get(&kv, "SP_INFLIGHT_SEG").contains("?dwarves"), "{kv:?}");
        }
    }

    fn held(standing: usize, overdue: bool) -> Incoming {
        Incoming::Held {
            owner: "ryan".into(),
            since: 1_796_667_300,
            review_by: "2026-12-14".into(),
            overdue,
            standing,
        }
    }

    fn seg_with(incoming: &Incoming) -> String {
        let src = [Some(vec![]), Some(vec![])];
        get(
            &compose(&src, Some(World::Running), incoming),
            "SP_INFLIGHT_SEG",
        )
        .to_string()
    }

    #[test_id(tg4aqvg)]
    #[test]
    fn a_standing_incoming_hold_is_in_the_segment_with_its_count_and_owner() {
        let seg = seg_with(&held(3, false));
        assert!(seg.contains("incoming held \u{b7} 3"), "{seg}");
        assert!(
            seg.contains("by ryan, since 2026-12-07 18:15Z, review by 2026-12-14"),
            "{seg}"
        );
        assert!(!seg.contains("overdue") && !seg.contains('?'), "{seg}");
        assert!(
            seg.ends_with("idle"),
            "a held queue is not running work: {seg}"
        );
    }

    #[test_id(tcmyaig)]
    #[test]
    fn an_incoming_hold_past_its_review_time_says_overdue() {
        assert!(seg_with(&held(3, true)).contains("overdue"));
    }

    #[test_id(t8yjp8w)]
    #[test]
    fn an_unreadable_incoming_hold_is_a_question_mark_and_an_off_one_changes_nothing() {
        assert_eq!(
            seg_with(&Incoming::Unread),
            "\u{2699} ?incoming \u{b7} idle"
        );
        assert_eq!(seg_with(&Incoming::Off), "\u{2699} idle");
    }

    #[test_id(tp7xiz8)]
    #[test]
    fn the_incoming_hold_is_read_across_every_page_and_any_failed_page_is_unread() {
        let on =
            r#""on":{"owner":"o","why":"w","since":5,"review_by":"2026-12-14"},"overdue":false"#;
        let pages = |after: Option<&str>| match after {
            None => Some(format!(r#"{{{on},"standing":2,"marked":[],"next":"a"}}"#)),
            Some("a") => Some(r#"{"on":null,"overdue":false,"standing":1,"marked":[]}"#.into()),
            _ => None,
        };
        assert!(matches!(
            incoming(&pages),
            Incoming::Held { standing: 3, .. }
        ));
        let second_fails = |after: Option<&str>| match after {
            None => pages(None),
            _ => None,
        };
        assert_eq!(incoming(&second_fails), Incoming::Unread);
        assert_eq!(incoming(&|_| None), Incoming::Unread);
        assert_eq!(incoming(&|_| Some("garbage".into())), Incoming::Unread);
    }

    #[test_id(tf58mjn)]
    #[test]
    fn an_unknown_total_is_shown_as_unknown() {
        let src = [
            Some(vec![]),
            Some(vec![row("a", "certifying", Some((3, None)))]),
        ];
        assert!(get(
            &compose(&src, Some(World::Running), &Incoming::Off),
            "SP_INFLIGHT_SEG"
        )
        .contains("(3/?)"));
    }
}

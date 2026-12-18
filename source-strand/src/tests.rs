use std::sync::Mutex;

use super::*;
use deciders::strand_check::Episode;

struct At(u64);

impl Clock for At {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

/// Says what it was asked.
#[derive(Default)]
struct Says(Mutex<Vec<String>>);

impl Says {
    fn said(&self, line: String) {
        self.0.lock().unwrap().push(line);
    }
}

impl Host for Says {
    fn classified(&self, now_s: i64) -> Result<Classified, String> {
        self.said(format!("classified at {now_s}"));
        Ok(Classified::default())
    }

    fn escalate(&self, row: &Escalation) -> Raised {
        self.said(format!("escalate {}", row.id));
        Raised::Withheld {
            why: "pending".into(),
        }
    }

    fn alarm(&self, act: &Alarm) -> Result<(), String> {
        self.said(format!("alarm {act:?}"));
        Ok(())
    }

    fn ended(&self, episodes: &Ended) -> Result<(), String> {
        self.said(format!("ended {episodes:?}"));
        Ok(())
    }

    fn record(&self, episodes: &Episodes) -> Result<(), String> {
        self.said(format!("record {}", episodes.len()));
        Err("the run directory is unknown".into())
    }
}

fn ask(clock: &dyn Clock, host: &dyn Host, fact: &str, input: &str, now_ms: u64) -> Response {
    let request = Request {
        id: 3,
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
        clock,
        host,
    )
    .unwrap();
    serde_json::from_slice(&out).unwrap()
}

fn input_for(fact: &str) -> String {
    match fact {
        ESCALATE => serde_json::to_string(&Escalation {
            part: "spira,plan".into(),
            kind: "stuck".into(),
            id: "sp-x".into(),
            title: "t".into(),
            detail: "d".into(),
            action: "a".into(),
            first: 1,
        })
        .unwrap(),
        ALARM => serde_json::to_string(&Alarm::Clear { key: "k".into() }).unwrap(),
        ENDED => serde_json::to_string(&vec![("k".to_string(), 1)]).unwrap(),
        RECORD => {
            serde_json::to_string(&Episodes::from([("k".to_string(), Episode::default())])).unwrap()
        }
        _ => String::new(),
    }
}

#[test_id(ttftwoa)]
#[test]
fn every_fact_and_request_the_program_declares_is_answered_at_the_time_the_scheduler_sent() {
    let declared =
        std::fs::read_to_string(testkit::manifest_dir().join(runtime::programs::DECLARATION_FILE))
            .unwrap();
    let declaration: runtime::programs::Declaration = serde_json::from_str(&declared).unwrap();
    assert_eq!(declaration.program, NAME);
    let host = Says::default();
    for fact in declaration.facts.iter().chain(&declaration.effects) {
        let got = ask(&At(1_000_000), &host, fact, &input_for(fact), 1_000_000);
        let err = got.err.unwrap_or_default();
        assert!(
            !err.contains("publishes no fact") && !err.contains("unreadable"),
            "{fact}: {err}"
        );
    }
    let said = host.0.lock().unwrap().join("\n");
    for heard in [
        "classified at 1000",
        "escalate sp-x",
        "alarm Clear",
        "ended [(\"k\", 1)]",
        "record 1",
    ] {
        assert!(said.contains(heard), "{heard}: {said}");
    }
    let escalated = ask(&At(0), &host, ESCALATE, &input_for(ESCALATE), 0);
    let raised: Raised = serde_json::from_str(&escalated.ok.unwrap()).unwrap();
    assert_eq!(
        raised,
        Raised::Withheld {
            why: "pending".into()
        }
    );
}

#[test_id(tqswjzz)]
#[test]
fn a_fact_it_does_not_publish_an_unreadable_input_and_a_failed_request_are_each_refused_saying_why()
{
    let host = Says::default();
    let unknown = ask(&At(0), &host, "strand.nothing", "", 0);
    assert!(unknown.err.unwrap().contains("strand.nothing"));
    let garbled = ask(&At(0), &host, ALARM, "{", 0);
    assert!(garbled
        .err
        .unwrap()
        .contains("strand.alarm was asked with an unreadable input"));
    let refused = ask(&At(0), &host, RECORD, &input_for(RECORD), 0);
    assert_eq!(refused.err.as_deref(), Some("the run directory is unknown"));
}

#[test_id(tsrly6q)]
#[test]
fn a_message_asked_after_its_deadline_is_refused_without_classifying() {
    let host = Says::default();
    let late = ask(&At(10_000), &host, CLASSIFIED, "", 4_000);
    assert!(late.err.unwrap().contains("past its 5000 ms deadline"));
    assert!(host.0.lock().unwrap().is_empty());
}

#[test_id(tppm65b)]
#[test]
fn the_classification_is_handed_on_row_for_row_with_whether_unrostered_beads_were_looked_for() {
    use strand::model::{Disposition as D, PartRow, Row};
    let c = strand::check::Classified {
        rows: vec![
            PartRow {
                part: "spira,plan".into(),
                row: Row::new("stale-blocked", "sp-a", D::Act, "d1".into(), "a1".into()),
            },
            PartRow {
                part: "spira,plan".into(),
                row: Row::new("held", "sp-b", D::Info, "d2".into(), "a2".into()),
            },
        ],
        watching: vec!["spira,plan".into()],
        live: vec![],
        unrostered_judged: false,
        scheduler: None,
        pause_end: Some(90),
    };
    let w = wire(&c, Some(70), Some(80));
    assert_eq!(
        w.strands
            .iter()
            .map(|s| (
                s.kind.as_str(),
                s.id.as_str(),
                s.disp,
                s.detail.as_str(),
                s.action.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("stale-blocked", "sp-a", Disposition::Act, "d1", "a1"),
            ("held", "sp-b", Disposition::Info, "d2", "a2"),
        ]
    );
    assert_eq!(w.strands[0].key(), "spira,plan:stale-blocked:sp-a");
    assert!(!w.unrostered_judged);
    assert_eq!(
        (w.snooze_end_s, w.diagnosis_lapse_s, w.pause_end_s),
        (Some(70), Some(80), Some(90))
    );
}

#[test_id(tfz71tb)]
#[test]
fn the_kinds_and_partition_the_decider_matches_on_are_the_ones_strand_classifies() {
    assert_eq!(deciders::strand_check::UNROSTERED, strand::unrostered::PART);
    assert_eq!(
        deciders::strand_check::STALE_BLOCKED,
        strand::classify::STALE_BLOCKED
    );
}

#[test_id(tviivsb)]
#[test]
fn recorded_episodes_are_what_strand_condition_answers_from() {
    let run = testkit::TempDir::new("source-strand-record");
    let cfg = strand::config::Config {
        run: Some(run.to_path_buf()),
        ..strand::config::Config::test_fixture()
    };
    let standing = Episodes::from([(
        "spira,plan:stuck:sp-x".to_string(),
        Episode {
            first: 10,
            acted: 0,
            escalated: 70,
        },
    )]);
    record(&cfg, &standing).unwrap();
    assert_eq!(
        strand::check::condition_exit(&cfg, "spira,plan:stuck:sp-x"),
        0
    );
    assert_eq!(
        strand::state::load(&cfg.state_path().unwrap())["spira,plan:stuck:sp-x"].escalated,
        70
    );
    record(&cfg, &Episodes::new()).unwrap();
    assert_eq!(
        strand::check::condition_exit(&cfg, "spira,plan:stuck:sp-x"),
        strand::check::CONDITION_ENDED,
        "an episode no longer recorded has ended"
    );
}

#[test_id(tf0y7oz)]
#[test]
fn the_doubles_default_answers_read_as_the_decider_reads_them() {
    let declared =
        std::fs::read_to_string(testkit::manifest_dir().join(runtime::programs::DECLARATION_FILE))
            .unwrap();
    let declaration: runtime::programs::Declaration = serde_json::from_str(&declared).unwrap();
    let classified: Classified =
        serde_json::from_str(&declaration.default_answers[CLASSIFIED]).unwrap();
    assert!(classified.strands.is_empty() && classified.unrostered_judged);
    let raised: Raised = serde_json::from_str(&declaration.default_answers[ESCALATE]).unwrap();
    assert!(matches!(raised, Raised::Escalated { .. }));
}

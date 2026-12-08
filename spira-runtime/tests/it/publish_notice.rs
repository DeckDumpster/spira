//! A publish PR's opened, red, green, merged or closed state is published by `publish`, right
//! after its own read of the PR, through the real engine and host: the read is woken by the boot
//! tick or a `forge.changed` pull-request delivery, and nothing else looks.

use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, ForgeChanged, ForgeKind, MemJournal, NullMarker, NullSink};
use serde_json::{json, Value};
use spira_runtime::open_engine;
use spira_runtime::tasks::a::{publish, queue_step};

const NOW: u64 = 1_794_294_300_000;
const TWO_MIN: u64 = 120_000;
const HEAD: &str = "abcdef0123456789";

#[derive(Clone, Debug)]
struct Ask {
    name: String,
    input: String,
    at: u64,
}

type Script = Arc<dyn Fn(&str, u64, &[Ask]) -> Option<String> + Send + Sync>;

struct Runner {
    clock: VirtualClock,
    asked: Mutex<Vec<Ask>>,
    script: Script,
}

impl EffectRunner for Runner {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let at = self.clock.now_ms();
        let mut asked = self.asked.lock().unwrap();
        asked.push(Ask {
            name: spec.name.clone(),
            input: spec.input.clone(),
            at,
        });
        if let Some(answer) = (self.script)(&spec.name, at, &asked) {
            return Ok(answer);
        }
        Ok(match spec.name.as_str() {
            queue_step::OBSERVE | publish::OBSERVE => {
                json!({ "repos": {}, "world_running": true }).to_string()
            }
            publish::PUSH_BRANCH => {
                json!({ "repo": "spira", "branch": "spira/publish/1" }).to_string()
            }
            publish::PR_CREATE => json!({ "pr": 1301 }).to_string(),
            _ => "{}".to_string(),
        })
    }
}

fn publish_snapshot(
    rec: Option<(u64, &str)>,
    pr: Value,
    pr_word: &str,
    head_sha: &str,
    forge_sha: &str,
    at: u64,
) -> String {
    let rec = rec.map(|(pr, head)| json!({ "pr": pr, "head": head, "branch": "spira/publish/1", "rerun": false, "alarmed": false }));
    let repo = json!({
        "mode": "queue.local", "publish_mode": "pr", "unpublished": false, "stopped": false,
        "publish_rec": rec, "pr": pr, "pr_word": pr_word, "open_publish_prs": [],
        "forge_sha": forge_sha, "head_sha": head_sha, "diverged": false, "red_marker": null,
        "fix_forward_live": false, "round_holds_hypervisor": false, "observed_at": at / 1000
    });
    json!({ "repos": { "spira": repo }, "world_running": true }).to_string()
}

fn open_pr(ci: &str, behind: bool) -> Value {
    json!({ "open": { "ci": ci, "behind": behind, "tries": 0 } })
}

fn red_pr(fail: &str) -> Value {
    json!({ "open": { "ci": "red", "behind": false, "tries": 0, "fail": fail } })
}

fn ran(asked: &[Ask], name: &str) -> bool {
    asked.iter().any(|a| a.name == name)
}

fn pull_request_delivery(id: &str) -> Submit {
    let c = ForgeChanged {
        repository: "acme/widgets".into(),
        kind: ForgeKind::PullRequest,
        number: Some(1301),
    };
    Submit::new(
        &ForgeChanged::submit_id(id),
        runtime::FORGE_STREAM,
        c.kind(),
    )
}

fn run(script: Script, until: u64) -> Vec<Ask> {
    run_with(script, vec![], until)
}

fn run_with(script: Script, deliveries: Vec<(u64, Submit)>, until: u64) -> Vec<Ask> {
    let clock = VirtualClock::new(NOW);
    let runner = Arc::new(Runner {
        clock: clock.clone(),
        asked: Mutex::new(vec![]),
        script,
    });
    let settings = spira_runtime::settings::fixture();
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(
        &settings,
        MemJournal::new(),
        Arc::new(clock.clone()),
        Arc::new(NullMarker),
        Arc::new(NullSink),
        vec![],
        std::time::Duration::from_secs(10),
    )
    .unwrap()
    .with_sweep(3_600_000, changes);
    spira_runtime::fixture::start_causes(&mut engine, &settings, 1);
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "forge.script",
            Arc::new(clock.clone()),
            deliveries,
        )))
        .unwrap();
    let mut d = VirtualDriver::new(engine, clock, runner.clone())
        .with_sources(sources)
        .unwrap();
    d.run_until(NOW + until).unwrap();
    let asked = runner.asked.lock().unwrap().clone();
    asked
}

/// Each topic published by `publish`, as `<STATE> #<n>` and when, with its payload.
fn said(asked: &[Ask]) -> Vec<(String, u64, Value)> {
    asked
        .iter()
        .filter(|a| a.name == publish::PR_TOPIC)
        .flat_map(|a| {
            serde_json::from_str::<std::collections::BTreeMap<String, Value>>(&a.input)
                .unwrap()
                .into_iter()
                .map(|(topic, v)| {
                    (
                        format!(
                            "{} #{}",
                            v["state"].as_str().unwrap(),
                            topic.rsplit('/').next().unwrap()
                        ),
                        a.at,
                        v,
                    )
                })
        })
        .collect()
}

fn lines(asked: &[Ask]) -> Vec<(String, u64)> {
    said(asked).into_iter().map(|(l, at, _)| (l, at)).collect()
}

fn first_at(asked: &[Ask], name: &str) -> u64 {
    asked
        .iter()
        .find(|a| a.name == name)
        .unwrap_or_else(|| panic!("{name} never ran"))
        .at
}

fn said_by(asked: &[Ask], prefix: &str, observed: &str) -> Vec<u64> {
    let t = first_at(asked, observed);
    lines(asked)
        .into_iter()
        .filter(|(l, _)| l.starts_with(prefix))
        .map(|(_, at)| at - t.min(at))
        .collect()
}

fn publish_notice(
    script: impl Fn(&str, u64, &[Ask]) -> Option<String> + Send + Sync + 'static,
    prefix: &str,
) -> Vec<u64> {
    let asked = run(Arc::new(script), 10 * 60_000);
    let at = said_by(&asked, prefix, publish::OBSERVE);
    let all = lines(&asked);
    assert_eq!(
        all.iter().filter(|(l, _)| l.starts_with(prefix)).count(),
        1,
        "{all:?}"
    );
    at
}

#[test_id(tcee24c)]
#[test]
fn a_red_publish_check_is_published_within_two_minutes_and_once_while_it_stays() {
    let script: Script = Arc::new(|name, now, _| {
        (name == publish::OBSERVE).then(|| {
            publish_snapshot(
                Some((1301, HEAD)),
                red_pr("build,lint"),
                "OPEN",
                HEAD,
                "f0",
                now,
            )
        })
    });
    let deliveries = vec![
        (NOW + 5 * 60_000, pull_request_delivery("again")),
        (NOW + 9 * 60_000, pull_request_delivery("and-again")),
    ];
    let asked = run_with(script, deliveries, 12 * 60_000);
    assert_eq!(
        asked.iter().filter(|a| a.name == publish::OBSERVE).count(),
        3,
        "the boot tick and the two deliveries each read it"
    );
    let said = said(&asked);
    assert_eq!(
        said.iter().map(|(l, _, _)| l.as_str()).collect::<Vec<_>>(),
        ["FAIL RED #1301"]
    );
    assert_eq!(said[0].2["fail"], "build,lint");
    assert!(said_by(&asked, "FAIL RED", publish::OBSERVE)[0] <= TWO_MIN);
}

#[test_id(t2ul38j)]
#[test]
fn a_created_publish_pr_is_published_opened_within_two_minutes() {
    let at = publish_notice(
        |name, now, asked| {
            if name != publish::OBSERVE {
                return None;
            }
            Some(if ran(asked, publish::PR_CREATE) {
                publish_snapshot(
                    Some((1301, HEAD)),
                    open_pr("pending", false),
                    "OPEN",
                    HEAD,
                    "f0",
                    now,
                )
            } else {
                publish_snapshot(None, json!("unknown"), "", HEAD, "f0", now)
            })
        },
        "OPENED #1301",
    );
    assert!(at[0] <= TWO_MIN);
}

#[test_id(taqn3pz)]
#[test]
fn a_superseded_publish_pr_is_published_closed() {
    let at = publish_notice(
        |name, now, asked| {
            if name != publish::OBSERVE {
                return None;
            }
            Some(if ran(asked, publish::PR_CLOSE) {
                publish_snapshot(None, json!("unknown"), "", "h2", "h2", now)
            } else {
                publish_snapshot(
                    Some((1302, HEAD)),
                    open_pr("red", true),
                    "OPEN",
                    "h2",
                    "f0",
                    now,
                )
            })
        },
        "CLOSED #1302",
    );
    assert!(at[0] <= TWO_MIN);
}

#[test_id(tv3kqkq)]
#[test]
fn a_settled_publish_pr_is_published_merged_within_two_minutes() {
    let at = publish_notice(
        |name, now, asked| match name {
            publish::OBSERVE if ran(asked, publish::SETTLE) => Some(publish_snapshot(
                None,
                json!("unknown"),
                "",
                HEAD,
                HEAD,
                now,
            )),
            publish::OBSERVE => Some(publish_snapshot(
                Some((1304, HEAD)),
                open_pr("green", false),
                "OPEN",
                HEAD,
                "f0",
                now,
            )),
            publish::SETTLE => Some(json!({ "settled": true, "why": "" }).to_string()),
            _ => None,
        },
        "MERGED #1304",
    );
    assert!(at[0] <= TWO_MIN);
}

#[test_id(tvhuc9e)]
#[test]
fn a_settle_that_waited_says_green_and_not_merged() {
    let script: Script = Arc::new(|name, now, _| match name {
        publish::OBSERVE => Some(publish_snapshot(
            Some((1304, HEAD)),
            open_pr("green", false),
            "OPEN",
            HEAD,
            "f0",
            now,
        )),
        publish::SETTLE => {
            Some(json!({ "settled": false, "why": "PR 1304 CI is pending" }).to_string())
        }
        _ => None,
    });
    let asked = run(script, 10 * 60_000);
    assert!(ran(&asked, publish::SETTLE));
    assert_eq!(
        lines(&asked)
            .into_iter()
            .map(|(l, _)| l)
            .collect::<Vec<_>>(),
        ["GREEN #1304"],
        "the PR is told green and, its merge not having happened, not merged"
    );
}

#[test_id(tag9nms)]
#[test]
fn a_publish_pr_the_forge_shows_gone_is_published_in_the_state_it_went() {
    for (word, line) in [("MERGED", "MERGED"), ("CLOSED", "CLOSED")] {
        let at = publish_notice(
            move |name, now, asked| {
                (name == publish::OBSERVE).then(|| {
                    if ran(asked, publish::RETIRE) {
                        publish_snapshot(None, json!("unknown"), "", HEAD, HEAD, now)
                    } else {
                        publish_snapshot(Some((1305, HEAD)), json!("gone"), word, HEAD, HEAD, now)
                    }
                })
            },
            &format!("{line} #1305"),
        );
        assert!(at[0] <= TWO_MIN, "{word}");
    }
}

fn walk(ends: &'static str) {
    let script: Script = Arc::new(move |name, now, asked| {
        if name != publish::OBSERVE {
            return None;
        }
        let read = asked.iter().filter(|a| a.name == publish::OBSERVE).count();
        Some(match read {
            1 => publish_snapshot(
                Some((1301, HEAD)),
                open_pr("pending", false),
                "OPEN",
                HEAD,
                "f0",
                now,
            ),
            2 => publish_snapshot(Some((1301, HEAD)), red_pr("gate"), "OPEN", HEAD, "f0", now),
            3 => publish_snapshot(
                Some((1301, HEAD)),
                open_pr("green", false),
                "OPEN",
                HEAD,
                "f0",
                now,
            ),
            4 => publish_snapshot(Some((1301, HEAD)), json!("gone"), ends, HEAD, HEAD, now),
            _ => publish_snapshot(None, json!("unknown"), "", HEAD, HEAD, now),
        })
    });
    let deliveries = (1..=3)
        .map(|n| {
            (
                NOW + n * 60_000,
                pull_request_delivery(&format!("walk-{n}")),
            )
        })
        .collect();
    let asked = run_with(script, deliveries, 10 * 60_000);
    let said = said(&asked);
    assert_eq!(
        said.iter().map(|(l, _, _)| l.as_str()).collect::<Vec<_>>(),
        [
            "OPENED #1301".to_string(),
            "FAIL RED #1301".into(),
            "GREEN #1301".into(),
            format!("{ends} #1301")
        ],
        "each told once, in the order the reads came"
    );
    assert_eq!(said[1].2["fail"], "gate");
}

#[test_id(tkb4m4z)]
#[test]
fn a_publish_pr_deliveries_publish_opened_red_green_and_merged_once_each_by_publish() {
    walk("MERGED");
}

#[test_id(t04hhrg)]
#[test]
fn a_publish_pr_deliveries_publish_opened_red_green_and_closed_once_each_by_publish() {
    walk("CLOSED");
}

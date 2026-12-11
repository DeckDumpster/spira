//! `landing.read`, for `landing-start` and `landing-stale`: the landing unit's state and age, the
//! world flags, the release skew, the tail of `landing.log` and the REWORK items whose red is to be
//! judged again.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use deciders::landing_start::Seen;
use runtime::units::{UnitFacts, UnitHandle, UnitState};
use spira_store::lc_call::LcClient;

use crate::sentinel::{Env, Git, Repos};

pub const FACT: &str = "landing.read";

const LOG: &str = "landing.log";
const TAIL_LINES: usize = 30;
const TAIL_WINDOW: u64 = 64 * 1024;

/// Whether the leg is running, and the seconds since its last run ended; none when none is known to have.
fn unit_view(facts: &UnitFacts, now_ms: u64) -> (bool, Option<u64>) {
    let running = matches!(facts.state, UnitState::Active | UnitState::Activating);
    let ended =
        matches!(facts.state, UnitState::Inactive | UnitState::Failed) && facts.exit.is_some();
    let age = facts
        .since_ms
        .filter(|_| ended)
        .map(|at| now_ms.saturating_sub(at) / 1000);
    (running, age)
}

/// The last lines of the landing log; a note when there is none.
pub fn log_tail(run: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(run.join(LOG))?;
        let len = f.metadata()?.len();
        let from = len.saturating_sub(TAIL_WINDOW);
        f.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::with_capacity((len - from) as usize);
        f.read_to_end(&mut bytes)?;
        if from > 0 {
            bytes.drain(
                ..bytes
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(bytes.len(), |i| i + 1),
            );
        }
        Ok(bytes)
    };
    match read() {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
        }
        Err(_) => "(no landing log — the worker has never written one)".into(),
    }
}

/// From `spira-lc list` rows and the deny list in force: the items to judge again, and the next
/// time a row lapsing could add one. An item the landing pass would leave alone (held, or its
/// branch off the red's tip) is not counted: it would start the pass with nothing to do.
pub fn rejudge_view(
    listed: &str,
    at_tip: impl Fn(&str, &str) -> bool,
    deny: impl FnOnce(u64) -> Result<String, String>,
    now_secs: u64,
) -> (Vec<String>, Option<u64>) {
    let raw: Vec<serde_json::Value> = serde_json::from_str(listed.trim()).unwrap_or_default();
    let held = |r: &sentinel::model::LcRow| {
        let expired = r
            .reason
            .as_deref()
            .is_some_and(|w| spira_store::lc_state::wait_expired(w, now_secs as i64));
        r.holds
            .iter()
            .filter(|h| !(expired && *h == "wait"))
            .any(|h| spira_store::lc_state::hold_kind(h).map(|k| k.as_str()) != Some("manual"))
    };
    let rows = sentinel::model::parse_lc_rows(listed).unwrap_or_default();
    let reds: Vec<(&str, &str)> = rows
        .iter()
        .filter(|r| {
            r.state == "REWORK"
                && !held(r)
                && r.tip.as_deref().is_some_and(|t| at_tip(&r.bead_id, t))
        })
        .filter_map(|r| {
            Some((
                r.bead_id.as_str(),
                raw.iter().find(|v| v["bead_id"] == r.bead_id.as_str())?["red_deny"]
                    .as_str()
                    .filter(|d| !d.is_empty())?,
            ))
        })
        .collect();
    if reds.is_empty() {
        return (vec![], None);
    }
    let read = deny(now_secs)
        .and_then(|text| spira_config::unit_tier::DenyList::parse(&text).map(|list| (text, list)));
    match read {
        Ok((text, list)) => (
            reds.into_iter()
                .filter(|(id, red)| list.judged_id(id) != *red)
                .map(|(id, _)| id.to_string())
                .collect(),
            spira_config::unit_tier::next_expiry(&text, now_secs).map(|until| until * 1000),
        ),
        Err(_) => (vec![], None),
    }
}

/// Whether any registered repository holds `spira/<id>` at `tip`.
fn on_tip(repos: &dyn Repos, git: &dyn Git, id: &str, tip: &str) -> bool {
    let name = format!("refs/heads/spira/{id}");
    repos
        .roots()
        .unwrap_or_default()
        .iter()
        .any(|(_, root)| git.ref_sha(root, &name).as_deref() == Some(tip))
}

/// Everything the fact says, from what the program read.
pub struct Reads<'a> {
    pub unit: &'a UnitFacts,
    pub now_ms: u64,
    pub world_running: bool,
    pub skew: Option<String>,
    pub log_tail: String,
    pub listed: &'a str,
    pub at_tip: &'a dyn Fn(&str, &str) -> bool,
    pub deny: &'a dyn Fn(u64) -> Result<String, String>,
}

pub fn seen(r: &Reads) -> Seen {
    let (running, age_secs) = unit_view(r.unit, r.now_ms);
    let (rejudge, deny_expiry_ms) = rejudge_view(r.listed, r.at_tip, r.deny, r.now_ms / 1000);
    Seen {
        running,
        age_secs,
        world_running: r.world_running,
        skew: r.skew.clone(),
        log_tail: r.log_tail.clone(),
        rejudge,
        deny_expiry_ms,
    }
}

pub fn read(env: &Env, now_ms: u64) -> Result<String, String> {
    let run = std::path::PathBuf::from((env.cfg)("SPIRA_RUN")?);
    let units = super::units(env);
    let handle = UnitHandle::named(task_kernel::shape::LANDING_RUN_UNIT);
    let unit = units
        .facts(&handle)
        .map_err(|e| format!("{FACT}: cannot read the landing unit: {}", e.0))?;
    let skew = (env.getenv)(spira_config::RELEASE_ENV)
        .filter(|r| !r.is_empty())
        .and_then(|r| spira_config::release_skew::skew(Path::new(&r)))
        .map(|s| s.describe());
    let listed = LcClient::configured()?
        .answer(&["list", "--live"])
        .map_err(|e| format!("{FACT}: cannot list the live rows: {e}"))?;
    super::said(
        FACT,
        &seen(&Reads {
            unit: &unit,
            now_ms,
            world_running: !run.join("world.halted").is_file()
                && !run.join("world.draining").is_file(),
            skew,
            log_tail: log_tail(&run),
            listed: &listed,
            at_tip: &|id, tip| on_tip(env.repos, env.git, id, tip),
            deny: &spira_config::unit_tier::registry_deny_list,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::Exit;

    fn facts(state: UnitState, exit: Option<Exit>, since_ms: Option<u64>) -> UnitFacts {
        UnitFacts {
            state,
            main_pid: None,
            exit,
            since_ms,
        }
    }

    #[test_id(t5pw5ut)]
    #[test]
    fn a_unit_ended_with_an_exit_is_aged_from_its_end_and_one_running_or_never_run_has_no_age() {
        let ended = |s| facts(s, Some(Exit::Code(0)), Some(1_000_000));
        assert_eq!(
            unit_view(&ended(UnitState::Inactive), 1_601_000),
            (false, Some(601))
        );
        assert_eq!(
            unit_view(&ended(UnitState::Failed), 1_601_000),
            (false, Some(601))
        );
        for s in [UnitState::Active, UnitState::Activating] {
            let (running, age) = unit_view(&ended(s), 1_601_000);
            assert_eq!((running, age), (true, None));
        }
        let never = facts(UnitState::Inactive, None, Some(1_000_000));
        assert_eq!(unit_view(&never, 1_601_000), (false, None));
        assert_eq!(unit_view(&UnitFacts::absent(), 1_601_000), (false, None));
    }

    fn listed(red_deny: &str) -> String {
        serde_json::json!([
            {"bead_id": "r1", "state": "REWORK", "holds": [], "tip": "t1", "red_deny": red_deny},
            {"bead_id": "ok", "state": "READY", "holds": []}
        ])
        .to_string()
    }

    fn judged_under_empty() -> String {
        spira_config::unit_tier::DenyList::parse("")
            .unwrap()
            .judged_id("r1")
    }

    #[test_id(t45wdcs)]
    #[test]
    fn a_red_judged_under_another_deny_list_is_judged_again_and_one_under_the_same_is_not() {
        let at_tip = |_: &str, t: &str| t == "t1";
        let (ids, _) = rejudge_view(&listed("old-list"), at_tip, |_| Ok(String::new()), 100);
        assert_eq!(ids, ["r1"]);
        let (ids, _) = rejudge_view(
            &listed(&judged_under_empty()),
            at_tip,
            |_| Ok(String::new()),
            100,
        );
        assert!(ids.is_empty());
    }

    #[test_id(t9etlwl)]
    #[test]
    fn a_red_off_its_tip_or_held_is_not_judged_again_and_the_deny_list_is_not_even_read() {
        let off_tip = |_: &str, _: &str| false;
        let denied = |_: u64| -> Result<String, String> { panic!("the deny list was read") };
        assert_eq!(
            rejudge_view(&listed("old"), off_tip, denied, 100),
            (vec![], None)
        );
        let held = serde_json::json!([{"bead_id": "r1", "state": "REWORK", "holds": ["ask"],
            "tip": "t1", "red_deny": "old"}])
        .to_string();
        assert_eq!(
            rejudge_view(&held, |_, _| true, denied, 100),
            (vec![], None)
        );
    }

    #[test_id(trmf9f0)]
    #[test]
    fn a_deny_list_that_cannot_be_read_judges_nothing_again_and_names_no_expiry() {
        let out = rejudge_view(
            &listed("old"),
            |_, _| true,
            |_| Err("no registry".into()),
            100,
        );
        assert_eq!(out, (vec![], None));
    }

    #[test_id(tmd243w)]
    #[test]
    fn the_deny_list_s_next_lapse_is_returned_in_milliseconds() {
        let text = "disabled\ttest:t0aaaaa\twhy\t500\n";
        let (_, next) = rejudge_view(&listed("old"), |_, _| true, |_| Ok(text.into()), 100);
        assert_eq!(next, Some(500_000));
    }

    #[test_id(thjland)]
    #[test]
    fn the_log_tail_is_its_last_thirty_lines_and_a_note_when_there_is_no_log() {
        let dir = testkit::TempDir::new("landing-read-log");
        assert!(log_tail(dir.path()).starts_with("(no landing log"));
        let text: String = (1..=40).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.path().join(LOG), text).unwrap();
        let tail = log_tail(dir.path());
        assert_eq!(tail.lines().count(), 30);
        assert!(
            tail.starts_with("line 11") && tail.ends_with("line 40"),
            "{tail}"
        );
    }

    #[test_id(tmp6yxf)]
    #[test]
    fn the_fact_carries_the_unit_the_world_the_skew_the_tail_and_the_rejudge_view() {
        let unit = facts(UnitState::Failed, Some(Exit::Code(1)), Some(1_000_000));
        let got = seen(&Reads {
            unit: &unit,
            now_ms: 1_700_000,
            world_running: false,
            skew: Some("older".into()),
            log_tail: "boom".into(),
            listed: &listed("old"),
            at_tip: &|_, t| t == "t1",
            deny: &|_| Ok("disabled\ttest:t0aaaaa\twhy\t5000\n".into()),
        });
        assert_eq!(
            got,
            Seen {
                running: false,
                age_secs: Some(700),
                world_running: false,
                skew: Some("older".into()),
                log_tail: "boom".into(),
                rejudge: vec!["r1".into()],
                deny_expiry_ms: Some(5_000_000),
            }
        );
    }
}

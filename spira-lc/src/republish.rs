//! `republish-dependents --changed a,b`: the records that wait on or descend from the changed
//! ones, and the changed ones themselves, are judged again and their readiness published. The
//! judgement is `spira-claim`'s, the one the dispatcher's pass makes, asked in-process of this
//! same store.

use std::sync::Arc;
use std::time::Duration;

use spira_claim::store::Store;
use spira_store::lc_call::{LcClient, Reply, Transport};

use crate::{flag, CANNOT_TELL, REFUSED};

pub const VERB: &str = "republish-dependents";

/// The most changed records one call names: the call answers within the store's answer limit
/// however many a slice of events moved.
pub const MOST_CHANGED: usize = 100;

const READ_BOUND: Duration = Duration::from_secs(3);

/// Every request answered by this process's own dispatch, as the service answers it.
struct Within(crate::control::served::Host);

impl Transport for Within {
    fn exchange(&self, argv: &[String], stdin: Option<&str>, _: Duration) -> Result<Reply, String> {
        let argv = match stdin {
            Some(body) => crate::cutover::inline_payload_from(argv.to_vec(), &mut body.as_bytes()),
            None => argv.to_vec(),
        };
        let (code, out) = crate::dispatch_with(&self.0, &argv);
        Ok(Reply {
            code,
            out,
            err: String::new(),
            read_ended: false,
        })
    }
}

pub(crate) fn run(host: &crate::control::served::Host, args: &[String]) -> (i32, String) {
    let answered = answer(args, Arc::new(Within(host.clone())));
    crate::slow::set_verb(VERB);
    answered
}

fn answer(args: &[String], lc: Arc<dyn Transport>) -> (i32, String) {
    let Some(changed) = flag(args, "--changed") else {
        return (
            REFUSED,
            format!("usage: spira-lc {VERB} --changed <id>[,<id>...]"),
        );
    };
    let changed: Vec<String> = changed
        .split(',')
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect();
    if changed.len() > MOST_CHANGED {
        return (
            REFUSED,
            format!(
                "{VERB}: {} records named, at most {MOST_CHANGED} in one call",
                changed.len()
            ),
        );
    }
    let store = Store::answered_by(LcClient::over(lc, false), READ_BOUND);
    let answer = spira_claim::cli::republish_changed(&store, &changed);
    crate::slow::set_verb(VERB);
    match answer {
        Ok(n) => (0, format!("{n}\n")),
        Err(e) => (CANNOT_TELL, format!("cannot tell: {VERB}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// The service of a store whose planning plane has `sp-w` blocking `sp-r`, `sp-w` the parent
    /// of `sp-s`, and `sp-x` only related to it; `sp-c` waits on nothing. Every request it was
    /// asked is kept.
    struct Plane(Mutex<Vec<Vec<String>>>);

    impl Transport for Plane {
        fn exchange(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            _: Duration,
        ) -> Result<Reply, String> {
            let mut seen = argv.to_vec();
            seen.extend(stdin.map(|b| format!("stdin={b}")));
            self.0.lock().unwrap().push(seen);
            let row = |id: &str, state: &str| {
                format!(r#"{{"bead_id":"{id}","state":"{state}","holds":[]}}"#)
            };
            let out = match argv.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["list", "--state", ..] => format!(
                    "[{}]",
                    [row("sp-r", "READY"), row("sp-c", "READY"), row("sp-s", "SUBMITTED"), row("sp-w", "WORKING")].join(",")
                ),
                ["list", "--ids", _] => format!("[{}]", row("sp-w", "WORKING")),
                ["plan", "watermark"] => r#"{"watermark":7}"#.into(),
                ["plan", "edges", "--ids", "sp-w", "--dependents"] => r#"{"watermark":7,"edges":[
                    {"issue_id":"sp-r","depends_on_id":"sp-w","type":"blocks"},
                    {"issue_id":"sp-s","depends_on_id":"sp-w","type":"parent-child"},
                    {"issue_id":"sp-x","depends_on_id":"sp-w","type":"related"}]}"#.into(),
                ["plan", "items", ..] => r#"{"watermark":7,"items":[
                    {"id":"sp-r","dependencies":[{"issue_id":"sp-r","depends_on_id":"sp-w","type":"blocks"}]},
                    {"id":"sp-s","dependencies":[{"issue_id":"sp-s","depends_on_id":"sp-w","type":"blocks"}]},
                    {"id":"sp-w"}]}"#.into(),
                _ => String::new(),
            };
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    fn published(plane: &Plane) -> Vec<String> {
        let seen = plane.0.lock().unwrap();
        let body = seen
            .iter()
            .find(|r| r[0] == "publish-readiness")
            .and_then(|r| r.iter().find_map(|a| a.strip_prefix("stdin=")))
            .expect("no publish-readiness request");
        let sent: serde_json::Value = serde_json::from_str(body).unwrap();
        let mut ids: Vec<String> = sent["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    }

    fn call(changed: &str) -> (Arc<Plane>, (i32, String)) {
        let dir = testkit::TempDir::new("republish");
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[(
                "SPIRA_LC_STORE_PATH",
                dir.join("control.db").to_str().unwrap(),
            )],
        );
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let plane = Arc::new(Plane(Mutex::new(vec![])));
        let answered = answer(&["--changed".into(), changed.into()], plane.clone());
        (plane, answered)
    }

    #[test_id(tdp5au9)]
    #[test]
    fn the_changed_record_and_what_waits_on_or_descends_from_it_are_judged_and_published_and_an_unrelated_one_is_left(
    ) {
        let (plane, answered) = call("sp-w");
        assert_eq!(answered, (0, "3\n".to_string()));
        assert_eq!(published(&plane), ["sp-r", "sp-s", "sp-w"]);
    }

    #[test_id(thrznm7)]
    #[test]
    fn more_records_than_one_call_takes_are_refused_before_the_store_is_asked() {
        let many = (0..=MOST_CHANGED)
            .map(|n| format!("sp-{n}"))
            .collect::<Vec<_>>()
            .join(",");
        let (plane, (code, out)) = call(&many);
        assert_eq!(code, REFUSED, "{out}");
        assert!(out.contains("at most 100"), "{out}");
        assert!(plane.0.lock().unwrap().is_empty());
    }

    #[test_id(tvpmbb8)]
    #[test]
    fn a_call_naming_no_records_is_refused_with_its_usage() {
        let plane = Arc::new(Plane(Mutex::new(vec![])));
        let (code, out) = answer(&[], plane.clone());
        assert_eq!(code, REFUSED, "{out}");
        assert!(out.contains("--changed"), "{out}");
    }
}

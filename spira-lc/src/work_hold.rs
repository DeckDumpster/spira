//! Whether the scheduler would run a verb lc-serve records for it, asked of the scheduler itself
//! before the request is written, so a verb it will not run is refused at once instead of queued.

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

const ASK_WITHIN: Duration = Duration::from_millis(1500);
const EXEC_TASK: &str = "broker.exec";

#[derive(Debug, PartialEq, Eq)]
pub enum Hold {
    Halted {
        reason: Option<String>,
        since_ms: Option<u64>,
    },
    ObserveMode,
    NotAnswering {
        socket: String,
        why: String,
    },
}

/// The hold in a `scheduler status` document: none when the scheduler would run a request.
pub fn parse(doc: &str) -> Result<Option<Hold>, String> {
    let v: serde_json::Value =
        serde_json::from_str(doc).map_err(|e| format!("its status is not JSON: {e}"))?;
    let halted = v["halted"]
        .as_bool()
        .ok_or("its status carries no `halted`")?;
    if halted {
        return Ok(Some(Hold::Halted {
            reason: v["halt"]["reason"].as_str().map(str::to_string),
            since_ms: v["halt"]["at"].as_u64(),
        }));
    }
    let observing = v["tasks"].as_array().is_some_and(|tasks| {
        tasks
            .iter()
            .any(|t| t["name"] == EXEC_TASK && t["mode"] == "observe")
    });
    Ok(observing.then_some(Hold::ObserveMode))
}

/// The hold on the scheduler listening on `socket`; a scheduler that does not answer within the
/// bound, or whose answer cannot be read, is itself a hold.
pub fn ask(socket: &Path) -> Option<Hold> {
    let (tx, rx) = mpsc::channel();
    let path = socket.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(runtime::socket::lc_call_within(
            &path,
            &["scheduler", "status"],
            ASK_WITHIN,
        ));
    });
    let not_answering = |why: String| {
        Some(Hold::NotAnswering {
            socket: socket.display().to_string(),
            why,
        })
    };
    // clock-safe: the wait is capped by the reply the thread sends
    match rx.recv_timeout(ASK_WITHIN + Duration::from_millis(250)) {
        Ok(Ok(doc)) => parse(&doc).unwrap_or_else(&not_answering),
        Ok(Err(_)) => not_answering("nothing accepted a status request there".into()),
        Err(_) => not_answering(format!("no answer within {} ms", ASK_WITHIN.as_millis())),
    }
}

/// The refusal for a request that would not be run: the state, who set it and since when, and
/// what the caller does.
pub fn refusal(verb: &str, hold: &Hold) -> String {
    let (state, detail, exit) = match hold {
        Hold::Halted { reason, since_ms } => (
            "the world is halted".to_string(),
            format!(
                "{} since {}",
                reason.as_deref().map_or_else(
                    || "halt set by an unknown party, with no reason on record".into(),
                    |r| format!("halt set: {r}")
                ),
                since_ms.map_or_else(|| "a time not on record".into(), local_time),
            ),
            "the operator lifts it with `world.sh start`",
        ),
        Hold::ObserveMode => (
            format!("{EXEC_TASK} is in observe mode"),
            format!("the scheduler observes and runs no `{verb}` request"),
            "the operator returns it to act mode",
        ),
        Hold::NotAnswering { socket, why } => (
            format!("the scheduler is not answering on {socket}"),
            why.clone(),
            "the operator restores the scheduler",
        ),
    };
    format!(
        "work {verb}: refused: {state}; nothing was recorded. {detail}. \
         If you are a dwarf: leave your tip in a `work note` and exit; the item keeps its branch \
         and returns to READY for the next builder. If you are the operator: {exit}, then repeat the call."
    )
}

fn local_time(ms: u64) -> String {
    let t = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r and strftime write only into the zeroed tm and the buffer this frame owns.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return format!("epoch {}", t);
        }
        let mut buf = [0u8; 64];
        let n = libc::strftime(
            buf.as_mut_ptr().cast(),
            buf.len(),
            c"%Y-%m-%d %H:%M:%S %Z".as_ptr(),
            &tm,
        );
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tm9s2vi)]
    #[test]
    fn a_halted_status_is_a_hold_with_its_reason_and_time() {
        let doc = r#"{"at":9,"halted":true,"halt":{"reason":"world drain","at":1000},"tasks":[]}"#;
        assert_eq!(
            parse(doc),
            Ok(Some(Hold::Halted {
                reason: Some("world drain".into()),
                since_ms: Some(1000)
            }))
        );
    }

    #[test_id(tzn09vq)]
    #[test]
    fn the_schedulers_own_status_document_reads_as_a_halt_and_its_mode_names_read_as_observe() {
        let status = runtime::engine::SchedulerStatus {
            at: 5,
            passed_at: None,
            ship: None,
            halted: true,
            halt: Some(runtime::engine::HaltNote {
                reason: "drain".into(),
                at: 1_700_000_000_000,
            }),
            held: 0,
            store_views: Default::default(),
            tasks: vec![],
            checks: vec![],
            classes: vec![],
        };
        assert_eq!(
            parse(&serde_json::to_string(&status).unwrap()),
            Ok(Some(Hold::Halted {
                reason: Some("drain".into()),
                since_ms: Some(1_700_000_000_000)
            }))
        );
        let mode = serde_json::to_value(runtime::event::Mode::Observe).unwrap();
        assert_eq!(mode, "observe");
    }

    #[test_id(tr96k1e)]
    #[test]
    fn broker_exec_in_observe_mode_is_a_hold_and_another_task_in_observe_is_not() {
        let observing = |name: &str| {
            format!(r#"{{"halted":false,"tasks":[{{"name":"{name}","mode":"observe"}}]}}"#)
        };
        assert_eq!(
            parse(&observing("broker.exec")),
            Ok(Some(Hold::ObserveMode))
        );
        assert_eq!(parse(&observing("queue.step")), Ok(None));
    }

    #[test_id(tr871iw)]
    #[test]
    fn a_running_scheduler_holds_nothing_and_an_unreadable_status_is_no_answer() {
        let running = r#"{"halted":false,"tasks":[{"name":"broker.exec","mode":"act"}]}"#;
        assert_eq!(parse(running), Ok(None));
        assert!(parse("garbage").is_err());
        assert!(parse(r#"{"tasks":[]}"#).is_err());
    }

    #[test_id(tnh8g6s)]
    #[test]
    fn every_refusal_names_its_exit_and_none_says_retry_or_names_spira_lc() {
        let holds = [
            Hold::Halted {
                reason: Some("drain".into()),
                since_ms: Some(1_000_000),
            },
            Hold::Halted {
                reason: None,
                since_ms: None,
            },
            Hold::ObserveMode,
            Hold::NotAnswering {
                socket: "x.sock".into(),
                why: "refused".into(),
            },
        ];
        for h in &holds {
            let said = refusal("submit", h);
            assert!(said.contains("`work note`"), "{said}");
            assert!(!said.contains("retry"), "{said}");
            assert!(!said.contains("spira-lc"), "{said}");
        }
        assert!(refusal("submit", &holds[0]).contains("the world is halted"));
        assert!(refusal("submit", &holds[0]).contains("drain"));
        assert!(refusal("submit", &holds[0]).contains("world.sh start"));
        assert!(refusal("submit", &holds[3]).contains("not answering on x.sock"));
    }

    #[test_id(t6ffe1p)]
    #[test]
    fn a_socket_nothing_listens_on_is_a_hold_naming_it() {
        let dir = testkit::TempDir::new("hold-none");
        let sock = dir.join("none.sock");
        match ask(&sock) {
            Some(Hold::NotAnswering { socket, .. }) => {
                assert_eq!(socket, sock.display().to_string())
            }
            other => panic!("{other:?}"),
        }
    }
}

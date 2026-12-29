//! What `sift` asks `worker-git` to run: the observe that reads git, the identity pages and the
//! registry for its decider, the base fetch, the send-back and the recorded pass.

use std::collections::BTreeMap;
use std::path::Path;

mod sifts;
pub use deciders::sift::*;
pub use sifts::{observe_repo, Reads};
use spira_store::lc_call::LcClient;

/// What the runners the git program runs reach outside themselves through.
pub struct Ports<'a> {
    pub lc_socket: &'a Path,
    pub run_dir: &'a Path,
    pub refs: &'a spira_pub::refs::RefBus,
}

fn client(socket: &Path, deadline_ms: u64) -> LcClient {
    LcClient::socket(socket).within(std::time::Duration::from_millis(deadline_ms))
}

fn registry(pinned: &BTreeMap<String, String>) -> Result<spira_config::repos::Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let env: BTreeMap<String, String> = std::env::vars().chain(pinned.clone()).collect();
    Ok(spira_config::repos::Registry::from_env(env, &home))
}

/// `sift.observe`: every screened repository's facts. A repository that cannot be read is left
/// out (its pass waits); when none can be, the probe fails.
pub fn observe(e: &Ports, input: &str) -> Result<String, String> {
    let req: ObserveIn = serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: {e}"))?;
    let pool = req.pool.as_deref().ok_or_else(|| {
        format!(
            "{OBSERVE}: the pool could not be read: {}",
            req.unread
                .as_deref()
                .unwrap_or("the scheduler handed over none")
        )
    })?;
    let pool: Vec<serde_json::Value> = serde_json::from_str(pool)
        .map_err(|e| format!("{OBSERVE}: the pool is unreadable: {e}"))?; // BDQ_READ_CONSIDERED="the decider's declared control-store read, handed over"
    let secs = req
        .pinned
        .get("SPIRA_LC_TIMEOUT")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(5);
    let lc = client(e.lc_socket, secs * 1000);
    let views = store_view::Projection::hot(lc.clone())?;
    let reg = registry(&req.pinned)?;
    let run = req
        .pinned
        .get("SPIRA_RUN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| e.run_dir.to_path_buf());
    let pin = |k: &str| req.pinned.get(k).cloned().unwrap_or_default();
    let (wiki, projects) = (pin("SPIRA_WIKI"), pin("SPIRA_IDENTITY_PROJECTS"));
    let reads = sifts::Reads {
        lc: &lc,
        views: &views,
        reg: &reg,
        wiki: &wiki,
        identity_projects: &projects,
        run: run.clone(),
        git_name: spira_config::process::cfg("SPIRA_GIT_NAME")?,
        git_email: spira_config::process::cfg("SPIRA_GIT_EMAIL")?,
        refs: e.refs,
        pool,
        now_ms: req.now_ms,
    };
    let mut snap = Snapshot::default();
    let mut failed = vec![];
    let repos = sifts::screened_repos(&reg);
    for (name, local) in &repos {
        match sifts::observe_repo(&reads, name, *local) {
            Ok(mut f) => {
                f.read_at_ms = req.now_ms;
                snap.repos.insert(name.clone(), f);
            }
            Err(err) => {
                eprintln!("{OBSERVE}: no item of {name} can be screened: {err}");
                failed.push(format!("{name}: {err}"));
            }
        }
    }
    if !repos.is_empty() && snap.repos.is_empty() {
        return Err(format!(
            "no repository could be read: {}",
            failed.join("; ")
        ));
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn write_of(input: &str, what: &str) -> Result<Write, String> {
    serde_json::from_str(input).map_err(|e| format!("{what}: {e}"))
}

/// `sift.fault`: the failed git steps written on their items and, for those now stopped, told to
/// the Concierge through `send`.
pub fn fault(
    e: &Ports,
    input: &str,
    deadline_ms: u64,
    send: &mut dyn FnMut(&str, &str) -> Result<(), String>,
) -> Result<String, String> {
    let f: Faults = serde_json::from_str(input).map_err(|e| format!("{FAULT}: {e}"))?;
    let lc = client(e.lc_socket, deadline_ms);
    let ledger = sift::Ledger::new(e.run_dir);
    let faults: Vec<sift::Fault> = f
        .faults
        .iter()
        .map(|x| sift::Fault {
            id: x.id.clone(),
            tip: x.tip.clone(),
            why: x.why.clone(),
        })
        .collect();
    let recorded = ledger.record(
        &f.repo,
        &faults,
        &f.cleared,
        Some(&f.live),
        &mut |id, text| sifts::lc_note(&lc, id, text),
    );
    let told = ledger.tell(send);
    recorded.and(told).map(|()| format!("recorded {}", f.repo))
}

/// The message to the Concierge that Sift has stopped on a failed git step.
pub fn tell(env: &mail::env::Env, subject: &str, body: &str) -> Result<(), String> {
    let args = mail::cmds::SendArgs {
        mailbox: "concierge",
        from: Some("Sift <sift@spira>"),
        subject,
        kind: "note",
        default: "",
        class: "",
        bead: "",
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, body.to_string()).map(drop)
}

/// `sift.send_back`: the send-back's logs copied into the run directory, then the send-back.
pub fn send_back(e: &Ports, input: &str, deadline_ms: u64) -> Result<String, String> {
    let w = write_of(input, SEND_BACK)?;
    let lc = client(e.lc_socket, deadline_ms);
    sifts::keep_sift_logs(&lc, e.run_dir, &w.id, &w.text);
    sifts::lc_gate_red(&lc, &w.id, &w.tip, &w.text)?;
    let fact = if w.brief.is_empty() {
        Ok(())
    } else {
        sifts::lc_send_back_fact(&lc, &w.id, &w.tip, &w.brief)
    };
    if let Err(e) = fact {
        eprintln!(
            "{SEND_BACK}: {} is sent back; its send-back fact was not recorded: {e}",
            w.id
        );
    }
    Ok(format!("sent {} back", w.id))
}

/// `sift.record_pass`: the pass recorded for the tip the decider screened.
pub fn record_pass(e: &Ports, input: &str, deadline_ms: u64) -> Result<String, String> {
    let w = write_of(input, RECORD_PASS)?;
    let mut said = Vec::new();
    sifts::lc_sifted(&client(e.lc_socket, deadline_ms), &w.id, &w.tip, &mut said)?;
    let said = String::from_utf8_lossy(&said).trim().to_string();
    Ok(if said.is_empty() {
        format!("sifted {} at {}", w.id, w.tip)
    } else {
        said
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sift::machine::Sifted` standing at `s`: the events that lead there.
    fn machine_at(id: &str, s: Sifted) -> sift::machine::Sifted {
        use sift::machine::{Recorded, SiftEvent};
        let mut m = sift::machine::Sifted::new(id);
        let tip = String::new();
        let mut push = |e: SiftEvent| m.events.push(Recorded { event: e, at: 0 });
        let sent = |n: u32| SiftEvent::SentBack {
            n,
            tip: String::new(),
            reason: String::new(),
        };
        match s {
            Sifted::Unrecorded => {}
            Sifted::Screened => push(SiftEvent::Screened { tip }),
            Sifted::SentBack(n) => (1..=u32::from(n)).for_each(|n| push(sent(n))),
            Sifted::Capped => {
                (1..=sift::SEND_BACK_CAP).for_each(|n| push(sent(n)));
                push(SiftEvent::Capped { tip });
            }
            Sifted::Mending => push(SiftEvent::Mending {
                tip,
                bead: String::new(),
            }),
        }
        m
    }

    #[test_id(tb3nq8w)]
    #[test]
    fn the_decider_s_table_of_moves_accepts_exactly_the_moves_the_sift_crate_s_machine_accepts() {
        use sift::machine::SiftEvent;
        let states = [
            Sifted::Unrecorded,
            Sifted::Screened,
            Sifted::SentBack(1),
            Sifted::SentBack(2),
            Sifted::SentBack(3),
            Sifted::Capped,
            Sifted::Mending,
        ];
        for from in states {
            for to in states {
                let tip = String::new();
                let event = match to {
                    Sifted::Unrecorded => continue,
                    Sifted::Screened => SiftEvent::Screened { tip },
                    Sifted::SentBack(n) => SiftEvent::SentBack {
                        n: u32::from(n),
                        tip,
                        reason: String::new(),
                    },
                    Sifted::Capped => SiftEvent::Capped { tip },
                    Sifted::Mending => SiftEvent::Mending {
                        tip,
                        bead: String::new(),
                    },
                };
                assert_eq!(
                    record("b", from, to).is_ok(),
                    machine_at("b", from).refusal(&event).is_none(),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test_id(tx2fk6h)]
    #[test]
    fn the_names_the_decider_shares_with_the_machine_the_kit_and_the_batchers_are_the_ones_they_use(
    ) {
        assert_eq!(u32::from(SEND_BACK_CAP), sift::SEND_BACK_CAP);
        assert_eq!(INFRA_FAULT, sift::INFRA_FAULT);
        assert_eq!(
            HANDOFF,
            task_kernel::shape::targets(task_kernel::shape::WORK_SUBMITTED)
        );
        assert_eq!(WORK_SUBMITTED, task_kernel::shape::WORK_SUBMITTED);
        assert_eq!((STREAM, NAME), ("task.sift", "sift"));
    }

    #[test_id(tp6ew1z)]
    #[test]
    fn a_target_gap_is_read_as_spira_config_reads_it() {
        let texts = [
            "",
            "plain",
            "Target: x < 1",
            "  Target:   x < 1  \nTARGET VERDICT: MET [x < 1] 0.5",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 follow-on: sp-f",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 escalation: sp-e",
            "Target: \nTARGET VERDICT: MET",
            "TARGET VERDICT: MET [y] 1",
            "Target: a\nTarget: b\nTARGET VERDICT: MET [a] 1\nTARGET VERDICT: SHORT [a] 3",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 follow-on: sp-f\nTARGET VERDICT: SHORT [x < 1] 3",
            "Target: x < 1\nTARGET VERDICT: SHORTER [x < 1] 2",
            "Target: x < 1\nTARGET VERDICT: SHORT follow-on: sp-f",
            "Target: x < 1\nTARGET VERDICT: SHORT [x < 1] 2 follow-on:sp-f",
            "Target: x < 1\r\nTARGET VERDICT: MET [x < 1] 1\r\n",
            "target: x < 1",
            "  TARGET VERDICT: SHORT [x] 1 escalation: e\nTarget: x",
            "Target: x < 1\nTARGET VERDICT:MET",
            "Target: x < 1\nTARGET VERDICT: ",
        ];
        for text in texts {
            assert_eq!(
                target_gap(text),
                spira_config::target::gap(text),
                "{text:?}"
            );
        }
    }

    #[test_id(tf0ga4s)]
    #[test]
    fn a_hold_leaves_a_bead_in_the_screen_exactly_when_the_store_reads_it_as_manual() {
        use lifecycle::bead::HoldKind;
        let kinds = [
            HoldKind::Poison,
            HoldKind::Ask,
            HoldKind::Wait,
            HoldKind::Manual,
            HoldKind::IssueMatch,
            HoldKind::ResultOwed,
        ];
        let _every_kind_is_listed = |k: HoldKind| match k {
            HoldKind::Poison
            | HoldKind::Ask
            | HoldKind::Wait
            | HoldKind::Manual
            | HoldKind::IssueMatch
            | HoldKind::ResultOwed => (),
        };
        let spelled: Vec<&str> = kinds
            .iter()
            .map(|k| k.as_str())
            .chain(["operator", "Operator", "MANUAL", " manual", "", "odd"])
            .collect();
        for hold in spelled {
            let manual = spira_store::lc_state::hold_kind(hold) == Some(HoldKind::Manual);
            let repo = Repo {
                rows: vec![PoolRow {
                    id: "a".into(),
                    state: "SUBMITTED".into(),
                    tip: "t1".into(),
                    holds: vec![hold.into()],
                    ..PoolRow::default()
                }],
                branch_tips: [("a".to_string(), "t1".to_string())].into(),
                items: [("a".to_string(), String::new())].into(),
                ..Repo::default()
            };
            assert_eq!(!repo.pool().is_empty(), manual, "{hold:?}");
        }
    }
}

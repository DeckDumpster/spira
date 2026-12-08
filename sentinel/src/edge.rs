//! The IO the scheduler's `sentinel-pass` reaches for through the sentinel library: CHECK 2b's
//! strand classification and its act (the strand library, in-process), and the incident event
//! line lib.sh's `spira_event` wrote (strand's in-process port of it).

/// strand's configuration from the one config door.
fn strand_cfg() -> Result<strand::config::Config, String> {
    strand::config::Config::resolve(&strand::config::Live::load())
}

/// The claimable set under one partition's predicate, from spira-claim in this process; a non-zero code is `Err`.
fn ready_in_process(
    labels: &str,
    exclude: &[String],
) -> Result<std::collections::HashSet<String>, String> {
    let argv = [
        "ready-count".to_string(),
        labels.to_string(),
        exclude.join(","),
        "--json".to_string(),
    ];
    let o = crate::claim::dispatch_in(&argv, &mut std::io::empty(), &|k| std::env::var(k).ok());
    if o.code != 0 {
        return Err(format!(
            "spira-claim ready-count {labels}: exit {}: {}",
            o.code,
            o.err.trim()
        ));
    }
    strand::probe::ready_ids(&o.out).map_err(|e| format!("spira-claim ready-count {labels}: {e}"))
}

static STRAND_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The strand classifications this process has read.
pub fn strand_reads() -> u64 {
    STRAND_READS.load(std::sync::atomic::Ordering::SeqCst)
}

/// CHECK 2b's read: every stranded item strand would act on or escalate, and every ended alarm it
/// has yet to clear, `<part>\t<kind>\t<id>\t<detail>`.
/// `Err` is an input strand could not read: no "nothing stranded" is concluded from it.
pub fn strand_observe() -> Result<Vec<String>, String> {
    STRAND_READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let cfg = strand_cfg()?;
    let c = strand::check::classify_live(&cfg, &ready_in_process)?;
    Ok(strand::check::observed(&cfg, &c))
}

/// CHECK 2b's act: `strand check`, in-process — the episode state, the mechanical fixes and the
/// escalations, under strand's own lock.
pub fn strand_act() -> Result<String, String> {
    let cfg = strand_cfg()?;
    let c = strand::check::classify_live(&cfg, &ready_in_process)?;
    match strand::check::check(&cfg, c, false) {
        0 => Ok("strand check ran".into()),
        rc => Err(format!("strand check exited {rc}")),
    }
}

/// lib.sh `spira_event <kind> <target> <title> <detail>`: one `events.log` line, or `Err` if unwritten.
pub fn incident_event(
    kind: &str,
    target: &str,
    title: &str,
    detail: &str,
) -> Result<String, String> {
    let cfg = strand_cfg()?;
    strand::check::spira_event(&cfg, kind, target, title, detail)?;
    Ok(format!("{kind} {target}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tixs07u)]
    #[test]
    fn a_refused_ready_read_is_an_error_never_an_empty_set() {
        let t = testkit::TempDir::new("edge-ready");
        let lc = t.join("spira-lc");
        testkit::write_exe(&lc, "#!/bin/sh\necho refused >&2\nexit 1\n");
        let toml = spira_config::process::fixture_toml(t.path(), &[]);
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_LC_BIN", lc.to_str()),
            ("SPIRA_LC_SOCKET", None),
        ]);
        let e = ready_in_process("spira,plan", &["x".to_string()]).unwrap_err();
        assert!(e.contains("ready-count spira,plan"), "{e}");
    }

    #[test_id(ta6ys60)]
    #[test]
    fn the_observe_lists_an_ended_alarm_so_that_a_pass_runs_to_clear_it() {
        let t = testkit::TempDir::new("edge-observe-ended");
        let lc = t.join("spira-lc");
        testkit::write_exe(
            &lc,
            "#!/bin/sh\ncase \"$1\" in\nclaimable) echo '{\"beads\":[]}';;\n*) echo '[]';;\nesac\n",
        );
        let systemctl = t.join("systemctl");
        testkit::write_exe(&systemctl, "#!/bin/sh\n");
        std::fs::create_dir(t.join("runes")).unwrap();
        std::fs::write(t.join("runes/builder.rune"), "RUNE_LABELS=\"spira,plan\"\n").unwrap();
        std::fs::write(
            t.join("strand-alarms"),
            r#"{"unrostered:unrostered:sp-x":"the line"}"#,
        )
        .unwrap();
        let (run, runes) = (
            t.display().to_string(),
            t.join("runes").display().to_string(),
        );
        let toml = spira_config::process::fixture_toml(
            t.path(),
            &[("SPIRA_RUN", &run), ("SPIRA_RUNES_DIR", &runes)],
        );
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", Some(&run)),
            ("SPIRA_LC_BIN", lc.to_str()),
            ("SPIRA_LC_SOCKET", None),
            ("SPIRA_LABELS", None),
            ("SPIRA_RUNES_DIR", None),
            ("SPIRA_SYSTEMCTL", systemctl.to_str()),
        ]);
        let said = strand_observe().unwrap();
        assert!(
            said.iter()
                .any(|l| l.starts_with("unrostered\talarm\tunrostered:unrostered:sp-x\t")),
            "{said:?}"
        );
    }

    #[test_id(th45fmo)]
    #[test]
    fn a_pass_asks_the_running_scheduler_whether_its_transitions_task_observed() {
        let t = testkit::TempDir::new("edge-scheduler-status");
        let lc = t.join("spira-lc");
        testkit::write_exe(
            &lc,
            "#!/bin/sh\ncase \"$1\" in\nclaimable) echo '{\"beads\":[]}';;\n*) echo '[]';;\nesac\n",
        );
        let systemctl = t.join("systemctl");
        testkit::write_exe(&systemctl, "#!/bin/sh\n");
        std::fs::create_dir(t.join("runes")).unwrap();
        std::fs::write(t.join("runes/builder.rune"), "RUNE_LABELS=\"spira,plan\"\n").unwrap();
        let sock = t.join("control.sock");
        let (run, runes, control) = (
            t.display().to_string(),
            t.join("runes").display().to_string(),
            sock.display().to_string(),
        );
        let toml = spira_config::process::fixture_toml(
            t.path(),
            &[
                ("SPIRA_RUN", &run),
                ("SPIRA_RUNES_DIR", &runes),
                ("SPIRA_RUNTIME_SOCKET", &control),
            ],
        );
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", Some(&run)),
            ("SPIRA_LC_BIN", lc.to_str()),
            ("SPIRA_LC_SOCKET", None),
            ("SPIRA_LABELS", None),
            ("SPIRA_RUNES_DIR", None),
            ("SPIRA_SYSTEMCTL", systemctl.to_str()),
        ]);
        let silent_kinds = || {
            let c = spira_config::process::with_fresh(|| {
                strand::check::classify_live(&strand_cfg().unwrap(), &ready_in_process)
            })
            .unwrap()
            .unwrap();
            c.rows
                .into_iter()
                .map(|r| r.row.kind)
                .filter(|k| k.ends_with("-silent"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            silent_kinds(),
            ["watch-transitions-silent"],
            "no scheduler on the socket"
        );
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|_| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                Ok(serde_json::json!({ "at": now, "tasks": [{ "name": strand::check::SCHEDULER_TASK, "observed_at": now }] }).to_string())
            })
        });
        assert_eq!(silent_kinds(), Vec::<String>::new());
    }

    fn raise_into(t: &testkit::TempDir, titles: &[&str]) -> Vec<Result<String, String>> {
        let run = t.display().to_string();
        let toml = spira_config::process::fixture_toml(t.path(), &[("SPIRA_RUN", &run)]);
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str()), ("SPIRA_HOME", Some(&run))]);
        spira_config::process::with_fresh(|| {
            titles
                .iter()
                .map(|title| incident_event("queue.starved", "-", title, "the detail"))
                .collect()
        })
        .unwrap()
    }

    fn logged_titles(t: &testkit::TempDir) -> Vec<String> {
        let log = std::fs::read_to_string(t.join("events.log")).unwrap();
        log.lines()
            .map(|l| l.split('\t').nth(3).unwrap().to_string())
            .collect()
    }

    #[test_id(toyim86)]
    #[test]
    fn a_changed_starved_finding_writes_its_new_title_to_the_events_log() {
        let t = testkit::TempDir::new("edge-event-changed");
        let titles = ["4 of 5 READY beads are held", "3 of 5 READY beads are held"];
        for said in raise_into(&t, &titles) {
            said.unwrap();
        }
        assert_eq!(logged_titles(&t), titles);
    }

    #[test_id(talftoi)]
    #[test]
    fn a_returned_starved_finding_writes_a_second_line_to_the_events_log() {
        let t = testkit::TempDir::new("edge-event-returned");
        let titles = ["4 of 5 READY beads are held"; 2];
        for said in raise_into(&t, &titles) {
            said.unwrap();
        }
        assert_eq!(logged_titles(&t), titles);
    }

    #[test_id(t6d9d5g)]
    #[test]
    fn an_events_log_that_cannot_be_written_fails_the_incident_event() {
        let t = testkit::TempDir::new("edge-event-unwritable");
        std::fs::create_dir(t.join("events.log")).unwrap();
        let said = raise_into(&t, &["4 of 5 READY beads are held"]).remove(0);
        assert!(
            said.as_ref().is_err_and(|e| e.contains("events.log")),
            "{said:?}"
        );
    }
}

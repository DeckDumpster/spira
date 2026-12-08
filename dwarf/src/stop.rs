//! `dwarf stop <bead> [--why <text>]`: ask the live dwarf on a bead to stop. Nothing signals a
//! pid and nothing reads `/proc`; the dwarf's own heartbeat sees the request and trips its
//! session, so the stop is as visible as any other end of a session.

use std::path::{Path, PathBuf};

pub fn request_file(run: &Path, bead: &str) -> PathBuf {
    strand::probe::stop_request_file(run, bead)
}

pub fn requested(run: &Path, bead: &str) -> bool {
    request_file(run, bead).is_file()
}

pub fn reason(run: &Path, bead: &str) -> String {
    parsed(run, bead).1
}

/// The session a request was made for (none when unbound) and its reason.
pub fn parsed(run: &Path, bead: &str) -> (Option<String>, String) {
    strand::probe::parse_stop_request(
        &std::fs::read_to_string(request_file(run, bead)).unwrap_or_default(),
    )
}

pub fn clear(run: &Path, bead: &str) {
    let _ = std::fs::remove_file(request_file(run, bead));
}

/// The identity pidfile of the dwarf whose lease is running on `bead`.
pub fn live_identity(run: &Path, bead: &str, now: i64) -> Option<PathBuf> {
    let suffix = format!("-{bead}.pid");
    std::fs::read_dir(run)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("dwarf-") && n.ends_with(&suffix))
                && strand::probe::lease_live(p, now)
        })
}

/// Record the stop request. `Err` names the state that refuses it: no dwarf holds `bead`.
pub fn request(run: &Path, bead: &str, why: &str, now: i64) -> Result<String, String> {
    let Some(pf) = live_identity(run, bead, now) else {
        return Err(format!(
            "no live dwarf on {bead}: no identity lease is running for it"
        ));
    };
    let name = std::fs::read_to_string(pf.with_extension("name")).unwrap_or_default();
    let name = if name.trim().is_empty() {
        "?"
    } else {
        name.trim()
    };
    let why = if why.is_empty() {
        "stopped by the operator"
    } else {
        why
    };
    strand::probe::write_stop_request(run, bead, &pf, why)
        .map_err(|e| format!("cannot record the stop: {e}"))?;
    Ok(format!(
        "dwarf {name} on {bead} will stop at its next heartbeat"
    ))
}

/// The CLI: `<bead> [--why <text>]`. Exit 0 requested, 1 refused (names the state), 2 usage.
pub fn run(run: &Path, args: &[String], now: i64) -> i32 {
    let mut bead = None;
    let mut why = String::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--why" => match it.next() {
                Some(w) => why = w.clone(),
                None => return usage(),
            },
            b if !b.starts_with('-') && bead.is_none() => bead = Some(b.to_string()),
            _ => return usage(),
        }
    }
    let Some(bead) = bead else { return usage() };
    match request(run, &bead, &why, now) {
        Ok(m) => {
            println!("{m}");
            0
        }
        Err(e) => {
            eprintln!("dwarf stop: {e}");
            1
        }
    }
}

fn usage() -> i32 {
    eprintln!("usage: dwarf stop <bead> [--why <text>]");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dwarf_on(run: &Path, bead: &str, deadline: i64) {
        let pf = run.join(format!("dwarf-builder-{bead}.pid"));
        std::fs::write(&pf, "1\n").unwrap();
        std::fs::write(pf.with_extension("name"), "eitri").unwrap();
        strand::probe::write_lease(&pf, deadline);
    }

    #[test_id(tdh3pxz)]
    #[test]
    fn a_running_lease_accepts_a_stop_and_records_it() {
        let t = testkit::TempDir::new("dwarf-stop-ok");
        dwarf_on(&t, "sp-a", 1000);
        let m = request(&t, "sp-a", "because", 500).unwrap();
        assert!(m.contains("eitri") && m.contains("sp-a"), "{m}");
        assert!(requested(&t, "sp-a"));
        assert_eq!(reason(&t, "sp-a"), "because");
        clear(&t, "sp-a");
        assert!(!requested(&t, "sp-a"));
    }

    #[test_id(tf5ho4a)]
    #[test]
    fn an_expired_or_absent_lease_refuses_naming_the_state() {
        let t = testkit::TempDir::new("dwarf-stop-refuse");
        dwarf_on(&t, "sp-a", 400);
        let e = request(&t, "sp-a", "", 500).unwrap_err();
        assert!(e.contains("no live dwarf on sp-a"), "{e}");
        assert!(request(&t, "sp-nobody", "", 500).is_err());
        assert!(!requested(&t, "sp-a"), "a refusal records nothing");
    }

    #[test_id(t9gperc)]
    #[test]
    fn the_stop_is_for_that_bead_only() {
        let t = testkit::TempDir::new("dwarf-stop-scope");
        dwarf_on(&t, "sp-a", 1000);
        dwarf_on(&t, "sp-ab", 1000);
        request(&t, "sp-a", "", 500).unwrap();
        assert!(!requested(&t, "sp-ab"));
    }

    #[test_id(to906zo)]
    #[test]
    fn a_request_after_the_target_session_ended_is_refused_and_leaves_nothing_for_a_later_one() {
        let t = testkit::TempDir::new("dwarf-stop-after-end");
        dwarf_on(&t, "sp-a", 400);
        assert!(request(&t, "sp-a", "stale", 500).is_err());
        assert!(!requested(&t, "sp-a"));
    }

    #[test_id(tdjt0ua)]
    #[test]
    fn a_request_names_the_session_it_was_made_for() {
        let t = testkit::TempDir::new("dwarf-stop-bound");
        dwarf_on(&t, "sp-a", 1000);
        request(&t, "sp-a", "because", 500).unwrap();
        assert_eq!(
            parsed(&t, "sp-a"),
            (Some("1".to_string()), "because".to_string())
        );
    }

    #[test_id(tbf9wym)]
    #[test]
    fn usage_is_exit_2() {
        let t = testkit::TempDir::new("dwarf-stop-usage");
        assert_eq!(run(&t, &[], 0), 2);
        assert_eq!(run(&t, &["--why".into()], 0), 2);
        assert_eq!(run(&t, &["sp-a".into(), "sp-b".into()], 0), 2);
        assert_eq!(run(&t, &["sp-none".into()], 0), 1);
    }
}

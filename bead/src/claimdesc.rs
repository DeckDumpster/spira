//! An edit to a claimed bead's description is invisible to the builder working it — it reads the
//! bead once, at claim. `bdq update` refuses a title/description edit on a live claim unless
//! `--force-claimed "<reason>"` acknowledges it; the dwarf compares `claim_desc_hash` against the
//! description at close and reopens a close where they differ.

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use sha2::{Digest, Sha256};

pub const FORCE_FLAG: &str = "--force-claimed";
pub const HASH_KEY: &str = "claim_desc_hash";

#[derive(Debug, PartialEq)]
pub struct LiveClaim {
    pub assignee: String,
    pub lease: String,
}

#[derive(Debug, PartialEq)]
pub struct UpdateArgs {
    pub passthrough: Vec<String>,
    pub force: Option<String>,
    pub touches_description: bool,
    pub id: Option<String>,
}

fn first_row(show_json: &str) -> Option<serde_json::Value> {
    match serde_json::from_str::<serde_json::Value>(show_json.trim()).ok()? {
        serde_json::Value::Array(mut a) if !a.is_empty() => Some(a.remove(0)),
        o @ serde_json::Value::Object(_) => Some(o),
        _ => None,
    }
}

/// sha256 hex of the description in a `bd show --json` blob; `None` when unreadable.
pub fn desc_hash(show_json: &str) -> Option<String> {
    let row = first_row(show_json)?;
    let desc = row
        .get("description")
        .and_then(|d| d.as_str())
        .unwrap_or("");
    Some(
        Sha256::digest(desc.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

pub fn metadata_value(show_json: &str, key: &str) -> String {
    first_row(show_json)
        .and_then(|r| {
            r.get("metadata")
                .and_then(|m| m.get(key))
                .and_then(|v| v.as_str().map(String::from))
        })
        .unwrap_or_default()
}

/// Splits spira's own `--force-claimed <reason>` pair out of `update`'s args (bd has no such
/// flag) and reports whether the call edits the title or description.
pub fn parse_update_args(args: &[String]) -> UpdateArgs {
    let touches_description = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--title" | "-d" | "--description" | "--body-file" | "--stdin"
        )
    });
    let id = args
        .iter()
        .take_while(|a| !a.starts_with('-'))
        .next()
        .cloned();
    let mut passthrough = Vec::new();
    let mut force = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == FORCE_FLAG {
            force = Some(it.next().cloned().unwrap_or_default());
        } else {
            passthrough.push(a.clone());
        }
    }
    UpdateArgs {
        passthrough,
        force,
        touches_description,
        id,
    }
}

/// A bead a dwarf holds: the lifecycle row WORKING, with a holder and a lease that has not
/// provably lapsed (sp-mve9i: the claim is the machine's row, never bd's `in_progress` and
/// `assignee`). A row with no lease counts as live: refusing wrongly costs a flag, missing an
/// edit costs a wasted session.
pub fn live_claim(row: Option<&spira_store::lc_state::Row>, now_epoch: i64) -> Option<LiveClaim> {
    let row = row.filter(|r| r.working())?;
    let holder = row
        .holder
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())?
        .to_string();
    if row.lease_until.is_some_and(|e| e <= now_epoch) {
        return None;
    }
    let lease = row
        .lease_until
        .map(iso_of)
        .unwrap_or_else(|| "unknown".to_string());
    Some(LiveClaim {
        assignee: holder,
        lease,
    })
}

/// `YYYY-MM-DDTHH:MM:SSZ` for an epoch second (the inverse of [`parse_iso`]'s UTC case).
pub fn iso_of(epoch: i64) -> String {
    let (days, secs) = (epoch.div_euclid(86_400), epoch.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

pub fn refusal(id: &str, c: &LiveClaim) -> String {
    format!(
        "bead: {id} is claimed by {} (lease expires {}) — editing its title/description now is invisible to the builder already working from what it read at claim. Pass {FORCE_FLAG} \"<reason>\" to override.\n",
        c.assignee, c.lease
    )
}

/// Whether `text` is [`refusal`]'s: a description edit stopped by a live claim.
pub fn is_refusal(text: &str) -> bool {
    text.contains(" is claimed by ") && text.contains(FORCE_FLAG)
}

pub fn override_note(actor: &str, c: &LiveClaim, reason: &str) -> String {
    let reason = if reason.is_empty() {
        "no reason given"
    } else {
        reason
    };
    format!(
        "Title/description edited by {actor} while claimed by {} (lease expires {}), overridden with {FORCE_FLAG}: {reason}",
        c.assignee, c.lease
    )
}

pub fn holder_message(actor: &str, reason: &str) -> String {
    let reason = if reason.is_empty() {
        "no reason given"
    } else {
        reason
    };
    format!("Its title or description was just edited while you hold the claim (overridden by {actor}: {reason}).")
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// RFC3339 / `YYYY-MM-DD HH:MM:SS` with optional fraction and `Z`/`±hh:mm` offset.
pub fn parse_iso(s: &str) -> Option<i64> {
    let s = s.trim();
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let epoch = days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?) * 86_400
        + n(11..13)? * 3600
        + n(14..16)? * 60
        + n(17..19)?;
    let mut rest = s.get(19..)?;
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let off = match rest.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let hh: i64 = rest.get(1..3)?.parse().ok()?;
            let mm: i64 = rest.get(4..6).and_then(|m| m.parse().ok()).unwrap_or(0);
            (hh * 3600 + mm * 60) * if sign == '+' { 1 } else { -1 }
        }
        _ => 0,
    };
    Some(epoch - off)
}

/// The epoch second a hold's `review-by:` token falls due: an instant `YYYY-MM-DDTHH:MM:SSZ`, or
/// a bare date, due at the end of that UTC day. `None` for anything else.
pub fn review_due(token: &str) -> Option<i64> {
    let b = token.as_bytes();
    let instant = match b.len() {
        10 => false,
        20 => true,
        _ => return None,
    };
    let punctuated = |i: usize| match i {
        4 | 7 => Some(b'-'),
        10 => Some(b'T'),
        13 | 16 => Some(b':'),
        19 => Some(b'Z'),
        _ => None,
    };
    if !(0..b.len()).all(|i| punctuated(i).map_or(b[i].is_ascii_digit(), |p| b[i] == p)) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| token[r].parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    if y < 1 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    if !instant {
        return Some((days_from_civil(y, m, 1) + d) * 86_400);
    }
    if n(11..13)? > 23 || n(14..16)? > 59 || n(17..19)? > 59 {
        return None;
    }
    parse_iso(token)
}

/// An overridden edit is its own acknowledgment: re-stamp the baseline so the close-time check
/// does not reopen a close nobody did anything wrong on, file the note, and tell the holder.
/// `show` answers the bead's JSON; `write` runs one metadata or note write (never a description
/// edit, so it does not re-enter the claim check).
pub fn acknowledge_forced_edit(
    show: &dyn Fn(&str) -> String,
    write: &mut dyn FnMut(&[&str]),
    actor: &str,
    id: &str,
    claim: &LiveClaim,
    reason: &str,
    (run, mail): (&str, &str),
) {
    if let Some(hash) = desc_hash(crate::bdq::json_only(&show(id))) {
        write(&[
            "update",
            id,
            "--set-metadata",
            &format!("{HASH_KEY}={hash}"),
        ]);
    }
    write(&[
        "note",
        id,
        &override_note(actor, claim, reason),
        "--writer",
        "bead.sh",
    ]);
    notify_live_dwarf(id, &holder_message(actor, reason), run, mail);
}

/// Mails the dwarf actually working `id`, if one is alive and its mailbox is open.
///
/// `run`/`mail` are `SPIRA_RUN`/`SPIRA_MAIL` (both registered config keys) — this is pure
/// logic, so it takes them as arguments rather than reading config itself (per Ryan
/// 2026-10-05: one source of config); callers resolve them through
/// `spira_config::process::cfg` at their own top level.
pub fn notify_live_dwarf(id: &str, message: &str, run: &str, mail: &str) -> Notified {
    if message.is_empty() {
        return Notified::NothingToSay;
    }
    let Some(to) = live_dwarf_mailbox(id, run, mail) else {
        return Notified::NoLiveHolder;
    };
    let new_dir = format!("{mail}/{to}/new");
    let before = mailbox_files(&new_dir);
    mail_send(&to, message);
    let arrived = mailbox_files(&new_dir)
        .into_iter()
        .find(|f| !before.contains(f));
    match arrived {
        Some(file) => {
            let msg_id = std::fs::read_to_string(format!("{new_dir}/{file}"))
                .ok()
                .and_then(|t| {
                    t.lines()
                        .find_map(|l| l.strip_prefix("Message-ID:").map(|v| v.trim().to_string()))
                })
                .unwrap_or(file);
            Notified::Mailed {
                mailbox: to,
                msg_id,
            }
        }
        None => Notified::Undelivered { mailbox: to },
    }
}

/// What `notify_live_dwarf` did, in the words `bead.sh amend` prints.
#[derive(Debug, PartialEq)]
pub enum Notified {
    NothingToSay,
    NoLiveHolder,
    Mailed { mailbox: String, msg_id: String },
    Undelivered { mailbox: String },
}

/// A rune whose partition would claim the item.
#[derive(Debug, PartialEq)]
pub struct Claimant {
    pub rune: String,
    /// Woken by a pass, not by queued work.
    pub pass: bool,
    /// What reaches its session in place of the notes; empty when it is shown them.
    pub instead: String,
}

/// The runes that would claim an item, or why that cannot be told.
pub type Claimants = Result<Vec<Claimant>, String>;

/// Which of `roster`'s runes under `home` claim an item carrying `labels`. An item that only
/// waits (on a queue, on a child) keeps its rune, so no waiting label is passed.
pub fn claimants(home: &Path, roster: &str, labels: &[String]) -> Claimants {
    use spira_config::runes;
    let parts = runes::partitions(home, Some(roster), "", "")?;
    Ok(runes::taking(labels, &parts, "")
        .into_iter()
        .map(|rune| Claimant {
            pass: runes::rune_get(home, &rune, "RUNE_REACTIVE", "") == "1",
            instead: runes::rune_get(home, &rune, runes::NOTES_WITHHELD_KEY, ""),
            rune,
        })
        .collect())
}

fn unheld_line(id: &str, claimants: &Claimants) -> String {
    let lead = format!("no live holder on {id}; the amendment is on the bead");
    let unshown = "so no session is known to be shown it";
    let claimants = match claimants {
        Err(why) => {
            return format!(
                "{lead}, but the rune that would claim it cannot be resolved ({why}), {unshown}"
            )
        }
        Ok(c) if c.is_empty() => {
            return format!("{lead}, but no rune's partition takes {id}, {unshown}")
        }
        Ok(c) => c,
    };
    let each: Vec<String> = claimants
        .iter()
        .map(|c| {
            let rune = &c.rune;
            match (c.instead.as_str(), c.pass) {
                ("", true) => format!("and reaches the next {rune} pass"),
                ("", false) => format!("and reaches the next {rune} that claims it"),
                (instead, _) => {
                    format!("but the note does not reach the {rune} session: {instead}")
                }
            }
        })
        .collect();
    format!("{lead} {}", each.join("; "))
}

impl Notified {
    pub fn report(&self, id: &str, claimants: &Claimants) -> Option<String> {
        match self {
            Notified::NothingToSay => None,
            Notified::NoLiveHolder => Some(unheld_line(id, claimants)),
            Notified::Mailed { mailbox, msg_id } => Some(format!(
                "mailed the live holder ({mailbox}): message {msg_id}"
            )),
            Notified::Undelivered { mailbox } => Some(format!(
                "live holder {mailbox} found but no message arrived in its mailbox"
            )),
        }
    }
}

/// What `bead.sh amend` prints: one line per change applied, then the holder line.
pub fn amend_report(
    id: &str,
    applied: &[String],
    notified: &Notified,
    claimants: &Claimants,
) -> Vec<String> {
    let mut lines: Vec<String> = applied.iter().map(|c| format!("{id}: {c}")).collect();
    lines.extend(notified.report(id, claimants));
    lines
}

fn mailbox_files(dir: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

/// Adds one change to the amend message, set off from what is already there by a blank line.
pub fn append_change(message: &mut String, change: &str) {
    if !message.is_empty() {
        message.push_str("\n\n");
    }
    message.push_str(change);
}

/// The mailbox of the first live dwarf holding `id`, `dwarf-<id>`, when its `new/` is open.
pub fn live_dwarf_mailbox(id: &str, run: &str, mail: &str) -> Option<String> {
    if id.is_empty() || run.is_empty() {
        return None;
    }
    let suffix = format!("-{id}.pid");
    let mut candidates: Vec<String> = std::fs::read_dir(run)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("dwarf-") && n.ends_with(&suffix))
        .collect();
    candidates.sort();
    candidates
        .into_iter()
        .find(|n| dwarf_alive(&format!("{run}/{n}")))?;
    Path::new(&format!("{mail}/dwarf-{id}/new"))
        .is_dir()
        .then(|| format!("dwarf-{id}"))
}

pub fn dwarf_alive(pidfile: &str) -> bool {
    strand::probe::dwarf_alive(Path::new(pidfile))
}

fn mail_send(dwarf_id: &str, body: &str) {
    mail_to(
        dwarf_id,
        "amend <amend@spira>",
        "Update while you work",
        body,
    );
}

/// Best-effort mail; a mailbox that will not take it loses the message, never the caller.
pub fn mail_to(mailbox: &str, from: &str, subject: &str, body: &str) {
    // FORK-EDGE: needs the mail library's send without its dependency on this crate (mail → bead; a bead → mail call is a cycle)
    let Ok(mut child) = spira_config::bounded::bounded("mail")
        .args(["send", mailbox, "--from", from, "--subject", subject])
        .env("SPIRA_MAIL_LINT_CONSIDERED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(body.as_bytes());
    }
    let _ = child.wait();
}

/// Whether a dwarf is alive on `id` with an open mailbox: the only holder a live amendment can bind.
pub fn live_dwarf(id: &str, run: &str, mail: &str) -> bool {
    if id.is_empty() || run.is_empty() || !Path::new(&format!("{mail}/dwarf-{id}/new")).is_dir() {
        return false;
    }
    let suffix = format!("-{id}.pid");
    let Ok(entries) = std::fs::read_dir(run) else {
        return false;
    };
    entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("dwarf-") && n.ends_with(&suffix))
        .any(|n| dwarf_alive(&format!("{run}/{n}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(live: bool, mailbox: bool) -> (testkit::TempDir, String, String) {
        let t = testkit::TempDir::new("live-dwarf-mailbox");
        let run = t.path().join("run");
        let mail = t.path().join("mail");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&mail).unwrap();
        if live {
            let pf = run.join("dwarf-builder-sp-amend2.pid");
            std::fs::write(&pf, std::process::id().to_string()).unwrap();
            std::fs::write(pf.with_extension("lease"), "99999999999").unwrap();
        }
        if mailbox {
            std::fs::create_dir_all(mail.join("dwarf-sp-amend2/new")).unwrap();
        }
        let (r, m) = (
            run.to_str().unwrap().to_string(),
            mail.to_str().unwrap().to_string(),
        );
        (t, r, m)
    }

    // covers: UC-operator-channel-12
    #[test_id(ttuhjhg)]
    #[test]
    fn a_live_dwarf_with_an_open_mailbox_is_mailed() {
        let (_t, run, mail) = fixture(true, true);
        assert_eq!(
            live_dwarf_mailbox("sp-amend2", &run, &mail).as_deref(),
            Some("dwarf-sp-amend2")
        );
    }

    // covers: UC-operator-channel-12
    #[test_id(tmu1udz)]
    #[test]
    fn no_live_dwarf_means_no_mail_and_no_mailbox_made() {
        let (_t, run, mail) = fixture(false, false);
        assert_eq!(live_dwarf_mailbox("sp-amend2", &run, &mail), None);
        assert!(!Path::new(&mail).join("dwarf-sp-amend2").exists());
    }

    // covers: UC-operator-channel-12
    #[test_id(tbj6o57)]
    #[test]
    fn an_expired_lease_is_not_a_live_dwarf() {
        let (_t, run, mail) = fixture(true, true);
        std::fs::write(Path::new(&run).join("dwarf-builder-sp-amend2.lease"), "1").unwrap();
        assert_eq!(live_dwarf_mailbox("sp-amend2", &run, &mail), None);
    }

    // covers: UC-operator-channel-12
    #[test_id(t8itqt7)]
    #[test]
    fn a_live_dwarf_without_a_mailbox_is_not_mailed() {
        let (_t, run, mail) = fixture(true, false);
        assert_eq!(live_dwarf_mailbox("sp-amend2", &run, &mail), None);
    }

    // covers: UC-operator-channel-12
    #[test_id(t9r8pva)]
    #[test]
    fn the_amend_message_carries_the_note_text() {
        let mut m = String::new();
        append_change(&mut m, "Marked express.");
        append_change(&mut m, "Scope expanded: add acceptance tests");
        assert_eq!(m, "Marked express.\n\nScope expanded: add acceptance tests");
    }

    fn claimant(rune: &str, pass: bool, instead: &str) -> Claimant {
        Claimant {
            rune: rune.into(),
            pass,
            instead: instead.into(),
        }
    }

    fn builder() -> Claimants {
        Ok(vec![claimant("builder", false, "")])
    }

    fn unheld(claimants: Claimants) -> String {
        Notified::NoLiveHolder.report("sp-x", &claimants).unwrap()
    }

    #[test_id(txlnvt9)]
    #[test]
    fn the_unheld_line_names_the_session_the_note_reaches() {
        assert!(unheld(builder()).ends_with("and reaches the next builder that claims it"));
        let pass = unheld(Ok(vec![claimant("issue-match", true, "")]));
        assert!(
            pass.ends_with("and reaches the next issue-match pass"),
            "{pass}"
        );
    }

    #[test_id(tgolnzv)]
    #[test]
    fn an_unresolved_or_unclaimed_item_is_not_reported_as_delivered() {
        for claimants in [Err("boom".to_string()), Ok(vec![])] {
            let line = unheld(claimants);
            assert!(
                line.contains("no session is known to be shown it"),
                "{line}"
            );
            assert!(!line.contains("reaches"), "{line}");
        }
    }

    #[test_id(tncu9q7)]
    #[test]
    fn amending_an_unheld_bead_says_no_live_holder() {
        let (_t, run, mail) = fixture(false, false);
        let n = notify_live_dwarf("sp-amend2", "Description appended.", &run, &mail);
        assert_eq!(n, Notified::NoLiveHolder);
        assert!(n
            .report("sp-amend2", &builder())
            .unwrap()
            .contains("no live holder on sp-amend2"));
    }

    #[test_id(tkdg5p6)]
    #[test]
    fn amend_report_names_each_change_and_the_holder_line() {
        let applied = vec!["priority P1 → P0".to_string(), "marked express".to_string()];
        let lines = amend_report("sp-x", &applied, &Notified::NoLiveHolder, &builder());
        assert_eq!(lines[0], "sp-x: priority P1 → P0");
        assert_eq!(lines[1], "sp-x: marked express");
        assert!(lines[2].contains("no live holder on sp-x"), "{lines:?}");
        let mailed = Notified::Mailed {
            mailbox: "dwarf-sp-x".into(),
            msg_id: "<1@spira>".into(),
        };
        let undelivered = Notified::Undelivered {
            mailbox: "dwarf-sp-x".into(),
        };
        for n in [&mailed, &undelivered, &Notified::NothingToSay] {
            let l = amend_report("sp-x", &applied, n, &builder());
            assert_eq!(l[1], "sp-x: marked express");
            assert_eq!(l.len(), if *n == Notified::NothingToSay { 2 } else { 3 });
        }
    }

    #[test_id(tcy08o9)]
    #[test]
    fn a_mailed_holder_is_reported_with_its_mailbox_and_message_id() {
        let n = Notified::Mailed {
            mailbox: "dwarf-sp-amend2".into(),
            msg_id: "<42@spira>".into(),
        };
        let line = n.report("sp-amend2", &builder()).unwrap();
        assert!(
            line.contains("dwarf-sp-amend2") && line.contains("<42@spira>"),
            "{line}"
        );
    }

    #[test_id(tgt6kso)]
    #[test]
    fn an_amend_with_nothing_to_say_prints_nothing() {
        let (_t, run, mail) = fixture(true, true);
        assert_eq!(
            notify_live_dwarf("sp-amend2", "", &run, &mail).report("sp-amend2", &builder()),
            None
        );
    }

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(t9q7jsm)]
    #[test]
    fn hash_follows_the_description_only() {
        let h1 = desc_hash(r#"[{"description":"one"}]"#).unwrap();
        assert_eq!(
            h1,
            desc_hash(r#"{"description":"one","title":"t"}"#).unwrap()
        );
        assert_ne!(h1, desc_hash(r#"[{"description":"two"}]"#).unwrap());
        assert_eq!(desc_hash("not json"), None);
        assert_eq!(
            desc_hash(r#"[{"id":"x"}]"#).unwrap(),
            desc_hash(r#"[{"description":""}]"#).unwrap()
        );
    }

    #[test_id(taqafbj)]
    #[test]
    fn metadata_reads_a_key_or_empty() {
        assert_eq!(
            metadata_value(r#"[{"metadata":{"claim_desc_hash":"abc"}}]"#, HASH_KEY),
            "abc"
        );
        assert_eq!(metadata_value(r#"[{"id":"x"}]"#, HASH_KEY), "");
    }

    #[test_id(td0e9xr)]
    #[test]
    fn force_pair_is_stripped_and_description_edits_detected() {
        let u = parse_update_args(&a(&[
            "sp-1",
            "--body-file",
            "f",
            "--force-claimed",
            "why",
            "--priority",
            "1",
        ]));
        assert_eq!(
            u.passthrough,
            a(&["sp-1", "--body-file", "f", "--priority", "1"])
        );
        assert_eq!(u.force.as_deref(), Some("why"));
        assert!(u.touches_description);
        assert_eq!(u.id.as_deref(), Some("sp-1"));
        let u = parse_update_args(&a(&["sp-1", "--set-metadata", "k=v"]));
        assert!(!u.touches_description);
        assert_eq!(u.force, None);
    }

    /// sp-mve9i: the claim is the lifecycle row's — WORKING, its holder, its lease — and bd's
    /// status and assignee play no part.
    #[test_id(tljkbex)]
    #[test]
    fn live_claim_is_the_lifecycle_rows_working_holder_and_lease() {
        use spira_store::lc_state::Row;
        let now = parse_iso("2026-10-02T12:00:00Z").unwrap();
        let row = |st: &str, holder: &str, lease: Option<i64>| Row {
            bead_id: "x".into(),
            state: st.into(),
            holder: Some(holder.to_string()).filter(|h| !h.is_empty()),
            lease_until: lease,
            holds: vec![],
            express: false,
            ..Default::default()
        };
        let live = live_claim(Some(&row("WORKING", "dwarf-x", Some(now + 3600))), now).unwrap();
        assert_eq!(
            (live.assignee.as_str(), live.lease.as_str()),
            ("dwarf-x", "2026-10-02T13:00:00Z")
        );
        assert!(live_claim(Some(&row("WORKING", "dwarf-x", Some(now - 3600))), now).is_none());
        assert!(live_claim(Some(&row("READY", "dwarf-x", Some(now + 3600))), now).is_none());
        assert!(live_claim(Some(&row("WORKING", "", Some(now + 3600))), now).is_none());
        assert_eq!(
            live_claim(Some(&row("WORKING", "dwarf-x", None)), now)
                .unwrap()
                .lease,
            "unknown"
        );
        assert!(live_claim(None, now).is_none());
    }

    #[test_id(tu18h0g)]
    #[test]
    fn iso_parses_offsets_and_fractions() {
        assert_eq!(iso_of(951_868_800), "2000-03-01T00:00:00Z");
        assert_eq!(parse_iso(&iso_of(1_790_000_123)), Some(1_790_000_123));
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_iso("1970-01-01T00:00:01.250Z"), Some(1));
        assert_eq!(parse_iso("2000-03-01 00:00:00"), Some(951_868_800));
    }
}

//! How the two asks are composed from an offer and its verdicts, shared by both halves.

use crate::facts::{Ask, AskKind, Candidate, Offer, Tried};
use crate::iso8601::parse_utc;
use crate::text;

/// The oldest `[ts]` prefix among `lines`, when it is not in the future: a stamp ahead of the
/// clock is no evidence of age.
pub fn oldest_stamp(lines: &[&String], now: i64) -> Option<i64> {
    lines
        .iter()
        .filter_map(|l| {
            l.strip_prefix('[')
                .and_then(|r| r.split_once(']'))
                .map(|(ts, _)| ts)
        })
        .filter_map(parse_utc)
        .min()
        .filter(|oldest| *oldest <= now)
}

/// The fingerprint of one half: the `key`s of `kind` in order, `None` when there are none.
pub fn half_fingerprint<'a>(
    candidates: impl Iterator<Item = &'a Candidate>,
    kind: AskKind,
) -> Option<String> {
    let key: String = candidates
        .filter(|c| c.kind == kind)
        .map(|c| c.key.as_str())
        .collect();
    (!key.is_empty()).then(|| text::fingerprint(&key))
}

/// Whether a half's candidates differ from what its last accepted ask was stamped with.
pub fn moved(stamp: Option<&str>, candidates: &[Candidate], kind: AskKind) -> bool {
    half_fingerprint(candidates.iter(), kind).is_some_and(|f| stamp != Some(f.as_str()))
}

/// The ask of one half once its offer was tried: the unhandled candidates as one question,
/// unless its fingerprint equals the stamp. A verdict list that does not match the offer
/// escalates every candidate.
pub fn ask_for(kind: AskKind, stamp: Option<&str>, offer: &Offer, tried: &[Tried]) -> Option<Ask> {
    let unmatched;
    let tried = if tried.len() == offer.candidates.len() {
        tried
    } else {
        unmatched = offer
            .candidates
            .iter()
            .map(|_| Tried {
                handled: false,
                note: None,
            })
            .collect::<Vec<_>>();
        &unmatched
    };
    let unhandled = || {
        offer
            .candidates
            .iter()
            .zip(tried)
            .filter(|(c, t)| c.kind == kind && !t.handled)
    };
    let fingerprint = half_fingerprint(unhandled().map(|(c, _)| c), kind)?;
    if stamp == Some(fingerprint.as_str()) {
        return None;
    }
    let mut report = String::new();
    for (c, t) in unhandled() {
        report.push_str(&c.evidence);
        if let Some(n) = &t.note {
            report.push_str(&format!("  {n}\n"));
        }
    }
    let (subject, default, why) = match kind {
        AskKind::Backlog => (
            text::BACKLOG_SUBJECT,
            text::BACKLOG_DEFAULT,
            text::BACKLOG_WHY,
        ),
        AskKind::Health => (text::HEALTH_SUBJECT, text::HEALTH_DEFAULT, text::HEALTH_WHY),
        AskKind::Leftover => return None,
    };
    Some(Ask {
        kind,
        body: text::ask_alert_body(subject, default, why, &report),
        subject: subject.into(),
        default: default.into(),
        fingerprint,
    })
}

/// The idempotency key an ask is requested under.
pub fn ask_key(ask: &Ask) -> String {
    format!(
        "inbox.notify:{}:{}",
        format!("{:?}", ask.kind).to_lowercase(),
        ask.fingerprint
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(kind: AskKind, row: &str) -> Candidate {
        Candidate {
            kind,
            row: row.into(),
            key: format!("{row}|1|x\n"),
            payload: String::new(),
            evidence: format!("\n{row} — evidence\n"),
        }
    }

    fn offer(rows: &[&str]) -> Offer {
        Offer {
            from: AskKind::Backlog,
            candidates: rows.iter().map(|r| cand(AskKind::Backlog, r)).collect(),
        }
    }

    #[test_id(t7mdo7k)]
    #[test]
    fn a_stamp_equal_to_the_unhandled_fingerprint_asks_nothing_and_any_other_asks_once() {
        let o = offer(&["a", "b"]);
        let none = [
            Tried {
                handled: false,
                note: None,
            },
            Tried {
                handled: false,
                note: None,
            },
        ];
        let first = ask_for(AskKind::Backlog, None, &o, &none).expect("asks");
        assert!(first.body.contains("a — evidence") && first.body.contains("b — evidence"));
        assert_eq!(
            ask_for(AskKind::Backlog, Some(&first.fingerprint), &o, &none),
            None
        );
        let stale = ask_for(AskKind::Backlog, Some("other"), &o, &none);
        assert_eq!(stale.map(|a| a.fingerprint), Some(first.fingerprint));
    }

    #[test_id(td193mv)]
    #[test]
    fn a_handled_candidate_is_left_out_of_the_ask_and_its_fingerprint_and_a_note_is_shown() {
        let o = offer(&["a", "b"]);
        let tried = [
            Tried {
                handled: true,
                note: None,
            },
            Tried {
                handled: false,
                note: Some("tried a thing".into()),
            },
        ];
        let ask = ask_for(AskKind::Backlog, None, &o, &tried).expect("asks");
        assert!(!ask.body.contains("a — evidence") && ask.body.contains("tried a thing"));
        let only_b = offer(&["b"]);
        let alone = ask_for(AskKind::Backlog, None, &only_b, &[tried[1].clone()]).unwrap();
        assert_eq!(ask.fingerprint, alone.fingerprint);
        let all = [
            tried[0].clone(),
            Tried {
                handled: true,
                note: None,
            },
        ];
        assert_eq!(ask_for(AskKind::Backlog, None, &o, &all), None);
    }

    #[test_id(tmfwfx4)]
    #[test]
    fn verdicts_that_do_not_match_the_offer_escalate_every_candidate() {
        let o = offer(&["a", "b"]);
        let ask = ask_for(AskKind::Backlog, None, &o, &[]).expect("asks");
        assert!(ask.body.contains("a — evidence") && ask.body.contains("b — evidence"));
    }

    #[test_id(trcywwl)]
    #[test]
    fn a_stamp_ahead_of_the_clock_is_no_evidence_of_age() {
        let line = "[2026-09-30T00:00:10Z] x".to_string();
        assert_eq!(oldest_stamp(&[&line], 1_790_726_409), None);
        assert_eq!(oldest_stamp(&[&line], 1_790_726_410), Some(1_790_726_410));
        let plain = "no stamp".to_string();
        assert_eq!(oldest_stamp(&[&plain], 2_000_000_000), None);
    }

    #[test_id(t8kbb5s)]
    #[test]
    fn a_half_has_moved_only_when_it_has_candidates_with_another_fingerprint() {
        let c = offer(&["a"]).candidates;
        let fp = half_fingerprint(c.iter(), AskKind::Backlog).unwrap();
        assert!(moved(None, &c, AskKind::Backlog));
        assert!(!moved(Some(&fp), &c, AskKind::Backlog));
        assert!(!moved(None, &c, AskKind::Health));
        assert!(!moved(None, &[], AskKind::Backlog));
    }
}

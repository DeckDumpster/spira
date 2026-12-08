//! Pure decision logic for the intake (DESIGN.md). Nothing here touches a process, a
//! clock, a file or the network — every fact a function needs is a parameter, so every
//! one of them is a table-driven unit test with no fixture database. The IO layer
//! (`real.rs`) is the only place that calls out to `bd`, `mail` or the filesystem.

use sha2::{Digest, Sha256};

pub use spira_store::incident::{bound_ref, ref_hash};

/// incident.sh sanitises SPIRA_INCIDENT_CAUSE with
/// `tr -c 'a-zA-Z0-9-' '-' | sed 's/-\{2,\}/-/g;s/^-//;s/-$//'`, defaulting to "unrecorded"
/// when that collapses to nothing. A space in a label would otherwise split it into two
/// labels and desynchronise the recurrence-cause ladder.
pub fn sanitize_cause(raw: &str) -> String {
    let translated: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut collapsed = String::with_capacity(translated.len());
    let mut last_dash = false;
    for c in translated.chars() {
        if c == '-' {
            if !last_dash {
                collapsed.push(c);
            }
            last_dash = true;
        } else {
            collapsed.push(c);
            last_dash = false;
        }
    }
    let trimmed = collapsed.trim_matches('-');
    if trimmed.is_empty() {
        "unrecorded".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `_reopen_cause`: a bead closed less than `interval_s` before the same fingerprint
/// recurred was still live — Ops had not yet had the interval's worth of time to see
/// whether the close held. Past the interval, the same event is an ordinary recurrence.
pub fn reopen_cause(closed_epoch: i64, now_epoch: i64, interval_s: i64) -> &'static str {
    if now_epoch - closed_epoch < interval_s {
        "closed-while-live"
    } else {
        "recurrence"
    }
}

/// A bead as `_dedup_incident` needs it: its lifecycle state, read as open-ish (READY/REWORK
/// or WORKING) or closed (past the builder), plus the bd content the decision depends on. An
/// incident bead is a work bead (sp-jgjvh): `status` is its lifecycle row's answer
/// ([`status_of_lc`]), never bd's `status`; `closed_at` is bd content, kept for the lookback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeadRow {
    pub id: String,
    pub status: BeadStatus,
    pub external_ref: Option<String>,
    pub labels: Vec<String>,
    pub closed_at: Option<String>,
}

/// Which incidents a dedup pass reads: the unfinished ones (the builder still owes work) or
/// the ones the builder has handed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Unfinished,
    HandedOn,
}

impl Scope {
    pub fn holds(self, status: BeadStatus) -> bool {
        match self {
            Scope::Unfinished => matches!(status, BeadStatus::Open | BeadStatus::InProgress),
            Scope::HandedOn => matches!(status, BeadStatus::Closed | BeadStatus::Terminal),
        }
    }
}

/// A bead's [`BeadStatus`] from its lifecycle row: WORKING is in progress, READY/REWORK open,
/// a terminal row (LANDED/DONE/SUPERSEDED/DROPPED — no move out, for any actor) terminal, and
/// anything else past the builder closed. No row is `Other` — a bead the machine has no row for is
/// not live work (it can never be claimed), and neither dedup pass matches it.
pub fn status_of_lc(row: Option<&spira_store::lc_state::Row>) -> BeadStatus {
    match row {
        Some(r) if r.working() => BeadStatus::InProgress,
        Some(r) if r.claimable() => BeadStatus::Open,
        Some(r) if r.terminal() => BeadStatus::Terminal,
        Some(r) if r.past_builder() => BeadStatus::Closed,
        _ => BeadStatus::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeadStatus {
    Open,
    InProgress,
    /// Past the builder but not terminal (SUBMITTED/CERTIFIED/IN_DELIVERY).
    Closed,
    /// A terminal row: the machine never leaves it (sp-nmlna).
    Terminal,
    Other,
}

/// Outcome of `_dedup_incident`/`incident-dedup-decision.py`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DedupHit {
    Open {
        id: String,
    },
    /// Handed on but its row can still move: the recurrence reopens it.
    Closed {
        id: String,
        closed_at: Option<String>,
    },
    /// Its row is terminal (sp-nmlna): the recurrence files a fresh bead citing this one as
    /// its predecessor, and this bead is left as it is.
    Terminal {
        id: String,
        closed_at: Option<String>,
    },
}

/// One pass of the scan incident-dedup-decision.py performed: `open`=true selects
/// open/in_progress candidates, `open`=false selects closed ones. `skip_ref_labeled`=true
/// is the O(N) fallback pass — it must skip any bead already carrying a `ref:` label,
/// because those were already checked on the label-keyed pass and re-matching them here
/// would let an unrelated bead's unlabeled duplicate short-circuit on the wrong row.
pub fn dedup_scan(
    rows: &[BeadRow],
    open: bool,
    skip_ref_labeled: bool,
    reference: &str,
) -> Option<DedupHit> {
    let mut terminal: Option<DedupHit> = None;
    for row in rows {
        if skip_ref_labeled && row.labels.iter().any(|l| l.starts_with("ref:")) {
            continue;
        }
        if row.external_ref.as_deref() != Some(reference) {
            continue;
        }
        if open {
            if Scope::Unfinished.holds(row.status) {
                return Some(DedupHit::Open { id: row.id.clone() });
            }
        } else if row.status == BeadStatus::Closed {
            return Some(DedupHit::Closed {
                id: row.id.clone(),
                closed_at: row.closed_at.clone(),
            });
        } else if row.status == BeadStatus::Terminal {
            // A ref can hold several terminal beads (each recurrence after a landing files a
            // fresh one): the predecessor is the most recently closed. ISO-8601 UTC strings
            // order lexically; a missing closed_at sorts first.
            let newer = match &terminal {
                Some(DedupHit::Terminal { closed_at, .. }) => row.closed_at > *closed_at,
                _ => true,
            };
            if newer {
                terminal = Some(DedupHit::Terminal {
                    id: row.id.clone(),
                    closed_at: row.closed_at.clone(),
                });
            }
        }
    }
    // A handed-on bead whose row can still move wins over any terminal one (returned above).
    terminal
}

/// Prints the first 2000 bytes of the payload when it differs from the last recorded
/// hash (or the bead was just reopened); prints nothing when unchanged — an unchanged
/// base-suite red must not grow the bead body every recurrence (sp-obwc, `_recur_note_body`).
/// Returns (note_suffix, this payload's hash label).
pub fn recur_note_body(
    prev_hash_label: Option<&str>,
    payload: &[u8],
    was_closed: bool,
) -> (Option<String>, String) {
    let digest = Sha256::digest(payload);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let cur = hex[..16].to_string();
    let prev_label = format!("payload-hash:{cur}");
    if !was_closed && prev_hash_label == Some(prev_label.as_str()) {
        (None, cur)
    } else {
        let truncated: Vec<u8> = payload.iter().take(2000).copied().collect();
        let body = String::from_utf8_lossy(&truncated).into_owned();
        (Some(format!("\n{body}")), cur)
    }
}

/// Whether a filing at recurrence count `n` crosses the Fenrir threshold and should escalate:
/// the events query succeeded (not blind), not exempt, at or past `fenrir_at`, and not
/// already labelled `fenrir`.
pub fn crosses_sin(
    n: u32,
    fenrir_at: u32,
    fenrir_exempt: bool,
    events_unknown: bool,
    already_fenrir: bool,
) -> bool {
    !events_unknown && !fenrir_exempt && n >= fenrir_at && !already_fenrir
}

/// `spira_home_repo`: `$SPIRA_HOME_REPO`, else the basename of `$SPIRA_REPO` (falling back
/// to `$SPIRA_HOME`). All three passed in explicitly rather than read from `std::env` here,
/// so the whole decision is a table-driven unit test.
pub fn home_repo(
    home_repo_env: Option<&str>,
    repo_env: Option<&str>,
    home_env: Option<&str>,
) -> String {
    if let Some(h) = home_repo_env {
        if !h.is_empty() {
            return h.to_string();
        }
    }
    let base = repo_env
        .filter(|s| !s.is_empty())
        .or(home_env)
        .unwrap_or("");
    std::path::Path::new(base)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string()
}

/// `repo_names`: every row's name column in the repository map, skipping `#`-comments and any row with
/// fewer than 2 `|`-separated fields (lib.sh's `awk ... NF > 1`).
pub fn repo_names(repo_map_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in repo_map_text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() <= 1 {
            continue;
        }
        let name = parts[0].trim();
        if !name.is_empty() {
            out.push(name.to_string());
        }
    }
    out
}

/// `_provenance`: `"<unit> on <host>: <path>"`, each part dropped when it is the `?` placeholder.
pub fn provenance(unit: &str, host: &str, path: &str) -> String {
    let who = if unit == "?" || unit.is_empty() {
        String::new()
    } else {
        format!("{unit} ")
    };
    let place = if path == "?" || path.is_empty() {
        String::new()
    } else {
        format!(": {path}")
    };
    format!("{who}on {host}{place}")
}

/// Whether a provenance from `provenance` names a unit, not just a host.
pub fn provenance_names_unit(provenance: &str) -> bool {
    !provenance.is_empty() && !provenance.starts_with("on ")
}

/// `_unit_from_cgroup`'s string half: the last path component of a cgroup line, kept only
/// when it looks like a systemd unit. `?` (never a guess) otherwise — the cgroup line
/// itself is read in `real.rs`.
pub fn unit_from_cgroup_line(line: &str) -> String {
    let last = line.rsplit('/').next().unwrap_or("");
    if last.ends_with(".service") || last.ends_with(".timer") || last.ends_with(".scope") {
        last.to_string()
    } else {
        "?".to_string()
    }
}

/// `_bdq_check_repo_label`: a `repo:<name>` in the create labels must be the home repo or
/// a name the repository map carries. Returns the invalid name to report, or None (allowed).
///
/// `_bdq_check_schema_delete`, applied here because this crate does not file through `bdq`: refused regardless of `needs-ryan` — approved three times
/// while still wrong (sp-1khst). Matching delegated to `bead::bdq::schema_delete_match`
/// (sp-pwmlj) — this one already agreed with the real fence (both tolerate arbitrary
/// whitespace between the three words), so the collapse is pure deduplication here, not a
/// bug fix.
pub fn contains_schema_delete(title: &str, description: &str) -> bool {
    bead::bdq::schema_delete_match(&format!("{title} {description}"))
}

/// The label set every incident bead is filed with: the scope label every persona predicate
/// requires is unconditional, whether the caller supplied labels or not. With no scope
/// configured the legacy `spira` label stands in.
pub fn incident_labels(
    supplied: Option<&str>,
    scope: Option<&str>,
    incident_label: &str,
) -> String {
    let scope = scope.filter(|s| !s.is_empty()).unwrap_or("spira");
    let base = supplied
        .map(str::to_string)
        .unwrap_or_else(|| incident_label.to_string());
    if base.split(',').any(|l| l == scope) {
        base
    } else {
        format!("{scope},{base}")
    }
}

/// Which lane a filing lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    Plan,
    Incident,
}

/// The repository a filing is filed against, and the lane there.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Route {
    pub repo: String,
    pub lane: Lane,
}

/// A mapped product repo's own landing-ref red, or a caller asking for the plan lane, is a
/// builder's work on that repo. Everything else is a harness fault: product repos admit no
/// incident lane, so it goes to the home repo.
pub fn route(
    reference: &str,
    labels: &str,
    repo_declared: Option<&str>,
    home_repo: &str,
    known_repos: &[String],
    plan_label: &str,
) -> Route {
    let asks_plan = !plan_label.is_empty() && labels.split(',').any(|l| l == plan_label);
    match repo_declared {
        Some(r)
            if r != home_repo
                && known_repos.iter().any(|k| k == r)
                && (asks_plan || reference.starts_with(&crate::supersede::red_ref_prefix(r))) =>
        {
            Route {
                repo: r.to_string(),
                lane: Lane::Plan,
            }
        }
        _ => Route {
            repo: home_repo.to_string(),
            lane: Lane::Incident,
        },
    }
}

/// `labels` for a filing routed to the incident lane: a plan request that did not route to a
/// product repo is replaced, since the door judges a plan label as builder work.
pub fn in_incident_lane(labels: &str, plan_label: &str) -> String {
    if plan_label.is_empty() || !labels.split(',').any(|l| l == plan_label) {
        return labels.to_string();
    }
    let incident = bead::lane_label(spira_config::Lane::Incident);
    let kept = labels
        .split(',')
        .filter(|l| *l != plan_label && *l != incident);
    kept.chain([incident.as_str()])
        .collect::<Vec<_>>()
        .join(",")
}

/// The `removed` keys a release's `config-delta.toml` lists, as `spira.<key>` paths.
pub fn delta_removed_keys(delta_text: &str) -> Vec<String> {
    let Some(start) = delta_text.find("removed") else {
        return Vec::new();
    };
    let rest = &delta_text[start..];
    let list = &rest[..rest.find(']').unwrap_or(rest.len())];
    let key = regex::Regex::new(r#""(spira\.[a-z0-9_]+)""#).expect("static pattern");
    key.captures_iter(list).map(|c| c[1].to_string()).collect()
}

/// The retired key a "`<KEY>` is not declared" failure names, when the running release's delta
/// lists it as removed: a process still on the previous release resolving a key activation
/// dropped, not a defect to build against.
pub fn activation_skew(title: &str, payload: &str, removed: &[String]) -> Option<String> {
    let name = regex::Regex::new(&format!(
        r"\b(?:SPIRA_)?([A-Z][A-Z0-9_]*) (?:is not declared|{})",
        spira_config::resolve::NOT_IN_REGISTRY
    ))
    .expect("static pattern");
    for text in [title, payload] {
        for c in name.captures_iter(text) {
            let path = format!("spira.{}", c[1].to_ascii_lowercase());
            if removed.contains(&path) {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t7vjsis)]
    #[test]
    fn bound_ref_keeps_short_keys_and_hashes_long_ones() {
        assert_eq!(bound_ref("incident:foo"), "incident:foo");
        let a = format!("basefail-local:r:s:{}", "x".repeat(900));
        let b = format!("{a}y");
        assert!(bound_ref(&a).chars().count() <= 160);
        assert_eq!(bound_ref(&a), bound_ref(&a));
        assert_ne!(bound_ref(&a), bound_ref(&b));
        assert!(bound_ref(&a).starts_with("basefail-local:r:s:"));
    }

    #[test_id(t51yuft)]
    #[test]
    fn ref_hash_is_deterministic_and_8_hex_chars() {
        let h1 = ref_hash("incident:foo");
        let h2 = ref_hash("incident:foo");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 8);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(h1, ref_hash("incident:bar"));
    }

    #[test_id(t1noi6p)]
    #[test]
    fn sanitize_cause_collapses_and_trims_and_defaults() {
        assert_eq!(sanitize_cause("suite-red"), "suite-red");
        assert_eq!(sanitize_cause("suite red!!"), "suite-red");
        assert_eq!(sanitize_cause("  --leading"), "leading");
        assert_eq!(sanitize_cause("trailing--  "), "trailing");
        assert_eq!(sanitize_cause(""), "unrecorded");
        assert_eq!(sanitize_cause("   "), "unrecorded");
        assert_eq!(sanitize_cause("---"), "unrecorded");
    }

    #[test_id(t42jfzy)]
    #[test]
    fn reopen_cause_classifies_by_interval() {
        assert_eq!(reopen_cause(1000, 1100, 1800), "closed-while-live");
        assert_eq!(reopen_cause(1000, 3000, 1800), "recurrence");
        // Exactly at the boundary is NOT still-live (bash: `-lt`, strictly less than).
        assert_eq!(reopen_cause(1000, 2800, 1800), "recurrence");
    }

    /// sp-jgjvh: an incident's open/closed is its lifecycle row's state.
    #[test_id(tu3tt9b)]
    #[test]
    fn status_reads_the_lifecycle_row() {
        use spira_store::lc_state::Row;
        let r = |st: &str| Row {
            bead_id: "a".into(),
            state: st.into(),
            ..Default::default()
        };
        assert_eq!(status_of_lc(Some(&r("READY"))), BeadStatus::Open);
        assert_eq!(status_of_lc(Some(&r("REWORK"))), BeadStatus::Open);
        assert_eq!(status_of_lc(Some(&r("WORKING"))), BeadStatus::InProgress);
        assert_eq!(status_of_lc(Some(&r("SUBMITTED"))), BeadStatus::Closed);
        assert_eq!(status_of_lc(Some(&r("LANDED"))), BeadStatus::Terminal);
        assert_eq!(status_of_lc(Some(&r("DONE"))), BeadStatus::Terminal);
        assert_eq!(status_of_lc(Some(&r("SUPERSEDED"))), BeadStatus::Terminal);
        assert_eq!(status_of_lc(Some(&r("DROPPED"))), BeadStatus::Terminal);
        assert_eq!(status_of_lc(None), BeadStatus::Other);
    }

    fn row(
        id: &str,
        status: BeadStatus,
        ext_ref: Option<&str>,
        labels: &[&str],
        closed_at: Option<&str>,
    ) -> BeadRow {
        BeadRow {
            id: id.into(),
            status,
            external_ref: ext_ref.map(str::to_string),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            closed_at: closed_at.map(str::to_string),
        }
    }

    // covers: UC-ops-detection-remediation-04
    #[test_id(tc2vuf6)]
    #[test]
    fn dedup_scan_label_keyed_pass_finds_open_bead() {
        let rows = vec![row(
            "sp-a",
            BeadStatus::Open,
            Some("incident:x"),
            &["ref:aa"],
            None,
        )];
        assert_eq!(
            dedup_scan(&rows, true, false, "incident:x"),
            Some(DedupHit::Open { id: "sp-a".into() })
        );
    }

    #[test_id(try1wg1)]
    #[test]
    fn dedup_scan_fallback_skips_ref_labeled_rows() {
        // A bead that already carries a ref: label was checked on the label-keyed pass;
        // the fallback must not re-match it even though the external_ref matches too.
        let rows = vec![row(
            "sp-a",
            BeadStatus::Open,
            Some("incident:x"),
            &["ref:aa"],
            None,
        )];
        assert_eq!(dedup_scan(&rows, true, true, "incident:x"), None);
    }

    // covers: UC-ops-detection-remediation-04
    #[test_id(tctmyss)]
    #[test]
    fn dedup_scan_fallback_finds_unlabeled_bead() {
        let rows = vec![row("sp-a", BeadStatus::Open, Some("incident:x"), &[], None)];
        assert_eq!(
            dedup_scan(&rows, true, true, "incident:x"),
            Some(DedupHit::Open { id: "sp-a".into() })
        );
    }

    #[test_id(tdvchwz)]
    #[test]
    fn dedup_scan_closed_pass_returns_closed_at() {
        let rows = vec![row(
            "sp-a",
            BeadStatus::Closed,
            Some("incident:x"),
            &[],
            Some("2026-09-01T00:00:00Z"),
        )];
        assert_eq!(
            dedup_scan(&rows, false, false, "incident:x"),
            Some(DedupHit::Closed {
                id: "sp-a".into(),
                closed_at: Some("2026-09-01T00:00:00Z".into())
            })
        );
    }

    /// sp-nmlna: a terminal row is its own hit, never `Closed` (which reopens).
    #[test_id(tj7ttvu)]
    #[test]
    fn dedup_scan_terminal_row_is_a_terminal_hit() {
        let rows = vec![row(
            "sp-a",
            BeadStatus::Terminal,
            Some("incident:x"),
            &[],
            Some("2026-09-01T00:00:00Z"),
        )];
        assert_eq!(
            dedup_scan(&rows, false, false, "incident:x"),
            Some(DedupHit::Terminal {
                id: "sp-a".into(),
                closed_at: Some("2026-09-01T00:00:00Z".into())
            })
        );
        assert_eq!(
            dedup_scan(&rows, true, false, "incident:x"),
            None,
            "never an open hit"
        );
    }

    #[test_id(tdu4fni)]
    #[test]
    fn dedup_scan_prefers_a_movable_row_then_the_latest_terminal_one() {
        let rows = vec![
            row(
                "sp-old",
                BeadStatus::Terminal,
                Some("incident:x"),
                &[],
                Some("2026-09-01T00:00:00Z"),
            ),
            row(
                "sp-new",
                BeadStatus::Terminal,
                Some("incident:x"),
                &[],
                Some("2026-09-03T00:00:00Z"),
            ),
            row(
                "sp-mid",
                BeadStatus::Terminal,
                Some("incident:x"),
                &[],
                Some("2026-09-02T00:00:00Z"),
            ),
        ];
        assert_eq!(
            dedup_scan(&rows, false, false, "incident:x"),
            Some(DedupHit::Terminal {
                id: "sp-new".into(),
                closed_at: Some("2026-09-03T00:00:00Z".into())
            })
        );
        let mut with_sub = rows.clone();
        with_sub.push(row(
            "sp-sub",
            BeadStatus::Closed,
            Some("incident:x"),
            &[],
            None,
        ));
        assert_eq!(
            dedup_scan(&with_sub, false, false, "incident:x"),
            Some(DedupHit::Closed {
                id: "sp-sub".into(),
                closed_at: None
            })
        );
    }

    #[test_id(trcp7pv)]
    #[test]
    fn dedup_scan_no_match_returns_none() {
        let rows = vec![row("sp-a", BeadStatus::Open, Some("incident:y"), &[], None)];
        assert_eq!(dedup_scan(&rows, true, false, "incident:x"), None);
    }

    #[test_id(t7g6x2z)]
    #[test]
    fn dedup_scan_wrong_status_bucket_returns_none() {
        // An in_progress bead is not found by the closed-status scan.
        let rows = vec![row(
            "sp-a",
            BeadStatus::InProgress,
            Some("incident:x"),
            &[],
            None,
        )];
        assert_eq!(dedup_scan(&rows, false, false, "incident:x"), None);
    }

    // covers: UC-ops-detection-remediation-06
    #[test_id(t7olzx8)]
    #[test]
    fn recur_note_body_empty_when_payload_unchanged_and_not_reopened() {
        let payload = b"same payload";
        let (_, hash) = recur_note_body(None, payload, false);
        let prev = format!("payload-hash:{hash}");
        let (note, hash2) = recur_note_body(Some(&prev), payload, false);
        assert_eq!(note, None);
        assert_eq!(hash, hash2);
    }

    // covers: UC-ops-detection-remediation-06
    #[test_id(tlaziya)]
    #[test]
    fn recur_note_body_present_when_payload_changed() {
        let (note, _) = recur_note_body(Some("payload-hash:deadbeef"), b"new payload", false);
        assert!(note.unwrap().contains("new payload"));
    }

    // covers: UC-ops-detection-remediation-06
    #[test_id(tmb7qib)]
    #[test]
    fn recur_note_body_present_on_reopen_even_if_unchanged() {
        let payload = b"same payload";
        let (_, hash) = recur_note_body(None, payload, false);
        let prev = format!("payload-hash:{hash}");
        let (note, _) = recur_note_body(Some(&prev), payload, true);
        assert!(
            note.is_some(),
            "a reopen must carry the note even with an unchanged payload"
        );
    }

    #[test_id(t42a4sp)]
    #[test]
    fn recur_note_body_truncates_to_2000_bytes() {
        let payload = vec![b'x'; 5000];
        let (note, _) = recur_note_body(None, &payload, false);
        // 1 leading newline + 2000 'x'.
        assert_eq!(note.unwrap().len(), 2001);
    }

    // covers: UC-ops-detection-remediation-07
    #[test_id(tgy051s)]
    #[test]
    fn fenrir_thresholds() {
        assert!(crosses_sin(5, 5, false, false, false));
        assert!(!crosses_sin(4, 5, false, false, false), "below threshold");
        assert!(!crosses_sin(5, 5, true, false, false), "exempt");
        assert!(
            !crosses_sin(5, 5, false, true, false),
            "blind on unknown count"
        );
        assert!(
            !crosses_sin(5, 5, false, false, true),
            "already labelled fenrir — no second page"
        );
    }

    #[test_id(tsa61tq)]
    #[test]
    fn home_repo_prefers_explicit_env() {
        assert_eq!(home_repo(Some("brain"), Some("whatever"), None), "brain");
    }

    #[test_id(t1uh98r)]
    #[test]
    fn home_repo_falls_back_to_repo_basename() {
        assert_eq!(home_repo(None, Some("r/spira/harness"), None), "harness");
    }

    #[test_id(tnbbd9h)]
    #[test]
    fn home_repo_falls_back_to_home_when_no_repo() {
        assert_eq!(home_repo(None, None, Some("r/spira/harness")), "harness");
    }

    #[test_id(tsd3l7f)]
    #[test]
    fn repo_names_skips_comments_and_short_rows() {
        let text =
            "# comment\nbrain | /path/to/brain | push\nlonewolf\nspira | /path/to/spira | hold\n";
        assert_eq!(
            repo_names(text),
            vec!["brain".to_string(), "spira".to_string()]
        );
    }

    #[test_id(tx0voz9)]
    #[test]
    fn provenance_format() {
        assert_eq!(
            provenance("spira-groom.service", "box1", "some/path"),
            "spira-groom.service on box1: some/path"
        );
        assert_eq!(provenance("u.service", "h", "?"), "u.service on h");
        assert_eq!(provenance("u.service", "h", ""), "u.service on h");
        assert_eq!(provenance("?", "h", "?"), "on h");
    }

    #[test_id(tnbt9v4)]
    #[test]
    fn unit_from_cgroup_line_recognises_unit_suffixes() {
        assert_eq!(
            unit_from_cgroup_line("0::/user.slice/spira-groom.service"),
            "spira-groom.service"
        );
        assert_eq!(
            unit_from_cgroup_line("0::/user.slice/spira-mimir.timer"),
            "spira-mimir.timer"
        );
        assert_eq!(
            unit_from_cgroup_line("0::/user.slice/session.scope"),
            "session.scope"
        );
        assert_eq!(unit_from_cgroup_line("0::/user.slice/something-else"), "?");
        assert_eq!(unit_from_cgroup_line(""), "?");
    }

    #[test_id(ta7gdxa)]
    #[test]
    fn incident_labels_always_carry_the_scope() {
        assert_eq!(
            incident_labels(None, Some("spira-ops"), "incident"),
            "spira-ops,incident"
        );
        assert_eq!(
            incident_labels(Some("spira,incident"), Some("spira-ops"), "incident"),
            "spira-ops,spira,incident"
        );
        assert_eq!(
            incident_labels(Some("spira-ops,incident"), Some("spira-ops"), "incident"),
            "spira-ops,incident"
        );
        assert_eq!(incident_labels(None, None, "incident"), "spira,incident");
        assert_eq!(
            incident_labels(None, Some(""), "incident"),
            "spira,incident"
        );
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(tsvql1l)]
    #[test]
    fn only_a_mapped_product_repos_red_or_plan_request_routes_to_the_plan_lane() {
        let known = vec![
            "spira".to_string(),
            "dumpstar".to_string(),
            "other".to_string(),
        ];
        let to = |reference: &str, labels: &str, repo: Option<&str>, plan: &str| {
            route(reference, labels, repo, "spira", &known, plan)
        };
        let planned = Route {
            repo: "dumpstar".into(),
            lane: Lane::Plan,
        };
        let home = Route {
            repo: "spira".into(),
            lane: Lane::Incident,
        };
        assert_eq!(
            to(
                "basefail-local:dumpstar:t:FAIL:1",
                "spira,incident",
                Some("dumpstar"),
                "plan"
            ),
            planned
        );
        assert_eq!(
            to(
                "incident:base-red:main",
                "spira,plan",
                Some("dumpstar"),
                "plan"
            ),
            planned
        );
        for (reference, labels, repo, plan) in [
            (
                "basefail-local:dumpstar:t:FAIL:1",
                "spira,incident",
                None,
                "plan",
            ),
            (
                "basefail-local:nope:t:FAIL:1",
                "spira,plan",
                Some("nope"),
                "plan",
            ),
            (
                "basefail-local:spira:t:FAIL:1",
                "spira,plan",
                Some("spira"),
                "plan",
            ),
            (
                "basefail-local:other:t:FAIL:1",
                "spira,incident",
                Some("dumpstar"),
                "plan",
            ),
            (
                "test-flip:dumpstar:t",
                "spira,incident,planning",
                Some("dumpstar"),
                "plan",
            ),
            (
                "test-flip:dumpstar:t",
                "spira,,incident",
                Some("dumpstar"),
                "",
            ),
            (
                "test-base-red:dumpstar:t",
                "spira,incident,planning",
                Some("dumpstar"),
                "plan",
            ),
        ] {
            assert_eq!(
                to(reference, labels, repo, plan),
                home,
                "{reference} {labels} {repo:?}"
            );
        }
    }

    #[test_id(t2zt071)]
    #[test]
    fn schema_delete_is_detected_regardless_of_case_or_spacing() {
        assert!(contains_schema_delete(
            "DELETE   FROM schema_migrations",
            ""
        ));
        assert!(contains_schema_delete(
            "",
            "please delete from schema_migrations now"
        ));
        assert!(!contains_schema_delete("delete from somewhere_else", ""));
    }

    #[test_id(t0yi21x)]
    #[test]
    fn a_not_declared_failure_for_a_removed_key_is_skew_and_any_other_is_not() {
        let removed = delta_removed_keys(
            "removed = [\"spira.cert_prices\",\n \"spira.mirror\"]\n[added]\n\"spira.other\" = 1\n",
        );
        assert_eq!(
            removed,
            vec!["spira.cert_prices".to_string(), "spira.mirror".to_string()]
        );
        let msg = "SPIRA_CERT_PRICES is not declared: no spira.cert_prices declared — every key is required; refusing";
        assert_eq!(
            activation_skew("gate red", msg, &removed).as_deref(),
            Some("spira.cert_prices")
        );
        assert!(activation_skew(
            "gate red",
            "SPIRA_OTHER is not declared: no spira.other declared",
            &removed
        )
        .is_none());
        assert!(activation_skew("gate red", msg, &[]).is_none());
    }

    #[test_id(tvbov84)]
    #[test]
    fn a_removed_key_a_hand_written_resolve_step_still_asks_for_is_skew() {
        let removed = vec!["spira.home_repo".to_string()];
        assert_eq!(
            activation_skew("gate red", &hand_step_refusal(), &removed).as_deref(),
            Some("spira.home_repo")
        );
    }

    fn hand_step_refusal() -> String {
        let none = testkit::TempDir::new("incident-hand-step");
        let env = Default::default();
        let input = spira_config::resolve::ResolveInput {
            env: &env,
            home: none.path(),
            repo: none.path(),
            toml: None,
            conf_d: none.path(),
        };
        spira_config::resolve::resolve(input)
            .unwrap_err()
            .to_string()
    }
}

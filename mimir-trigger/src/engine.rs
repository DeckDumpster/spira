//! Pure decision logic for the Mimir trigger (DESIGN.md "Contract"). Nothing here touches
//! a filesystem, a clock or a subprocess — every function is a total function of its
//! arguments, which is what makes it unit-testable without a database or a git checkout.

use std::collections::HashSet;

fn is_id_char(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// Leftmost match of `[a-z0-9]+-[a-z0-9]+` anywhere in `s` (bash's `awk match()` semantics
/// for the "spira: land " and "spira/" commit forms), or `None`.
fn first_bead_id(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if is_id_char(b[i]) {
            let start = i;
            let mut j = i;
            while j < n && is_id_char(b[j]) {
                j += 1;
            }
            if j < n && b[j] == b'-' {
                let id_start2 = j + 1;
                let mut k = id_start2;
                while k < n && is_id_char(b[k]) {
                    k += 1;
                }
                if k > id_start2 {
                    return Some(s[start..k].to_string());
                }
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    None
}

/// `[a-z0-9]+-[a-z0-9]+` matched from position 0 of `line`, immediately followed by `:`
/// (the dwarf commit-prefix form `<id>: ...`), or `None`.
fn id_prefix_colon(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let n = b.len();
    let mut j = 0;
    while j < n && is_id_char(b[j]) {
        j += 1;
    }
    if j == 0 || j >= n || b[j] != b'-' {
        return None;
    }
    let id_start2 = j + 1;
    let mut k = id_start2;
    while k < n && is_id_char(b[k]) {
        k += 1;
    }
    if k == id_start2 {
        return None;
    }
    if k < n && b[k] == b':' {
        Some(line[0..k].to_string())
    } else {
        None
    }
}

/// The bead id a single commit subject names as landed, by the three forms the harness
/// writes plus the dwarf prefix form.
/// Dispatch is mutually exclusive and ordered:
/// `spira: land ` first, then any `spira/`, then the bare prefix form.
pub fn landing_id(line: &str) -> Option<String> {
    if let Some(rest) = line.strip_prefix("spira: land ") {
        return first_bead_id(rest);
    }
    if let Some(pos) = line.find("spira/") {
        return first_bead_id(&line[pos + "spira/".len()..]);
    }
    id_prefix_colon(line)
}

/// Distinct bead ids landed in a `git log --format=%s` subject list, in first-seen order
/// (a merge and its landing commit for the same bead count once).
pub fn parse_landing_ids(subjects: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for line in subjects.lines() {
        if let Some(id) = landing_id(line) {
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
    }
    ids
}

/// One line of `$SPIRA_REPO_MAP`'s file: `name | path | ...`. Comment (`#`) and blank names are
/// skipped, as the bash `while IFS='|' read` loop does; leading/trailing whitespace on name
/// and path is trimmed.
pub fn parse_repo_map(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '|');
        let name = parts.next().unwrap_or("").trim();
        let path = parts.next().unwrap_or("").trim();
        if name.is_empty() || name.starts_with('#') {
            continue;
        }
        if path.is_empty() {
            continue;
        }
        out.push((name.to_string(), path.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tci1nj8)]
    #[test]
    fn landing_id_spira_land_form() {
        assert_eq!(
            landing_id("spira: land sp-herv0"),
            Some("sp-herv0".to_string())
        );
    }

    #[test_id(tsssu7d)]
    #[test]
    fn landing_id_merge_branch_form() {
        assert_eq!(
            landing_id("Merge branch 'spira/sp-z61hj' into local/main"),
            Some("sp-z61hj".to_string())
        );
    }

    #[test_id(tl68w69)]
    #[test]
    fn landing_id_merge_pr_form() {
        assert_eq!(
            landing_id("Merge pull request #42 from rgantt/spira/sp-ak7qm"),
            Some("sp-ak7qm".to_string())
        );
    }

    #[test_id(th60z8y)]
    #[test]
    fn landing_id_dwarf_prefix_form() {
        assert_eq!(
            landing_id("sp-htrqk: retire test-batch-red-main.sh — subject covered by queue crate unit tests"),
            Some("sp-htrqk".to_string())
        );
    }

    #[test_id(tex9o5k)]
    #[test]
    fn landing_id_prefix_form_requires_leading_position() {
        // A commit whose subject does not start with an id: no match, even though the
        // subject contains something id-shaped later.
        assert_eq!(landing_id("merge local/main (sp-htrqk)"), None);
    }

    #[test_id(t9idkeq)]
    #[test]
    fn landing_id_non_landing_commit_is_none() {
        assert_eq!(landing_id("update README"), None);
    }

    #[test_id(t8umeo1)]
    #[test]
    fn landing_id_spira_land_precedence_over_prefix() {
        // A subject matching both the "spira: land " prefix and looking prefix-colon-shaped
        // must take the land-form branch (awk's `next` after the first match).
        assert_eq!(
            landing_id("spira: land sp-abcde"),
            Some("sp-abcde".to_string())
        );
    }

    #[test_id(trryynt)]
    #[test]
    fn parse_landing_ids_dedupes_merge_and_landing_commit() {
        let subjects = "spira: land sp-herv0\nsp-herv0: mark the four use cases it uncovers\nspira: land sp-k6m1m\n";
        assert_eq!(parse_landing_ids(subjects), vec!["sp-herv0", "sp-k6m1m"]);
    }

    #[test_id(trcf75k)]
    #[test]
    fn parse_landing_ids_real_fixture_window() {
        // Captured verbatim from `git log --format=%s` on this repository's own history.
        let subjects = "\
spira: land sp-herv0
sp-herv0: mark the four use cases it uncovers
sp-herv0: delete flipping suite test-watch-notify.sh
spira: land sp-k6m1m
sp-k6m1m: merge local/main
sp-k6m1m: merge local/main
sp-k6m1m: test-hel's stub store answers the list positive control
spira: land sp-z61hj
sp-k6m1m: stub stores answer the list positive control; boundary README regenerated
sp-z61hj: merge local/main (sp-htrqk)
spira: land sp-htrqk
sp-htrqk: retire test-batch-red-main.sh — subject covered by queue crate unit tests
spira: land sp-ak7qm
sp-ak7qm: merge local/main
spira: land sp-uy2gd
sp-uy2gd: delete flipping install suite
spira: land sp-s0e1k
";
        assert_eq!(
            parse_landing_ids(subjects),
            vec![
                "sp-herv0", "sp-k6m1m", "sp-z61hj", "sp-htrqk", "sp-ak7qm", "sp-uy2gd", "sp-s0e1k"
            ]
        );
    }

    #[test_id(ta9suci)]
    #[test]
    fn parse_repo_map_skips_comments_and_blanks() {
        let text = "# comment\n\nbrain | r/spira/brain | push\nspira | r/spira/harness | hold\n";
        assert_eq!(
            parse_repo_map(text),
            vec![
                ("brain".to_string(), "r/spira/brain".to_string()),
                ("spira".to_string(), "r/spira/harness".to_string()),
            ]
        );
    }

    #[test_id(tqxdx35)]
    #[test]
    fn parse_repo_map_trims_whitespace() {
        let text = "  brain   |   path/to/brain   | push\n";
        assert_eq!(
            parse_repo_map(text),
            vec![("brain".to_string(), "path/to/brain".to_string())]
        );
    }
}

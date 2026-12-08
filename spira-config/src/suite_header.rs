//! The header parser for `# covers:` and `# tier:`.
//!
//! THE RULE `covers_of` ENCODES. A suite with no `# covers:` line — or one that is empty after
//! the prefix — covers everything and must never be skipped for want of a declaration: the
//! caller sees `None` and runs it always.

/// The first `# covers:` line's globs, folded with its continuation lines —
/// a comment line indented by two or more blanks that is not itself a `# word:` directive.
/// `None` when the suite declares nothing. (Like the bash, this reads the first `# covers:`
/// anywhere in the file.)
pub fn covers_of(text: &str) -> Option<Vec<String>> {
    let mut it = text.lines();
    let first = it.by_ref().find_map(|l| {
        let rest = l.strip_prefix('#')?.trim_start_matches(' ');
        rest.strip_prefix("covers:")
            .map(|r| r.trim_start_matches(' ').to_string())
    })?;
    let mut out = first;
    for l in it {
        let Some(body) = l.strip_prefix('#') else {
            break;
        };
        let blanks = body.len() - body.trim_start_matches([' ', '\t']).len();
        let rest = &body[blanks..];
        let is_directive = body.starts_with(' ')
            && body[1..].split_once(':').is_some_and(|(w, _)| {
                !w.is_empty()
                    && w.as_bytes()[0].is_ascii_alphabetic()
                    && w.bytes()
                        .all(|b| b.is_ascii_alphabetic() || b == b'_' || b == b'-')
            });
        if blanks >= 2 && !rest.is_empty() && !rest.starts_with('#') && !is_directive {
            out.push(' ');
            out.push_str(rest);
        } else {
            break;
        }
    }
    Some(out.split_whitespace().map(str::to_string).collect())
}

/// The value of the first `# <key>:` line before the first `set -` line, as the bash's
/// `sed -n '/^set -/q;s/^# *<key>: *//p' | head -1` (the `set -` stop keeps a heredoc in the
/// suite body from spoofing a declaration).
fn directive(text: &str, key: &str) -> Option<String> {
    for l in text.lines() {
        if l.starts_with("set -") {
            return None;
        }
        if let Some(rest) = l.strip_prefix('#') {
            if let Some(v) = rest.trim_start_matches(' ').strip_prefix(key) {
                if let Some(v) = v.strip_prefix(':') {
                    return Some(v.trim_start_matches(' ').to_string());
                }
            }
        }
    }
    None
}

/// The raw `# tier:` value, or `None` when undeclared.
pub fn tier_of(text: &str) -> Option<String> {
    directive(text, "tier")
}

/// The `UC-<area>-NN` tokens on the `# covers:` line — path globs never take
/// this shape, so filtering `covers_of` picks out exactly the use-case ids.
pub fn uc_of(text: &str) -> Vec<String> {
    covers_of(text)
        .into_iter()
        .flatten()
        .filter(|t| is_uc_token(t))
        .collect()
}

/// `case "$_tok" in UC-*-[0-9][0-9]) ;; esac`: starts with `UC-`, ends with two digits
/// preceded by a `-` that is NOT the same character as the prefix's own `-` (so the
/// minimum match is 6 bytes, e.g. `UC--00`; `UC-01` at 5 bytes does not match).
fn is_uc_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    b.len() >= 6
        && tok.starts_with("UC-")
        && b[b.len() - 3] == b'-'
        && b[b.len() - 2].is_ascii_digit()
        && b[b.len() - 1].is_ascii_digit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(trqhhqo)]
    #[test]
    fn covers_folds_continuations_and_stops_at_a_directive() {
        let t = "#!/bin/bash\n# covers: a.sh b.sh\n#   c/* UC-x-01\n# tier: T1\n#   d.sh\nset -u\n";
        assert_eq!(covers_of(t).unwrap(), ["a.sh", "b.sh", "c/*", "UC-x-01"]);
        assert_eq!(covers_of("# covers:\n").unwrap(), Vec::<String>::new());
        assert_eq!(covers_of("#!/bin/bash\nset -u\n"), None);
        // A lone `#` ends the block; one blank of indent is not a continuation.
        assert_eq!(covers_of("# covers: a\n#\n#   b\n").unwrap(), ["a"]);
        assert_eq!(covers_of("# covers: a\n# b\n").unwrap(), ["a"]);
        // `#covers:` with no blank is still the declaration (`^# *covers:`).
        assert_eq!(covers_of("#covers: x\n").unwrap(), ["x"]);
    }

    #[test_id(tckx9h5)]
    #[test]
    fn tier_stops_at_set_dash() {
        assert_eq!(
            tier_of("# tier: T2\nset -uo pipefail\n# tier: T0\n").as_deref(),
            Some("T2")
        );
        assert_eq!(tier_of("set -u\ncat <<X\n# tier: T3\nX\n"), None);
        assert_eq!(tier_of("# tier:\n").as_deref(), Some(""));
    }

    // UC ids on # covers:, path globs never match.
    #[test_id(ty8yg8n)]
    #[test]
    fn uc_of_picks_only_uc_shaped_tokens_off_covers() {
        let t = "# covers: a.sh b/*.sh UC-covers-01 UC-plan-02\n";
        assert_eq!(uc_of(t), ["UC-covers-01", "UC-plan-02"]);
        assert!(uc_of("# covers: a.sh *.sh\n").is_empty());
        assert!(uc_of("# tier: T1\n").is_empty());
        // UC-01 is 5 bytes: "UC-" + "*" + "-DD" needs >= 6, so this does NOT match, exactly
        // as the bash glob `UC-*-[0-9][0-9]` would not match it either.
        assert!(!is_uc_token("UC-01"));
        assert!(is_uc_token("UC--00"));
        assert!(is_uc_token("UC-covers-01"));
        assert!(!is_uc_token("UCX-01-02"));
    }
}

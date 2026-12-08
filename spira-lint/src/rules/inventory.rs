//! `inventory` — refuse to ship one operator's infrastructure. Contract: DESIGN.md.
//! Ported from `spira/inventory.sh` (deleted).

use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct Inventory;

const NAME: &str = "inventory";
const DENY_FILE: &str = "spira/inventory-deny";
/// This rule's own source spells out every pattern it hunts; it and the deny file it reads
/// (whose content IS the deny list) must never flag themselves.
const OWN_SOURCE: &str = "spira-lint/src/rules/inventory.rs";

/// The structural patterns, before the operator's own `inventory-deny` additions.
pub const PATTERNS: &[&str] = &[
    r"[/]home/[a-z][a-z0-9_.-]*/",
    r"[/]Users/[A-Za-z][A-Za-z0-9_.-]*/",
    r"[/]workspaces/",
    r"\(per [A-Z][a-z]+, [0-9]{4}-[0-9]{2}-[0-9]{2}",
];

const EMAIL_PATTERN: &str = r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}";

/// Reserved for documentation (RFC 2606 / RFC 6761), the `git@host` SSH remote form, a
/// systemd template instance (`unit@instance.service`, which has the shape of an address but
/// no mail domain ends this way), this harness's own synthetic author, and a diff's added or
/// removed marker before a decorator (`+@pytest.fixture`), which is not an address.
const EMAIL_EXEMPT: &str = concat!(
    r"^git@|@example\.(com|net|org|invalid)|@[A-Za-z0-9_.-]+\.invalid$|",
    r"@(example|test|invalid|localhost)$|@spira\.local|",
    r"^[-+]@|@[A-Za-z0-9_.-]*\.(service|timer|socket|target|path|mount|slice|scope|swap|device)$"
);

fn is_own(path: &str) -> bool {
    path == OWN_SOURCE || path == DENY_FILE
}

/// The release's vendored third-party binaries (`vendor/bin/**`, never tracked in git). Their bytes are someone else's — an
/// upstream's test addresses and maintainers' mail — not this harness's history, and no
/// edit here could change them; the fast tier scans a release tree, where they sit.
const VENDORED: &str = "vendor/bin/";

fn is_vendored(path: &str) -> bool {
    path.starts_with(VENDORED)
}

/// The deny file's lines, `#`-comment stripped, blank lines dropped — extra ERE fragments
/// the operator adds to the structural patterns.
pub fn deny_fragments(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn pattern_re(deny: &[String]) -> Result<Regex, String> {
    let mut alts: Vec<String> = PATTERNS.iter().map(|s| s.to_string()).collect();
    alts.extend(deny.iter().cloned());
    Regex::new(&alts.join("|")).map_err(|e| e.to_string())
}

fn email_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(EMAIL_PATTERN).expect("static regex"))
}

fn email_exempt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(EMAIL_EXEMPT).expect("static regex"))
}

fn hex_value(b: &[u8]) -> Option<u32> {
    if b.is_empty() || !b.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u32::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok()
}

/// One escape at `c[i]` (a backslash): the decoded char and the escape's length in bytes.
fn decode_one(c: &[u8], i: usize) -> Option<(char, usize)> {
    let simple = |ch| Some((ch, 2));
    match *c.get(i + 1)? {
        b'/' => simple('/'),
        b'"' => simple('"'),
        b'\'' => simple('\''),
        b'\\' => simple('\\'),
        b'n' => simple('\n'),
        b'r' => simple('\r'),
        b't' => simple('\t'),
        b'0' => simple('\0'),
        b'b' => simple('\u{8}'),
        b'f' => simple('\u{c}'),
        b'x' => {
            let v = hex_value(c.get(i + 2..i + 4)?)?;
            (v <= 0x7f).then_some((v as u8 as char, 4))
        }
        b'u' if c.get(i + 2) == Some(&b'{') => {
            let close = c[i + 3..].iter().take(7).position(|&b| b == b'}')?;
            let v = hex_value(&c[i + 3..i + 3 + close])?;
            (close <= 6)
                .then(|| char::from_u32(v).map(|ch| (ch, close + 4)))
                .flatten()
        }
        b'u' => char::from_u32(hex_value(c.get(i + 2..i + 6)?)?).map(|ch| (ch, 6)),
        b'U' => char::from_u32(hex_value(c.get(i + 2..i + 10)?)?).map(|ch| (ch, 10)),
        _ => None,
    }
}

/// `content` with its string escapes decoded, and for each decoded byte the offset in
/// `content` where its source starts; `None` when no escape decodes.
fn decode_escapes(content: &[u8]) -> Option<(Vec<u8>, Vec<usize>)> {
    if !content.contains(&b'\\') {
        return None;
    }
    let (mut out, mut offs, mut any) = (
        Vec::with_capacity(content.len()),
        Vec::with_capacity(content.len()),
        false,
    );
    let mut i = 0;
    while i < content.len() {
        if content[i] == b'\\' {
            if let Some((ch, len)) = decode_one(content, i) {
                let mut buf = [0u8; 4];
                for &b in ch.encode_utf8(&mut buf).as_bytes() {
                    out.push(b);
                    offs.push(i);
                }
                i += len;
                any = true;
                continue;
            }
        }
        out.push(content[i]);
        offs.push(i);
        i += 1;
    }
    any.then_some((out, offs))
}

/// Every offending token in `content`, sorted and deduplicated — `inventory.sh`'s `scan()`.
/// A token written with string escapes is reported as `<decoded> (written <raw>)`.
pub fn scan(content: &[u8], pat: &Regex) -> Vec<String> {
    let mut hits: std::collections::BTreeSet<Vec<u8>> = std::collections::BTreeSet::new();
    let spans = |text: &[u8]| -> Vec<(usize, usize)> {
        let mut v: Vec<(usize, usize)> =
            pat.find_iter(text).map(|m| (m.start(), m.end())).collect();
        for m in email_re().find_iter(text) {
            if !email_exempt_re().is_match(m.as_bytes()) {
                v.push((m.start(), m.end()));
            }
        }
        v
    };
    for (s, e) in spans(content) {
        hits.insert(content[s..e].to_vec());
    }
    if let Some((decoded, offs)) = decode_escapes(content) {
        for (s, e) in spans(&decoded) {
            let end = offs.get(e).copied().unwrap_or(content.len());
            let raw = &content[offs[s]..end];
            if raw != &decoded[s..e] {
                let mut hit = decoded[s..e].to_vec();
                hit.extend_from_slice(b" (written ");
                hit.extend_from_slice(raw);
                hit.push(b')');
                hits.insert(hit);
            }
        }
    }
    hits.into_iter()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect()
}

impl Rule for Inventory {
    fn name(&self) -> &'static str {
        NAME
    }

    /// Every tracked-or-untracked-not-ignored file (the whole walk) except its own pattern
    /// files — the exemption is applied here rather than narrowing the scope, so an empty
    /// repository (not merely an all-exempt one) is what refuses.
    fn applies_to(&self, _e: &Entry) -> bool {
        true
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let files = crate::scope(tree, self)?;
        let deny = deny_fragments(&tree.read_text(DENY_FILE));
        // A malformed deny-list entry must refuse, not silently disable every pattern check:
        // the bash fence's `grep -E` on a bad regex errored to stderr but the pipeline still
        // read as "no hits", an undetected false-negative wide open.
        let pat = pattern_re(&deny).map_err(|reason| LintError::BadAllow {
            file: DENY_FILE.to_string(),
            line: 0,
            reason,
        })?;
        let mut out = Vec::new();
        for e in files {
            if is_own(&e.path) || is_vendored(&e.path) {
                continue;
            }
            let Some(content) = tree.content(e) else {
                continue;
            };
            let hits = scan(content, &pat);
            if hits.is_empty() {
                continue;
            }
            out.push(Finding {
                rule: NAME,
                path: e.path.clone(),
                line: None,
                message: hits.join(", "),
            });
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "The files above name one operator's infrastructure. This repository is meant to be \
cloned: move the case history — the path, the host, the person and the date — to wherever \
your own notes live, and cite it from there. A genuinely generic token can be added to \
spira/inventory-deny as an extended regex, or exempted structurally if the pattern itself is wrong. \
Writing a token with a string escape (`\\u002f`, `\\x2f`, `\\/`) does not pass the fence."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(Inventory)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tjq06g7)]
    #[test]
    fn scan_is_sorted_and_deduplicated() {
        let pat = pattern_re(&[]).unwrap();
        let home = system_paths::HOME;
        let ws = format!("{}s/", system_paths::guest::WORKSPACE);
        let text = format!("{home}/a/x and {home}/a/x again, plus {ws}\n");
        let hits = scan(text.as_bytes(), &pat);
        assert_eq!(hits, vec![format!("{home}/a/"), ws]);
    }

    fn re() -> Regex {
        pattern_re(&[]).unwrap()
    }

    #[test_id(tck88qg)]
    #[test]
    fn an_escaped_home_path_in_a_toml_line_is_refused_and_names_the_escape() {
        let hits = scan(
            br#"metrics_podman_root = "\u002fhome/alice/spira/x""#,
            &re(),
        );
        assert_eq!(
            hits,
            vec![format!("{}home/alice/ (written \\u002fhome/alice/)", "/")]
        );
    }

    #[test_id(tm7388s)]
    #[test]
    fn each_escape_form_is_refused_like_the_plain_token() {
        let deny = pattern_re(&["secrethost".into()]).unwrap();
        let rows: [(&[u8], &Regex, &str); 6] = [
            (br#"p = "\/home\/alice\/x""#, &re(), "home/alice/"),
            (br#"p = "\U0000002fhome/alice/x""#, &re(), "home/alice/"),
            (br#"p = "\u{2f}home/alice/x""#, &re(), "home/alice/"),
            (br#"p = "\x2fhome/alice/x""#, &re(), "home/alice/"),
            (br#"m = "bob\u0040corp.io""#, &re(), "bob@corp.io"),
            (br#"h = "secr\u0065thost""#, &deny, "secrethost"),
        ];
        for (line, pat, decoded) in rows {
            let hits = scan(line, pat);
            assert!(
                hits.len() == 1
                    && hits[0].starts_with(&format!(
                        "{}{decoded} (written ",
                        if decoded.starts_with("home") { "/" } else { "" }
                    )),
                "{}: {hits:?}",
                String::from_utf8_lossy(line)
            );
        }
    }

    #[test_id(tv71twh)]
    #[test]
    fn an_escaped_backslash_is_not_an_escape() {
        assert!(scan(br#"x = "\\u002fhome/alice/""#, &re()).is_empty());
        let plain = scan(br#"a = "\\n" /home/bob/x"#, &re());
        assert_eq!(plain, vec![format!("{}home/bob/", "/")]);
    }

    #[test_id(ti3yux3)]
    #[test]
    fn a_diff_marker_before_a_decorator_is_not_an_address() {
        assert!(scan(br#"{"d":"\n+\u0040pytest.fixture"}"#, &re()).is_empty());
    }

    #[test_id(t3yy2z9)]
    #[test]
    fn the_gate_fence_refuses_an_escaped_path_in_a_config_delta() {
        let t = crate::testutil::TempDir::new("inv-esc");
        t.write(
            "spira/config-delta.d/x.toml",
            "metrics_podman_root = \"\\u002fhome/alice/spira/x\"\n",
        );
        let tree = Tree::from_paths(
            t.path(),
            ["spira/config-delta.d/x.toml"],
            std::iter::empty::<&str>(),
        );
        let found = Inventory.check(&tree).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "spira/config-delta.d/x.toml");
        assert!(
            found[0].message.contains("\\u002fhome/alice/"),
            "{}",
            found[0].message
        );
    }

    #[test_id(texe1ne)]
    #[test]
    fn the_hint_says_a_string_escape_does_not_pass() {
        assert!(Inventory.hint().contains("string escape"));
    }
}

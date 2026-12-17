//! The one recognition of a credential in printed text.

const SECRET_PREFIXES: [&str; 11] = [
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "ghr_",
    "github_pat_",
    "AKIA",
    "ASIA",
    "xoxb-",
    "xoxp-",
    "sk-",
];
const SECRET_KEYS: [&str; 9] = [
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "_key",
    "credential",
    "credentials",
];

/// A URL with its `user:password@` blanked, when it carries one.
fn without_userinfo(tok: &str) -> Option<String> {
    let (scheme, after) = tok.split_once("://")?;
    let host_end = after.find('/').unwrap_or(after.len());
    let at = after[..host_end].rfind('@')?;
    Some(format!("{scheme}://***{}", &after[at..]))
}

/// Blank what looks like a credential. GitHub masks its own secrets in a log; this is for the
/// ones a suite echoes that GitHub never registered.
pub fn redact_line(l: &str) -> String {
    let mut out = String::with_capacity(l.len());
    let mut prev_bearer = false;
    let mut rest = l;
    while !rest.is_empty() {
        let ws = rest.len() - rest.trim_start().len();
        out.push_str(&rest[..ws]);
        rest = &rest[ws..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let tok = &rest[..end];
        rest = &rest[end..];
        let mut bad = prev_bearer && !tok.is_empty();
        prev_bearer = tok.eq_ignore_ascii_case("bearer");
        let body = tok.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        bad |= tok.len() >= 12
            && (SECRET_PREFIXES.iter().any(|p| body.starts_with(p)) || body.starts_with("eyJ"));
        if !bad {
            if let Some(url) = without_userinfo(tok) {
                out.push_str(&url);
                continue;
            }
            if let Some(i) = tok.find(['=', ':']) {
                let (k, v) = (tok[..i].to_ascii_lowercase(), &tok[i + 1..]);
                let numeric = v.chars().all(|c| c.is_ascii_digit());
                if !v.is_empty() && !numeric && SECRET_KEYS.iter().any(|s| k.ends_with(s)) {
                    out.push_str(&tok[..=i]);
                    out.push_str("***");
                    continue;
                }
            }
        }
        out.push_str(if bad { "***" } else { tok });
    }
    out
}

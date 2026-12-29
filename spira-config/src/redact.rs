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

/// Whether a setting's value is itself a credential. A path names the file that holds one and is
/// no secret.
pub fn holds_secret(key: &str, value: &str) -> bool {
    if value.is_empty() || value.starts_with(['/', '~', '$']) {
        return false;
    }
    let key = key.to_ascii_lowercase();
    crate::is_secret_shaped(&key)
        || key.ends_with("_key")
        || key.ends_with("_secret")
        || redact_line(value) != value
}

/// Whether a file's bytes carry a key or a token.
pub fn file_holds_secret(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.contains("PRIVATE KEY-----")
        || text
            .split(|c: char| !(c.is_ascii_alphanumeric() || "_-".contains(c)))
            .any(|w| w.len() >= 20 && SECRET_PREFIXES.iter().any(|p| w.starts_with(p)))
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

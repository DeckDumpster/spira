//! What the intake trusts of a GitHub issue.

pub mod epic;

/// Where an issue is read on the web.
pub fn web_address(ext_ref: &str) -> String {
    let at = ext_ref.strip_prefix("github:").unwrap_or(ext_ref);
    let (repo, number) = at.split_once('#').unwrap_or((at, ""));
    format!("https://github.com/{repo}/issues/{number}")
}

/// The issue as its author wrote it, under where it came from.
pub fn as_written(reference: &str, login: &str, body: &str) -> String {
    format!("{} by {login}\n\n{body}\n", web_address(reference))
}

//! The one boundary: launching `${SPIRA_GH:-gh}`. Production is [`crate::real::RealGh`];
//! unit tests use a fake that records calls and answers canned JSON.

use std::path::Path;

/// What one `gh` invocation returned.
#[derive(Debug, Clone, Default)]
pub struct GhOut {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl GhOut {
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }
    /// gh's own first non-empty stderr line, when it said one.
    pub fn err_line(&self) -> Option<String> {
        String::from_utf8_lossy(&self.stderr)
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
    }
    pub fn ok(&self) -> bool {
        self.code == 0
    }
}

pub trait Gh {
    /// `cd repo && timeout $GH_TIMEOUT $SPIRA_GH <args...>` (stderr captured in `GhOut.stderr`), or without a
    /// cwd when `repo` is `None`. Mirrors bash `ghq()` called under `2>/dev/null`.
    fn call(&self, repo: Option<&Path>, args: &[&str]) -> GhOut;

    /// Same, but stdin is `input` (when given) and stdout+stderr are merged — bash's
    /// `branch-protect` (`2>&1`) and `pr-create` (body on stdin) shape.
    fn call_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut;

    /// [`Gh::call`] for a write: production sends it through the door (`spira_config::outside`).
    fn change(&self, repo: Option<&Path>, args: &[&str]) -> GhOut;

    /// [`Gh::call_merged`] for a write.
    fn change_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut;
}

/// A program run as a plain subprocess (the artifact-zip Python reader, `gh api` for a
/// binary zip download). Kept separate from [`Gh`] because it is not always `gh` itself.
pub trait Proc {
    /// Run `program` with `args`; stdin is `input` when given. Returns (rc, stdout bytes).
    fn run(&self, program: &str, args: &[&str], input: Option<&[u8]>) -> (i32, Vec<u8>);
}

const ESCAPE_REFUSAL: &str = "terminal escape sequences";

pub fn is_escape_refusal(stderr: &str) -> bool {
    stderr.contains(ESCAPE_REFUSAL)
}

/// `text` without ANSI/OSC escape sequences (and any stray ESC).
pub fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match it.peek().copied() {
            Some('[') => {
                it.next();
                for n in it.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&n) {
                        break;
                    }
                }
            }
            Some(']') => {
                it.next();
                while let Some(n) = it.next() {
                    if n == '\u{7}' {
                        break;
                    }
                    if n == '\x1b' {
                        if it.peek() == Some(&'\\') {
                            it.next();
                        }
                        break;
                    }
                }
            }
            Some(n) if n != '\x1b' => {
                it.next();
            }
            _ => {}
        }
    }
    out
}

/// One job's log through `call`, which runs gh with the given args. A body gh refuses for its
/// escape sequences is read again with them allowed; any text returned has them stripped. Every
/// other failure is returned as gh gave it.
pub fn job_log_via(call: &dyn Fn(&[&str]) -> GhOut, job_id: impl std::fmt::Display) -> GhOut {
    let endpoint = format!("repos/{{owner}}/{{repo}}/actions/jobs/{job_id}/logs");
    let mut out = call(&["api", &endpoint]);
    if !out.ok() && is_escape_refusal(&String::from_utf8_lossy(&out.stderr)) {
        out = call(&["api", &endpoint, "--allow-escape-sequences"]);
    }
    if out.ok() {
        out.stdout = strip_escapes(&out.text()).into_bytes();
    }
    out
}

pub fn job_log(gh: &dyn Gh, repo: &Path, job_id: impl std::fmt::Display) -> GhOut {
    job_log_via(&|args| gh.call(Some(repo), args), job_id)
}

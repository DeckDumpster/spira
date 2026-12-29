//! `gate test-review <item>...`: the test code reviewer's pack for each named item of the
//! repository, one review session over it, and the verdict printed. It changes nothing but the
//! pack it writes under the run directory.

pub mod admit;
pub mod git;
pub mod knob;
pub mod marker;
pub mod pack;
pub mod record;
pub mod rust_src;
pub mod session;
pub mod silent;
pub mod submit;
pub mod tools;
pub mod verdict;

use git::Git;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use verdict::Verdict;

pub const PROMPT: &str = include_str!("../../../spira/runes/test-code-reviewer.md");
pub const MODEL_KEY: &str = "SPIRA_TEST_REVIEW_MODEL";
pub const ARMED_KEY: &str = "SPIRA_TEST_REVIEW_ARMED";
pub const CUTOFF_KEY: &str = "SPIRA_TEST_REVIEW_CUTOFF_SECS";

pub struct ItemInfo {
    pub state: String,
    pub description: String,
}

/// What the command reads or runs outside the repository.
pub trait Deps {
    fn cfg(&self, key: &str) -> Result<String, String>;
    fn item(&self, id: &str) -> Result<ItemInfo, String>;
    fn landing_times(&self) -> Result<BTreeMap<String, u64>, String>;
    fn run_dir(&self) -> Result<PathBuf, String>;
    /// One session under `prompt` with `input` on stdin: its answer text, or why it gave none.
    fn session(
        &self,
        model: &str,
        prompt: &str,
        input: &str,
        cutoff: Duration,
        tree: &Tree,
    ) -> Result<String, String>;
}

/// The commit of a repository the session's tools read.
pub struct Tree<'a> {
    pub root: &'a Path,
    pub rev: &'a str,
}

pub struct Settings {
    pub model: String,
    pub cutoff: Duration,
}

pub fn settings(deps: &dyn Deps) -> Result<Settings, String> {
    let get = |key: &str| {
        deps.cfg(key)
            .map_err(|e| format!("{key} is not set: {e}"))
            .and_then(|v| {
                (!v.trim().is_empty())
                    .then_some(v)
                    .ok_or_else(|| format!("{key} is empty"))
            })
    };
    let model = get(MODEL_KEY)?;
    let secs = get(CUTOFF_KEY)?;
    let secs = secs
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|s| *s > 0)
        .ok_or_else(|| format!("{CUTOFF_KEY} is not a positive number of seconds: {secs:?}"))?;
    Ok(Settings {
        model,
        cutoff: Duration::from_secs(secs),
    })
}

/// The reviewed diff of an item: its commit, the commit it is taken against, and whether it landed.
fn reviewed(
    git: &Git,
    landing: &str,
    id: &str,
    state: &str,
) -> Result<(String, String, bool), String> {
    if state == "LANDED" {
        let merge = git.landed_commit(landing, id)?;
        let parent = git.first_parent(&merge)?;
        return Ok((merge, parent, true));
    }
    let tip = git
        .rev_parse(&format!("refs/heads/spira/{id}"))
        .map_err(|_| format!("{id} is {state} and has no branch spira/{id}"))?;
    let base = git.merge_base(landing, &tip)?;
    Ok((tip, base, false))
}

fn review_one(
    deps: &dyn Deps,
    set: &Settings,
    git: &Git,
    landing: &str,
    id: &str,
    out: &mut dyn Write,
) -> Result<(), String> {
    let info = deps.item(id)?;
    let (rev, base, landed) = reviewed(git, landing, id, &info.state)?;
    let times = deps.landing_times();
    let text = pack::build(&pack::Input {
        git,
        item: id,
        acceptance: &pack::acceptance_of(&info.description),
        rev: &rev,
        base: &base,
        landed,
        landing: &times,
    })?;
    let dir = deps.run_dir()?.join("test-review");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{id}-{}.md", &rev[..rev.len().min(12)]));
    std::fs::write(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
    let verdict = match deps.session(
        &set.model,
        PROMPT,
        &text,
        set.cutoff,
        &Tree {
            root: git.root(),
            rev: &rev,
        },
    ) {
        Ok(answer) => verdict::parse(&answer),
        Err(why) => Verdict::None(why),
    };
    let _ = writeln!(out, "{id}\npack: {}\n{}", path.display(), verdict.render());
    Ok(())
}

fn refuse_all(ids: &[String], why: &str, err: &mut dyn Write) -> i32 {
    for id in ids {
        let _ = writeln!(err, "gate test-review: {}: {why}", id.escape_debug());
    }
    1
}

/// Reviews each item; the exit code is 0 when every item got a pack, 1 when one did not.
pub fn run(
    deps: &dyn Deps,
    git: &Git,
    landing: &str,
    ids: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let set = match settings(deps) {
        Ok(s) => s,
        Err(e) => return refuse_all(ids, &format!("refusing: {e}"), err),
    };
    let mut code = 0;
    for id in ids {
        if let Some(why) = unsafe_reason(id) {
            let _ = writeln!(err, "gate test-review: {}: {why}", id.escape_debug());
            code = 1;
        } else if let Err(e) = review_one(deps, &set, git, landing, id, out) {
            let _ = writeln!(err, "gate test-review: {id}: {e}");
            code = 1;
        }
    }
    code
}

/// Why `name` cannot be a file-name and ref component. Whether it names an item is the store's answer.
fn unsafe_reason(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("is empty")
    } else if name.starts_with('-') {
        Some("starts with `-`")
    } else if name.starts_with('.') {
        Some("starts with `.`")
    } else if name.contains("..") {
        Some("holds `..`")
    } else if name.contains('/') {
        Some("holds `/`")
    } else if name.chars().any(char::is_whitespace) {
        Some("holds whitespace")
    } else if name.chars().any(char::is_control) {
        Some("holds a control character")
    } else {
        None
    }
}

/// The command over its argument list; `locate` gives the checkout and landing ref to review in.
pub fn command(
    deps: &dyn Deps,
    args: &[String],
    locate: impl FnOnce() -> Result<(PathBuf, String), String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if args.is_empty() {
        let _ = writeln!(err, "gate test-review: usage: gate test-review <item>...");
        return 2;
    }
    match locate() {
        Ok((root, landing)) => run(deps, &Git::new(&root), &landing, args, out, err),
        Err(e) => refuse_all(args, &e, err),
    }
}

pub fn main(args: &[String], home: impl FnOnce() -> Result<PathBuf, String>) -> i32 {
    command(
        &session::Real,
        args,
        || located(&home()?),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

/// `gate test-review-tools <root> <rev>` serves the session's four tools on stdio;
/// `gate test-review-run <repo> <bead> <tip>` runs the session of a review a pass began.
pub fn detached_main(args: &[String], home: &Path) -> i32 {
    match args {
        [_, root, rev] if args[0] == "test-review-tools" => {
            tools::serve(
                &Git::new(Path::new(root)),
                rev,
                &mut std::io::stdin().lock(),
                &mut std::io::stdout(),
            );
            0
        }
        [_, repo, bead, tip]
            if args[0] == "test-review-run"
                && [repo, bead, tip].iter().all(|a| unsafe_reason(a).is_none()) =>
        {
            match run_review(home, repo, bead, tip) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("gate test-review-run: {bead}: {e}");
                    1
                }
            }
        }
        _ => {
            eprintln!("gate: usage: gate test-review-tools <root> <rev> | gate test-review-run <repo> <bead> <tip>");
            2
        }
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The home repository's checkout and its landing ref.
pub fn located(home: &Path) -> Result<(PathBuf, String), String> {
    let reg = spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), home);
    let root = reg
        .root(reg.home_repo())
        .ok_or_else(|| format!("no checkout of {}", reg.home_repo()))?;
    let landing = spira_config::repos::landref_explained(&reg, &root)?;
    Ok((PathBuf::from(root), landing))
}

/// Begins and runs the review of `bead`'s `tip` when `repo` is the home repository, review is armed and the tip's diff holds a test.
fn run_review(home: &Path, repo: &str, bead: &str, tip: &str) -> Result<(), String> {
    let spawned = now_secs();
    let deps = &session::Real;
    let (root, landing) = located(home)?;
    let reg = spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), home);
    if reg.home_repo() != repo {
        return Ok(());
    }
    let armed = spira_config::process::parse_bool(ARMED_KEY, &deps.cfg(ARMED_KEY)?)?;
    let git = Git::new(&root);
    let started = submit::start(&submit::Call {
        run: &deps.run_dir()?,
        git: &git,
        landing: &landing,
        bead,
        tip,
        armed,
        cutoff_secs: settings(deps)?.cutoff.as_secs(),
        now: spawned,
    });
    match started {
        submit::Started::Started => {
            submit::run_session(deps, deps, &git, &landing, bead, tip, &now_secs)
        }
        submit::Started::Failed(e) => Err(e),
        _ => Ok(()),
    }
}

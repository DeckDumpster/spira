//! `gate test-review <item>...`: the test code reviewer's pack for each named item of the
//! repository, one review session over it, and the verdict printed. It changes nothing but the
//! pack it writes under the run directory.

pub mod git;
pub mod knob;
pub mod pack;
pub mod rust_src;
pub mod session;
pub mod verdict;

use git::Git;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use verdict::Verdict;

pub const PROMPT: &str = include_str!("../../../spira/runes/test-code-reviewer.md");
pub const MODEL_KEY: &str = "SPIRA_TEST_REVIEW_MODEL";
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
    ) -> Result<String, String>;
}

struct Settings {
    model: String,
    cutoff: Duration,
}

fn settings(deps: &dyn Deps) -> Result<Settings, String> {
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
    let verdict = match deps.session(&set.model, PROMPT, &text, set.cutoff) {
        Ok(answer) => verdict::parse(&answer),
        Err(why) => Verdict::None(why),
    };
    let _ = writeln!(out, "{id}\npack: {}\n{}", path.display(), verdict.render());
    Ok(())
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
        Err(e) => {
            let _ = writeln!(err, "gate test-review: refusing: {e}");
            return 1;
        }
    };
    let mut code = 0;
    for id in ids {
        if let Err(e) = review_one(deps, &set, git, landing, id, out) {
            let _ = writeln!(err, "gate test-review: {id}: {e}");
            code = 1;
        }
    }
    code
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn main(args: &[String], home: &Path) -> i32 {
    if args.is_empty() || !args.iter().all(|a| valid_id(a)) {
        eprintln!("gate test-review: usage: gate test-review <item>...");
        return 2;
    }
    let located = (|| {
        let reg =
            spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), home);
        let root = reg
            .root(reg.home_repo())
            .ok_or_else(|| format!("no checkout of {}", reg.home_repo()))?;
        let landing = spira_config::repos::landref_explained(&reg, &root)?;
        Ok::<_, String>((PathBuf::from(root), landing))
    })();
    match located {
        Ok((root, landing)) => run(
            &session::Real,
            &Git::new(&root),
            &landing,
            args,
            &mut std::io::stdout(),
            &mut std::io::stderr(),
        ),
        Err(e) => {
            eprintln!("gate test-review: {e}");
            1
        }
    }
}

//! The observe's git ancestry: a fixed few calls per checkout however many commits are asked,
//! each checkout read off the observe's path so a stalled one costs its own answers only.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use runtime::ports::{Proc, ProcSpec, SysProc};
use task_kernel::world::ObserveTime;

const CALL_DEADLINE: Duration = Duration::from_secs(4);

/// What one checkout is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Question {
    /// Waiting tips, tested against the landing ref.
    pub tips: BTreeSet<String>,
    /// Landed commits, tested against `releases`.
    pub landings: BTreeSet<String>,
    pub releases: BTreeSet<String>,
}

/// The tips on the landing ref and the landings some release contains, spelled as asked. A commit
/// the checkout does not know is in neither. Each is walked, and fails, on its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contained {
    pub tips: Result<BTreeSet<String>, Unread>,
    pub landings: Result<BTreeSet<String>, Unread>,
}

/// Why a repository's ancestry was not read, naming it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    /// The observe gave up on a read still running.
    Open(String),
    Failed(String),
}

impl Unread {
    pub fn why(&self) -> &str {
        match self {
            Unread::Open(why) | Unread::Failed(why) => why,
        }
    }
}

/// One answer per repository asked.
pub type Answers = BTreeMap<String, Contained>;

type Await = Arc<dyn Fn(&str, &Receiver<()>, Duration) + Send + Sync + std::panic::RefUnwindSafe>;

#[derive(Clone, Default)]
pub struct Ancestry {
    /// Stands in for waiting out a span on a repository's answer.
    pub waiting: Option<Await>,
}

impl std::fmt::Debug for Ancestry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ancestry")
    }
}

impl PartialEq for Ancestry {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Ancestry {}

impl Ancestry {
    /// Asks every checkout `(repo, root, question)` at once and waits `span` for them all.
    /// An abandoned read ends on its own calls' deadlines.
    pub fn read(
        &self,
        asked: Vec<(String, String, Question)>,
        time: &ObserveTime,
        span: Duration,
        waiting_on: &dyn Fn(&str),
    ) -> Answers {
        let began = time.now();
        let flights: Vec<_> = asked
            .into_iter()
            .map(|(repo, root, question)| {
                let (done, answered) = std::sync::mpsc::channel();
                let (tx, rx) = std::sync::mpsc::channel();
                let tally = spira_config::bounded::tally();
                let name = repo.clone();
                std::thread::spawn(move || {
                    let found =
                        spira_config::bounded::in_tally(tally, || read(&name, &root, &question));
                    let _ = tx.send(found);
                    let _ = done.send(());
                });
                (repo, answered, rx)
            })
            .collect();
        flights
            .into_iter()
            .map(|(repo, answered, found)| {
                waiting_on(&repo);
                let left = span.saturating_sub(time.since(began));
                match &self.waiting {
                    Some(wait) => wait(&repo, &answered, left),
                    None => drop(time.wait(&answered, left)),
                }
                let found = found.try_recv().unwrap_or_else(|_| {
                    let open = Unread::Open(format!("git on repo {repo} had not answered"));
                    Contained {
                        tips: Err(open.clone()),
                        landings: Err(open),
                    }
                });
                (repo, found)
            })
            .collect()
    }
}

fn git(root: &str, args: &[&str], stdin: String) -> Result<String, String> {
    let out = SysProc.run(&ProcSpec {
        prog: "git".into(),
        args: ["-C", root]
            .iter()
            .chain(args)
            .map(|s| s.to_string())
            .collect(),
        stdin: stdin.into_bytes(),
        deadline: CALL_DEADLINE,
    })?;
    if out.code != Some(0) {
        return Err(format!(
            "git {} exited {:?}: {}",
            args.join(" "),
            out.code,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The commit id each of `names` resolves to; a name the checkout does not know has none.
fn commits<'a>(
    root: &str,
    names: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<&'a str, String>, String> {
    let names: Vec<&str> = names
        .filter(|n| !n.is_empty() && !n.contains(char::is_whitespace))
        .collect();
    let asked: String = names.iter().map(|n| format!("{n}^{{commit}}\n")).collect();
    let said = git(root, &["cat-file", "--batch-check"], asked)?;
    Ok(names
        .into_iter()
        .zip(said.lines())
        .filter_map(|(name, line)| {
            let mut words = line.split(' ');
            let id = words.next()?;
            (words.next() == Some("commit")).then(|| (name, id.to_string()))
        })
        .collect())
}

/// Which of `asked` are reachable from one of `within`: all of them are walked in one call, and
/// what it lists is what is not contained.
fn contained(
    root: &str,
    known: &BTreeMap<&str, String>,
    asked: &BTreeSet<String>,
    within: &[&str],
) -> Result<BTreeSet<String>, String> {
    let asked: Vec<(&String, &String)> = asked
        .iter()
        .filter_map(|a| Some((a, known.get(a.as_str())?)))
        .collect();
    if asked.is_empty() || within.is_empty() {
        return Ok(BTreeSet::new());
    }
    let revs: String = asked
        .iter()
        .map(|(_, id)| format!("{id}\n"))
        .chain(within.iter().map(|w| format!("^{w}\n")))
        .collect();
    let said = git(root, &["rev-list", "--stdin"], revs)?;
    let outside: BTreeSet<&str> = said.lines().collect();
    Ok(asked
        .into_iter()
        .filter(|(_, id)| !outside.contains(id.as_str()))
        .map(|(a, _)| a.clone())
        .collect())
}

const LOCAL_MAIN: &str = "local/main";

fn read(repo: &str, root: &str, q: &Question) -> Contained {
    let failed = |why: String| Unread::Failed(format!("git on repo {repo} failed: {why}"));
    let known = match commits(
        root,
        std::iter::once(LOCAL_MAIN).chain(
            q.tips
                .iter()
                .chain(&q.landings)
                .chain(&q.releases)
                .map(String::as_str),
        ),
    ) {
        Ok(known) => known,
        Err(why) => {
            return Contained {
                tips: Err(failed(why.clone())),
                landings: Err(failed(why)),
            }
        }
    };
    let tips = if q.tips.iter().any(|t| known.contains_key(t.as_str())) {
        let landing = match known.get(LOCAL_MAIN) {
            Some(id) => id.clone(),
            None => crate::transitions::mapped_land_ref(root),
        };
        contained(root, &known, &q.tips, &[&landing]).map_err(failed)
    } else {
        Ok(BTreeSet::new())
    };
    let releases: Vec<&str> = q
        .releases
        .iter()
        .filter_map(|r| known.get(r.as_str()).map(String::as_str))
        .collect();
    let landings = contained(root, &known, &q.landings, &releases).map_err(failed);
    Contained { tips, landings }
}

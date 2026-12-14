//! What `steward-change`'s observe and act do: the reads outside the store the decider is
//! answered with (git, the brief at each tip, the item's content and steward facts, the captures
//! on disk), and the pass filing, the landing record and its metric.

use std::path::{Path, PathBuf};

use bead::steward::{Change, Pass, Target};
use spira_config::change_pass::{self, Facts};
use spira_config::cite::message_names_bead;
use spira_config::fact_kind::{
    STEWARD_LANDED, STEWARD_PASS, STEWARD_SKIPPED, STEWARD_VERDICT, STEWARD_WANTED,
};
use spira_otel::metrics::{MetricsSink, Point};
use spira_store::lc_call::LcClient;

pub use deciders::steward_change::{Action, Asked, Blind, Item, Row, Snapshot, ACT, NAME, OBSERVE};

/// A repository's checkout and landing ref; `None` when it has no checkout.
pub type RepoOf<'a> = dyn Fn(&str) -> Result<Option<(PathBuf, String)>, String> + 'a;

/// One git read in a checkout: its stdout, or why it failed.
pub type Git<'a> = dyn Fn(&Path, &[&str]) -> Result<String, String> + 'a;

pub struct Looking<'a> {
    pub lc: &'a LcClient,
    pub run: &'a Path,
    pub repo_of: &'a RepoOf<'a>,
    pub git: &'a Git<'a>,
    /// `SPIRA_STEWARD_DEADLINE_SECS`.
    pub allowed_secs: u64,
    pub now_secs: i64,
}

/// Runs `with` over a look at the program's store, checkouts and git, at the program's time.
pub fn looking<T>(
    env: &crate::env::Env,
    with: impl FnOnce(&Looking) -> Result<T, String>,
) -> Result<T, String> {
    let allowed = (env.pins)(deciders::steward_change::DEADLINE_KEY)?;
    let bound = spira_config::bounded::CALL_TIMEOUT_SECS
        .parse()
        .map(std::time::Duration::from_secs)
        .map_err(|e| format!("CALL_TIMEOUT_SECS: {e}"))?;
    let git = |dir: &Path, args: &[&str]| env.git(dir, args, bound);
    with(&Looking {
        lc: &env.lc,
        run: &env.run_dir,
        repo_of: &*env.checkout_of,
        git: &git,
        allowed_secs: allowed.trim().parse().map_err(|_| {
            format!(
                "{} is not a valid value: {allowed:?}",
                deciders::steward_change::DEADLINE_KEY
            )
        })?,
        now_secs: (env.clock.now_ms() / 1000) as i64,
    })
}

struct Content {
    priority: u8,
    repo: Option<String>,
    contract_fix: bool,
}

impl Looking<'_> {
    fn content(&self, id: &str) -> Result<Content, String> {
        let text = self
            .lc
            .answer(&["content", "show", id, "--json"])
            .map_err(|e| e.to_string())?;
        let at = text.find(['[', '{']).ok_or("content show: no JSON")?;
        let v: serde_json::Value =
            serde_json::from_str(&text[at..]).map_err(|e| format!("content show: {e}"))?;
        let row = v.as_array().and_then(|a| a.first()).unwrap_or(&v);
        let labels: Vec<&str> = row["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str())
            .collect();
        Ok(Content {
            priority: row["priority"].as_u64().map_or(2, |p| p.min(3) as u8),
            repo: labels
                .iter()
                .find_map(|l| l.strip_prefix("repo:"))
                .map(str::to_string),
            contract_fix: labels.contains(&spira_config::scoped_stop::CONTRACT_FIX_LABEL),
        })
    }

    fn facts(&self, id: &str) -> Result<Facts, String> {
        let kinds = change_pass::KINDS.map(|k| k.to_string()).join(",");
        let said = self
            .lc
            .answer(&["fact", "list", "--ids", id, "--kinds", &kinds])
            .map_err(|e| e.to_string())?;
        change_pass::facts_from_list(&said)
    }

    /// The commit the tip's diff is taken from, when the brief at the tip selects that diff. A
    /// tip already on the landing ref is measured from where the item's own commits begin.
    fn selects(&self, id: &str, repo: &str, tip: &str) -> Result<Option<String>, String> {
        let Some((checkout, land_ref)) = (self.repo_of)(repo)? else {
            return Ok(None);
        };
        let git = |args: &[&str]| (self.git)(&checkout, args);
        let Some(brief) = change_pass::read_brief(tip, git)? else {
            return Ok(None);
        };
        let mut base = git(&["merge-base", &land_ref, tip])?.trim().to_string();
        if base == tip {
            let range = format!("{tip}..{land_ref}");
            let merges = git(&["log", "--merges", "--ancestry-path", "--format=%P", &range])?; // BDQ_READ_CONSIDERED="git log, no bead store"
            base = match merged_onto(&merges, tip) {
                Some(onto) => git(&["merge-base", onto, tip])?.trim().to_string(),
                None => {
                    let log = git(&["log", "--first-parent", OWN_LOG, "-z", OWN_DEPTH, tip])?; // BDQ_READ_CONSIDERED="git log, no bead store"
                    let Some(before) = before_own(&log, id) else {
                        return Ok(None);
                    };
                    before
                }
            };
        }
        let range = format!("{base}..{tip}");
        let changed: Vec<String> = git(&["diff", "--name-only", "--no-renames", &range])? // BDQ_READ_CONSIDERED="git diff, no bead store"
            .lines()
            .map(str::to_string)
            .collect();
        Ok(change_pass::select(&brief, &changed, &change_pass::covered(&checkout)).map(|_| base))
    }

    fn item(&self, id: &str, tip: &str, facts: &Facts, content: Content) -> Item {
        let pass = change_pass::at(facts, STEWARD_PASS, tip);
        let mut words = pass.unwrap_or_default().split_whitespace();
        let (pass_id, ready) = (words.next(), words.next().and_then(|w| w.parse().ok()));
        let ready: i64 = ready.unwrap_or(self.now_secs);
        Item {
            id: id.to_string(),
            tip: tip.to_string(),
            repo: content.repo.unwrap_or_default(),
            priority: content.priority,
            ready_ms: ready.max(0) as u64 * 1000,
            pass: pass_id.map(str::to_string),
            judged: change_pass::at(facts, STEWARD_VERDICT, tip).is_some(),
            recorded: change_pass::at(facts, STEWARD_LANDED, tip).is_some(),
            captures: !change_pass::captured(self.run, id, tip).is_empty(),
            ..Item::default()
        }
    }

    fn in_flight(&self, row: &Row, asked: &Asked, snap: &mut Snapshot) -> Result<(), String> {
        let Some(tip) = row.tip.as_deref().filter(|t| !t.is_empty()) else {
            return Ok(());
        };
        let pair = format!("{} {tip}", row.bead_id);
        if asked.unselected.contains(&pair) {
            snap.unselected.push(pair);
            return Ok(());
        }
        let content = self.content(&row.bead_id)?;
        let selected = match content.repo.as_deref() {
            Some(repo) => self.selects(&row.bead_id, repo, tip)?,
            None => None,
        };
        let Some(base) = selected else {
            snap.unselected.push(pair);
            return Ok(());
        };
        let facts = self.facts(&row.bead_id)?;
        let mut item = self.item(&row.bead_id, tip, &facts, content);
        if item.pass.is_none() {
            item.ready_ms = row.since.unwrap_or(self.now_secs).max(0) as u64 * 1000;
        }
        item.base = base;
        snap.items.push(item);
        Ok(())
    }

    /// A landed item. A fact of it names what landed only when its tip is the row's or is on the
    /// landing ref: the item may have been reworked off an earlier one. A tip that landed before
    /// any pass read it is measured from git.
    fn landed(&self, row: &Row, snap: &mut Snapshot) -> Result<(), String> {
        let id = row.bead_id.as_str();
        let content = self.content(id)?;
        let checkout = match content.repo.as_deref() {
            Some(repo) => (self.repo_of)(repo)?,
            None => None,
        };
        let on_base = |tip: &str| {
            checkout.as_ref().is_some_and(|(at, land_ref)| {
                (self.git)(at, &["merge-base", "--is-ancestor", tip, land_ref]).is_ok()
            })
        };
        let facts = self.facts(id)?;
        let marks = [
            STEWARD_PASS,
            STEWARD_VERDICT,
            STEWARD_SKIPPED,
            STEWARD_WANTED,
        ]
        .map(|k| k.as_str());
        let marked_tips: Vec<&str> = facts
            .iter()
            .rev()
            .filter(|(k, _)| marks.contains(&k.as_str()))
            .filter_map(|(_, cause)| cause.split_whitespace().next())
            .collect();
        // The row's tip is what landed when the landing ref holds it; an earlier mark is what
        // landed only when it does not.
        let row_tip = row.tip.as_deref().filter(|t| !t.is_empty());
        let current = row_tip.filter(|t| marked_tips.contains(t) || on_base(t));
        let Some(tip) = current
            .or_else(|| marked_tips.iter().copied().find(|t| on_base(t)))
            .or(row_tip)
        else {
            return Ok(());
        };
        let base = if marked_tips.contains(&tip) {
            marked_base(&facts, tip)
        } else {
            let selected = match content.repo.as_deref() {
                Some(repo) => self.selects(id, repo, tip)?,
                None => None,
            };
            let Some(base) = selected else {
                return Ok(());
            };
            base
        };
        let mut item = self.item(id, tip, &facts, content);
        item.base = base;
        item.landed = true;
        snap.items.push(item);
        Ok(())
    }
}

/// The parent the merge that brought `tip` in was made on, from `git log --merges --format=%P`.
fn merged_onto<'a>(merges: &'a str, tip: &str) -> Option<&'a str> {
    merges.lines().find_map(|parents| {
        let mut parents = parents.split_whitespace();
        let onto = parents.next()?;
        parents.any(|p| p == tip).then_some(onto)
    })
}

/// `git log --first-parent`'s format for [`before_own`]: a commit's parents and whole message.
const OWN_LOG: &str = "--format=%P%n%B";
/// The most commits of one item's branch read to find where it began.
const OWN_DEPTH: &str = "--max-count=500";

/// What the oldest commit of a `-z` [`OWN_LOG`] naming `id` was built on. A later commit of the
/// branch may name only a sibling.
fn before_own(log: &str, id: &str) -> Option<String> {
    log.split('\0').rev().find_map(|entry| {
        let (parents, message) = entry.trim_start_matches('\n').split_once('\n')?;
        message_names_bead(message, id)
            .then(|| parents.split_whitespace().next().map(str::to_string))?
    })
}

/// The base a fact recorded with `tip`: a pass's, or a skipped landing's.
fn marked_base(facts: &Facts, tip: &str) -> String {
    let word = |kind, at: usize| {
        change_pass::at(facts, kind, tip).and_then(|r| r.split_whitespace().nth(at))
    };
    word(STEWARD_PASS, 2)
        .or_else(|| word(STEWARD_SKIPPED, 0))
        .unwrap_or_default()
        .to_string()
}

/// Each in-flight tip the decider names, and each landing among what it read moved or owed.
pub fn observe(asked: &Asked, at: &Looking) -> Result<String, String> {
    let mut snap = Snapshot::default();
    for row in &asked.flying {
        if let Err(error) = at.in_flight(row, asked, &mut snap) {
            let since = row.since.unwrap_or_default().max(0) as u64;
            snap.blind.push(Blind {
                id: row.bead_id.clone(),
                tip: row.tip.clone().unwrap_or_default(),
                due_ms: (since + at.allowed_secs) * 1000,
                error,
            });
            snap.unreadable.push(row.bead_id.clone());
        }
    }
    for row in &asked.landed {
        if at.landed(row, &mut snap).is_err() {
            snap.unreadable.push(row.bead_id.clone());
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn dispatch(item: &Item, at: &Looking) -> Result<(), String> {
    if change_pass::at(&at.facts(&item.id)?, STEWARD_PASS, &item.tip).is_some() {
        return Ok(());
    }
    let ready = item.ready_ms / 1000;
    let body = Pass {
        target: Target::Item(item.id.clone()),
        repo: item.repo.clone(),
        ready: ready as i64,
        change: Some(Change {
            tip: item.tip.clone(),
            base: item.base.clone(),
        }),
    }
    .body();
    let short: String = item.tip.chars().take(10).collect();
    let title = format!("Steward pass: {} {short}", item.id);
    let mut request = bead::steward::filing(&title, &item.repo, item.priority);
    if at.content(&item.id)?.contract_fix {
        // The broker reads `--actor <name>` off the end, so a flag goes ahead of it.
        let actor = request.len().saturating_sub(2);
        request.insert(actor, "--contract-fix".into());
    }
    let filed = at
        .lc
        .call_stdin(&request, &body)
        .map_err(|e| e.to_string())?;
    if filed.code != 0 {
        return Err(format!("work file {title:?}: {}", filed.why()));
    }
    let pass = filed
        .out
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or("work file printed no id")?;
    fact(
        at,
        &item.id,
        STEWARD_PASS.as_str(),
        &format!("{} {pass} {ready} {}", item.tip, item.base),
    )
}

fn fact(at: &Looking, id: &str, kind: &str, cause: &str) -> Result<(), String> {
    at.lc
        .answer(&[
            "fact", "add", id, "--kind", kind, "--actor", NAME, "--cause", cause,
        ])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// One selected landing, by product and whether it had captures.
pub fn count_landed(sink: &MetricsSink, product: &str, captures: bool) {
    let captures = if captures { "yes" } else { "no" };
    sink.push(
        &[Point::Count {
            name: "spira_steward_landed",
            value: 1,
        }],
        &[("product", product), ("captures", captures)],
    );
}

/// Files the owed pass, or records the selected landing; `count` is the telemetry of one.
pub fn act(action: &Action, at: &Looking, count: &dyn Fn(&str, bool)) -> Result<String, String> {
    match action {
        Action::Dispatch(item) => dispatch(item, at)?,
        Action::Landed(item) => {
            let captures = if item.captures { "yes" } else { "no" };
            let cause = format!("{} captures={captures}", item.tip);
            fact(at, &item.id, STEWARD_LANDED.as_str(), &cause)?;
            count(&item.repo, item.captures);
        }
    }
    Ok("done".into())
}

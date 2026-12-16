//! What `steward-upkeep`'s observe and act do: the reads outside the store the decider is answered
//! with (git at the landing ref's head, the brief, the facts and asks of the amendments already
//! made), and the Surfaces correction, the asks, the steward session and the settle it requests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bead::steward::{filing, surfaces_section, upkeep_body};
use spira_config::change_pass::{self, Facts};
use spira_config::fact_kind::{STEWARD_AMENDMENT, STEWARD_PASS};
use spira_config::upkeep as brief_upkeep;
use spira_otel::metrics::{MetricsSink, Point};
use spira_store::lc_call::LcClient;

pub use deciders::steward_upkeep::{
    Action, Amendment, Asked, Open, Pass, Row, Snapshot, ACT, NAME, OBSERVE,
};

pub type RepoOf<'a> = dyn Fn(&str) -> Result<Option<(PathBuf, String)>, String> + 'a;
pub type Git<'a> = dyn Fn(&Path, &[&str]) -> Result<String, String> + 'a;

pub struct Looking<'a> {
    pub lc: &'a LcClient,
    pub run: &'a Path,
    pub home_repo: &'a str,
    pub repo_of: &'a RepoOf<'a>,
    pub git: &'a Git<'a>,
    /// Files one ask to the operator, as a message in JSON; answers the ask's id.
    pub send: &'a (dyn Fn(&str) -> Result<String, String> + Sync),
    /// Commits a corrected brief on its carrier item and lands it; answers the carrier's id.
    pub correct: &'a dyn Fn(&Surfaces) -> Result<String, String>,
    pub now_secs: i64,
}

/// What `steward surfaces` is given.
pub struct Surfaces<'a> {
    pub repo: &'a str,
    pub head: &'a str,
    pub items: &'a [String],
    pub brief: &'a str,
}

fn amendment_of(a: &brief_upkeep::Amendment) -> Amendment {
    Amendment {
        kind: a.kind.word().to_string(),
        key: a.key.clone(),
        subject: a.subject.clone(),
        why: a.why.clone(),
        text: a.text.clone(),
        covers: a.covers.clone(),
    }
}

/// One path the landing changed: `status` is git's first letter, `path` the one after.
struct Changed {
    status: char,
    path: String,
    from: Option<String>,
}

fn changes(named: &str) -> Vec<Changed> {
    named
        .lines()
        .filter_map(|l| {
            let mut cols = l.split('\t');
            let status = cols.next()?.chars().next()?;
            let first = cols.next()?.to_string();
            Some(match cols.next() {
                Some(second) if status == 'R' => Changed {
                    status,
                    path: second.to_string(),
                    from: Some(first),
                },
                _ => Changed {
                    status,
                    path: first,
                    from: None,
                },
            })
        })
        .collect()
}

fn renames_of(changed: &[Changed]) -> Vec<(String, String)> {
    changed
        .iter()
        .filter_map(|c| Some((c.from.clone()?, c.path.clone())))
        .collect()
}

/// The items that made the brief untrue: these landings', unless every fault predates them.
fn took(landed: Vec<String>, earlier: Vec<String>, fresh: bool) -> Vec<String> {
    if earlier.is_empty() {
        return landed;
    }
    let mut out = if fresh { landed } else { Vec::new() };
    out.extend(earlier);
    out.sort();
    out.dedup();
    out
}

/// Every file of a tree and every directory that holds one.
struct Tree {
    entries: BTreeSet<String>,
}

impl Tree {
    fn read(git: &dyn Fn(&[&str]) -> Result<String, String>, rev: &str) -> Result<Tree, String> {
        let listed = git(&["ls-tree", "-r", "--name-only", rev])?; // BDQ_READ_CONSIDERED="git ls-tree, no bead store"
        let mut entries = BTreeSet::new();
        for file in listed.lines() {
            let mut at = 0;
            while let Some(i) = file[at..].find('/') {
                entries.insert(file[..at + i].to_string());
                at += i + 1;
            }
            entries.insert(file.to_string());
        }
        Ok(Tree { entries })
    }

    fn has(&self, path: &str) -> bool {
        self.entries.contains(path.trim_end_matches('/'))
    }
}

/// The shallowest directory of each added file that the base tree has no file under.
fn new_directories(added: &[&str], base: &Tree) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for file in added {
        let parts: Vec<&str> = file.split('/').collect();
        for depth in 1..parts.len() {
            let dir = parts[..depth].join("/");
            if !base.has(&dir) {
                if !out.contains(&dir) {
                    out.push(dir);
                }
                break;
            }
        }
    }
    out
}

/// An amendment already asked: where, which, by what ask, and the surfaces it names.
struct Made {
    repo: String,
    key: String,
    ask: String,
    covers: Vec<String>,
}

impl Looking<'_> {
    fn repo_of_item(&self, id: &str) -> Result<Option<String>, String> {
        let text = self
            .lc
            .answer(&["content", "show", id, "--json"])
            .map_err(|e| e.to_string())?;
        let at = text.find(['[', '{']).ok_or("content show: no JSON")?;
        let v: serde_json::Value =
            serde_json::from_str(&text[at..]).map_err(|e| format!("content show: {e}"))?;
        let row = v.as_array().and_then(|a| a.first()).unwrap_or(&v);
        Ok(row["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|l| l.as_str()?.strip_prefix("repo:"))
            .map(str::to_string))
    }

    /// Each amendment ever made.
    fn made(&self) -> Result<Vec<Made>, String> {
        let listed = self
            .lc
            .answer(&["fact", "list", "--kinds", STEWARD_AMENDMENT.as_str()])
            .map_err(|e| e.to_string())?;
        let facts: Facts = change_pass::facts_from_list(&listed)?;
        Ok(facts
            .iter()
            .filter(|(k, _)| k == STEWARD_AMENDMENT.as_str())
            .filter_map(|(_, cause)| {
                let mut w = cause.split_whitespace();
                let (ask, repo, key, covers) = (w.next()?, w.next()?, w.next()?, w.next()?);
                let covers = covers
                    .split(',')
                    .filter(|c| *c != "-")
                    .map(str::to_string)
                    .collect();
                Some(Made {
                    repo: repo.to_string(),
                    key: key.to_string(),
                    ask: ask.to_string(),
                    covers,
                })
            })
            .collect())
    }

    /// The open asks and when each was opened.
    fn open_asks(&self) -> Result<BTreeMap<String, i64>, String> {
        let listed = self.lc.answer(&["list-asks"]).map_err(|e| e.to_string())?;
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(listed.trim()).map_err(|e| format!("list-asks: {e}"))?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some((
                    r["ask_id"].as_str()?.to_string(),
                    r["opened_at"]
                        .as_str()
                        .and_then(|t| t.parse().ok())
                        .unwrap_or(self.now_secs),
                ))
            })
            .collect())
    }

    fn pass(
        &self,
        repo: &str,
        rows: &[&Row],
        seen: &BTreeMap<String, String>,
    ) -> Result<Option<Pass>, String> {
        let Some((checkout, land_ref)) = (self.repo_of)(repo)? else {
            return Ok(None);
        };
        let git = |args: &[&str]| (self.git)(&checkout, args);
        let Some(brief) = change_pass::read_brief(&land_ref, git)? else {
            return Ok(None);
        };
        let head = git(&["rev-parse", &land_ref])?.trim().to_string();
        if seen.get(repo) == Some(&head) {
            return Ok(None);
        }
        let ancestor = |rev: &str| git(&["merge-base", "--is-ancestor", rev, &head]).is_ok();
        let base = seen
            .get(repo)
            .filter(|s| ancestor(s))
            .cloned()
            .or_else(|| {
                rows.iter()
                    .filter_map(|r| r.tip.as_deref())
                    .find_map(|tip| git(&["merge-base", &head, tip]).ok())
                    .map(|b| b.trim().to_string())
                    .filter(|b| *b != head)
            })
            .map_or_else(|| git(&["rev-parse", &format!("{head}^")]), Ok)?
            .trim()
            .to_string();
        let range = format!("{base}..{head}");
        let named = git(&["diff", "--name-status", "-M", "--no-color", &range])?; // BDQ_READ_CONSIDERED="git diff, no bead store"
        let changed = changes(&named);
        let at_head = Tree::read(&git, &head)?;
        let exists = |p: &str| at_head.has(p);
        let mut renames = renames_of(&changed);
        // A Surfaces path gone before `base` is one no correction reached: the commit that took
        // it still says where it went and who took it.
        let at_base = Tree::read(&git, &base)?;
        let (mut earlier, mut fresh): (Vec<String>, bool) = (Vec::new(), false);
        for path in spira_config::brief::untrue_surfaces(&brief, &exists) {
            if at_base.has(&path) {
                fresh = true;
                continue;
            }
            let gone = git(&[
                "log",
                "-1",
                "--format=%H %s",
                "--no-renames",
                "--diff-filter=D",
                &head,
                "--",
                &path,
            ])?; // BDQ_READ_CONSIDERED="git log, no bead store"
            let Some((commit, subject)) = gone.trim().split_once(' ') else {
                continue;
            };
            let took = format!("{commit}^..{commit}");
            let named = git(&["diff", "--name-status", "-M", "--no-color", &took])?; // BDQ_READ_CONSIDERED="git diff, no bead store"
            renames.extend(renames_of(&changes(&named)));
            earlier.extend(spira_config::brief::item_ids(subject));
        }
        let mut found = brief_upkeep::broken_pointers(&brief, &exists, &renames);
        let broken = found.len() as u32;
        let mut correction = None;
        match brief_upkeep::surfaces_correction(&brief, &found, &exists, &renames) {
            brief_upkeep::Correction::Renamed(text) => correction = Some(text),
            brief_upkeep::Correction::Judged => found
                .iter_mut()
                .filter(|a| a.kind == brief_upkeep::Kind::Surfaces)
                .for_each(|a| a.text = None),
            // No corrected brief would pass, so these are amendments like any other.
            brief_upkeep::Correction::Left => found
                .iter_mut()
                .filter(|a| a.kind == brief_upkeep::Kind::Surfaces)
                .for_each(|a| a.kind = brief_upkeep::Kind::Pointer),
        }
        let mut mended: Vec<brief_upkeep::Amendment> = Vec::new();
        if correction.is_some() {
            (mended, found) = found
                .into_iter()
                .partition(|a| a.kind == brief_upkeep::Kind::Surfaces);
        }
        // What else is proposed builds on the corrected brief, so accepting it undoes nothing.
        let brief = correction.clone().unwrap_or(brief);

        let added: Vec<&str> = changed
            .iter()
            .filter(|c| c.status == 'A')
            .map(|c| c.path.as_str())
            .collect();
        let mut surfaces: Vec<brief_upkeep::Amendment> = Vec::new();
        if repo == self.home_repo {
            surfaces = self.machinery(&checkout, &base, &head, &brief)?;
        } else {
            for dir in new_directories(&added, &at_base) {
                surfaces.extend(brief_upkeep::unlisted_surface(
                    &brief,
                    "directory",
                    &dir,
                    &format!("{dir}/"),
                ));
            }
        }
        found.extend(surfaces);

        let ids: Vec<String> = rows.iter().map(|r| r.bead_id.clone()).collect();
        let contains = |path: &str, needle: &str| {
            git(&["show", &format!("{head}:{path}")]) // BDQ_READ_CONSIDERED="git show, no bead store"
                .is_ok_and(|t| t.contains(needle))
        };
        found.extend(brief_upkeep::fixed_departures(
            &brief, &ids, &exists, &contains,
        ));

        let touched: Vec<String> = changed
            .iter()
            .flat_map(|c| [Some(c.path.clone()), c.from.clone()])
            .flatten()
            .collect();
        found.extend(brief_upkeep::ruling_amendments(&brief, &touched));

        let (made, asks) = (self.made()?, self.open_asks()?);
        let mut open: Vec<Open> = Vec::new();
        let mut covers: BTreeSet<String> = BTreeSet::new();
        for m in made.iter().filter(|m| m.repo == repo) {
            if let Some(opened) = asks.get(&m.ask) {
                open.push(Open {
                    key: m.key.clone(),
                    age_secs: (self.now_secs - opened).max(0) as u64,
                });
                covers.extend(m.covers.iter().cloned());
            }
        }
        let known: BTreeSet<&str> = made
            .iter()
            .filter(|m| m.repo == repo)
            .map(|m| m.key.as_str())
            .collect();
        let amendments: Vec<Amendment> = found
            .iter()
            .filter(|a| !known.contains(a.key.as_str()))
            .map(amendment_of)
            .collect();
        covers.extend(amendments.iter().flat_map(|a| a.covers.iter().cloned()));
        let corrected: Vec<Amendment> = mended
            .iter()
            .filter(|a| !known.contains(a.key.as_str()))
            .map(amendment_of)
            .collect();
        Ok(Some(Pass {
            repo: repo.to_string(),
            head,
            base,
            correction: correction.filter(|_| !corrected.is_empty()),
            corrected,
            items: took(ids, earlier, fresh),
            amendments,
            open,
            broken,
            covers: covers.into_iter().collect(),
            ready_secs: self.now_secs,
        }))
    }

    /// Spira's own surfaces: `steward machinery` at the tree before and the tree after.
    fn machinery(
        &self,
        checkout: &Path,
        base: &str,
        head: &str,
        brief: &str,
    ) -> Result<Vec<brief_upkeep::Amendment>, String> {
        let scratch = self.run.join("upkeep");
        std::fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let stem: String = head.chars().take(12).collect();
        let (old, new) = (
            scratch.join(format!("{stem}-before")),
            scratch.join(format!("{stem}-after")),
        );
        let add = |at: &Path, rev: &str| {
            (self.git)(
                checkout,
                &["worktree", "add", "--detach", &at.to_string_lossy(), rev],
            )
        };
        let remove = |at: &Path| {
            let _ = (self.git)(
                checkout,
                &["worktree", "remove", "--force", &at.to_string_lossy()],
            );
        };
        let made = add(&old, base).and_then(|_| add(&new, head));
        let answer = made.and_then(|_| {
            steward::upkeep::added(&old, &new).map(|added| steward::upkeep::unlisted(brief, &added))
        });
        remove(&old);
        remove(&new);
        answer.map(|found| {
            found
                .into_iter()
                .map(|a| brief_upkeep::Amendment {
                    kind: brief_upkeep::Kind::Surface,
                    key: a.key,
                    subject: a.subject,
                    why: a.why,
                    text: a.text,
                    covers: a.covers,
                })
                .collect()
        })
    }
}

/// One pass for each repository with a brief that the landed rows are in.
pub fn observe(asked: &Asked, at: &Looking) -> Result<String, String> {
    let mut snap = Snapshot::default();
    let mut by_repo: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for row in &asked.landed {
        match at.repo_of_item(&row.bead_id) {
            Ok(Some(repo)) => by_repo.entry(repo).or_default().push(row),
            Ok(None) => {}
            Err(_) => snap.unreadable.push(row.clone()),
        }
    }
    for (repo, rows) in by_repo {
        match at.pass(&repo, &rows, &asked.seen) {
            Ok(Some(pass)) => snap.passes.push(pass),
            Ok(None) => {}
            Err(_) => snap.unreadable.extend(rows.into_iter().cloned()),
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn fact(at: &Looking, id: &str, kind: &str, cause: &str) -> Result<(), String> {
    at.lc
        .answer(&[
            "fact", "add", id, "--kind", kind, "--actor", NAME, "--cause", cause,
        ])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn ask_body(repo: &str, head: &str, a: &Amendment, text: &str) -> String {
    format!(
        "## Question\nShould the product brief of {repo} change as proposed? {}\n\n## Default\nAccept the proposed brief below.\n\n## Class basis\nThe brief changes only on the operator's ruling; this amends it to what the code at {head} now is.\n\n## What was read\nThe brief and the tree of {repo} at {head}; no approved design or ruling answers whether this stays unlisted.\n\n## Proposed brief\nAccepting it commits it with `steward rule {repo} --ask <this ask> --brief-file <file>`.\n\n~~~markdown\n{text}~~~\n",
        a.why
    )
}

fn amend(repo: &str, head: &str, item: &str, a: &Amendment, at: &Looking) -> Result<(), String> {
    if at.made()?.iter().any(|m| m.repo == repo && m.key == a.key) {
        return Ok(());
    }
    let text = a
        .text
        .as_deref()
        .ok_or("an amendment with no text is not asked")?;
    let message = incident::alarms_pass::Message {
        mailbox: "operator".into(),
        subject: format!("Amend the brief of {repo}: {}", a.subject),
        kind: "question".into(),
        class: Some("design".into()),
        default: "Accept the proposed brief".into(),
        body: ask_body(repo, head, a, text),
    };
    let json = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    let ask = (at.send)(&json)?;
    record(at, item, &ask, repo, a)
}

/// Marks `a` as handed to `by`, an ask or a session, so a later landing that sees the same fault
/// does not hand it over again.
fn record(at: &Looking, item: &str, by: &str, repo: &str, a: &Amendment) -> Result<(), String> {
    let covers = if a.covers.is_empty() {
        "-".to_string()
    } else {
        a.covers.join(",")
    };
    fact(
        at,
        item,
        STEWARD_AMENDMENT.as_str(),
        &format!("{by} {repo} {} {covers}", a.key),
    )
}

fn correct(at: &Looking, surfaces: &Surfaces, faults: &[Amendment]) -> Result<(), String> {
    let made = at.made()?;
    let owed: Vec<&Amendment> = faults
        .iter()
        .filter(|a| {
            !made
                .iter()
                .any(|m| m.repo == surfaces.repo && m.key == a.key)
        })
        .collect();
    if owed.is_empty() {
        return Ok(());
    }
    (at.correct)(surfaces).map(drop)
}

fn session(pass: &Pass, at: &Looking) -> Result<(), String> {
    let item = pass.items.first().cloned().unwrap_or_default();
    let marker = format!("upkeep:{}", pass.head);
    if change_pass::at(&at.facts_of(&item)?, STEWARD_PASS, &marker).is_some() {
        return Ok(());
    }
    let (untrue, judge): (Vec<&Amendment>, Vec<&Amendment>) = pass
        .amendments
        .iter()
        .filter(|a| a.text.is_none())
        .partition(|a| a.kind == "surfaces");
    let lines = |of: Vec<&Amendment>| -> Vec<String> {
        of.iter()
            .map(|a| format!("{}: {}", a.subject, a.why))
            .collect()
    };
    let (untrue, judge) = (lines(untrue), lines(judge));
    let mut body = upkeep_body(&pass.repo, &pass.head, pass.ready_secs, &judge);
    if !untrue.is_empty() {
        body.push_str(&surfaces_section(
            &pass.base,
            &pass.head,
            &pass.items,
            &untrue,
        ));
    }
    let short: String = pass.head.chars().take(10).collect();
    let title = format!("Steward upkeep: {} {short}", pass.repo);
    let filed = at
        .lc
        .call_stdin(&filing(&title, &pass.repo, 2), &body)
        .map_err(|e| e.to_string())?;
    if filed.code != 0 {
        return Err(format!("work file {title:?}: {}", filed.why()));
    }
    let id = filed
        .out
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or("work file printed no id")?;
    fact(at, &item, STEWARD_PASS.as_str(), &format!("{marker} {id}"))?;
    let judged = pass.amendments.iter().filter(|a| a.text.is_none());
    for a in judged.filter(|a| a.kind != "surfaces") {
        record(at, &item, id, &pass.repo, a)?;
    }
    Ok(())
}

impl Looking<'_> {
    fn facts_of(&self, id: &str) -> Result<Facts, String> {
        let said = self
            .lc
            .answer(&[
                "fact",
                "list",
                "--ids",
                id,
                "--kinds",
                STEWARD_PASS.as_str(),
            ])
            .map_err(|e| e.to_string())?;
        change_pass::facts_from_list(&said)
    }
}

/// Keeps the surfaces open amendments name, and pushes the repository's gauges.
fn settle(pass: &Pass, at: &Looking, sink: &MetricsSink) -> Result<(), String> {
    if let Some((checkout, _)) = (at.repo_of)(&pass.repo)? {
        change_pass::keep_covered(&checkout, &pass.covers)?;
    }
    let open = pass.open.len() + pass.amendments.iter().filter(|a| a.text.is_some()).count();
    let oldest = pass.open.iter().map(|o| o.age_secs).max().unwrap_or(0);
    sink.push(
        &[
            Point::Gauge {
                name: "spira_steward_amendments_open",
                value: open as f64,
            },
            Point::Gauge {
                name: "spira_steward_amendment_age_seconds",
                value: oldest as f64,
            },
            Point::Gauge {
                name: "spira_steward_broken_pointers",
                value: pass.broken as f64,
            },
        ],
        &[("product", pass.repo.as_str())],
    );
    Ok(())
}

pub fn act(action: &Action, at: &Looking, sink: &MetricsSink) -> Result<String, String> {
    match action {
        Action::Amend {
            repo,
            head,
            item,
            amendment,
        } => amend(repo, head, item, amendment, at)?,
        Action::Correct {
            repo,
            head,
            items,
            brief,
            faults,
        } => correct(
            at,
            &Surfaces {
                repo,
                head,
                items,
                brief,
            },
            faults,
        )?,
        Action::Session(pass) => session(pass, at)?,
        Action::Settle(pass) => settle(pass, at, sink)?,
    }
    Ok("done".into())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use spira_config::fact_kind::FactKind;
    use steward::git::GitRepo;
    use steward::{departure, rule, surfaces};

    use super::*;

    const BRIEF: &str = "## Purpose\nCards.\n\n## Surfaces\n- Cards: at `/cards`, served by `web/cards.rs`\n\n## Conventions\nnone\n\n## How to run it\n`make run`\n\n## Rulings\nnone\n\n## Known departures\n- the legacy page `old/legacy.rs` hand-rolls tables; fixed by sp-fixer1\n";

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The tree before a landing, committed on `main`: the brief, the page it serves and a legacy page.
    fn before() -> testkit::TempDir {
        let dir = testkit::TempDir::new("upkeep-repo");
        testkit::git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, ".spira/product.md", BRIEF);
        write(&dir, "web/cards.rs", "cards\n");
        write(&dir, "old/legacy.rs", "legacy\n");
        testkit::git(&dir, &["add", "-A"]);
        testkit::git(&dir, &["commit", "-qm", "base"]);
        dir
    }

    struct Store {
        asked: Mutex<Vec<String>>,
        facts: Mutex<Vec<String>>,
        filed: Mutex<Vec<String>>,
    }

    impl spira_store::lc_call::Transport for Store {
        fn exchange(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            _: std::time::Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            let words: Vec<&str> = argv.iter().map(String::as_str).collect();
            let out = match words[..] {
                ["content", "show", ..] => r#"[{"title":"t","labels":["repo:app"]}]"#.to_string(),
                ["list-asks"] => r#"[{"ask_id":"sp-ask1","opened_at":"100"}]"#.to_string(),
                ["fact", "list", "--kinds", "steward-amendment"] => {
                    serde_json::to_string(&self.facts.lock().unwrap().iter().map(|c| {
                        serde_json::json!({"bead_id": "sp-x", "event_type": "steward-amendment", "new_value": c})
                    }).collect::<Vec<_>>()).unwrap()
                }
                ["fact", "list", ..] => "[]".to_string(),
                ["work", ..] => {
                    self.filed.lock().unwrap().push(stdin.unwrap_or_default().to_string());
                    "sp-pass1\n".to_string()
                }
                ["fact", "add", _, "--kind", "steward-pass", ..] => String::new(),
                ["fact", "add", _, "--kind", "steward-amendment", "--actor", _, "--cause", cause] => {
                    self.facts.lock().unwrap().push(cause.to_string());
                    String::new()
                }
                _ => return Err(format!("no such store call: {argv:?}")),
            };
            self.asked.lock().unwrap().push(argv.join(" "));
            Ok(spira_store::lc_call::Reply {
                out,
                ..Default::default()
            })
        }
    }

    fn looking<T>(
        dir: &Path,
        store: &Arc<Store>,
        sent: &Arc<Mutex<Vec<String>>>,
        with: impl FnOnce(&Looking) -> Result<T, String>,
    ) -> Result<T, String> {
        let lc = LcClient::over(store.clone(), true);
        let repo_of = |_: &str| Ok(Some((dir.to_path_buf(), "main".to_string())));
        let git = |at: &Path, args: &[&str]| Ok(testkit::git(at, args));
        let run = testkit::TempDir::new("upkeep-run");
        let sent = sent.clone();
        let send = move |m: &str| {
            sent.lock().unwrap().push(m.to_string());
            Ok("sp-ask9".to_string())
        };
        let carriers = Carriers::at(dir, store);
        let correct = |s: &Surfaces| carriers.run(s.repo, s.head, s.items, s.brief);
        with(&Looking {
            lc: &lc,
            run: &run,
            correct: &correct,
            home_repo: "other",
            repo_of: &repo_of,
            git: &git,
            send: &send,
            now_secs: 1_000,
        })
    }

    fn store() -> Arc<Store> {
        Arc::new(Store {
            asked: Mutex::default(),
            facts: Mutex::default(),
            filed: Mutex::default(),
        })
    }

    fn observed(dir: &Path, rows: &[&str], seen: &[(&str, &str)]) -> Snapshot {
        let asked = Asked {
            landed: rows
                .iter()
                .map(|id| Row {
                    bead_id: id.to_string(),
                    tip: None,
                })
                .collect(),
            seen: seen
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        };
        let said = looking(dir, &store(), &Arc::default(), |at| observe(&asked, at)).unwrap();
        serde_json::from_str(&said).unwrap()
    }

    /// The store and queue `steward surfaces` reaches, over the fixture's real git: an item
    /// per title, under `.git/carriers`, `landed` once its branch is handed to the queue.
    struct Carriers {
        git: GitRepo,
        store: Arc<Store>,
        queue_down: bool,
    }

    impl Carriers {
        fn at(dir: &Path, store: &Arc<Store>) -> Carriers {
            Carriers {
                store: store.clone(),
                queue_down: dir.join(".git/queue-down").exists(),
                git: GitRepo {
                    dir: dir.to_path_buf(),
                    land_ref: "main".into(),
                },
            }
        }

        fn run(
            &self,
            repo: &str,
            head: &str,
            items: &[String],
            brief: &str,
        ) -> Result<String, String> {
            let request = surfaces::Request {
                repo,
                head,
                items,
                brief,
            };
            surfaces::run(self, &request)
                .map(|o| o.item().to_string())
                .map_err(|e| e.to_string())
        }

        fn list(&self) -> Vec<String> {
            std::fs::read_to_string(self.git.dir.join(".git/carriers"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        fn id(&self, title: &str) -> String {
            let mut titles = self.list();
            let at = titles.iter().position(|t| t == title).unwrap_or_else(|| {
                titles.push(title.to_string());
                std::fs::write(self.git.dir.join(".git/carriers"), titles.join("\n")).unwrap();
                titles.len() - 1
            });
            format!("sp-carry{}", at + 1)
        }
    }

    impl rule::Ports for Carriers {
        fn ask(&self, id: &str) -> Result<Option<rule::AskRecord>, String> {
            Err(format!("a correction reads no ask: {id}"))
        }
        fn operator(&self) -> Result<String, String> {
            Err("a correction needs no operator".into())
        }
        fn exists_at_landing_ref(&self, path: &str) -> bool {
            self.git.exists_at_land_ref(path)
        }
        fn item(&self, id: &str) -> Result<Option<rule::ItemRecord>, String> {
            let landed = !self.queue_down && self.git.tip(&format!("spira/{id}"))?.is_some();
            Ok(Some(rule::ItemRecord {
                repo: "app".into(),
                state: if landed { "SUBMITTED" } else { "READY" }.into(),
                held_by: None,
                holds: match std::fs::read_to_string(self.git.dir.join(".git/held")) {
                    Ok(held) if held == id => vec!["manual".into()],
                    _ => vec![],
                },
            }))
        }
        fn foreign_commits(&self, item: &str) -> Result<usize, String> {
            self.git.foreign_commits(item)
        }
        fn checked_out(&self, item: &str) -> Result<Option<String>, String> {
            self.git.checked_out(item)
        }
        fn draft(&self, brief: &str, message: &str) -> Result<rule::Draft, String> {
            self.git.draft(brief, message)
        }
        fn publish(&self, item: &str, draft: &rule::Draft) -> Result<String, String> {
            self.git.publish(item, draft)
        }
        fn land(&self, _: &str) -> Result<(), String> {
            if self.queue_down {
                return Err("the queue is down".into());
            }
            Ok(())
        }
    }

    impl departure::Ports for Carriers {
        fn bead(&self, id: &str) -> Result<departure::Content, String> {
            Err(format!("a correction reads no item: {id}"))
        }
        fn departure_facts(&self, _: &str) -> Result<Facts, String> {
            Ok(Vec::new())
        }
        fn landing_brief(&self) -> Result<Option<String>, String> {
            bead::steward::brief_in(&self.git.dir, &self.git.land_ref)
        }
        fn record(&self, _: &str, _: FactKind, cause: &str) -> Result<(), String> {
            self.store.facts.lock().unwrap().push(cause.to_string());
            Ok(())
        }
        fn file_entry_item(&self, _: &str, title: &str, _: &str, _: u8) -> Result<String, String> {
            Ok(self.id(title))
        }
        fn withdraw(&self, item: &str) -> Result<(), String> {
            self.git.withdraw(item)
        }
        fn hold(&self, item: &str, _: &str) -> Result<(), String> {
            std::fs::write(self.git.dir.join(".git/held"), item).map_err(|e| e.to_string())
        }
        fn release(&self, _: &str) -> Result<(), String> {
            std::fs::remove_file(self.git.dir.join(".git/held")).map_err(|e| e.to_string())
        }
    }

    /// One landing of `sp-one` over `dir`: the observe, then each act the decider asks for.
    struct Upkeep {
        dir: testkit::TempDir,
        base: String,
        store: Arc<Store>,
        sent: Arc<Mutex<Vec<String>>>,
    }

    impl Upkeep {
        fn over(dir: testkit::TempDir, base: String) -> Upkeep {
            Upkeep {
                dir,
                base,
                store: store(),
                sent: Arc::default(),
            }
        }

        fn pass(&self) -> Pass {
            self.pass_after("sp-one", &self.base)
        }

        fn pass_after(&self, item: &str, seen: &str) -> Pass {
            let asked = Asked {
                landed: vec![Row {
                    bead_id: item.into(),
                    tip: None,
                }],
                seen: [("app".to_string(), seen.to_string())].into(),
            };
            let said = looking(&self.dir, &self.store, &self.sent, |at| observe(&asked, at));
            let mut snap: Snapshot = serde_json::from_str(&said.unwrap()).unwrap();
            snap.passes.remove(0)
        }

        fn act(&self, pass: &Pass) {
            let sink = MetricsSink::new(None, "t", std::time::Duration::from_millis(10));
            for action in deciders::steward_upkeep::actions(pass) {
                if matches!(action, Action::Settle(_)) {
                    continue;
                }
                looking(&self.dir, &self.store, &self.sent, |at| {
                    act(&action, at, &sink)
                })
                .unwrap();
            }
        }

        fn carriers(&self) -> usize {
            Carriers::at(&self.dir, &self.store).list().len()
        }

        fn at(&self, rev: &str, format: &str) -> String {
            testkit::git(
                &self.dir,
                &["show", "-s", &format!("--format={format}"), rev],
            )
        }

        fn brief_at(&self, rev: &str) -> String {
            testkit::git(&self.dir, &["show", &format!("{rev}:.spira/product.md")])
        }

        /// The carrier's brief passes the check in its own tree.
        fn checks(&self, rev: &str) -> bool {
            let listed = testkit::git(&self.dir, &["ls-tree", "-r", "--name-only", rev]);
            let exists = |p: &str| listed.lines().any(|l| l == p);
            spira_config::brief::check(&self.brief_at(rev), &exists).is_empty()
        }
    }

    fn landed(change: impl FnOnce(&Path)) -> Upkeep {
        landed_over(BRIEF, change)
    }

    fn landed_over(brief: &str, change: impl FnOnce(&Path)) -> Upkeep {
        let dir = before();
        write(&dir, ".spira/product.md", brief);
        write(&dir, "lib/id.rs", "ids\n");
        testkit::git(&dir, &["add", "-A"]);
        testkit::git(&dir, &["commit", "-qm", "brief"]);
        let base = testkit::git(&dir, &["rev-parse", "HEAD"]);
        change(&dir);
        testkit::git(&dir, &["add", "-A"]);
        testkit::git(&dir, &["commit", "-qm", "landed"]);
        Upkeep::over(dir, base)
    }

    fn rename_cards(dir: &Path) {
        testkit::git(dir, &["mv", "web/cards.rs", "web/cards_page.rs"]);
    }

    #[test_id(t6qv1sd)]
    #[test]
    fn a_landing_that_renames_a_surfaces_file_corrects_the_brief_on_a_carrier_and_asks_nobody() {
        let up = landed(rename_cards);
        let pass = up.pass();
        assert_eq!(pass.broken, 1);
        up.act(&pass);
        assert!(up.sent.lock().unwrap().is_empty(), "no ask");
        assert!(up.store.filed.lock().unwrap().is_empty(), "no session");
        assert!(up
            .brief_at("spira/sp-carry1")
            .contains("`web/cards_page.rs`"));
        assert!(up.checks("spira/sp-carry1"));
        let message = up.at("spira/sp-carry1", "%B");
        assert!(message.contains("sp-one"), "{message}");
        assert!(
            message.contains("Was: Cards") && message.contains("Now: Cards"),
            "{message}"
        );
        assert_eq!(
            up.store.facts.lock().unwrap().as_slice(),
            ["sp-carry1 app pointer:web/cards.rs web/cards.rs"]
        );
    }

    #[test_id(t2mk8rd)]
    #[test]
    fn a_second_pass_over_the_same_head_corrects_nothing_and_files_no_second_carrier() {
        let up = landed(rename_cards);
        let first = up.pass();
        up.act(&first);
        let tip = testkit::git(&up.dir, &["rev-parse", "spira/sp-carry1"]);
        let again = up.pass();
        assert!(
            again.correction.is_none() && again.amendments.is_empty(),
            "{again:?}"
        );
        up.act(&again);
        up.act(&first);
        Carriers::at(&up.dir, &up.store)
            .run(
                "app",
                &first.head,
                &first.items,
                first.correction.as_deref().unwrap(),
            )
            .unwrap();
        assert_eq!(up.carriers(), 1);
        assert_eq!(
            testkit::git(&up.dir, &["rev-parse", "spira/sp-carry1"]),
            tip
        );
        assert!(up.sent.lock().unwrap().is_empty());
    }

    /// The judged cases: the pass hands the entry to a session, and the session's brief lands.
    fn judged(up: &Upkeep, corrected: &str) {
        let pass = up.pass();
        up.act(&pass);
        assert!(up.sent.lock().unwrap().is_empty(), "no ask");
        let filed = up.store.filed.lock().unwrap();
        assert_eq!(filed.len(), 1);
        assert!(
            filed[0].contains("## Surfaces to correct\nLanded: sp-one\n- web/cards.rs")
                && filed[0].contains("work verdict surfaces"),
            "{}",
            filed[0]
        );
        let landed = bead::steward::landed_of(&filed[0]);
        Carriers::at(&up.dir, &up.store)
            .run("app", &pass.head, &landed, corrected)
            .unwrap();
        assert_eq!(up.carriers(), 1);
        assert!(up.checks("spira/sp-carry1"));
        assert!(up.at("spira/sp-carry1", "%B").contains("Landed: sp-one"));
    }

    #[test_id(t5ha3wn)]
    #[test]
    fn a_surface_replaced_without_a_rename_is_judged_and_lands_naming_the_new_page() {
        let up = landed(|dir| {
            testkit::git(dir, &["rm", "-q", "web/cards.rs"]);
            write(dir, "web/decks.rs", "a different page altogether\n");
        });
        judged(&up, &BRIEF.replace("web/cards.rs", "web/decks.rs"));
        assert!(up.brief_at("spira/sp-carry1").contains("`web/decks.rs`"));
    }

    #[test_id(t8dz1qp)]
    #[test]
    fn a_surface_the_landing_removed_is_struck() {
        let up = landed(|dir| {
            testkit::git(dir, &["rm", "-q", "web/cards.rs"]);
        });
        let struck = BRIEF.replace("- Cards: at `/cards`, served by `web/cards.rs`\n", "");
        judged(&up, &struck);
        assert!(!up.brief_at("spira/sp-carry1").contains("Cards: at"));
    }

    #[test_id(t9bw4fx)]
    #[test]
    fn a_correction_that_would_fail_the_check_is_not_committed_and_is_asked_as_an_amendment() {
        let brief = BRIEF.replace(
            "## Conventions\nnone",
            "## Conventions\n- ids are opaque - example: `lib/id.rs`; code: `lib/id.rs`",
        );
        let up = landed_over(&brief, |dir| {
            rename_cards(dir);
            testkit::git(dir, &["rm", "-q", "lib/id.rs"]);
        });
        let pass = up.pass();
        assert!(pass.correction.is_none(), "{pass:?}");
        up.act(&pass);
        assert_eq!(up.carriers(), 0);
        let sent = up.sent.lock().unwrap();
        assert!(
            sent.iter()
                .any(|m| m.contains("Amend the brief of app: web/cards.rs")),
            "{sent:?}"
        );
    }

    #[test_id(t4re7ks)]
    #[test]
    fn a_conventions_pointer_a_landing_breaks_is_still_asked() {
        let brief = BRIEF.replace(
            "## Conventions\nnone",
            "## Conventions\n- ids are opaque - example: `lib/id.rs`; code: `lib/id.rs`",
        );
        let up = landed_over(&brief, |dir| {
            testkit::git(dir, &["mv", "lib/id.rs", "lib/ids.rs"]);
        });
        up.act(&up.pass());
        assert_eq!(up.carriers(), 0);
        let sent = up.sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("Amend the brief of app: lib/id.rs"));
    }

    #[test_id(t6zhdl3)]
    #[test]
    fn an_open_amendments_age_counts_from_when_its_ask_was_opened() {
        let dir = before();
        let base = testkit::git(&dir, &["rev-parse", "HEAD"]);
        testkit::git(&dir, &["commit", "-q", "--allow-empty", "-m", "land"]);
        let asked = Asked {
            landed: vec![Row {
                bead_id: "sp-one".into(),
                tip: None,
            }],
            seen: [("app".to_string(), base)].into_iter().collect(),
        };
        let store = store();
        store
            .facts
            .lock()
            .unwrap()
            .push("sp-ask1 app a-key -".into());
        let said = looking(&dir, &store, &Arc::default(), |at| observe(&asked, at)).unwrap();
        let snap: Snapshot = serde_json::from_str(&said).unwrap();
        assert_eq!(snap.passes[0].open[0].age_secs, 900);
    }

    #[test_id(t0nm5ye)]
    #[test]
    fn a_landing_that_adds_a_directory_the_brief_does_not_list_is_one_surface_amendment() {
        let dir = before();
        let base = testkit::git(&dir, &["rev-parse", "HEAD"]);
        write(&dir, "billing/invoice.rs", "x\n");
        testkit::git(&dir, &["add", "-A"]);
        testkit::git(&dir, &["commit", "-qm", "billing"]);
        let snap = observed(&dir, &["sp-one"], &[("app", &base)]);
        let surfaces: Vec<&Amendment> = snap.passes[0]
            .amendments
            .iter()
            .filter(|a| a.kind == "surface")
            .collect();
        assert_eq!(surfaces.len(), 1, "{:?}", snap.passes[0].amendments);
        assert!(surfaces[0]
            .text
            .as_deref()
            .unwrap()
            .contains("billing (directory): served by `billing/`"));
        let quiet = observed(
            &dir,
            &["sp-one"],
            &[("app", &testkit::git(&dir, &["rev-parse", "HEAD"]))],
        );
        assert!(
            quiet.passes.is_empty(),
            "a head already seen is not read again"
        );
    }

    #[test_id(t3cw8ja)]
    #[test]
    fn a_landing_by_the_fixer_a_departure_names_proposes_striking_it_once_its_file_is_gone() {
        let dir = before();
        let base = testkit::git(&dir, &["rev-parse", "HEAD"]);
        testkit::git(&dir, &["rm", "-q", "old/legacy.rs"]);
        testkit::git(&dir, &["commit", "-qm", "fix"]);
        let snap = observed(&dir, &["sp-fixer1"], &[("app", &base)]);
        let strike: Vec<&Amendment> = snap.passes[0]
            .amendments
            .iter()
            .filter(|a| a.kind == "departure")
            .collect();
        assert_eq!(strike.len(), 1, "{:?}", snap.passes[0].amendments);
        assert!(!strike[0].text.as_deref().unwrap().contains("old/legacy.rs"));
        let other = observed(&dir, &["sp-other"], &[("app", &base)]);
        assert!(!other.passes[0]
            .amendments
            .iter()
            .any(|a| a.kind == "departure"));
    }

    #[test_id(tx9bd4r)]
    #[test]
    fn a_landing_that_changes_nothing_the_brief_cares_about_finds_no_candidate() {
        let dir = before();
        let base = testkit::git(&dir, &["rev-parse", "HEAD"]);
        write(&dir, "web/cards.rs", "cards, edited\n");
        testkit::git(&dir, &["commit", "-qam", "edit"]);
        let snap = observed(&dir, &["sp-one"], &[("app", &base)]);
        let pass = &snap.passes[0];
        assert!(pass.amendments.is_empty() && pass.broken == 0, "{pass:?}");
        assert_eq!(
            deciders::steward_upkeep::actions(pass).len(),
            1,
            "the settle alone"
        );
    }

    #[test_id(tq5gf3m)]
    #[test]
    fn a_landing_in_spiras_repository_that_adds_a_topic_publisher_is_one_surface_amendment() {
        let dir = testkit::TempDir::new("upkeep-spira");
        testkit::git(&dir, &["init", "-q", "-b", "main"]);
        let brief = BRIEF
            .replace("`web/cards.rs`", "`base-pub/src/lib.rs`")
            .replace("old/legacy.rs", "base-pub/Cargo.toml");
        write(&dir, ".spira/product.md", &brief);
        write(&dir, "spira-runtime/src/tasks/a.rs", "pub static TASKS: &[Task] = &[\n    Task {\n        name: \"base-task\",\n        reads: Reads::Only(&[\"lifecycle/\"]),\n        plane: runtime::Plane::Work,\n        files: |_| vec![], units: |_| vec![],\n        forge: &[],\n        period: None,\n    },\n];\n");
        write(
            &dir,
            "store/schema.sql",
            "CREATE TABLE `base_table` (\n  id INT\n);\n",
        );
        write(&dir, "base-pub/src/lib.rs", "fn go() {\n    let p = Publisher::new(\"base-pub\").unwrap();\n    p.publish(Class::State, \"base/status\", &v);\n}\n");
        write(
            &dir,
            "base-pub/Cargo.toml",
            "[package]\nname = \"base-pub\"\n",
        );
        write(
            &dir,
            "base-pub/src/main.rs",
            "usage: base-pub go\nfn main() {}\n",
        );
        testkit::git(&dir, &["add", "-A"]);
        testkit::git(&dir, &["commit", "-qm", "base"]);
        let base = testkit::git(&dir, &["rev-parse", "HEAD"]);
        write(&dir, "base-pub/src/more.rs", "fn more() {\n    let p = Publisher::new(\"base-pub\").unwrap();\n    p.publish(Class::State, \"fresh/changed\", &v);\n}\n");
        testkit::git(&dir, &["add", "-A"]);
        testkit::git(&dir, &["commit", "-qm", "publisher"]);
        let asked = Asked {
            landed: vec![Row {
                bead_id: "sp-one".into(),
                tip: None,
            }],
            seen: [("app".to_string(), base)].into(),
        };
        let lc = LcClient::over(store(), true);
        let repo_of = |_: &str| Ok(Some((dir.to_path_buf(), "main".to_string())));
        let git = |at: &Path, args: &[&str]| Ok(testkit::git(at, args));
        let run = testkit::TempDir::new("upkeep-run");
        let send = |_: &str| Ok(String::new());
        let correct = |_: &Surfaces| Err("nothing to correct here".to_string());
        let said = observe(
            &asked,
            &Looking {
                lc: &lc,
                run: &run,
                home_repo: "app",
                repo_of: &repo_of,
                git: &git,
                send: &send,
                correct: &correct,
                now_secs: 1_000,
            },
        )
        .unwrap();
        let snap: Snapshot = serde_json::from_str(&said).unwrap();
        let keys: Vec<&str> = snap.passes[0]
            .amendments
            .iter()
            .map(|a| a.key.as_str())
            .collect();
        assert_eq!(keys, ["surface:topic:fresh/changed"], "{snap:?}");
        assert_eq!(
            std::fs::read_dir(run.join("upkeep")).unwrap().count(),
            0,
            "the trees it read are removed"
        );
    }

    #[test_id(tf6n2dz)]
    #[test]
    fn no_landing_path_depends_on_the_worker_or_the_deciders_that_do_the_upkeep() {
        for krate in ["queue", "landing-pass", "batcher-cut", "gate", "round-vm"] {
            let manifest = testkit::manifest_dir()
                .join("..")
                .join(krate)
                .join("Cargo.toml");
            let text = std::fs::read_to_string(&manifest).unwrap_or_default();
            for dep in ["deciders", "worker-git"] {
                assert!(
                    !text
                        .lines()
                        .any(|l| l.trim_start().starts_with(&format!("{dep} "))),
                    "{krate} depends on {dep}, which hosts the upkeep a landing must not wait on"
                );
            }
        }
    }

    fn amendment() -> Amendment {
        Amendment {
            kind: "pointer".into(),
            key: "pointer:web/cards.rs".into(),
            subject: "web/cards.rs".into(),
            why: "renamed".into(),
            text: Some("the corrected brief\n".into()),
            covers: vec!["web/cards.rs".into()],
        }
    }

    #[test_id(tm7ep2k)]
    #[test]
    fn an_amendment_is_asked_once_with_its_text_and_a_default_and_recorded_so_a_second_pass_asks_nothing(
    ) {
        let dir = before();
        let (store, sent) = (store(), Arc::new(Mutex::new(Vec::new())));
        let action = Action::Amend {
            repo: "app".into(),
            head: "h1".into(),
            item: "sp-one".into(),
            amendment: amendment(),
        };
        let sink = MetricsSink::new(None, "t", std::time::Duration::from_millis(10));
        for _ in 0..2 {
            looking(&dir, &store, &sent, |at| act(&action, at, &sink)).unwrap();
        }
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "one ask for one amendment: {sent:?}");
        let message: serde_json::Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(message["mailbox"], "operator");
        assert!(message["default"].as_str().unwrap().contains("Accept"));
        let body = message["body"].as_str().unwrap();
        assert!(body.contains("the corrected brief") && body.contains("## Default"));
        let facts = store.facts.lock().unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0], "sp-ask9 app pointer:web/cards.rs web/cards.rs");
    }

    #[test_id(tn4hy6u)]
    #[test]
    fn the_settle_keeps_the_surfaces_open_amendments_name_so_the_change_pass_covers_them() {
        let dir = before();
        let sink = MetricsSink::new(None, "t", std::time::Duration::from_millis(10));
        let pass = Pass {
            repo: "app".into(),
            head: "h1".into(),
            covers: vec!["web/cards.rs".into(), "billing/".into()],
            ..Pass::default()
        };
        looking(&dir, &store(), &Arc::default(), |at| {
            settle(&pass, at, &sink)
        })
        .unwrap();
        assert_eq!(change_pass::covered(&dir), ["web/cards.rs", "billing/"]);
        let brief = std::fs::read_to_string(dir.join(".spira/product.md")).unwrap();
        let diff = vec!["billing/invoice.rs".to_string()];
        assert!(change_pass::select(&brief, &diff, &[]).is_none());
        assert!(change_pass::select(&brief, &diff, &change_pass::covered(&dir)).is_some());
    }

    #[test_id(t7qc4yn)]
    #[test]
    fn a_failed_landing_holds_the_carrier_and_a_later_pass_lands_the_rename_on_that_one() {
        let up = landed(rename_cards);
        testkit::git(
            &up.dir,
            &["commit", "-q", "--amend", "-m", "spira: land sp-ren4me"],
        );
        std::fs::write(up.dir.join(".git/queue-down"), "").unwrap();
        let first = up.pass();
        let sink = MetricsSink::new(None, "t", std::time::Duration::from_millis(10));
        let correct = &deciders::steward_upkeep::actions(&first)[0];
        let refused = looking(&up.dir, &up.store, &up.sent, |at| act(correct, at, &sink));
        assert!(refused.unwrap_err().contains("the queue is down"));
        assert_eq!(
            std::fs::read_to_string(up.dir.join(".git/held")).unwrap(),
            "sp-carry1"
        );
        assert!(up.store.facts.lock().unwrap().is_empty());

        std::fs::remove_file(up.dir.join(".git/queue-down")).unwrap();
        let seen = first.head.clone();
        testkit::git(
            &up.dir,
            &["commit", "-q", "--allow-empty", "-m", "another landing"],
        );
        let again = up.pass_after("sp-later", &seen);
        assert_eq!(again.items, ["sp-ren4me"], "{again:?}");
        up.act(&again);
        assert!(!up.dir.join(".git/held").exists(), "released");
        assert_eq!(up.carriers(), 1);
        assert!(up
            .brief_at("spira/sp-carry1")
            .contains("`web/cards_page.rs`"));
        assert!(up.at("spira/sp-carry1", "%B").contains("Landed: sp-ren4me"));
        assert!(up.sent.lock().unwrap().is_empty());
    }

    #[test_id(t3hw9ke)]
    #[test]
    fn a_judged_entry_no_correction_reached_is_handed_over_again() {
        let up = landed(|dir| {
            testkit::git(dir, &["rm", "-q", "web/cards.rs"]);
        });
        let first = up.pass();
        up.act(&first);
        assert!(up.store.facts.lock().unwrap().is_empty());
        testkit::git(
            &up.dir,
            &["commit", "-q", "--allow-empty", "-m", "another landing"],
        );
        let again = up.pass_after("sp-later", &first.head);
        assert_eq!(again.amendments.len(), 1, "{again:?}");
        assert_eq!(again.amendments[0].kind, "surfaces");
    }

    #[test_id(t6ud2mf)]
    #[test]
    fn a_removed_surface_no_corrected_brief_could_pass_is_left_to_judge_as_an_amendment() {
        let brief = BRIEF.replace(
            "## Conventions\nnone",
            "## Conventions\n- ids are opaque - example: `lib/id.rs`; code: `lib/id.rs`",
        );
        let up = landed_over(&brief, |dir| {
            testkit::git(dir, &["rm", "-q", "web/cards.rs", "lib/id.rs"]);
        });
        let pass = up.pass();
        assert!(
            pass.amendments.iter().all(|a| a.kind == "pointer"),
            "{pass:?}"
        );
        up.act(&pass);
        let filed = up.store.filed.lock().unwrap();
        assert_eq!(filed.len(), 1);
        assert!(filed[0].contains("## To judge") && !filed[0].contains("## Surfaces to correct"));
    }
}

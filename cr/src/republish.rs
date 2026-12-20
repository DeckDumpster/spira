//! `cr republish`: each open review whose unit's files changed at the landing ref is moved to that
//! commit, and one whose unit is no longer drawn is closed.

use crate::cli::Outcome;
use crate::history;
use crate::index::Index;
use crate::ledger::{self, LedgerFile, Row};
use crate::ports::{CommitInfo, Ports, SourceTree};
use crate::record::{self, Review, State};
use crate::review::{self, Cover};
use crate::units::{self, Unit};
use margin_client::{Anchor, Source};
use std::collections::BTreeSet;

pub fn republish(ports: &Ports) -> Outcome {
    let open = match record::all(&ports.run_dir) {
        Ok(rs) => rs.into_iter().filter(|r| r.state == State::Open),
        Err(e) => return review::refuse(1, &e),
    };
    let head = match ports.tree.commit() {
        Ok(c) => c,
        Err(e) => return review::refuse(1, &e),
    };
    let mut behind = open.filter(|r| r.source_sha != head).peekable();
    let mut out = review::done(String::new());
    if behind.peek().is_none() {
        return out;
    }
    let ix = match Index::build(ports.tree.as_ref()) {
        Ok(i) => i,
        Err(e) => return review::refuse(1, &e),
    };
    let drawn = units::all(&ix);
    // One review's failure leaves it where it was, for the next landing, and stops no other.
    for r in behind {
        let number = r.number;
        let unit = drawn.iter().find(|u| u.id == r.unit.id);
        match one(r, unit, &ix, ports) {
            Ok(done) => {
                out.stdout.push_str(&done.stdout);
                out.stderr.push_str(&done.stderr);
            }
            Err(e) => {
                out.code = 1;
                out.stderr.push_str(&format!(
                    "cr: review {number:03} was not republished: {e}\n"
                ));
            }
        }
    }
    out
}

fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn paths_of(u: &Unit) -> impl Iterator<Item = &String> {
    u.files.iter().map(|f| &f.path)
}

fn one(r: Review, drawn: Option<&Unit>, ix: &Index, ports: &Ports) -> Result<Outcome, String> {
    let head = ports.tree.as_ref();
    let collection = r
        .collection
        .clone()
        .ok_or("it is open with no collection")?;
    let info = ports.margin.collection(&collection)?;
    // Published or closed in the reader and not yet recorded: what was read stays as it was read.
    if info.state != "open" {
        return Ok(review::done(String::new()));
    }
    let Some(drawn) = drawn else {
        return close_vanished(r, &collection, ports);
    };
    let paths: BTreeSet<String> = paths_of(&r.unit).chain(paths_of(drawn)).cloned().collect();
    let before = head.at(&r.source_sha)?;
    if paths.iter().all(|p| before.blob(p) == head.blob(p)) {
        return Ok(review::done(String::new()));
    }
    let number = r.number;
    let commit = head.commit()?;
    let opened = r.opened_sha.clone().unwrap_or_else(|| r.source_sha.clone());
    let all: Vec<String> = paths.iter().cloned().collect();
    let commits = since(&all, head.at(&opened)?.as_ref(), head);

    let mut shown = r.clone();
    shown.source_sha = commit.clone();
    shown.unit.files.retain(|f| head.blob(&f.path).is_some());
    let files = shown
        .unit
        .files
        .iter()
        .map(|f| {
            head.read(&f.path)
                .map(|b| (f.path.clone(), b))
                .ok_or_else(|| format!("{} is not readable at {commit}", f.path))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let dir = record::dir(&ports.run_dir, number);
    let cover: Cover = std::fs::read(dir.join("cover.json"))
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
        .map_err(|e| format!("cover.json: {e}"))?;
    let sha = r.sealed_sha256.clone().unwrap_or_default();

    let mut note = format!(
        "**Changed since it opened** at `{}`. These commits touched its files:\n\n",
        short(&opened)
    );
    for c in &commits {
        note.push_str(&format!("- `{}` {}\n", short(&c.sha), c.subject));
    }
    for f in &r.unit.files {
        if head.blob(&f.path).is_none() {
            note.push_str(&format!("\n`{}` has been removed.\n", f.path));
        }
    }
    for p in paths_of(drawn).filter(|p| !paths_of(&r.unit).any(|q| q == *p)) {
        note.push_str(&format!(
            "\n`{p}` is now part of this unit and is not shown.\n"
        ));
    }
    let body = format!(
        "{note}\n{}",
        review::cover_note(&shown, head, ix, &files, &cover, &sha, ports)
    );

    for d in &info.documents {
        let now = match head.read(&d.path) {
            Some(bytes) => String::from_utf8(bytes)
                .map_err(|_| format!("{} is not UTF-8; the reader holds text", d.path))?,
            None => String::new(),
        };
        // A rerun after a partial failure posts only what the reader does not hold yet.
        if ports.margin.document_text(&d.id, d.version)? != now {
            ports.margin.post_version(&d.id, &now)?;
        }
    }
    let source = Source {
        repository: ports.source_url.clone()?,
        commit: commit.clone(),
    };
    ports.margin.amend(&collection, &body, &source)?;
    move_ledger(number, &commit, &shown.unit, head, ports)?;
    let mut moved = r;
    moved.opened_sha = Some(opened);
    moved.source_sha = commit.clone();
    record::save(&ports.run_dir, &moved)?;
    Ok(review::done(format!(
        "review {number:03} republished at {}\n",
        short(&commit)
    )))
}

/// The commits touching `paths` that `head` holds and `opened` does not, newest first.
fn since(paths: &[String], opened: &dyn SourceTree, head: &dyn SourceTree) -> Vec<CommitInfo> {
    let had: BTreeSet<String> = history::unit_commits(paths, opened)
        .into_iter()
        .map(|c| c.sha)
        .collect();
    let mut new = history::unit_commits(paths, head);
    new.retain(|c| !had.contains(&c.sha));
    new.sort_by_key(|c| std::cmp::Reverse(c.at_ms));
    new
}

/// The review's row again, naming the blobs now under review, so that closing it counts those.
fn move_ledger(
    number: u32,
    commit: &str,
    unit: &Unit,
    head: &dyn SourceTree,
    ports: &Ports,
) -> Result<(), String> {
    let id = format!("{number:03}");
    let Some(row) = ledger::load(ports)?.latest_of(&id).cloned() else {
        return Ok(());
    };
    if row.commit == commit {
        return Ok(());
    }
    let files = unit
        .files
        .iter()
        .map(|f| LedgerFile {
            path: f.path.clone(),
            blob: head.blob(&f.path).unwrap_or_default(),
        })
        .collect();
    ledger::append(
        ports,
        &[Row {
            commit: commit.to_string(),
            files,
            ..row
        }],
    )
}

fn close_vanished(mut r: Review, collection: &str, ports: &Ports) -> Result<Outcome, String> {
    let commit = ports.tree.commit()?;
    let renamed = ports.tree.renamed_since(&r.source_sha)?;
    let mut lost: Vec<String> = Vec::new();
    for p in paths_of(&r.unit) {
        if let Some(to) = renamed.get(p) {
            lost.push(format!("{p} was renamed to {to}"));
        } else if ports.tree.blob(p).is_none() {
            lost.push(format!("{p} is gone"));
        }
    }
    let mut reason = format!(
        "unit {} is no longer drawn at {}",
        r.unit.id,
        short(&commit)
    );
    if !lost.is_empty() {
        reason = format!("{reason}: {}", lost.join(", "));
    }
    let body = format!("**Closed:** {reason}.");
    let first = r.unit.files.first().ok_or("its unit has no file")?;
    let anchor = Anchor {
        path: first.path.clone(),
        first: 1,
        last: 1,
    };
    let said = ports
        .margin
        .threads(collection)?
        .iter()
        .any(|t| t.comments.iter().any(|c| c.body == body));
    if !said {
        ports
            .margin
            .post_comment(collection, &anchor, &body, false, None)?;
    }
    r.closed_reason = Some(reason.clone());
    record::save(&ports.run_dir, &r)?;
    let closed = review::close(r.number, ports);
    if closed.code != 0 {
        return Err(closed.stderr.trim().to_string());
    }
    Ok(Outcome {
        stdout: format!("review {:03} closed: {reason}\n", r.number),
        ..closed
    })
}

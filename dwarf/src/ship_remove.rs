//! The last step of a ship-pass: a raw log goes from the run folder once every attempt in it is
//! read back from the bucket at its key with the size the scrubbed copy has, and its job has
//! settled. Anything doubtful keeps the log. Sagas are never touched.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;

use crate::ship_pass::{self, Attempt, Host, Jobs, Pass};

const REMOVED: &str = "removed";

/// Whether `<id>.log` is, or once was, in the run folder.
pub fn has_log(run: &Path, id: &str) -> bool {
    spira_config::history::home(run, id)
        .join(format!("{id}.log"))
        .exists()
        || ship_pass::load(&run.join(ship_pass::DIR).join(REMOVED)).contains(&format!("{id}.log"))
}

struct Kept(&'static str, String);

fn kept(reason: &'static str, why: impl Into<String>) -> Kept {
    Kept(reason, why.into())
}

struct Bead<'a> {
    host: &'a Host,
    id: &'a str,
    jobs: &'a Jobs<'a>,
    done: &'a HashSet<String>,
    faults: Option<Vec<crate::ship_files::Fault>>,
    stage: std::path::PathBuf,
}

impl Bead<'_> {
    fn settled(&mut self) -> Result<(), Kept> {
        match self.jobs.get(self.id) {
            Some(Ok(Some(j))) => match ship_pass::settled(&j.show) {
                Ok(true) => Ok(()),
                Ok(false) => Err(kept("not settled", "")),
                Err(e) => Err(kept("store unreadable", e)),
            },
            Some(Ok(None)) | None => Err(kept("not settled", "")),
            Some(Err(e)) => Err(kept("store unreadable", e.clone())),
        }
    }

    fn repo(&mut self) -> Result<String, Kept> {
        match self.jobs.get(self.id) {
            Some(Ok(Some(j))) => j
                .content
                .as_deref()
                .ok_or_else(|| "the store has no content for it".to_string())
                .and_then(|c| ship_pass::repo_of(c, &self.host.home_repo)),
            Some(Err(e)) => Err(e.clone()),
            _ => Err("the store has no row for it".into()),
        }
        .map_err(|e| kept("store unreadable", e))
    }

    fn fault_of(&mut self, input: &str) -> Option<(bool, String)> {
        let (host, id, stage) = (self.host, self.id, &self.stage);
        let faults = self.faults.get_or_insert_with(|| {
            let _ = std::fs::remove_dir_all(stage);
            crate::ship_files::produce(&ship_pass::files_host(host), id, stage).faults
        });
        faults
            .iter()
            .find(|f| f.file.is_empty() || f.file == input)
            .map(|f| (f.refused, f.why.clone()))
    }

    fn confirm(&mut self, a: &Attempt, first_day: &str, repo: &str) -> Result<(), Kept> {
        let kind = a.session.split_once('.').map_or("", |(_, k)| k);
        let input = if a.session.contains(".review-") {
            format!("{}.jsonl", a.session)
        } else {
            format!("{}.log", self.id)
        };
        let staged = self.stage.join(format!("{}.raw.zst", a.session));
        let fault = self.fault_of(&input);
        let Some(expect) = std::fs::metadata(&staged).ok().map(|m| m.len()) else {
            return Err(match fault {
                Some((true, why)) => kept("refused", format!("{}: {why}", a.session)),
                Some((false, why)) => kept("withheld", format!("{}: {why}", a.session)),
                None => kept("withheld", format!("{}: no scrubbed copy", a.session)),
            });
        };
        if !self.done.contains(&format!("session {}", a.session)) {
            return Err(kept("not shipped", a.session.clone()));
        }
        let day = a.day.as_deref().unwrap_or(first_day);
        let key = format!("sessions/repo={repo}/date={day}/{}/{kind}.raw.zst", self.id);
        match (self.host.size)(&key) {
            Ok(Some(n)) if n == expect => Ok(()),
            Ok(Some(n)) => Err(kept(
                "size differs",
                format!("{key} is {n}, expected {expect}"),
            )),
            Ok(None) => Err(kept("missing", key)),
            Err(e) => Err(kept("bucket unreadable", e)),
        }
    }
}

fn first_day_of(host: &Host, id: &str) -> Option<String> {
    let text = ship_pass::read_to_string(&host.run.join(format!("{id}.log"))).ok()?;
    ship_pass::attempts(&text, &host.mark, id).1
}

fn judge(bead: &mut Bead, file: &str) -> Result<(), Kept> {
    let host = bead.host;
    let id = bead.id;
    let review = file.strip_suffix(".jsonl");
    let saga = review.unwrap_or(id);
    if !host.run.join(format!("{saga}.saga")).is_file() {
        return Err(kept("no saga", ""));
    }
    bead.settled()?;
    let mut first = None;
    let sessions = match review {
        Some(s) => vec![Attempt {
            session: s.to_string(),
            finished: true,
            day: None,
        }],
        None => {
            let text = ship_pass::read_to_string(&host.run.join(file))
                .map_err(|e| kept("withheld", format!("{file}: {e}")))?;
            let (sessions, day) = ship_pass::attempts(&text, &host.mark, id);
            first = day;
            sessions
        }
    };
    if sessions.is_empty() {
        return Err(kept("not shipped", "no attempt in it"));
    }
    let Some(day) = first.or_else(|| first_day_of(host, id)) else {
        return Err(kept("not shipped", "no attempt mark, so no date"));
    };
    let repo = bead.repo()?;
    sessions
        .iter()
        .try_for_each(|a| bead.confirm(a, &day, &repo))
}

pub(crate) fn run(host: &Host, jobs: &mut Jobs, out: &mut Pass, err: &mut dyn Write) {
    let dir = host.run.join(ship_pass::DIR);
    let done = ship_pass::load(&dir.join(ship_pass::SHIPPED));
    let shipped: HashSet<&str> = done
        .iter()
        .filter_map(|l| l.strip_prefix("session "))
        .filter_map(|s| s.split('.').next())
        .collect();
    let mut logs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in std::fs::read_dir(&host.run).into_iter().flatten().flatten() {
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        let stem = name
            .strip_suffix(".log")
            .or_else(|| name.strip_suffix(".jsonl"));
        let Some(id) = stem.and_then(|s| s.split('.').next()) else {
            continue;
        };
        let own = if name.ends_with(".log") {
            stem == Some(id)
        } else {
            stem.is_some_and(|s| s.starts_with(&format!("{id}.review-")))
        };
        if own && bead::looks_like_bead_id(&host.prefix, id) && e.path().is_file() {
            logs.entry(id.to_string()).or_default().push(name);
        }
    }
    logs.retain(|id, files| {
        shipped.contains(id.as_str())
            || jobs.get(id).is_some()
            || !host.run.join(format!("{id}.saga")).is_file()
            || files.iter().any(|f| f.ends_with(".jsonl"))
    });
    let asked: Vec<String> = logs
        .iter()
        .filter(|(_, files)| {
            files.iter().any(|f| {
                let saga = f
                    .strip_suffix(".jsonl")
                    .or_else(|| f.strip_suffix(".log"))
                    .unwrap_or(f);
                host.run.join(format!("{saga}.saga")).is_file()
            })
        })
        .map(|(id, _)| id.clone())
        .collect();
    jobs.load(&asked);
    'beads: for (id, files) in logs {
        let mut bead = Bead {
            host,
            id: &id,
            jobs,
            done: &done,
            faults: None,
            stage: dir.join(ship_pass::STAGE).join(format!("{id}.rm")),
        };
        for file in files {
            if out.removed >= host.remove_per_pass || host.stop.load(Ordering::Relaxed) {
                let _ = std::fs::remove_dir_all(&bead.stage);
                break 'beads;
            }
            match judge(&mut bead, &file) {
                Ok(()) => match std::fs::remove_file(host.run.join(&file)) {
                    Ok(()) => {
                        let _ = ship_pass::record(&dir.join(REMOVED), &file);
                        out.removed += 1;
                    }
                    Err(e) => out.keep("remove failed", &file, &e.to_string(), err),
                },
                Err(Kept(reason, why)) => out.keep(reason, &file, &why, err),
            }
        }
        let _ = std::fs::remove_dir_all(&bead.stage);
    }
}

//! What a person or an actor has reserved or stopped under a run directory, as one record a
//! backup can carry to another machine, and put back there.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scoped_stop::{self, RepoStop, Reservation};

const NOT_RECORDED: &str = "not recorded";

/// A batcher pause a person set. The other pauses there lift themselves and do not travel.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Hold {
    pub repo: String,
    pub text: String,
    pub by: Option<String>,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Carried {
    pub repo_stops: Vec<RepoStop>,
    pub reservations: Vec<Reservation>,
    pub holds: Vec<Hold>,
    /// Halt and drain stamps, by file name.
    pub stamps: BTreeMap<String, String>,
    /// Records that stand and cannot be read, one line each.
    pub damaged: Vec<String>,
}

/// Written by the first `world start` of the work plane, and never removed.
pub fn started_path(run: &Path) -> PathBuf {
    run.join("world.started")
}

/// Present while a restore could not read what was stopped; only a person removes it.
pub fn refusal_path(run: &Path) -> PathBuf {
    run.join("restore-stops.refused")
}

/// Why a restore refuses to start work, or `None`.
pub fn refusal(run: &Path) -> Result<Option<String>, String> {
    let path = refusal_path(run);
    match fs::read_to_string(&path) {
        Ok(t) => Ok(Some(t.trim().to_string())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn is_stamp(name: &str) -> bool {
    name == "world.halted"
        || name == "world.draining"
        || name
            .strip_prefix("world.halted.")
            .is_some_and(|p| p != "tmp" && scoped_stop::valid_name(p))
}

/// The names in `dir`, sorted; an absent directory holds none, any other failure is an error.
fn names(dir: &Path) -> Result<Vec<String>, String> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        if let Ok(name) = entry.file_name().into_string() {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}

fn parsed<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn pause_file(run: &Path, repo: &str) -> PathBuf {
    run.join("rounds-pace").join(repo).join("pause")
}

/// What stands under `run`. A hold's setter and reason are left to [`attribute`].
pub fn capture(run: &Path) -> Result<Carried, String> {
    let mut c = Carried::default();
    let stops = scoped_stop::dir(run);
    for name in names(&stops)? {
        if !name.ends_with(".json") {
            continue;
        }
        let path = stops.join(&name);
        if name.starts_with("repo-") {
            match parsed(&path) {
                Ok(s) => c.repo_stops.push(s),
                Err(e) => c.damaged.push(e),
            }
        } else if name.starts_with("reserve-") {
            match parsed(&path) {
                Ok(r) => c.reservations.push(r),
                Err(e) => c.damaged.push(e),
            }
        }
    }
    for repo in names(&run.join("rounds-pace"))? {
        let path = pause_file(run, &repo);
        match fs::read_to_string(&path) {
            Ok(text) if text.starts_with("hold:") => c.holds.push(Hold {
                repo,
                text,
                by: None,
                reason: None,
            }),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(e) => c.damaged.push(format!("{}: {e}", path.display())),
        }
    }
    for name in names(run)?.into_iter().filter(|n| is_stamp(n)) {
        let path = run.join(&name);
        match fs::read_to_string(&path) {
            Ok(text) => {
                c.stamps.insert(name, text);
            }
            // Lifted between the listing and the read.
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => c.damaged.push(format!("{}: {e}", path.display())),
        }
    }
    Ok(c)
}

/// Who set each hold and why, from the line its setting left in `landing.log`.
pub fn attribute(run: &Path, c: &mut Carried) {
    if c.holds.is_empty() {
        return;
    }
    let log = fs::read(run.join("landing.log")).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    for h in &mut c.holds {
        let repo = format!(" repo={} by=", h.repo);
        let said = log.lines().rev().find_map(|l| {
            let rest = l.strip_prefix("QUEUE ROUND-PAUSE ")?.split_once(&repo)?.1;
            rest.split_once(" kind=hold reason=")
        });
        if let Some((by, reason)) = said {
            h.by = Some(by.to_string());
            h.reason = Some(reason.to_string());
        }
    }
}

/// One line per record, saying what the old machine did not record.
pub fn describe(c: &Carried) -> Vec<String> {
    let or_none = |v: &str| {
        if v.trim().is_empty() {
            NOT_RECORDED.to_string()
        } else {
            v.to_string()
        }
    };
    let mut out = Vec::new();
    for s in &c.repo_stops {
        out.push(format!(
            "stop {} [{}] owner={} reason={} until={}",
            s.repo,
            s.lanes.join(","),
            or_none(&s.owner),
            or_none(&s.reason),
            or_none(&s.until)
        ));
    }
    for r in &c.reservations {
        out.push(format!(
            "reservation {} owner={} reason={} until={}",
            r.bead,
            or_none(&r.owner),
            or_none(&r.reason),
            if r.until.is_empty() {
                "the bead lands"
            } else {
                &r.until
            }
        ));
    }
    for h in &c.holds {
        out.push(format!(
            "round hold {} owner={} reason={} until={NOT_RECORDED}",
            h.repo,
            h.by.as_deref().unwrap_or(NOT_RECORDED),
            h.reason.as_deref().unwrap_or(NOT_RECORDED)
        ));
    }
    for (name, text) in &c.stamps {
        let said = text.lines().collect::<Vec<_>>().join("; ");
        // A drain stamp says its own owner and end; a halt stamp has neither.
        let unsaid = if name == "world.draining" {
            String::new()
        } else {
            format!(" (owner={NOT_RECORDED} until={NOT_RECORDED})")
        };
        out.push(format!("{name}: {said}{unsaid}"));
    }
    out.extend(c.damaged.iter().map(|d| format!("UNREADABLE {d}")));
    out
}

/// The records under `run` that still say what they said in `then`, by path under `run`. The halt
/// of the whole work plane is not one of them: it is what keeps the machine stopped.
pub fn unchanged(run: &Path, then: &Carried) -> Result<Vec<PathBuf>, String> {
    let now = capture(run)?;
    let stops = scoped_stop::dir(Path::new(""));
    let mut out = Vec::new();
    for s in now
        .repo_stops
        .iter()
        .filter(|s| then.repo_stops.contains(s))
    {
        out.push(stops.join(format!("repo-{}.json", s.repo)));
    }
    for r in now
        .reservations
        .iter()
        .filter(|r| then.reservations.contains(r))
    {
        out.push(stops.join(format!("reserve-{}.json", r.bead)));
    }
    for h in &now.holds {
        if then
            .holds
            .iter()
            .any(|t| (&t.repo, &t.text) == (&h.repo, &h.text))
        {
            out.push(pause_file(Path::new(""), &h.repo));
        }
    }
    for (name, text) in &now.stamps {
        if name != "world.halted" && then.stamps.get(name) == Some(text) {
            out.push(PathBuf::from(name));
        }
    }
    Ok(out)
}

fn write_new(path: &Path, body: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("no parent directory")?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    fs::write(path, body).map_err(|e| format!("{}: {e}", path.display()))
}

fn present(path: &Path) -> Result<bool, String> {
    path.try_exists()
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Puts `c` back under `run`. Nothing standing there is lifted or overwritten: a repository
/// already stopped keeps its record and gains the carried lanes.
pub fn apply(run: &Path, c: &Carried, now: u64) -> Result<(), String> {
    for s in &c.repo_stops {
        apply_stop(run, s)?;
    }
    for r in &c.reservations {
        apply_reservation(run, r)?;
    }
    for h in &c.holds {
        apply_hold(run, h, now)?;
    }
    for (name, text) in &c.stamps {
        if !is_stamp(name) {
            return Err(format!("{name:?} is not a stamp"));
        }
        let path = run.join(name);
        if !present(&path)? {
            write_new(&path, text)?;
        }
    }
    Ok(())
}

fn apply_stop(run: &Path, s: &RepoStop) -> Result<(), String> {
    if !scoped_stop::valid_name(&s.repo) {
        return Err(format!("bad repo name {:?}", s.repo));
    }
    let path = scoped_stop::dir(run).join(format!("repo-{}.json", s.repo));
    if !present(&path)? {
        return scoped_stop::put_repo(run, s);
    }
    // A record already there that cannot be read is left for its owner.
    let Ok(mut local) = parsed::<RepoStop>(&path) else {
        return Ok(());
    };
    let before = local.lanes.len();
    for l in &s.lanes {
        if !local.lanes.contains(l) {
            local.lanes.push(l.clone());
        }
    }
    if local.lanes.len() == before {
        return Ok(());
    }
    local
        .lanes
        .sort_by_key(|l| scoped_stop::LANES.iter().position(|x| x == l));
    scoped_stop::put_repo(run, &local)
}

fn apply_reservation(run: &Path, r: &Reservation) -> Result<(), String> {
    if !scoped_stop::valid_name(&r.bead) {
        return Err(format!("bad bead id {:?}", r.bead));
    }
    let path = scoped_stop::dir(run).join(format!("reserve-{}.json", r.bead));
    if present(&path)? {
        return Ok(());
    }
    let body = serde_json::to_string_pretty(r).map_err(|e| e.to_string())?;
    write_new(&path, &body)
}

/// A pause already there that lifts itself gives way to the hold.
fn apply_hold(run: &Path, h: &Hold, now: u64) -> Result<(), String> {
    if !scoped_stop::valid_name(&h.repo) {
        return Err(format!("bad repo name {:?}", h.repo));
    }
    let path = pause_file(run, &h.repo);
    if fs::read_to_string(&path).is_ok_and(|t| t.starts_with("hold:")) {
        return Ok(());
    }
    write_new(&path, &h.text)?;
    let (Some(by), Some(reason)) = (&h.by, &h.reason) else {
        return Ok(());
    };
    let log = run.join("landing.log");
    let line = format!(
        "QUEUE ROUND-PAUSE {now} repo={} by={by} kind=hold reason={reason}",
        h.repo
    );
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .and_then(|mut f| writeln!(f, "{line}"))
        .map_err(|e| format!("{}: {e}", log.display()))
}

/// Halts the work plane and records why, so nothing starts until a person says so.
pub fn refuse(run: &Path, why: &str, at: &str) -> Result<(), String> {
    write_new(&refusal_path(run), &format!("{why}\n"))?;
    let halt = run.join("world.halted");
    if !present(&halt)? {
        write_new(&halt, &format!("{at}\nwhy: {why}\n"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqg4w04)]
    #[test]
    fn applying_adds_what_is_missing_and_leaves_what_stands() {
        let (old, new) = (
            testkit::TempDir::new("carried-old"),
            testkit::TempDir::new("carried-new"),
        );
        let (old, new) = (old.path(), new.path());
        let lanes = |l: &str| scoped_stop::parse_lanes(l).unwrap();
        scoped_stop::pause_repo(old, "a", &lanes("rounds,claims"), "them", "old", "u", 1).unwrap();
        scoped_stop::reserve(old, "sp-a", "them", "old", "", 1).unwrap();
        write_new(&pause_file(old, "a"), "hold: old\n").unwrap();
        write_new(&old.join("world.halted"), "t\nwhy: old\n").unwrap();
        scoped_stop::pause_repo(new, "a", &lanes("land"), "me", "mine", "v", 2).unwrap();
        scoped_stop::reserve(new, "sp-a", "me", "mine", "", 2).unwrap();
        write_new(&pause_file(new, "a"), "red:9").unwrap();
        write_new(&new.join("world.halted"), "t\nwhy: mine\n").unwrap();

        apply(new, &capture(old).unwrap(), 3).unwrap();

        let stop = scoped_stop::repo_stops(new).remove(0);
        assert_eq!(
            (stop.owner.as_str(), stop.lanes),
            ("me", lanes("claims,rounds,land"))
        );
        assert_eq!(scoped_stop::reservations(new)[0].owner, "me");
        assert_eq!(
            fs::read_to_string(pause_file(new, "a")).unwrap(),
            "hold: old\n",
            "a pause that lifts itself gives way to a person's hold"
        );
        assert_eq!(
            fs::read_to_string(new.join("world.halted")).unwrap(),
            "t\nwhy: mine\n"
        );
    }

    #[test_id(tgvbbtz)]
    #[test]
    fn one_damaged_record_is_named_and_not_skipped() {
        let d = testkit::TempDir::new("carried-damaged");
        write_new(&scoped_stop::dir(d.path()).join("reserve-sp-x.json"), "{").unwrap();
        let c = capture(d.path()).unwrap();
        assert_eq!(c.damaged.len(), 1, "{c:?}");
        assert!(c.damaged[0].contains("reserve-sp-x.json"), "{c:?}");
    }
}

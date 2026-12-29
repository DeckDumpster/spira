//! `dwarf tidy-run`: the one-time move of what is finished out of the run folder, and its undo.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use spira_config::history;

use crate::ship_pass::{self, Jobs, Show};

const USAGE: &str = "usage: dwarf tidy-run [--dry-run] | --undo <record>";

const HELP: &str = "\
Move what is finished out of the run folder, once, while no landing round is running.

  moved to history/<id>/   the files of an item the store has no row for, and of a finished one
                           with no session or with its session shipped and raw logs removed;
                           ship-pass moves the other finished ones as it ships them
  moved to release-logs/   release-activate-* logs
  removed                  ctx-operator.ptr.* and sweep-ops-*, which nothing reads

Every move is written to history/moves-<seconds> before it is made. Counts by kind are printed,
with the kinds of what stayed.

  --dry-run        print the counts, change nothing; may run during a landing round
  --undo <record>  move back everything that record names; removed files do not come back
  -h, --help       this text

Exit 0 done; 1 refused or something could not be judged or moved, each named; 2 usage.";

const RETIRED: [&str; 2] = ["ctx-operator.ptr.", "sweep-ops-"];
const RELEASE_LOG: &str = "release-activate-";
const RELEASE_LOGS: &str = "release-logs";

pub struct Host {
    pub run: PathBuf,
    pub queue: PathBuf,
    pub prefix: String,
    /// Seconds since the epoch, naming the record.
    pub now: u64,
}

/// A name with its item and its numbers blanked, so the counts group by kind.
fn kind(prefix: &str, name: &str) -> String {
    let name = match history::item_of(prefix, name) {
        Some(id) => name.replacen(id, "<id>", 1),
        None => name.to_string(),
    };
    let mut out = String::new();
    for word in name.split_inclusive(|c: char| !c.is_ascii_alphanumeric()) {
        let body = word.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        let number = body.len() > 1
            && body.chars().all(|c| c.is_ascii_hexdigit())
            && body.chars().any(|c| c.is_ascii_digit());
        if number || (!body.is_empty() && body.chars().all(|c| c.is_ascii_digit())) {
            out += "N";
            out += &word[body.len()..];
        } else {
            out += word;
        }
    }
    out
}

#[derive(Default)]
struct Counts(BTreeMap<(&'static str, String), usize>);

impl Counts {
    fn add(&mut self, to: &'static str, kind: String) {
        *self.0.entry((to, kind)).or_default() += 1;
    }

    fn print(&self, out: &mut dyn Write) {
        for ((to, kind), n) in &self.0 {
            let _ = writeln!(out, "{to}\t{kind}\t{n}");
        }
    }
}

/// The landing lock, held for the move; `Err` names what says a round is running.
fn hold_landing(host: &Host) -> Result<std::fs::File, String> {
    let path = host.run.join("landing.lock");
    // Gate admission and per-tree locks are not a round's: a builder's own tests hold them.
    let round: Vec<PathBuf> = hel::lock_holders::lock_files(&host.run, &host.queue)
        .into_iter()
        .filter(|p| {
            p.parent() != Some(&host.run.join("gate-admission"))
                && p.parent() != Some(&host.run.join("worktree"))
        })
        .collect();
    let held = hel::lock_holders::holders(&round);
    if let Some(h) = held.iter().find(|h| h.alive) {
        return Err(format!(
            "a landing round is running: {} holds {}",
            h.who,
            h.lock.display()
        ));
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // SAFETY: flock on a descriptor `f` keeps open.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!("a landing round is running: {}", path.display()));
    }
    Ok(f)
}

fn undo(record: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let text = match std::fs::read_to_string(record) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "dwarf tidy-run: {}: {e}", record.display());
            return 1;
        }
    };
    let (mut back, mut failed) = (0, 0);
    for (from, to) in text.lines().filter_map(|l| l.split_once('\t')) {
        let (from, to) = (Path::new(from), Path::new(to));
        if to == Path::new("removed")
            || to.symlink_metadata().is_err()
            || from.symlink_metadata().is_ok()
        {
            continue;
        }
        match std::fs::rename(to, from) {
            Ok(()) => back += 1,
            Err(e) => {
                let _ = writeln!(err, "dwarf tidy-run: {}: {e}", to.display());
                failed += 1;
            }
        }
    }
    let _ = writeln!(out, "moved back {back}");
    i32::from(failed > 0)
}

fn tidy(
    host: &Host,
    show: Show,
    dry: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool, String> {
    let _lock = if dry { None } else { Some(hold_landing(host)?) };
    let shown = |e: std::io::Error| format!("{}: {e}", host.run.display());
    let mut items: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut retired, mut release, mut other) = (vec![], vec![], vec![]);
    for e in std::fs::read_dir(&host.run).map_err(shown)? {
        let Ok(name) = e.map_err(shown)?.file_name().into_string() else {
            continue;
        };
        if RETIRED.iter().any(|p| name.starts_with(p)) {
            retired.push(name);
        } else if name.starts_with(RELEASE_LOG) {
            release.push(name);
        } else if let Some(id) = history::item_of(&host.prefix, &name) {
            items.entry(id.to_string()).or_default().push(name);
        } else {
            other.push(name);
        }
    }

    let record = history::dir(&host.run).join(format!("moves-{}", host.now));
    let mut log = None;
    if !dry {
        std::fs::create_dir_all(host.run.join(RELEASE_LOGS)).map_err(shown)?;
        std::fs::create_dir_all(history::dir(&host.run)).map_err(shown)?;
        log = Some(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&record)
                .map_err(shown)?,
        );
    }
    let mut note = |from: &Path, to: &Path| match log.as_mut() {
        Some(f) => writeln!(f, "{}\t{}", from.display(), to.display()),
        None => Ok(()),
    };
    let mut counts = Counts::default();
    let mut whole = true;

    for name in retired {
        counts.add("removed", kind(&host.prefix, &name));
        if !dry {
            let path = host.run.join(&name);
            note(&path, Path::new("removed")).map_err(shown)?;
            std::fs::remove_file(&path)
                .or_else(|_| std::fs::remove_dir_all(&path))
                .map_err(shown)?;
        }
    }
    for name in release {
        counts.add(RELEASE_LOGS, kind(&host.prefix, &name));
        if !dry {
            let (from, to) = (
                host.run.join(&name),
                host.run.join(RELEASE_LOGS).join(&name),
            );
            note(&from, &to).map_err(shown)?;
            std::fs::rename(from, to).map_err(shown)?;
        }
    }

    let shipped = ship_pass::load(&host.run.join(ship_pass::DIR).join(ship_pass::SHIPPED));
    let mut jobs = Jobs::new(show);
    jobs.load(&items.keys().cloned().collect::<Vec<_>>());
    for (id, files) in items {
        let finished = match jobs.get(&id) {
            Some(Ok(Some(j))) => ship_pass::settled(&j.show).map(|done| {
                done && (!history::has_session(&files)
                    || shipped.contains(&format!("job {id}")) && !history::has_raw_log(&id, &files))
            }),
            Some(Err(e)) => Err(e.clone()),
            Some(Ok(None)) | None => Ok(true),
        };
        let finished = match finished {
            Ok(f) => {
                f && !(history::has_holder_record(&files)
                    && strand::probe::holder_alive(&host.run, &id))
            }
            Err(e) => {
                let _ = writeln!(err, "dwarf tidy-run: {id}: kept, not judged: {e}");
                whole = false;
                false
            }
        };
        if !finished {
            other.extend(files);
            continue;
        }
        for name in &files {
            counts.add("history", kind(&host.prefix, name));
            let to = history::dir(&host.run).join(&id).join(name);
            note(&host.run.join(name), &to).map_err(shown)?;
        }
        if !dry {
            if let Err(e) = history::retire(&host.run, &id, &files) {
                let _ = writeln!(err, "dwarf tidy-run: {id}: {e}");
                whole = false;
            }
        }
    }
    for name in other {
        counts.add("stayed", kind(&host.prefix, &name));
    }
    counts.print(out);
    if !dry {
        let _ = writeln!(out, "undo: dwarf tidy-run --undo {}", record.display());
    }
    Ok(whole)
}

/// The verb: returns its exit code.
pub fn run(
    args: &[String],
    host: impl FnOnce() -> Result<Host, String>,
    show: Show,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let dry = match args.as_slice() {
        ["-h" | "--help"] => {
            let _ = writeln!(out, "{USAGE}\n\n{HELP}");
            return 0;
        }
        ["--undo", record] => {
            let record = Path::new(record);
            return match host().and_then(|h| hold_landing(&h)) {
                Ok(_lock) => undo(record, out, err),
                Err(e) => {
                    let _ = writeln!(err, "dwarf tidy-run: {e}");
                    1
                }
            };
        }
        [] => false,
        ["--dry-run"] => true,
        _ => {
            let _ = writeln!(err, "{USAGE}");
            return 2;
        }
    };
    match host().and_then(|h| tidy(&h, show, dry, out, err)) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            let _ = writeln!(err, "dwarf tidy-run: {e}");
            1
        }
    }
}

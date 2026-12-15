//! Sorts a name clash by who put the system entry there: an entry a clean worker of the same
//! executor carries makes the release invalid; any other executable is this worker's own.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// One release executable that has the name of an entry in a system directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clash {
    pub sub: &'static str,
    pub name: String,
    pub system: PathBuf,
}

impl std::fmt::Display for Clash {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{}/{} shadows {}",
            self.sub,
            self.name,
            self.system.display()
        )
    }
}

/// Where a clean worker of this executor records what it carries, rooted at `root`.
#[derive(Debug, Clone)]
pub struct CleanWorker {
    pub root: PathBuf,
    /// The package manager's per-package file lists (`*.list`).
    pub package_lists: PathBuf,
    /// The OS's update-alternatives records, one file a name.
    pub alternatives: PathBuf,
    /// The entries the executor's image recipe adds, one path a line.
    pub image_entries: PathBuf,
}

impl CleanWorker {
    pub fn on_host(image_entries: PathBuf) -> CleanWorker {
        let dpkg = Path::new(system_paths::VAR_LIB).join("dpkg");
        CleanWorker {
            root: PathBuf::from(system_paths::ROOT),
            package_lists: dpkg.join("info"),
            alternatives: dpkg.join("alternatives"),
            image_entries,
        }
    }

    fn key(&self, path: &Path) -> Option<String> {
        let rel = path.strip_prefix(&self.root).ok()?;
        Some(rel.to_string_lossy().trim_start_matches('/').to_string())
    }

    /// Every system path a clean worker has, root-relative; Err names what could not be read.
    fn carried(&self) -> Result<BTreeSet<String>, String> {
        let mut out = BTreeSet::new();
        let lists = fs::read_dir(&self.package_lists)
            .map_err(|e| format!("{}: {e}", self.package_lists.display()))?;
        let mut read = 0;
        for f in lists.flatten().map(|e| e.path()) {
            if f.extension().is_some_and(|x| x == "list") {
                let text = fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
                out.extend(text.lines().map(norm));
                read += 1;
            }
        }
        if read == 0 {
            return Err(format!(
                "{} holds no package file list",
                self.package_lists.display()
            ));
        }
        let records = fs::read_dir(&self.alternatives)
            .map_err(|e| format!("{}: {e}", self.alternatives.display()))?;
        for f in records.flatten().map(|e| e.path()) {
            let text = fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
            out.extend(alternative_links(&text).map(|l| norm(&l)));
        }
        let image = fs::read_to_string(&self.image_entries)
            .map_err(|e| format!("{}: {e}", self.image_entries.display()))?;
        out.extend(image.lines().filter(|l| !l.trim().is_empty()).map(norm));
        Ok(out)
    }
}

fn norm(line: &str) -> String {
    line.trim().trim_start_matches('/').to_string()
}

/// The master and secondary link paths of one dpkg alternatives record.
fn alternative_links(record: &str) -> impl Iterator<Item = String> + '_ {
    let mut lines = record.lines().skip(1);
    let master = lines.next().map(str::to_string);
    let rest: Vec<String> = lines
        .take_while(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    master
        .into_iter()
        .chain(rest.into_iter().skip(1).step_by(2))
}

/// Clashes split by cause.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sorted {
    pub candidate: Vec<Clash>,
    pub host: Vec<Clash>,
}

/// Sorts `clashes` by whether a clean worker carries the system entry. The merged-`/usr` alias
/// of a directory is tried too, since package lists name the real directory.
pub fn sort(clashes: Vec<Clash>, clean: &CleanWorker) -> Result<Sorted, String> {
    let carried = clean.carried()?;
    let mut out = Sorted::default();
    for c in clashes {
        let real = c
            .system
            .parent()
            .and_then(|d| fs::canonicalize(d).ok())
            .map(|d| d.join(&c.name));
        let seen = [Some(c.system.clone()), real]
            .into_iter()
            .flatten()
            .filter_map(|p| clean.key(&p))
            .any(|k| carried.contains(&k));
        if seen {
            out.candidate.push(c);
        } else {
            out.host.push(c);
        }
    }
    Ok(out)
}

/// What a refused packaging was, as the one value the caller exits from.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub why: String,
    /// True only when every clash was this worker's own: a clean worker would accept the tip.
    pub host_conflict: bool,
}

impl Refusal {
    /// The exit `release build` ends with for this refusal.
    pub fn exit(&self) -> u8 {
        if self.host_conflict {
            crate::HOST_CONFLICT_EXIT
        } else {
            1
        }
    }
}

impl From<String> for Refusal {
    fn from(why: String) -> Refusal {
        Refusal {
            why,
            host_conflict: false,
        }
    }
}

impl From<Refusal> for String {
    fn from(r: Refusal) -> String {
        r.why
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

fn join(cs: &[Clash]) -> String {
    cs.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// The refusal for `clashes` of release `sha`; `clean` is the baseline the caller was given.
pub fn refusal(sha: &str, clashes: Vec<Clash>, clean: Option<&CleanWorker>) -> Refusal {
    let Some(clean) = clean else {
        return Refusal::from(format!(
            "{sha} would shadow system commands: {}",
            join(&clashes)
        ));
    };
    match sort(clashes.clone(), clean) {
        Err(why) => Refusal::from(format!(
            "{sha} would shadow system commands (the baseline of what a clean worker carries could not be read, so every clash is the candidate's: {why}): {}",
            join(&clashes)
        )),
        Ok(s) if s.host.is_empty() => Refusal::from(format!(
            "{sha} would shadow system commands a clean worker carries: {}",
            join(&s.candidate)
        )),
        Ok(s) if s.candidate.is_empty() => Refusal {
            why: format!(
                "{sha} is refused by this worker's own executables, which a clean worker of its executor does not carry (the host's conflict, not the candidate's): {}",
                join(&s.host)
            ),
            host_conflict: true,
        },
        Ok(s) => Refusal::from(format!(
            "{sha} would shadow system commands a clean worker carries: {}; and this worker's own executables, which it does not: {}",
            join(&s.candidate),
            join(&s.host)
        )),
    }
}

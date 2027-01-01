//! What cargo built into a program, read from its fingerprints, in the layout of cargo before
//! 1.100 (`.fingerprint/`, outputs in `deps/`) or since (`build/<package>/<unit>/`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::{dep_info_inputs, modified};

pub(crate) struct Linked {
    /// Each file a unit read, with the oldest stamp of a unit that read it: cargo calls a unit
    /// stale when a file it read is newer than its stamp.
    pub reads: BTreeMap<PathBuf, SystemTime>,
    /// Each library linked into the program, with its build time.
    pub libraries: Vec<(SystemTime, PathBuf)>,
}

struct Unit {
    fingerprint: PathBuf,
    /// Its own output directory, listed only for a unit the walk visits.
    out: PathBuf,
    /// Its outputs in the shared `deps/`.
    shared: Vec<PathBuf>,
}

impl Unit {
    fn outputs(&self) -> Vec<PathBuf> {
        entries(self.out.clone())
            .chain(self.shared.iter().cloned())
            .collect()
    }
}

fn entries(dir: PathBuf) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}

fn extension_is(path: &Path, want: &str) -> bool {
    path.extension().is_some_and(|x| x == want)
}

fn units(profile: &Path) -> Vec<Unit> {
    let mut deps: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for path in entries(profile.join("deps")) {
        let stem = path.file_stem().and_then(|s| s.to_str());
        if let Some((_, hash)) = stem.and_then(|s| s.rsplit_once('-')) {
            deps.entry(hash.to_string()).or_default().push(path);
        }
    }
    let flat = entries(profile.join(".fingerprint")).map(|fingerprint| {
        let name = fingerprint.file_name().unwrap_or_default();
        let hash = name.to_str().and_then(|n| n.rsplit_once('-'));
        Unit {
            // A build script is compiled into `build/`, not `deps/`.
            out: profile.join("build").join(name),
            shared: hash
                .and_then(|(_, h)| deps.get(h))
                .cloned()
                .unwrap_or_default(),
            fingerprint,
        }
    });
    let split = entries(profile.join("build"))
        .flat_map(entries)
        .map(|unit| Unit {
            fingerprint: unit.join("fingerprint"),
            out: unit.join("out"),
            shared: Vec::new(),
        });
    flat.chain(split).collect()
}

/// A unit's fingerprint hash as cargo writes it: the bytes of a u64, least significant first.
fn hash_in(file: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    Some(u64::from_str_radix(text.trim(), 16).ok()?.swap_bytes())
}

/// Every unit by its fingerprint hash, with the hash of the one `bin` is a hard link to.
struct Graph<'a> {
    by_hash: HashMap<u64, (&'a Unit, PathBuf)>,
    top: u64,
}

fn graph<'a>(units: &'a [Unit], bin: &Path, name: &str) -> Option<Graph<'a>> {
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let uplifted = id(bin)?;
    let top_stem = format!("bin-{name}");
    let mut by_hash = HashMap::new();
    let mut top = None;
    for unit in units {
        for json in entries(unit.fingerprint.clone()).filter(|p| extension_is(p, "json")) {
            let Some(hash) = hash_in(&json.with_extension("")) else {
                continue;
            };
            if json.file_stem().is_some_and(|s| *s == *top_stem)
                && unit.outputs().iter().any(|o| id(o) == Some(uplifted))
            {
                top = Some(hash);
            }
            by_hash.insert(hash, (unit, json));
        }
    }
    Some(Graph { by_hash, top: top? })
}

/// Lowers each file the unit read to the unit's stamp; None where it cannot be told.
fn record_reads(
    root: &Path,
    unit: &Unit,
    outputs: &[PathBuf],
    json: &Path,
    reads: &mut BTreeMap<PathBuf, SystemTime>,
) -> Option<()> {
    let stem = json.file_stem()?.to_str()?;
    let stamp = modified(&unit.fingerprint.join(format!("dep-{stem}")))?;
    let mut dep_infos = outputs.iter().filter(|o| extension_is(o, "d")).peekable();
    dep_infos.peek()?;
    for dep_info in dep_infos {
        let text = std::fs::read_to_string(dep_info).ok()?;
        for input in dep_info_inputs(root, &text) {
            let oldest = reads.entry(input).or_insert(stamp);
            *oldest = stamp.min(*oldest);
        }
    }
    Some(())
}

/// What cargo built into `bin`, the binary target `name`; None where it cannot be followed whole.
pub(crate) fn linked(root: &Path, bin: &Path, name: &str) -> Option<Linked> {
    let units = units(bin.parent()?);
    let graph = graph(&units, bin, name)?;
    let mut found = Linked {
        reads: BTreeMap::new(),
        libraries: Vec::new(),
    };
    let mut seen = BTreeSet::new();
    let mut next = vec![(graph.top, true)];
    while let Some((hash, in_program)) = next.pop() {
        if !seen.insert((hash, in_program)) {
            continue;
        }
        let (unit, json) = graph.by_hash.get(&hash)?;
        let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(json).ok()?).ok()?;
        let outputs = unit.outputs();
        let mut locals = doc.get("local")?.as_array()?.iter();
        // A build script's run reads no source of its own through rustc.
        if locals.any(|l| l.get("CheckDepInfo").is_some()) {
            record_reads(root, unit, &outputs, json, &mut found.reads)?;
        }
        // Only an rlib is linked: a build script and a proc macro run at build time.
        let rlibs: Vec<&PathBuf> = outputs.iter().filter(|o| extension_is(o, "rlib")).collect();
        let linked_here = hash == graph.top || (in_program && !rlibs.is_empty());
        if linked_here {
            for rlib in rlibs {
                found.libraries.push((modified(rlib)?, rlib.clone()));
            }
        }
        for dep in doc.get("deps")?.as_array()? {
            next.push((dep.get(3)?.as_u64()?, linked_here));
        }
    }
    Some(found)
}

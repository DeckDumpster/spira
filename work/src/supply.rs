//! Crates a box lacks, put into the host's crate cache, which the box and its checks mount
//! read-only. The host fetches them with `cargo fetch` on a manifest of its own naming only crates
//! and versions: cargo verifies each against the registry's checksum before it writes it, and a
//! fetch runs no build script.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use spira_config::toolbox::Toolbox;
use testenv::confined::git;

const FETCH_SECS: u64 = 600;
/// Bounds all of a box start's fetches together, so that the session is told what is missing.
const LOCKED_SECS: u64 = 600;
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// What to do about a crate the host cannot supply.
pub const ASK: &str = "Ask with `work blocked`, naming the crate and this reason. Do not work around it: no substitute written by hand and no other crate in its place.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitSource {
    /// Repository URL without `git+`, query (`?...`) or fragment (`#...`).
    url: String,
    /// Full commit hash (40 or 64 hex digits) from `#<rev>`.
    rev: String,
}

impl GitSource {
    fn lock_source(&self) -> String {
        format!("git+{}?rev={}#{}", self.url, self.rev, self.rev)
    }
}

/// Parses a `Cargo.lock` `git+<url>[?<query>]#<rev>` source pinned to a full commit hash.
fn git_source(source: &str) -> Option<GitSource> {
    let rest = source.strip_prefix("git+")?;
    let (before_hash, rev) = rest.split_once('#')?;
    if !matches!(rev.len(), 40 | 64) || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let url = before_hash.split_once('?').map_or(before_hash, |(u, _)| u);
    let valid_url = !url.is_empty()
        && url.contains("://")
        && url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\' | b'#'));
    valid_url.then(|| GitSource {
        url: url.to_string(),
        rev: rev.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    name: String,
    version: String,
    features: Vec<String>,
    /// Off for a lock's crates: each one its features bring is in the lock by name.
    defaults: bool,
    git: Option<GitSource>,
}

impl Wanted {
    fn lock_source(&self) -> String {
        match &self.git {
            Some(g) => g.lock_source(),
            None => CRATES_IO.to_string(),
        }
    }
}

impl std::fmt::Display for Wanted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

/// The refusal naming `what` and why.
pub fn refused(what: &str, why: &str) -> String {
    format!("cannot supply {what}: {why}\n{ASK}")
}

/// Whether `word` is only letters, digits and `extra`, so it can be written into a manifest.
fn plain(word: &str, extra: &str) -> bool {
    !word.is_empty()
        && word.len() <= 64
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

fn wanted(
    name: &str,
    version: &str,
    features: Vec<String>,
    defaults: bool,
    git: Option<GitSource>,
) -> Option<Wanted> {
    let named = plain(name, "-_")
        && plain(version, ".+-")
        && version.starts_with(|c: char| c.is_ascii_digit())
        && features.iter().all(|f| plain(f, "-_+."));
    named.then(|| Wanted {
        name: name.to_string(),
        version: version.to_string(),
        features,
        defaults,
        git,
    })
}

/// `<name>@<version> [--features a,b]`.
pub fn parse(args: &[String]) -> Result<Wanted, String> {
    let (spec, features) = match args {
        [spec] => (spec, ""),
        [spec, flag, features] if flag == "--features" => (spec, features.as_str()),
        _ => {
            return Err("usage: work crates --add <name>@<version> [--features a,b]".to_string());
        }
    };
    let features = features
        .split(',')
        .filter(|f| !f.is_empty())
        .map(String::from)
        .collect();
    spec.split_once('@')
        .and_then(|(name, version)| wanted(name, version, features, true, None))
        .ok_or_else(|| {
            refused(
                spec,
                "only a crate of crates.io, named with a version, can be supplied",
            )
        })
}

fn manifest(crates: &[Wanted]) -> String {
    let mut text = "[package]\nname = \"spira-supply\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\
                    [lib]\npath = \"lib.rs\"\n[workspace]\n[dependencies]\n"
        .to_string();
    for (i, c) in crates.iter().enumerate() {
        // A whole version is that version; `1.2` is the newest that requirement allows.
        let core = c.version.split(['-', '+']).next().unwrap_or_default();
        let exact = if core.split('.').count() == 3 {
            "="
        } else {
            ""
        };
        let features: Vec<String> = c.features.iter().map(|f| format!("\"{f}\"")).collect();
        let git = match &c.git {
            Some(g) => format!(
                ", git = {}, rev = {}",
                toml::Value::String(g.url.clone()),
                toml::Value::String(g.rev.clone()),
            ),
            None => String::new(),
        };
        text.push_str(&format!(
            "d{i} = {{ package = \"{}\", version = \"{exact}{}\"{git}, features = [{}], default-features = {} }}\n",
            c.name,
            c.version,
            features.join(", "),
            c.defaults
        ));
    }
    text
}

/// One package entry carried from a branch's `Cargo.lock` into the synthetic fetch lockfile,
/// so Cargo honors its pinned versions, pinned git commits, and already-locked yanked crates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Locked {
    wanted: Wanted,
    checksum: Option<String>,
    dependencies: Vec<String>,
}

fn rewrite_dep(
    dep: &str,
    known_names: &BTreeSet<&str>,
    known_sources: &BTreeSet<(&str, String)>,
) -> Option<String> {
    let name = dep.split_whitespace().next()?;
    if !known_names.contains(name) {
        return None;
    }
    let Some((prefix, rest)) = dep.split_once(" (") else {
        return Some(dep.to_string());
    };
    let src = rest.strip_suffix(')')?;
    let canonical = if src.starts_with("git+") {
        git_source(src)?.lock_source()
    } else {
        src.to_string()
    };
    known_sources
        .contains(&(name, canonical.clone()))
        .then(|| format!("{prefix} ({canonical})"))
}

fn lockfile(crates: &[Wanted], locked: &[Locked]) -> String {
    let mut text =
        "version = 4\n\n[[package]]\nname = \"spira-supply\"\nversion = \"0.0.0\"\n".to_string();
    if !crates.is_empty() {
        text.push_str("dependencies = [\n");
        for c in crates {
            let dep = format!("{} {} ({})", c.name, c.version, c.lock_source());
            text.push_str(&format!(" {},\n", toml::Value::String(dep)));
        }
        text.push_str("]\n");
    }
    let known_names: BTreeSet<&str> = locked.iter().map(|l| l.wanted.name.as_str()).collect();
    let known_sources: BTreeSet<(&str, String)> = locked
        .iter()
        .map(|l| (l.wanted.name.as_str(), l.wanted.lock_source()))
        .collect();
    for entry in locked {
        text.push_str(&format!(
            "\n[[package]]\nname = \"{}\"\nversion = \"{}\"\nsource = {}\n",
            entry.wanted.name,
            entry.wanted.version,
            toml::Value::String(entry.wanted.lock_source()),
        ));
        if let Some(sum) = &entry.checksum {
            text.push_str(&format!("checksum = \"{sum}\"\n"));
        }
        let deps: Vec<String> = entry
            .dependencies
            .iter()
            .filter_map(|d| rewrite_dep(d, &known_names, &known_sources))
            .collect();
        if !deps.is_empty() {
            text.push_str("dependencies = [\n");
            for dep in deps {
                text.push_str(&format!(" {},\n", toml::Value::String(dep)));
            }
            text.push_str("]\n");
        }
    }
    text
}

/// The host's cargo, on the toolbox's toolchain and cache, in a directory of its own outside every
/// tree, so that it reads no configuration but the host's.
pub fn fetch(tools: &Toolbox, crates: &[Wanted]) -> Result<(), String> {
    run_fetch(tools, crates, None, false, FETCH_SECS)
}

/// `offline`, it succeeds only when the host already holds every one of them in the active
/// crates.io registry cache. With `locked`, Cargo also reads a synthetic `Cargo.lock` carrying the
/// branch lockfile's crates.io pins.
fn run_fetch(
    tools: &Toolbox,
    crates: &[Wanted],
    locked: Option<&[Locked]>,
    offline: bool,
    secs: u64,
) -> Result<(), String> {
    let set = |k: &str| tools.env.iter().find(|(key, _)| key == k).map(|(_, v)| v);
    let path = set("PATH").ok_or("the box's toolbox names no PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(path).collect();
    let cargo = crate::trusted::resolve("cargo", &dirs)
        .ok_or_else(|| format!("there is no cargo on the host (looked in {path})"))?;
    let dir = std::env::temp_dir().join(format!("spira-supply-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let said = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir(&dir).map_err(said)?;
    let ran = std::fs::write(dir.join("Cargo.toml"), manifest(crates))
        .and_then(|()| std::fs::write(dir.join("lib.rs"), ""))
        .and_then(|()| match locked {
            Some(entries) => std::fs::write(dir.join("Cargo.lock"), lockfile(crates, entries)),
            None => Ok(()),
        })
        .and_then(|()| {
            let mut command = spira_config::bounded::bounded_for(&cargo, &secs.to_string());
            command
                .arg("fetch")
                .current_dir(&dir)
                .env_clear()
                .env("PATH", path)
                .env("HOME", tools.cargo_home.parent().unwrap_or(&dir))
                .env("CARGO_HOME", &tools.cargo_home)
                .env("CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS", "fallback")
                .env("CARGO_NET_OFFLINE", offline.to_string());
            if let Some(rustup) = set("RUSTUP_HOME") {
                command.env("RUSTUP_HOME", rustup);
            }
            command.output()
        })
        .map_err(said);
    let _ = std::fs::remove_dir_all(&dir);
    let out = ran?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "`cargo fetch` failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Whether the cache of a registry other than crates.io holds this crate's file.
fn held(cargo_home: &Path, name: &str, version: &str) -> bool {
    let file = format!("{name}-{version}.crate");
    std::fs::read_dir(cargo_home.join("registry/cache"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|r| {
            !r.file_name()
                .to_string_lossy()
                .starts_with("index.crates.io-")
        })
        .any(|registry| registry.path().join(&file).is_file())
}

/// A crate nothing can supply, and why.
type Cannot = (String, String);
/// `(name, version, source)` of git dependencies pinned in `Cargo.lock` on the landing ref or
/// where the branch forked from it.
type AllowedGit = BTreeSet<(String, String, String)>;

fn cargo_locks(tree: &Path, rev: &str) -> Result<Vec<String>, String> {
    let listed = git(
        tree,
        &[],
        &["ls-tree", "-r", "--full-tree", "--name-only", "-z", rev],
    )?;
    Ok(listed
        .split('\0')
        .filter(|p| Path::new(p).file_name().is_some_and(|n| n == "Cargo.lock"))
        .map(str::to_string)
        .collect())
}

/// Git dependencies pinned to a commit in `Cargo.lock` on `landed` or at `merge-base(landed, HEAD)`.
/// Empty when no landing ref is known, so nothing from a branch's own choosing is ever fetched.
fn allowed_git(tree: &Path, landed: Option<&str>) -> AllowedGit {
    let Some(landed) = landed else {
        return AllowedGit::new();
    };
    let mut revs = vec![landed.to_string()];
    if let Ok(fork) = git(tree, &[], &["merge-base", landed, "HEAD"]) {
        if !fork.is_empty() && fork != landed {
            revs.push(fork);
        }
    }
    let mut allowed = AllowedGit::new();
    for rev in revs {
        let Ok(paths) = cargo_locks(tree, &rev) else {
            continue;
        };
        for path in paths {
            let Ok(text) = git(tree, &[], &["cat-file", "blob", &format!("{rev}:{path}")]) else {
                continue;
            };
            let Ok(lock) = text.parse::<toml::Table>() else {
                continue;
            };
            for package in lock
                .get("package")
                .and_then(|p| p.as_array())
                .into_iter()
                .flatten()
            {
                let field = |k: &str| package.get(k).and_then(|v| v.as_str());
                if let (Some(name), Some(version), Some(source)) =
                    (field("name"), field("version"), field("source"))
                {
                    if git_source(source).is_some() {
                        allowed.insert((name.to_string(), version.to_string(), source.to_string()));
                    }
                }
            }
        }
    }
    allowed
}

/// Of the crates `lock` names: those to fetch (crates.io and allowed pinned git dependencies,
/// with their lock metadata), and each that nothing can supply, with why.
fn missing(
    lock: &str,
    cargo_home: &Path,
    allowed: &AllowedGit,
) -> Result<(Vec<Locked>, Vec<Cannot>), String> {
    let lock: toml::Table = lock.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let (mut fetch, mut cannot): (Vec<Locked>, Vec<Cannot>) = (Vec::new(), Vec::new());
    let mut push_locked = |entry: Locked| {
        let src = entry.wanted.lock_source();
        if let Some(existing) = fetch.iter_mut().find(|e| {
            e.wanted.name == entry.wanted.name
                && e.wanted.version == entry.wanted.version
                && e.wanted.lock_source() == src
        }) {
            if existing.checksum.is_none() {
                existing.checksum = entry.checksum;
            }
            for dep in entry.dependencies {
                if !existing.dependencies.contains(&dep) {
                    existing.dependencies.push(dep);
                }
            }
        } else {
            fetch.push(entry);
        }
    };
    let packages = lock.get("package").and_then(|p| p.as_array());
    for package in packages.into_iter().flatten() {
        let field = |k: &str| package.get(k).and_then(|v| v.as_str());
        // With no source it is a path of the tree's own.
        let (Some(name), Some(version), Some(source)) =
            (field("name"), field("version"), field("source"))
        else {
            continue;
        };
        let crate_ = format!("{name}@{version}");
        let deps = || {
            package
                .get("dependencies")
                .and_then(|d| d.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        };
        if source.starts_with("git+") {
            match git_source(source) {
                None => cannot.push((
                    crate_,
                    format!("it is a git dependency not pinned to a commit ({source})"),
                )),
                Some(_)
                    if !allowed.contains(&(
                        name.to_string(),
                        version.to_string(),
                        source.to_string(),
                    )) =>
                {
                    cannot.push((
                        crate_,
                        format!("it is a git dependency not pinned on the landing ref ({source})"),
                    ));
                }
                Some(g) => match wanted(name, version, Vec::new(), false, Some(g)) {
                    Some(w) => push_locked(Locked {
                        wanted: w,
                        checksum: None,
                        dependencies: deps(),
                    }),
                    None => cannot.push((crate_, "its name or version cannot be read".to_string())),
                },
            }
        } else if source != CRATES_IO {
            if !held(cargo_home, name, version) {
                let why =
                    format!("it is from another registry ({source}) and this machine lacks it");
                cannot.push((crate_, why));
            }
        } else if let Some(w) = wanted(name, version, Vec::new(), false, None) {
            let checksum = field("checksum")
                .filter(|s| plain(s, ""))
                .map(str::to_string);
            push_locked(Locked {
                wanted: w,
                checksum,
                dependencies: deps(),
            });
        } else {
            cannot.push((crate_, "its name or version cannot be read".to_string()));
        }
    }
    Ok((fetch, cannot))
}

/// Supplies what the lock files committed at `tree`'s HEAD name and the host lacks. Git
/// dependencies are supplied only when pinned to a commit in a lock file on `landed` or where
/// `HEAD` forked from it. `Err` says which could not be.
pub fn locked(tools: &Toolbox, tree: &Path, landed: Option<&str>) -> Result<(), String> {
    let paths = cargo_locks(tree, "HEAD")?;
    let allowed = allowed_git(tree, landed);
    let until = Instant::now() + Duration::from_secs(LOCKED_SECS);
    let left = || until.saturating_duration_since(Instant::now()).as_secs();
    let mut cannot: Vec<Cannot> = Vec::new();
    let mut failed_keys: BTreeSet<(String, String)> = BTreeSet::new();
    let record = |cannot: &mut Vec<Cannot>, more: Vec<Cannot>| {
        for (what, why) in more {
            if !cannot.iter().any(|(w, r)| w == &what && r == &why) {
                cannot.push((what, why));
            }
        }
    };
    for path in paths {
        let text = git(tree, &[], &["cat-file", "blob", &format!("HEAD:{path}")])?;
        // Each lockfile is resolved on its own with its pinned entries so patch versions from
        // separate lockfiles do not collide and locked yanked crates stay allowed.
        match missing(&text, &tools.cargo_home, &allowed) {
            Ok((entries, c)) => {
                record(&mut cannot, c);
                let want: Vec<Wanted> = entries
                    .iter()
                    .map(|e| e.wanted.clone())
                    .filter(|w| !failed_keys.contains(&(w.to_string(), w.lock_source())))
                    .collect();
                let failed = supply(tools, want, &entries, left);
                for (w, _) in &failed {
                    failed_keys.insert((w.to_string(), w.lock_source()));
                }
                record(
                    &mut cannot,
                    failed
                        .into_iter()
                        .map(|(w, why)| (w.to_string(), why))
                        .collect(),
                );
            }
            Err(e) => record(&mut cannot, vec![(path, format!("it cannot be read: {e}"))]),
        }
    }
    if cannot.is_empty() {
        return Ok(());
    }
    let each: Vec<String> = cannot
        .iter()
        .map(|(what, why)| format!("cannot supply {what}: {why}"))
        .collect();
    Err(format!("{}\n{ASK}", each.join("\n")))
}

/// Fetches what of `want` the host lacks: all at once, and if that fails one at a time, to say
/// which could not be.
fn supply(
    tools: &Toolbox,
    want: Vec<Wanted>,
    entries: &[Locked],
    left: impl Fn() -> u64,
) -> Vec<(Wanted, String)> {
    supply_with(want, left, |crates, offline, secs| {
        run_fetch(tools, crates, Some(entries), offline, secs)
    })
}

fn supply_with(
    want: Vec<Wanted>,
    left: impl Fn() -> u64,
    mut fetch: impl FnMut(&[Wanted], bool, u64) -> Result<(), String>,
) -> Vec<(Wanted, String)> {
    let mut tried = |crates: &[Wanted]| match left() {
        // `timeout 0` would be no limit at all.
        0 => Err(format!("not fetched within {LOCKED_SECS} seconds")),
        secs => fetch(crates, true, secs).or_else(|_| match left() {
            0 => Err(format!("not fetched within {LOCKED_SECS} seconds")),
            secs => fetch(crates, false, secs),
        }),
    };
    if want.is_empty() || tried(&want).is_ok() {
        return Vec::new();
    }
    want.into_iter()
        .filter_map(|one| {
            let why = tried(std::slice::from_ref(&one)).err()?;
            Some((one, why))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|w| w.to_string()).collect()
    }

    #[test_id(tcrs4n1)]
    #[test]
    fn only_a_named_version_can_reach_the_manifest() {
        let w = parse(&words(&["axum@0.8.4", "--features", "ws,macros"])).unwrap();
        let text = manifest(std::slice::from_ref(&w));
        assert!(text.contains("version = \"=0.8.4\""), "{text}");
        assert!(text.contains("features = [\"ws\", \"macros\"]"), "{text}");
        let newest = manifest(&[parse(&words(&["axum@0.8"])).unwrap()]);
        assert!(newest.contains("version = \"0.8\""), "{newest}");
        for bad in [
            "axum",
            "axum@git+https://x",
            "a\"b@1",
            "axum@1\" }",
            "../x@1",
        ] {
            let why = parse(&words(&[bad])).unwrap_err();
            assert!(why.contains(bad) && why.contains("work blocked"), "{why}");
        }
    }

    #[test_id(tcrs4n2)]
    #[test]
    fn a_lock_names_what_the_host_lacks_and_what_nothing_can_supply() {
        let home = testkit::TempDir::new("supply-held");
        std::fs::create_dir_all(home.join("registry/cache/other-1")).unwrap();
        std::fs::write(home.join("registry/cache/other-1/mine-1.0.0.crate"), "").unwrap();
        let sha = "a".repeat(40);
        let landed_src = format!("git+https://example.invalid/kit?tag=v0.2.0#{sha}");
        let landed_bare_src = format!("git+https://example.invalid/kit#{sha}");
        let branch_src = format!("git+https://example.invalid/other#{sha}");
        let package = |name: &str, source: &str| {
            format!("[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\n{source}\n")
        };
        let public = format!(
            "[[package]]\nname = \"public\"\nversion = \"1.0.0\"\nsource = \"{CRATES_IO}\"\n\
             checksum = \"{}\"\ndependencies = [\"helper 1.0.0\", \"branch-git 1.0.0\"]\n",
            "a".repeat(64)
        );
        let landed_git = format!(
            "[[package]]\nname = \"landed-git\"\nversion = \"1.0.0\"\nsource = \"{landed_src}\"\n\
             dependencies = [\"helper 1.0.0\", \"landed-inner 1.0.0 ({landed_src})\"]\n"
        );
        // Same crate and pinned commit referenced under a second ref kind collapses into one
        // synthetic lockfile package with merged dependencies.
        let landed_git_dup = format!(
            "[[package]]\nname = \"landed-git\"\nversion = \"1.0.0\"\nsource = \"{landed_bare_src}\"\n\
             dependencies = [\"public 1.0.0\"]\n"
        );
        let lock = [
            package("own", ""),
            package("mine", "source = \"registry+https://other\""),
            package("theirs", "source = \"registry+https://other\""),
            package("unpinned", "source = \"git+https://x#0\""),
            package("branch-git", &format!("source = \"{branch_src}\"")),
            landed_git,
            landed_git_dup,
            package("landed-inner", &format!("source = \"{landed_src}\"")),
            public,
            package("helper", &format!("source = \"{CRATES_IO}\"")),
        ]
        .concat();
        let allowed = AllowedGit::from([
            ("landed-git".into(), "1.0.0".into(), landed_src.clone()),
            ("landed-git".into(), "1.0.0".into(), landed_bare_src),
            ("landed-inner".into(), "1.0.0".into(), landed_src),
        ]);
        let (fetch, cannot) = missing(&lock, home.path(), &allowed).unwrap();
        let git_wanted = |name: &str| {
            wanted(
                name,
                "1.0.0",
                Vec::new(),
                false,
                Some(GitSource {
                    url: "https://example.invalid/kit".into(),
                    rev: sha.clone(),
                }),
            )
            .unwrap()
        };
        let names: Vec<Wanted> = fetch.iter().map(|e| e.wanted.clone()).collect();
        assert_eq!(
            names,
            [
                git_wanted("landed-git"),
                git_wanted("landed-inner"),
                wanted("public", "1.0.0", Vec::new(), false, None).unwrap(),
                wanted("helper", "1.0.0", Vec::new(), false, None).unwrap(),
            ]
        );
        let rendered_manifest = manifest(&names);
        assert!(
            rendered_manifest.contains(&format!(
                "git = \"https://example.invalid/kit\", rev = \"{sha}\""
            )),
            "{rendered_manifest}"
        );
        let rendered = lockfile(&names, &fetch);
        assert_eq!(
            rendered.matches("name = \"landed-git\"").count(),
            1,
            "{rendered}"
        );
        assert!(rendered.contains("\"public 1.0.0\""), "{rendered}");
        assert!(
            rendered.contains(&format!("checksum = \"{}\"", "a".repeat(64))),
            "{rendered}"
        );
        assert!(rendered.contains("\"helper 1.0.0\""), "{rendered}");
        assert!(
            rendered.contains(&format!(
                "\"landed-inner 1.0.0 (git+https://example.invalid/kit?rev={sha}#{sha})\""
            )),
            "{rendered}"
        );
        assert!(!rendered.contains("\"branch-git 1.0.0\""), "{rendered}");
        let cannot_names: Vec<&str> = cannot.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(
            cannot_names,
            ["theirs@1.0.0", "unpinned@1.0.0", "branch-git@1.0.0"]
        );
        assert!(cannot[1].1.contains("not pinned to a commit"), "{cannot:?}");
        assert!(
            cannot[2].1.contains("not pinned on the landing ref"),
            "{cannot:?}"
        );
    }

    #[test_id(tcrs4n3)]
    #[test]
    fn supply_stops_at_its_deadline_without_running_offline_cargo() {
        let want = vec![wanted("public", "1.0.0", Vec::new(), false, None).unwrap()];
        let mut calls = 0;
        let cannot = supply_with(
            want.clone(),
            || 0,
            |_, _, _| {
                calls += 1;
                Ok(())
            },
        );
        assert_eq!(calls, 0);
        assert_eq!(cannot.len(), 1);
        assert_eq!(cannot[0].0.to_string(), "public@1.0.0");
        assert!(
            cannot[0].1.contains("not fetched within"),
            "{}",
            cannot[0].1
        );

        let mut seen = Vec::new();
        let ok = supply_with(
            want,
            || 42,
            |_, offline, secs| {
                seen.push((offline, secs));
                if offline {
                    Err("miss".into())
                } else {
                    Ok(())
                }
            },
        );
        assert!(ok.is_empty());
        assert_eq!(seen, [(true, 42), (false, 42)]);
    }
}

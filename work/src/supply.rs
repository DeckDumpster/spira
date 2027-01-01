//! Crates a box lacks, put into the host's crate cache, which the box and its checks mount
//! read-only. The host fetches them with `cargo fetch` on a manifest of its own naming only crates
//! and versions: cargo verifies each against the registry's checksum before it writes it, and a
//! fetch runs no build script.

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
pub struct Wanted {
    name: String,
    version: String,
    features: Vec<String>,
    /// Off for a lock's crates: each one its features bring is in the lock by name.
    defaults: bool,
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

fn wanted(name: &str, version: &str, features: Vec<String>, defaults: bool) -> Option<Wanted> {
    let named = plain(name, "-_")
        && plain(version, ".+-")
        && version.starts_with(|c: char| c.is_ascii_digit())
        && features.iter().all(|f| plain(f, "-_+."));
    named.then(|| Wanted {
        name: name.to_string(),
        version: version.to_string(),
        features,
        defaults,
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
        .and_then(|(name, version)| wanted(name, version, features, true))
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
        text.push_str(&format!(
            "d{i} = {{ package = \"{}\", version = \"{exact}{}\", features = [{}], default-features = {} }}\n",
            c.name,
            c.version,
            features.join(", "),
            c.defaults
        ));
    }
    text
}

/// The host's cargo, on the toolbox's toolchain and cache, in a directory of its own outside every
/// tree, so that it reads no configuration but the host's.
pub fn fetch(tools: &Toolbox, crates: &[Wanted]) -> Result<(), String> {
    run_fetch(tools, crates, false, FETCH_SECS)
}

/// `offline`, it succeeds only when the host already holds every one of them.
fn run_fetch(tools: &Toolbox, crates: &[Wanted], offline: bool, secs: u64) -> Result<(), String> {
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

/// Whether `cargo_home` already holds the crate both compressed and unpacked (`.cargo-ok`), so
/// an offline box with a read-only cache can build it without another fetch.
fn cached_unpacked(cargo_home: &Path, name: &str, version: &str) -> bool {
    let stem = format!("{name}-{version}");
    let file = format!("{stem}.crate");
    let src_root = cargo_home.join("registry/src");
    std::fs::read_dir(cargo_home.join("registry/cache"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|registry| {
            registry.path().join(&file).is_file()
                && src_root
                    .join(registry.file_name())
                    .join(&stem)
                    .join(".cargo-ok")
                    .is_file()
        })
}

/// A crate nothing can supply, and why.
type Cannot = (String, String);

/// Of the crates `lock` names: those of crates.io the host lacks, and each that nothing can
/// supply, with why.
fn missing(lock: &str, cargo_home: &Path) -> Result<(Vec<Wanted>, Vec<Cannot>), String> {
    let lock: toml::Table = lock.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let (mut fetch, mut cannot) = (Vec::new(), Vec::new());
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
        if source.starts_with("git+") {
            cannot.push((crate_, format!("it is a git dependency ({source})")));
        } else if source != CRATES_IO {
            if !held(cargo_home, name, version) {
                let why =
                    format!("it is from another registry ({source}) and this machine lacks it");
                cannot.push((crate_, why));
            }
        } else if let Some(w) = wanted(name, version, Vec::new(), false) {
            if !cached_unpacked(cargo_home, name, version) {
                fetch.push(w);
            }
        } else {
            cannot.push((crate_, "its name or version cannot be read".to_string()));
        }
    }
    Ok((fetch, cannot))
}

/// Supplies what the lock files committed at `tree`'s HEAD name and the host lacks. `Err` says
/// which could not be.
pub fn locked(tools: &Toolbox, tree: &Path) -> Result<(), String> {
    let at = |args: &[&str]| git(tree, &[], args);
    let listed = at(&["ls-tree", "-r", "--full-tree", "--name-only", "-z", "HEAD"])?;
    let until = Instant::now() + Duration::from_secs(LOCKED_SECS);
    let left = || until.saturating_duration_since(Instant::now()).as_secs();
    let mut cannot: Vec<Cannot> = Vec::new();
    let record = |cannot: &mut Vec<Cannot>, more: Vec<Cannot>| {
        for (what, why) in more {
            if !cannot.iter().any(|(seen, _)| seen == &what) {
                cannot.push((what, why));
            }
        }
    };
    for path in listed
        .split('\0')
        .filter(|p| Path::new(p).file_name().is_some_and(|n| n == "Cargo.lock"))
    {
        let text = at(&["cat-file", "blob", &format!("HEAD:{path}")])?;
        // Each lockfile is resolved on its own so patch versions from separate lockfiles do not
        // collide in one synthetic manifest.
        match missing(&text, &tools.cargo_home) {
            Ok((want, c)) => {
                record(&mut cannot, c);
                let want: Vec<Wanted> = want
                    .into_iter()
                    .filter(|w| !cannot.iter().any(|(seen, _)| seen == &w.to_string()))
                    .collect();
                record(&mut cannot, supply(tools, want, &left));
            }
            Err(e) => record(
                &mut cannot,
                vec![(path.to_string(), format!("it cannot be read: {e}"))],
            ),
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
fn supply(tools: &Toolbox, want: Vec<Wanted>, left: impl Fn() -> u64) -> Vec<Cannot> {
    let tried = |crates: &[Wanted]| match left() {
        // `timeout 0` would be no limit at all.
        0 => Err(format!("not fetched within {LOCKED_SECS} seconds")),
        secs => run_fetch(tools, crates, true, secs).or_else(|_| match left() {
            0 => Err(format!("not fetched within {LOCKED_SECS} seconds")),
            secs => run_fetch(tools, crates, false, secs),
        }),
    };
    if want.is_empty() || tried(&want).is_ok() {
        return Vec::new();
    }
    want.iter()
        .filter_map(|one| {
            let why = tried(std::slice::from_ref(one)).err()?;
            Some((one.to_string(), why))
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
        std::fs::create_dir_all(home.join("registry/cache/index.crates.io-1")).unwrap();
        std::fs::write(
            home.join("registry/cache/index.crates.io-1/ready-1.0.0.crate"),
            "",
        )
        .unwrap();
        std::fs::create_dir_all(home.join("registry/src/index.crates.io-1/ready-1.0.0")).unwrap();
        std::fs::write(
            home.join("registry/src/index.crates.io-1/ready-1.0.0/.cargo-ok"),
            "{\"v\":1}",
        )
        .unwrap();
        // Compressed only: not unpacked, so still needed.
        std::fs::write(
            home.join("registry/cache/index.crates.io-1/packed-1.0.0.crate"),
            "",
        )
        .unwrap();
        let package = |name: &str, source: &str| {
            format!("[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\n{source}\n")
        };
        let lock = [
            package("own", ""),
            package("mine", "source = \"registry+https://other\""),
            package("theirs", "source = \"registry+https://other\""),
            package("pinned", "source = \"git+https://x#0\""),
            package("ready", &format!("source = \"{CRATES_IO}\"")),
            package("packed", &format!("source = \"{CRATES_IO}\"")),
            package("public", &format!("source = \"{CRATES_IO}\"")),
        ]
        .concat();
        let (fetch, cannot) = missing(&lock, home.path()).unwrap();
        assert_eq!(
            fetch,
            [
                wanted("packed", "1.0.0", Vec::new(), false).unwrap(),
                wanted("public", "1.0.0", Vec::new(), false).unwrap(),
            ]
        );
        let cannot: Vec<&str> = cannot.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(cannot, ["theirs@1.0.0", "pinned@1.0.0"]);
    }

    #[test_id(tcrs4n3)]
    #[test]
    fn supply_stops_at_its_deadline_without_running_offline_cargo() {
        let want = vec![wanted("public", "1.0.0", Vec::new(), false).unwrap()];
        let cannot = supply(&Toolbox::default(), want, || 0);
        assert_eq!(cannot.len(), 1);
        assert_eq!(cannot[0].0, "public@1.0.0");
        assert!(
            cannot[0].1.contains("not fetched within"),
            "{}",
            cannot[0].1
        );
    }
}

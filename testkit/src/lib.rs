//! Test scaffolding shared across the workspace. Contract: DESIGN.md.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod acl;
pub mod broker;
pub mod cargo_fixture;
#[path = "../tests/support/clock_relay.rs"]
pub mod clock_relay;
pub mod config_fixture;
#[path = "../tests/support/filing_store.rs"]
pub mod filing_store;
#[path = "../tests/support/held_lane.rs"]
pub mod held_lane;
#[path = "../tests/support/lc_store.rs"]
pub mod lc_store;
mod linked;
pub mod registry;
pub mod round_site;
#[cfg(target_os = "linux")]
pub mod scaling;
pub mod scenarios;
mod source_text;
pub mod stall;
pub use source_text::{rejoined_calls, unwrapped_source};
pub use spira_test_support::{
    alive, await_file, env_read, gone, gone_in, manifest_dir, write_exe, write_exe_answering,
    ChildGuard, Deadline, EnvGuard, EnvReadGuard, Signal, TempDir,
};

thread_local! {
    static ENV_EDITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A loopback address and port no port-0 bind is given and no other call in this process shares:
/// the address comes from the process id, the port from a counter below the ephemeral range,
/// skipping any port something else already holds on that address (a wildcard listener included).
pub fn own_loopback() -> std::net::SocketAddr {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(2525);
    let pid = std::process::id();
    loop {
        let port = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(port < 30000, "own_loopback found no free port below 30000");
        let at = std::net::SocketAddr::from((
            [127, (pid >> 16) as u8, (pid >> 8) as u8, pid as u8],
            port,
        ));
        if std::net::TcpListener::bind(at).is_ok() {
            return at;
        }
    }
}

/// How many times this thread has called [`env`]: the witness that code under test edited no
/// environment, unaffected by other tests' threads.
pub fn env_edits() -> usize {
    ENV_EDITS.with(|c| c.get())
}

/// Hold the environment lock, then set (`Some`) or unset (`None`) each key.
pub fn env(edits: &[(&str, Option<&str>)]) -> EnvGuard {
    ENV_EDITS.with(|c| c.set(c.get() + 1));
    spira_test_support::env(edits)
}

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub use spira_test_support::git;
pub use spira_test_support::shared::{pidfd, readable};

/// [`git`] with the committer date, which also dates a reflog entry, at `epoch` seconds.
pub fn git_at(dir: &Path, epoch: u64, args: &[&str]) -> String {
    spira_test_support::shared::git_with(
        dir,
        args,
        &[("GIT_COMMITTER_DATE", format!("@{epoch} +0000"))],
    )
}

/// Backdates what `repo`'s recent git writes touched under `.git`. A key built on
/// `spira_config::git_refs::refs_digest` moves once more as a recent write settles in real time;
/// this makes the write settled now, so a test comparing keys does not depend on its own speed.
/// `.git` must be a directory.
pub fn settle_git_refs(repo: &Path) {
    for name in ["refs", "HEAD", "packed-refs", "worktrees"] {
        backdate_recent(&repo.join(".git").join(name));
    }
}

fn backdate_recent(path: &Path) {
    let m = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => panic!("stat {}: {e}", path.display()),
    };
    if m.is_dir() {
        for e in std::fs::read_dir(path).expect("list a ref directory") {
            backdate_recent(&e.expect("a ref directory entry").path());
        }
    }
    let (written, back) = (
        m.modified().expect("mtime"),
        std::time::Duration::from_secs(60),
    );
    if written > SystemTime::now() - back / 2 {
        // clock-safe: file mtimes are real time, and nothing waits on this
        std::fs::File::open(path)
            .and_then(|f| f.set_modified(written - back))
            .expect("backdate a ref path");
    }
}

/// What a git read did to `repo`'s index while `file`'s cached stat data was stale.
#[derive(Debug, PartialEq, Eq)]
pub struct IndexTouch {
    pub took_lock: bool,
    pub rewrote_index: bool,
}

/// Moves tracked `file`'s mtime back, so the index's stat data for it is stale, then runs `read`.
/// The lock is seen through inotify, so one created and removed within `read` still counts. A Mac
/// tells of no file that has gone again, so there any change to what `.git` holds counts as it.
pub fn index_touch_by(repo: &Path, file: &str, read: impl FnOnce()) -> IndexTouch {
    let f = std::fs::File::options()
        .write(true)
        .open(repo.join(file))
        .expect("open the file to age");
    let aged = f.metadata().and_then(|m| m.modified()).expect("mtime")
        - std::time::Duration::from_secs(3600);
    f.set_modified(aged).expect("age the file");
    let index = repo.join(".git/index");
    let state = || {
        (
            std::fs::metadata(&index).expect("stat index").ino(),
            std::fs::read(&index).expect("read index"),
        )
    };
    let before = state();
    let git = repo.join(".git");
    let mut events = file_watch::Inotify::init().expect("inotify");
    let mask = file_watch::WatchMask::CREATE | file_watch::WatchMask::DELETE;
    events.watches().add(&git, mask).expect("watch .git");
    let entries_changed = || std::fs::metadata(&git).and_then(|m| m.modified());
    let entries_before = entries_changed().expect("stat .git");
    read();
    let entries_moved = entries_changed().expect("stat .git") != entries_before;
    // Events come in order, so all of `read`'s are in once this file's is.
    let last = git.join("testkit-read-done");
    std::fs::write(&last, "").expect("mark the end of the read");
    let mut took_lock = cfg!(target_os = "macos") && entries_moved;
    let mut done = false;
    let mut buf = [0u8; 4096];
    while !done {
        for ev in events.read_events_blocking(&mut buf).expect("inotify read") {
            took_lock |= ev.name.is_some_and(|n| n == "index.lock");
            done |= ev.name == last.file_name();
        }
    }
    std::fs::remove_file(&last).expect("remove the mark");
    IndexTouch {
        took_lock,
        rewrote_index: state() != before,
    }
}

/// How often each file or directory at or under `roots` was opened while `read` ran, by this
/// process or any it started. Counted through inotify, so an open of a missing file is none.
#[cfg(target_os = "linux")]
pub fn opens_under(
    roots: &[PathBuf],
    read: impl FnOnce(),
) -> std::collections::BTreeMap<PathBuf, usize> {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    // SAFETY: the fd is checked, then owned by `events`.
    let mut events = unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        assert!(
            fd >= 0,
            "inotify_init1: {}",
            std::io::Error::last_os_error()
        );
        std::fs::File::from_raw_fd(fd)
    };
    let mut watched = std::collections::HashMap::new();
    let mut dirs = roots.to_vec();
    while let Some(dir) = dirs.pop() {
        let entries =
            std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("list {}: {e}", dir.display()));
        dirs.extend(
            entries
                .map(|e| e.expect("an entry"))
                .filter(|e| e.file_type().expect("its type").is_dir())
                .map(|e| e.path()),
        );
        watched.insert(dir, 0);
    }
    // Added after the listing above, so the walk that places the watches is not counted.
    let watched: std::collections::HashMap<i32, PathBuf> = watched
        .into_keys()
        .map(|dir| {
            let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).expect("path");
            // The close mask keeps two opens in a row from being merged into one event.
            // SAFETY: `c` is NUL-terminated and outlives the call.
            let wd = unsafe {
                libc::inotify_add_watch(
                    events.as_raw_fd(),
                    c.as_ptr(),
                    libc::IN_OPEN | libc::IN_CLOSE_NOWRITE,
                )
            };
            assert!(
                wd >= 0,
                "inotify_add_watch {}: {}",
                dir.display(),
                std::io::Error::last_os_error()
            );
            (wd, dir)
        })
        .collect();
    read();
    let mut opened = std::collections::BTreeMap::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match events.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return opened,
            Err(e) => panic!("inotify read: {e}"),
        };
        let mut at = 0;
        while at < n {
            let field = |i: usize| {
                u32::from_ne_bytes(buf[at + i..at + i + 4].try_into().expect("four bytes"))
            };
            let (wd, mask, len) = (field(0) as i32, field(4), field(12) as usize);
            assert_eq!(mask & libc::IN_Q_OVERFLOW, 0, "inotify dropped events");
            let name: Vec<u8> = buf[at + 16..at + 16 + len]
                .iter()
                .copied()
                .take_while(|b| *b != 0)
                .collect();
            if mask & libc::IN_OPEN != 0 {
                let dir = &watched[&wd];
                let path = if name.is_empty() {
                    dir.clone()
                } else {
                    dir.join(std::ffi::OsString::from_vec(name))
                };
                *opened.entry(path).or_insert(0) += 1;
            }
            at += 16 + len;
        }
    }
}

/// A repo where `main` declares `f merge=union` and holds one side's edit of `f`, `b` holds
/// the other side's, and the checked-out branch (`stale`) carries no attributes. `b` merges
/// onto `main` clean only when the merge reads attributes from `main`'s tree.
pub fn union_repo(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    let p = d.path();
    let commit = |file: &str, body: &str| {
        std::fs::write(p.join(file), body).unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", file]);
    };
    git(p, &["init", "-q", "-b", "stale"]);
    commit("keep", "x\n");
    git(p, &["checkout", "-q", "-b", "main"]);
    commit(".gitattributes", "f merge=union\n");
    commit("f", "base\n");
    git(p, &["checkout", "-q", "-b", "a", "main"]);
    commit("f", "base\nfrom a\n");
    git(p, &["checkout", "-q", "-b", "b", "main"]);
    commit("f", "base\nfrom b\n");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--ff-only", "a"]);
    git(p, &["checkout", "-q", "stale"]);
    d
}

/// Whether one of the agent's `Bash(<pattern>)` rules in `tools` admits `command`; `*` is any run.
pub fn bash_allows<S: AsRef<str>>(tools: &[S], command: &str) -> bool {
    fn glob(pattern: &str, text: &str) -> bool {
        match pattern.split_once('*') {
            None => pattern == text,
            Some((head, tail)) => text.strip_prefix(head).is_some_and(|rest| {
                (0..=rest.len()).any(|at| rest.is_char_boundary(at) && glob(tail, &rest[at..]))
            }),
        }
    }
    tools
        .iter()
        .filter_map(|t| t.as_ref().strip_prefix("Bash(")?.strip_suffix(')'))
        .any(|pattern| glob(pattern, command))
}

/// Where the built binary `name` sits relative to a test executable in `<profile>/deps/`, or since
/// cargo 1.100 in `<profile>/build/<package>/<unit>/out/`.
fn bin_beside(test_exe: &Path, name: &str) -> PathBuf {
    let deps = test_exe
        .parent()
        .filter(|d| d.file_name() == Some(OsStr::new("deps")))
        .and_then(Path::parent);
    let split = || {
        let mut above = test_exe.ancestors().skip(4);
        let build = above.next().and_then(Path::file_name);
        above.next().filter(|_| build == Some(OsStr::new("build")))
    };
    let profile = deps.or_else(split);
    let profile = profile.unwrap_or_else(|| {
        panic!(
            "the test executable {} is under neither <profile>/deps nor <profile>/build/<package>/<unit>/out",
            test_exe.display()
        )
    });
    profile.join(name)
}

/// The built binary `name`, beside the running test executable (`<target>/<profile>/<name>`),
/// found from `current_exe` at run time. `CARGO_BIN_EXE_*` is deliberately not read: cargo
/// and nextest differ on it, and there is one way to find the binary.
///
/// A binary that is neither the crate's own nor built by a package in its
/// `[package.metadata.spira] test-bins` is refused, because nothing builds it for the test, and so is one cargo would rebuild: a source
/// changed after the unit that read it was compiled, or a linked library newer than the program.
pub fn bin_exe(name: &str) -> PathBuf {
    let dir = manifest_dir();
    if let Err(why) = declared_bin(&dir, name) {
        panic!("{why}");
    }
    built_beside(&dir, &std::env::current_exe().expect("current_exe"), name)
}

/// Runs `<name> --verbs` with an empty environment and requires it to list every word of
/// `dispatched`, saying nothing else and writing nothing.
pub fn assert_states_verbs(name: &str, dispatched: &str) {
    let dir = TempDir::new("states-verbs");
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let o = std::process::Command::new(bin_exe(name))
        .arg("--verbs")
        .env_clear()
        .current_dir(dir.path())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!((o.status.code(), err.as_ref()), (Some(0), ""));
    let said = String::from_utf8(o.stdout).unwrap();
    let listed: Vec<&str> = said.lines().collect();
    for verb in dispatched.split_whitespace() {
        assert!(listed.contains(&verb), "{verb} is not listed:\n{said}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

fn read_manifest(dir: &Path, name: &str) -> Result<toml::Value, String> {
    let manifest = dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest)
        .map_err(|e| format!("binary {name}: cannot read {}: {e}", manifest.display()))?;
    text.parse()
        .map_err(|e| format!("binary {name}: {} is not TOML: {e}", manifest.display()))
}

fn package_name(doc: &toml::Value) -> Option<&str> {
    doc.get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
}

/// Whether the crate at `dir` has a `[[bin]]` or `src/bin` target called `name`.
fn names_bin_target(dir: &Path, doc: &toml::Value, name: &str) -> bool {
    doc.get("bin").and_then(|b| b.as_array()).is_some_and(|b| {
        b.iter()
            .any(|b| b.get("name").and_then(|n| n.as_str()) == Some(name))
    }) || std::fs::read_dir(dir.join("src/bin"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let p = e.path();
            p.file_stem().and_then(|s| s.to_str()) == Some(name)
                && (p.is_dir() || p.extension().is_some_and(|x| x == "rs"))
        })
}

fn declared_bin(manifest_dir: &Path, name: &str) -> Result<(), String> {
    let manifest = manifest_dir.join("Cargo.toml");
    let doc = read_manifest(manifest_dir, name)?;
    if package_name(&doc) == Some(name) || names_bin_target(manifest_dir, &doc, name) {
        return Ok(());
    }
    let (_, package, _) = building_member(manifest_dir, name)?;
    let declared = doc
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.get("spira"))
        .and_then(|s| s.get("test-bins"))
        .and_then(|t| t.as_array())
        .is_some_and(|t| t.iter().any(|t| t.as_str() == Some(package.as_str())));
    if declared {
        Ok(())
    } else {
        Err(format!(
            "binary {name} is neither built by this crate nor declared: add {package:?}, the package that builds it, to `test-bins` under `[package.metadata.spira]` in {}",
            manifest.display()
        ))
    }
}

/// [`bin_exe`] with the crate and the test executable named, and without the declaration check.
pub fn built_beside(manifest_dir: &Path, test_exe: &Path, name: &str) -> PathBuf {
    let bin = bin_beside(test_exe, name);
    assert!(
        bin.is_file(),
        "binary {name} is not built at {}: build it with cargo before running this test",
        bin.display()
    );
    if let Some(why) = staleness(manifest_dir, &bin, name) {
        let test = std::thread::current()
            .name()
            .unwrap_or("<test name>")
            .to_string();
        panic!("{why}, or run the test through `testenv --tests {test} <branch>`");
    }
    bin
}

/// [`stale_why`], judged once per binary per process.
fn staleness(manifest_dir: &Path, bin: &Path, name: &str) -> Option<String> {
    static SEEN: Mutex<BTreeMap<PathBuf, Option<String>>> = Mutex::new(BTreeMap::new());
    let seen = || SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(verdict) = seen().get(bin) {
        return verdict.clone();
    }
    let verdict = stale_why(manifest_dir, bin, name);
    seen().insert(bin.to_path_buf(), verdict.clone());
    verdict
}

/// Why cargo would rebuild `bin`; None when it would not. Reads files only, and
/// panics or refuses where it cannot tell, since a pass would run the binary unchecked.
fn stale_why(manifest_dir: &Path, bin: &Path, name: &str) -> Option<String> {
    let (root, package, dir) =
        building_member(manifest_dir, name).unwrap_or_else(|why| panic!("{why}"));
    let built = modified(bin).unwrap_or_else(|| {
        panic!(
            "binary {name}: cannot read the build time of {}",
            bin.display()
        )
    });
    let crates = build_inputs(&dir, name);
    let members = crates
        .iter()
        .map(|c| (c.package.clone(), c.dir.clone()))
        .collect();
    if let Some(linked) = linked::linked(&root, bin, name, &members) {
        return linked_why(&linked, &crates, bin, &package, built);
    }
    // The units cannot be followed, so the binary's own time stands in for their stamps.
    let newer: Vec<(SystemTime, usize, &PathBuf)> = crates
        .iter()
        .enumerate()
        .flat_map(|(i, c)| c.files.iter().map(move |f| (i, f)))
        .filter_map(|(i, f)| Some((modified(f)?, i, f)))
        .filter(|(changed, ..)| *changed > built)
        .collect();
    if newer.is_empty() {
        return None;
    }
    // cargo does not relink for a file it left out of the binary (a cfg(test) module, a manifest
    // edit), so only what its dep-info lists can make the binary stale.
    let (compiled, unknown, judged_by) = compiled_inputs(&root, bin, name, &crates);
    let head = |changed: SystemTime, file: &Path| {
        format!(
            "binary {name} at {} was built {} and {} changed after it ({})",
            bin.display(),
            utc(built),
            file.display(),
            utc(changed)
        )
    };
    let provenance = provenance(bin, &package, &judged_by);
    if let Some((changed, _, file)) = newer.iter().filter(|(.., f)| compiled.contains(*f)).max() {
        return Some(format!(
            "{}: rebuild it with `cargo build -p {package} --bins`{provenance}",
            head(*changed, file)
        ));
    }
    let (changed, _, file) = newer.iter().filter(|(_, i, _)| unknown.contains(i)).max()?;
    let missing: Vec<&str> = unknown
        .iter()
        .map(|i| crates[*i].package.as_str())
        .collect();
    let profile = match bin
        .parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
    {
        Some("debug") | None => "dev",
        Some(profile) => profile,
    };
    // A rebuild alone relinks nothing here, so cargo never rewrites the lost dep-info.
    let clean: String = missing.iter().map(|p| format!(" -p {p}")).collect();
    Some(format!(
        "{}, and cargo left no dep-info for {} to say whether it is compiled in, so the binary cannot be judged: \
         run `cargo clean --profile {profile}{clean}`, then `cargo build -p {package} --bins` under that profile{provenance}",
        head(*changed, file),
        missing.join(", ")
    ))
}

/// Which member built `bin`, where, and what the verdict was reached from.
fn provenance(bin: &Path, package: &str, judged_by: &str) -> String {
    format!(
        " [the binary is member {package}'s, built into the `{}` target dir {}; judged by {judged_by}]",
        bin.parent()
            .and_then(Path::file_name)
            .and_then(OsStr::to_str)
            .unwrap_or("?"),
        bin.parent().unwrap_or(bin).display(),
    )
}

/// cargo's own rule over the units `bin` was built from: a build newer than the program, or a
/// file newer than the stamp of the unit that read it.
fn linked_why(
    linked: &linked::Linked,
    crates: &[CrateInputs],
    bin: &Path,
    package: &str,
    built: SystemTime,
) -> Option<String> {
    let why = |since: String| {
        format!(
            "binary {name} at {} was built {} and {since}: rebuild it with `cargo build -p {package} --bins`{}",
            bin.display(),
            utc(built),
            provenance(bin, package, "cargo's fingerprints"),
            name = bin.file_name().and_then(OsStr::to_str).unwrap_or("?"),
        )
    };
    if let Some((at, output)) = linked.built.iter().filter(|(at, _)| *at > built).max() {
        return Some(why(format!(
            "{}, which cargo built it from, was built after it ({})",
            output.display(),
            utc(*at)
        )));
    }
    let (changed, file, stamp) = crates
        .iter()
        .flat_map(|c| &c.files)
        .filter_map(|f| Some((modified(f)?, f, *linked.reads.get(f)?)))
        .filter(|(changed, _, stamp)| changed > stamp)
        .max()?;
    Some(why(format!(
        "{} changed ({}) after the unit that read it was compiled ({})",
        file.display(),
        utc(changed),
        utc(stamp)
    )))
}

/// The files cargo's dep-info says `bin` is compiled from, and the indices into `crates` of
/// those it says nothing about. cargo writes `<bin>.d` beside the binary only when the build
/// asked for that binary; otherwise rustc's own dep-info in the unit's `out/` holds the binary's
/// sources, and one more for each library it links.
fn compiled_inputs(
    root: &Path,
    bin: &Path,
    name: &str,
    crates: &[CrateInputs],
) -> (BTreeSet<PathBuf>, BTreeSet<usize>, String) {
    let describes =
        |inputs: &BTreeSet<PathBuf>, i: usize| crates[i].files.iter().any(|f| inputs.contains(f));
    if let Ok(text) = std::fs::read_to_string(bin.with_extension("d")) {
        let inputs = dep_info_inputs(root, &text);
        if (0..crates.len()).any(|i| describes(&inputs, i)) {
            let by = format!(
                "{} ({} inputs)",
                bin.with_extension("d").display(),
                inputs.len()
            );
            return (inputs, BTreeSet::new(), by);
        }
    }
    let units = Units::read(bin);
    let (mut compiled, mut unknown) = (BTreeSet::new(), BTreeSet::new());
    for (i, c) in crates.iter().enumerate() {
        let own = (i == 0).then(|| units.of_binary(root, bin, name));
        let lib = c.lib.as_deref().map(|lib| units.of_library(root, lib));
        for inputs in own.into_iter().chain(lib) {
            if !describes(&inputs, i) {
                unknown.insert(i);
            }
            compiled.extend(inputs);
        }
    }
    let by = format!(
        "the unit dep-info beside it, no usable {} ({} compiled inputs)",
        bin.with_extension("d").display(),
        compiled.len()
    );
    (compiled, unknown, by)
}

/// The dep-info of every unit beside a binary: in `<profile>/deps/`, and in each
/// `<profile>/build/<package>/<unit>/out/`.
struct Units {
    dep_infos: Vec<PathBuf>,
}

impl Units {
    fn read(bin: &Path) -> Units {
        let entries = |dir: PathBuf| {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
        };
        let split = entries(bin.with_file_name("build"))
            .flat_map(entries)
            .flat_map(|unit| entries(unit.join("out")));
        let dep_infos = entries(bin.with_file_name("deps"))
            .chain(split)
            .filter(|p| p.extension().is_some_and(|x| x == "d"))
            .collect();
        Units { dep_infos }
    }

    /// Each dep-info of `<krate>` or `<krate>-<16 hex>`, with that stem.
    fn of_crate<'a>(&'a self, krate: &'a str) -> impl Iterator<Item = (&'a Path, &'a str)> {
        self.dep_infos.iter().filter_map(move |p| {
            let stem = p.file_stem()?.to_str()?;
            let rest = stem.strip_prefix(krate)?;
            let hashed = rest
                .strip_prefix('-')
                .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()));
            (rest.is_empty() || hashed).then_some((p.as_path(), stem))
        })
    }

    /// The unit `bin` is a hard link to: its own sources, whatever else shares its crate name.
    fn of_binary(&self, root: &Path, bin: &Path, name: &str) -> BTreeSet<PathBuf> {
        let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
        let uplifted = id(bin);
        let krate = name.replace('-', "_");
        let found = self
            .of_crate(&krate)
            .find(|(path, _)| id(&path.with_extension("")) == uplifted);
        found
            .map(|(path, _)| {
                dep_info_inputs(root, &std::fs::read_to_string(path).unwrap_or_default())
            })
            .unwrap_or_default()
    }

    /// Every linkable build of `lib`. A test harness shares the crate name and lists cfg(test)
    /// files, and so does a test-mode check, which writes only `.rmeta`.
    fn of_library(&self, root: &Path, lib: &str) -> BTreeSet<PathBuf> {
        let mut inputs = BTreeSet::new();
        for (path, unit) in self.of_crate(lib) {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let linkable = [format!("lib{unit}.rlib"), format!("lib{unit}.so")];
            let mut targets = text
                .lines()
                .filter_map(|l| l.split_once(": "))
                .filter_map(|(target, _)| Path::new(target).file_name()?.to_str());
            if targets.any(|t| linkable.iter().any(|a| a == t)) {
                inputs.extend(dep_info_inputs(root, &text));
            }
        }
        inputs
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn manifest_of(dir: &Path, name: &str) -> toml::Value {
    read_manifest(dir, name).unwrap_or_else(|why| panic!("{why}"))
}

/// The workspace root, and the package name and directory of the member that builds the binary `name`.
fn building_member(manifest_dir: &Path, name: &str) -> Result<(PathBuf, String, PathBuf), String> {
    let (root, members) = manifest_dir
        .ancestors()
        .filter(|dir| dir.join("Cargo.toml").is_file())
        .find_map(|dir| {
            let members = workspace_members::disk_members(dir, manifest_of(dir, name).as_table()?)?;
            Some((dir.to_path_buf(), members))
        })
        .ok_or_else(|| {
            format!(
                "binary {name}: no workspace holds {}, so what builds it cannot be told",
                manifest_dir.display()
            )
        })?;
    let crates: Vec<(PathBuf, toml::Value)> = members
        .iter()
        .map(|m| {
            let dir = root.join(m);
            let doc = manifest_of(&dir, name);
            (dir, doc)
        })
        .collect();
    // A bin target outranks a package of the same name, which may build no binary.
    crates
        .iter()
        .find(|(dir, doc)| names_bin_target(dir, doc, name))
        .or_else(|| {
            crates.iter().find(|(dir, doc)| {
                package_name(doc) == Some(name) && dir.join("src/main.rs").is_file()
            })
        })
        .and_then(|(dir, doc)| Some((root.clone(), package_name(doc)?.to_string(), normal(dir))))
        .ok_or_else(|| {
            format!(
                "binary {name}: no member of {} builds it, so it cannot be declared or judged",
                root.display()
            )
        })
}

struct CrateInputs {
    package: String,
    dir: PathBuf,
    /// The crate name of its library target.
    lib: Option<String>,
    files: Vec<PathBuf>,
}

/// `Cargo.toml` and `src/**` of the crate at `dir`, first, and of every crate it reaches through
/// non-dev `path =` dependencies.
fn build_inputs(dir: &Path, name: &str) -> Vec<CrateInputs> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    let mut crates = vec![dir.to_path_buf()];
    while let Some(dir) = crates.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let doc = manifest_of(&dir, name);
        let package = package_name(&doc)
            .unwrap_or_else(|| {
                panic!(
                    "binary {name}: {} names no package",
                    dir.join("Cargo.toml").display()
                )
            })
            .to_string();
        let lib_table = doc.get("lib");
        let lib = (lib_table.is_some() || dir.join("src/lib.rs").is_file()).then(|| {
            lib_table
                .and_then(|l| l.get("name"))
                .and_then(|n| n.as_str())
                .map_or_else(|| package.replace('-', "_"), str::to_string)
        });
        let mut files = vec![dir.join("Cargo.toml")];
        files_under(&dir.join("src"), &mut files);
        found.push(CrateInputs {
            package,
            dir: dir.clone(),
            lib,
            files,
        });
        let targets = doc
            .get("target")
            .and_then(|t| t.as_table())
            .into_iter()
            .flat_map(|t| t.values());
        for scope in std::iter::once(&doc).chain(targets) {
            for kind in ["dependencies", "build-dependencies"] {
                let deps = scope
                    .get(kind)
                    .and_then(|d| d.as_table())
                    .into_iter()
                    .flat_map(|d| d.values());
                crates.extend(
                    deps.filter_map(|d| d.get("path")?.as_str())
                        .map(|p| normal(&dir.join(p))),
                );
            }
        }
    }
    found
}

fn files_under(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.file_type() {
            Ok(t) if t.is_dir() => files_under(&entry.path(), into),
            Ok(_) => into.push(entry.path()),
            Err(_) => {}
        }
    }
}

/// `path` with `.` and `..` resolved by name, as cargo writes paths in dep-info.
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The inputs of a `<target>: <input> <input>` dep-info file; a space in a path is `\ `, and
/// rustc writes a workspace member's paths relative to the workspace `root`.
fn dep_info_inputs(root: &Path, text: &str) -> BTreeSet<PathBuf> {
    let rules = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(": "));
    rules
        .map(|(_, inputs)| inputs.replace("\\ ", "\0"))
        .flat_map(|l| {
            l.split_whitespace()
                .map(|p| normal(&root.join(p.replace('\0', " "))))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn utc(at: SystemTime) -> String {
    let secs = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: gmtime_r writes only the zeroed tm it is handed.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&secs, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test_id(tq2trqr)]
    #[test]
    fn unwrapped_source_reads_a_wrapped_call_as_the_unwrapped_one() {
        let wrapped = "f(&[\n    \"list\",\n    // why\n    \"--all\",\n]);";
        assert_eq!(
            unwrapped_source(wrapped),
            unwrapped_source("f(&[\"list\", \"--all\"]);")
        );
    }

    #[test_id(tfdcagl)]
    #[test]
    fn rejoined_calls_puts_a_wrapped_call_on_its_first_line_and_keeps_line_numbers() {
        let src = "let _ =\n    Command::new(\n        \"bd\",\n    )\n    .arg(x);\n// a.\n.b();";
        assert_eq!(
            rejoined_calls(src),
            "let _ = Command::new(\"bd\").arg(x);\n\n\n\n\n// a.\n.b();"
        );
    }

    fn crate_with(manifest: &str, bins: &[&str]) -> TempDir {
        let t = TempDir::new("testkit-declared-bin");
        std::fs::write(t.path().join("Cargo.toml"), manifest).unwrap();
        for b in bins {
            let p = t.path().join("src/bin").join(b);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "fn main() {}").unwrap();
        }
        t
    }

    /// Every path at and under `path`.
    fn walked(path: PathBuf) -> Vec<PathBuf> {
        let under = std::fs::read_dir(&path)
            .into_iter()
            .flatten()
            .flat_map(|e| walked(e.unwrap().path()));
        let mut all: Vec<PathBuf> = under.collect();
        all.push(path);
        all
    }

    #[test_id(tduhyiu)]
    #[test]
    fn settle_git_refs_leaves_no_ref_path_recently_written() {
        let t = TempDir::new("testkit-settle-refs");
        git(&t, &["init", "-q", "-b", "main"]);
        git(&t, &["commit", "-q", "--allow-empty", "-m", "one"]);
        settle_git_refs(&t);
        let mut paths = walked(t.join(".git/refs"));
        paths.push(t.join(".git/HEAD"));
        assert!(
            paths.contains(&t.join(".git/refs/heads/main")),
            "the commit wrote a ref: {paths:?}"
        );
        let fresh = t.join("fresh");
        std::fs::write(&fresh, "").unwrap();
        let limit = std::fs::metadata(&fresh).unwrap().modified().unwrap()
            - std::time::Duration::from_secs(30);
        for p in paths {
            assert!(
                std::fs::metadata(&p).unwrap().modified().unwrap() <= limit,
                "{} reads as recently written",
                p.display()
            );
        }
    }

    #[test_id(tlhq2jy)]
    #[test]
    fn env_read_nests_on_one_thread_and_frees_the_lock_when_the_outer_guard_drops() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let wait = Duration::from_secs(5);
        let (nested_tx, nested_rx) = channel();
        let (release_tx, release_rx) = channel::<()>();
        // A timed channel, so a self-deadlock fails the test instead of hanging it.
        let reader = std::thread::spawn(move || {
            let outer = env_read();
            let inner = env_read();
            drop(inner);
            // Dropping a nested guard must not forget the outer hold.
            drop(env_read());
            nested_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(outer);
            release_rx.recv().unwrap();
            // The hold is forgotten with its guard: this one takes the lock afresh.
            let again = env_read();
            nested_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(again);
        });
        let editor = || {
            let (tx, rx) = channel();
            let t = std::thread::spawn(move || {
                let _g = env(&[]);
                tx.send(()).unwrap();
            });
            (t, rx)
        };
        for hold in ["nested", "again"] {
            nested_rx
                .recv_timeout(wait)
                .expect("a nested env_read returns without blocking");
            let (t, got) = editor();
            assert!(
                got.recv_timeout(Duration::from_millis(100)).is_err(),
                "{hold}: env() was taken under a held env_read"
            );
            release_tx.send(()).unwrap();
            got.recv_timeout(wait)
                .expect("env() is free once the outer guard drops");
            t.join().unwrap();
            if hold == "nested" {
                release_tx.send(()).unwrap();
            }
        }
        reader.join().unwrap();
    }

    /// A workspace of `me`, listing `listed` as its test-bins, and `launchd-units`, which
    /// builds `unit-supervise` and `no-such-bin-xyz`; `me`'s directory is `join("me")`.
    fn declaring(listed: &str) -> TempDir {
        let t = TempDir::new("testkit-declaring");
        let put = |rel: &str, body: String| {
            std::fs::create_dir_all(t.join(rel).parent().unwrap()).unwrap();
            std::fs::write(t.join(rel), body).unwrap();
        };
        put(
            "Cargo.toml",
            "[workspace]\nmembers = [\"me\", \"launchd-units\"]\n".into(),
        );
        put(
            "me/Cargo.toml",
            format!("[package]\nname = \"me\"\n[package.metadata.spira]\ntest-bins = [{listed}]\n"),
        );
        put(
            "launchd-units/Cargo.toml",
            "[package]\nname = \"launchd-units\"\n[[bin]]\nname = \"unit-supervise\"\n[[bin]]\nname = \"no-such-bin-xyz\"\n".into(),
        );
        t
    }

    #[test_id(te3sqtk)]
    #[test]
    fn an_undeclared_binary_is_refused_naming_the_package_to_add() {
        let t = declaring("");
        let why = declared_bin(&t.join("me"), "unit-supervise").unwrap_err();
        assert!(
            why.contains("add \"launchd-units\"")
                && why.contains("test-bins")
                && why.contains("Cargo.toml"),
            "{why}"
        );
    }

    #[test_id(t8k5zck)]
    #[test]
    #[should_panic(expected = "test-bins")]
    fn bin_exe_panics_on_an_undeclared_binary() {
        let t = declaring("");
        let me = t.join("me");
        let _g = env(&[("CARGO_MANIFEST_DIR", Some(me.to_str().unwrap()))]);
        bin_exe("unit-supervise");
    }

    #[test_id(t9v9osw)]
    #[test]
    fn a_program_of_a_declared_package_and_the_crates_own_are_accepted() {
        let t = declaring("\"launchd-units\"");
        assert_eq!(declared_bin(&t.join("me"), "unit-supervise"), Ok(()));
        let own = crate_with(
            "[package]\nname = \"me\"\n[[bin]]\nname = \"tool\"\npath = \"src/x.rs\"\n",
            &["extra.rs"],
        );
        for ok in ["me", "tool", "extra"] {
            assert!(declared_bin(own.path(), ok).is_ok(), "{ok}");
        }
        assert!(declared_bin(&t.join("me"), "other").is_err());
    }

    #[test_id(tc000z5)]
    #[test]
    #[should_panic(expected = "CARGO_MANIFEST_DIR is not set")]
    fn manifest_dir_refuses_when_unset() {
        let _g = env(&[("CARGO_MANIFEST_DIR", None)]);
        manifest_dir();
    }

    #[test_id(tt037tu)]
    #[test]
    fn manifest_dir_reads_the_variable_at_run_time() {
        let _g = env(&[("CARGO_MANIFEST_DIR", Some("x"))]);
        assert_eq!(manifest_dir(), PathBuf::from("x"));
    }

    #[test_id(trgk0ku)]
    #[test]
    fn bin_beside_is_the_profile_directory_in_either_layout() {
        assert_eq!(
            bin_beside(Path::new("t/debug/build/p/1a2b/out/x-1a2b"), "a"),
            PathBuf::from("t/debug/a")
        );
        assert_eq!(
            bin_beside(Path::new("t/debug/deps/x-1a2b"), "a"),
            PathBuf::from("t/debug/a")
        );
    }

    #[test_id(tzm4xdm)]
    #[test]
    #[should_panic(expected = "is under neither <profile>/deps")]
    fn bin_beside_refuses_an_exe_with_no_profile_directory() {
        bin_beside(Path::new("x"), "a");
    }

    #[test_id(t0rq2lc)]
    #[test]
    fn a_binary_beside_the_test_exe_is_found() {
        let t = built_workspace();
        assert_eq!(built_tool(&t), t.join("target/debug/tool"));
    }

    #[test_id(tcq6yca)]
    #[test]
    fn a_pattern_member_list_finds_the_crate_that_builds_the_binary() {
        let t = built_workspace();
        std::fs::write(
            t.join("Cargo.toml"),
            "[workspace]\nmembers = [\"[a-z]*\"]\n",
        )
        .unwrap();
        assert_eq!(built_tool(&t), t.join("target/debug/tool"));
    }

    fn age(path: &Path, secs: u64) {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    /// A workspace whose `tool` binary (package `me`) links the path dependency `dep`, with every
    /// source at time 100 and the binary built at 200.
    fn built_workspace() -> TempDir {
        let t = crate_with("[workspace]\nmembers = [\"me\", \"dep\", \"dev\"]\n", &[]);
        let me = "[package]\nname = \"me\"\n[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\n\
                  [dependencies]\ndep = { path = \"../dep\" }\n[dev-dependencies]\ndev = { path = \"../dev\" }\n";
        for (rel, body) in [
            ("me/Cargo.toml", me),
            ("me/src/main.rs", ""),
            ("me/src/deep/tests.rs", ""),
            ("dep/Cargo.toml", "[package]\nname = \"dep\"\n"),
            ("dep/src/lib.rs", ""),
            ("dev/Cargo.toml", "[package]\nname = \"dev\"\n"),
            ("dev/src/lib.rs", ""),
            ("target/debug/tool", ""),
        ] {
            let p = t.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            age(&p, if rel.starts_with("target") { 200 } else { 100 });
        }
        t
    }

    fn built_tool(t: &Path) -> PathBuf {
        built_beside(
            &t.join("me"),
            &t.join("target/debug/build/me/1/out/x-1"),
            "tool",
        )
    }

    fn refusal(t: &Path) -> String {
        let why =
            std::panic::catch_unwind(|| built_tool(t)).expect_err("a stale binary is refused");
        why.downcast_ref::<String>()
            .expect("a formatted panic")
            .clone()
    }

    fn assert_stale(changed: &str) {
        let t = built_workspace();
        age(&t.join(changed), 300);
        let why = refusal(&t);
        for needle in [
            "binary tool at ".to_string(),
            t.join("target/debug/tool").display().to_string(),
            "was built 1970-01-01T00:03:20Z".to_string(),
            format!(
                "{} changed after it (1970-01-01T00:05:00Z)",
                t.join(changed).display()
            ),
            "`cargo build -p me --bins`".to_string(),
            "`testenv --tests ".to_string(),
            "member me's, built into the `debug` target dir ".to_string(),
            "judged by the unit dep-info beside it, no usable ".to_string(),
        ] {
            assert!(why.contains(&needle), "{needle:?} missing from {why}");
        }
    }

    #[test_id(t0a25gt)]
    #[test]
    fn a_binary_older_than_its_own_source_is_refused_naming_the_rebuild() {
        assert_stale("me/src/deep/tests.rs");
    }

    #[test_id(tiddxlb)]
    #[test]
    fn a_binary_older_than_a_path_dependencys_source_is_refused() {
        assert_stale("dep/src/lib.rs");
    }

    #[test_id(tjxl71t)]
    #[test]
    fn a_binary_older_than_a_manifest_is_refused_when_cargo_left_no_dep_info() {
        assert_stale("dep/Cargo.toml");
    }

    #[test_id(t8qwhgj)]
    #[test]
    fn a_binary_newer_than_every_file_that_builds_it_is_returned() {
        let t = built_workspace();
        age(&t.join("dev/src/lib.rs"), 300);
        assert_eq!(built_tool(&t), t.join("target/debug/tool"));
    }

    #[test_id(tedffl1)]
    #[test]
    fn dep_info_clears_a_newer_file_cargo_did_not_compile_into_the_binary() {
        let t = built_workspace();
        let dep_info = format!(
            "{0}/target/debug/tool: {0}/me/src/main.rs {0}/dep/src/lib.rs\n",
            t.display()
        );
        std::fs::write(t.join("target/debug/tool.d"), dep_info).unwrap();
        age(&t.join("me/src/deep/tests.rs"), 300);
        age(&t.join("me/Cargo.toml"), 300);
        assert_eq!(built_tool(&t), t.join("target/debug/tool"));
    }

    #[test_id(tswip0m)]
    #[test]
    fn dep_info_keeps_a_newer_compiled_source_refused() {
        let t = built_workspace();
        let dep_info = format!(
            "{0}/target/debug/tool: {0}/me/src/main.rs {0}/dep/src/lib.rs\n",
            t.display()
        );
        std::fs::write(t.join("target/debug/tool.d"), dep_info).unwrap();
        age(&t.join("dep/src/lib.rs"), 300);
        let why = refusal(&t);
        assert!(why.contains("dep/src/lib.rs"), "{why}");
        let judged = format!("judged by {}/target/debug/tool.d (2 inputs)]", t.display());
        assert!(why.contains(&judged), "{judged:?} missing from {why}");
    }

    const BIN_HASH: &str = "0123456789abcdef";
    const LIB_HASH: &str = "aaaaaaaaaaaaaaaa";
    const HARNESS_HASH: &str = "bbbbbbbbbbbbbbbb";
    const CHECK_HASH: &str = "cccccccccccccccc";

    /// Where one unit of a round's `unittest` profile puts its outputs, in the layout cargo
    /// wrote before 1.100 (`split` false) or since.
    fn unit_out(t: &Path, stem: &str, split: bool) -> PathBuf {
        let (krate, hash) = stem.split_once('-').unwrap();
        match split {
            true => t.join(format!("target/unittest/build/{krate}/{hash}/out")),
            false => t.join("target/unittest/deps"),
        }
    }

    /// [`built_workspace`] laid out as a round leaves its target: `tool` hard-linked from its
    /// unit, no `tool.d` beside it, and rustc's dep-info in each unit with
    /// workspace-relative paths, for the binary, the `dep` library and a test harness of each.
    fn round_workspace_in(split: bool) -> TempDir {
        let t = built_workspace();
        for rel in ["me/src/only_tests.rs", "dep/src/only_tests.rs"] {
            std::fs::write(t.join(rel), "").unwrap();
            age(&t.join(rel), 100);
        }
        let info = |stem: String, target: String, inputs: &str| {
            let out = unit_out(&t, &stem, split);
            std::fs::create_dir_all(&out).unwrap();
            let d = out.display();
            let phony: String = inputs.split(' ').map(|i| format!("{i}:\n")).collect();
            let text = format!(
                "{d}/{stem}.d: {inputs}\n\n{d}/{target}: {inputs}\n\n{phony}\n# env-dep:X=a: b\n"
            );
            std::fs::write(out.join(format!("{stem}.d")), text).unwrap();
        };
        info(
            format!("tool-{BIN_HASH}"),
            format!("tool-{BIN_HASH}"),
            "me/src/main.rs",
        );
        info(
            format!("tool-{HARNESS_HASH}"),
            format!("tool-{HARNESS_HASH}"),
            "me/src/main.rs me/src/only_tests.rs",
        );
        info(
            format!("dep-{LIB_HASH}"),
            format!("libdep-{LIB_HASH}.rlib"),
            "dep/src/lib.rs",
        );
        info(
            format!("dep-{HARNESS_HASH}"),
            format!("dep-{HARNESS_HASH}"),
            "dep/src/lib.rs dep/src/only_tests.rs",
        );
        // `cargo check --all-targets` names its test-mode check like a library.
        info(
            format!("dep-{CHECK_HASH}"),
            format!("libdep-{CHECK_HASH}.rmeta"),
            "dep/src/lib.rs dep/src/only_tests.rs",
        );
        let exe = unit_out(&t, &format!("tool-{BIN_HASH}"), split).join(format!("tool-{BIN_HASH}"));
        std::fs::write(&exe, "").unwrap();
        age(&exe, 200);
        std::fs::hard_link(&exe, t.join("target/unittest/tool")).unwrap();
        t
    }

    fn round_workspace() -> TempDir {
        round_workspace_in(true)
    }

    fn round_tool(t: &Path) -> PathBuf {
        built_beside(
            &t.join("me"),
            &t.join("target/unittest/build/me/1/out/x-1"),
            "tool",
        )
    }

    fn round_refusal(t: &Path) -> String {
        let why = std::panic::catch_unwind(|| round_tool(t)).expect_err("the binary is refused");
        why.downcast_ref::<String>()
            .expect("a formatted panic")
            .clone()
    }

    #[test_id(typatts)]
    #[test]
    fn with_no_dep_info_beside_the_binary_a_newer_file_cargo_did_not_compile_into_it_does_not_make_it_stale(
    ) {
        let t = round_workspace();
        for rel in [
            "me/src/only_tests.rs",
            "dep/src/only_tests.rs",
            "me/Cargo.toml",
            "dep/Cargo.toml",
        ] {
            age(&t.join(rel), 300);
        }
        assert_eq!(round_tool(&t), t.join("target/unittest/tool"));
    }

    #[test_id(tokbjkd)]
    #[test]
    fn unit_dep_info_keeps_a_newer_file_of_the_binary_or_its_library_refused() {
        for (split, changed) in [
            (true, "me/src/main.rs"),
            (true, "dep/src/lib.rs"),
            (false, "me/src/main.rs"),
            (false, "dep/src/lib.rs"),
        ] {
            let t = round_workspace_in(split);
            age(&t.join(changed), 300);
            age(&t.join("me/src/only_tests.rs"), 400);
            let why = round_refusal(&t);
            let needle = format!("{} changed after it (1970-01-01T00:05:00Z): rebuild it with `cargo build -p me --bins`", t.join(changed).display());
            assert!(why.contains(&needle), "{needle:?} missing from {why}");
            assert!(
                why.contains("built into the `unittest` target dir ")
                    && why.contains("judged by the unit dep-info beside it, no usable ")
                    && why.contains("(2 compiled inputs)]"),
                "{why}"
            );
        }
    }

    #[test_id(tpwpo6o)]
    #[test]
    fn a_newer_file_of_a_crate_with_no_dep_info_is_refused_as_unjudgeable_naming_a_command_that_clears_it(
    ) {
        for (removed, package, changed) in [
            (format!("tool-{BIN_HASH}.d"), "me", "me/src/only_tests.rs"),
            (format!("dep-{LIB_HASH}.d"), "dep", "dep/src/only_tests.rs"),
        ] {
            let t = round_workspace();
            let stem = removed.trim_end_matches(".d");
            std::fs::remove_file(unit_out(&t, stem, true).join(&removed)).unwrap();
            age(&t.join(changed), 300);
            let why = round_refusal(&t);
            for needle in [
                format!("{} changed after it", t.join(changed).display()),
                format!("no dep-info for {package} "),
                "cannot be judged".to_string(),
                format!("`cargo clean --profile unittest -p {package}`, then `cargo build -p me --bins` under that profile"),
            ] {
                assert!(why.contains(&needle), "{needle:?} missing from {why}");
            }
        }
    }

    /// Where cargo keeps the fingerprint of the unit `<krate>-<hash>`.
    fn fingerprint_dir(t: &Path, stem: &str, split: bool) -> PathBuf {
        match split {
            true => unit_out(t, stem, true).with_file_name("fingerprint"),
            false => t.join(format!("target/unittest/.fingerprint/{stem}")),
        }
    }

    /// [`round_workspace_in`] with cargo's fingerprints: `tool` links the `dep` built as
    /// `dep-{LIB_HASH}`, each unit stamped at 150 and the library built at 180.
    fn fingerprinted_workspace(split: bool) -> TempDir {
        let t = round_workspace_in(split);
        let unit = |stem: &str, kind: &str, hash: u64, deps: &str| {
            let dir = fingerprint_dir(&t, stem, split);
            std::fs::create_dir_all(&dir).unwrap();
            let local = r#"[{"CheckDepInfo":{"dep_info":"x","fingerprint":"mtime"}}]"#;
            let json = format!(r#"{{"deps":[{deps}],"local":{local}}}"#);
            std::fs::write(dir.join(format!("{kind}.json")), json).unwrap();
            std::fs::write(dir.join(kind), format!("{:016x}", hash.swap_bytes())).unwrap();
            std::fs::write(dir.join(format!("dep-{kind}")), "").unwrap();
            age(&dir.join(format!("dep-{kind}")), 150);
        };
        let dep = format!(r#"[1,"dep",false,{}]"#, u64::MAX);
        unit(&format!("tool-{BIN_HASH}"), "bin-tool", 7, &dep);
        unit(&format!("dep-{LIB_HASH}"), "lib-dep", u64::MAX, "");
        let rlib =
            unit_out(&t, &format!("dep-{LIB_HASH}"), split).join(format!("libdep-{LIB_HASH}.rlib"));
        std::fs::write(&rlib, "").unwrap();
        age(&rlib, 180);
        t
    }

    fn restamp(t: &Path, split: bool, secs: u64) {
        for (stem, kind) in [
            (format!("tool-{BIN_HASH}"), "dep-bin-tool"),
            (format!("dep-{LIB_HASH}"), "dep-lib-dep"),
        ] {
            age(&fingerprint_dir(t, &stem, split).join(kind), secs);
        }
    }

    #[test_id(t70njrk)]
    #[test]
    fn a_file_dated_after_the_binary_but_before_its_units_stamp_is_accepted() {
        for split in [true, false] {
            let t = fingerprinted_workspace(split);
            for source in ["me/src/main.rs", "dep/src/lib.rs"] {
                age(&t.join(source), 300);
            }
            restamp(&t, split, 400);
            // Nor is a file no unit read: a cfg(test) module, a manifest.
            age(&t.join("me/src/only_tests.rs"), 900);
            age(&t.join("me/Cargo.toml"), 900);
            assert_eq!(round_tool(&t), t.join("target/unittest/tool"), "{split}");
        }
    }

    #[test_id(tbzq1xy)]
    #[test]
    fn a_file_changed_after_the_unit_that_read_it_was_compiled_is_refused() {
        // 160 is before the binary was built: the stamp alone decides.
        for (split, changed, at) in [
            (true, "me/src/main.rs", 160),
            (false, "dep/src/lib.rs", 160),
            (true, "dep/src/lib.rs", 300),
        ] {
            let t = fingerprinted_workspace(split);
            age(&t.join(changed), at);
            let why = round_refusal(&t);
            let needle = format!("{} changed (", t.join(changed).display());
            assert!(
                why.contains(&needle)
                    && why.contains(
                        "after the unit that read it was compiled (1970-01-01T00:02:30Z)"
                    )
                    && why.contains("`cargo build -p me --bins`"),
                "{why}"
            );
        }
    }

    #[test_id(tkm05ub)]
    #[test]
    fn a_binary_older_than_a_library_it_links_is_refused_and_one_it_does_not_link_is_no_reason() {
        for split in [true, false] {
            let t = fingerprinted_workspace(split);
            let other = format!("dep-{HARNESS_HASH}");
            let unlinked = unit_out(&t, &other, split).join(format!("lib{other}.rlib"));
            std::fs::write(&unlinked, "").unwrap();
            age(&unlinked, 300);
            assert_eq!(round_tool(&t), t.join("target/unittest/tool"), "{split}");

            let t = fingerprinted_workspace(split);
            let linked = unit_out(&t, &format!("dep-{LIB_HASH}"), split)
                .join(format!("libdep-{LIB_HASH}.rlib"));
            age(&linked, 300);
            let why = round_refusal(&t);
            let needle = format!(
                "{}, which cargo built it from, was built after it",
                linked.display()
            );
            assert!(why.contains(&needle), "{needle:?} missing from {why}");
        }
    }

    #[test_id(tp3mq8d)]
    #[test]
    fn a_binary_older_than_a_proc_macro_it_was_built_with_is_refused() {
        let t = fingerprinted_workspace(true);
        let so = unit_out(&t, &format!("dep-{LIB_HASH}"), true).join("libdep.so");
        std::fs::write(&so, "").unwrap();
        age(&so, 300);
        let why = round_refusal(&t);
        assert!(
            why.contains("libdep.so, which cargo built it from"),
            "{why}"
        );
    }

    #[test_id(tvdjz7w)]
    #[test]
    fn a_redated_file_is_accepted_by_its_units_stamp_and_refused_once_the_stamp_is_gone() {
        let redated = || {
            let t = fingerprinted_workspace(true);
            age(&t.join("dep/src/lib.rs"), 300);
            restamp(&t, true, 400);
            t
        };
        let t = redated();
        assert_eq!(round_tool(&t), t.join("target/unittest/tool"));

        let t = redated();
        let dir = fingerprint_dir(&t, &format!("dep-{LIB_HASH}"), true);
        std::fs::remove_file(dir.join("dep-lib-dep")).unwrap();
        let why = round_refusal(&t);
        assert!(why.contains("dep/src/lib.rs changed after it"), "{why}");
    }

    #[test_id(trmua45)]
    #[test]
    fn a_build_or_target_specific_path_dependency_makes_the_binary_stale() {
        for table in [
            "build-dependencies",
            "target.'cfg(unix)'.dependencies",
            "target.'cfg(unix)'.build-dependencies",
        ] {
            let t = built_workspace();
            let manifest =
                format!("[package]\nname = \"dep\"\n[{table}]\ndev = {{ path = \"../dev\" }}\n");
            std::fs::write(t.join("dep/Cargo.toml"), manifest).unwrap();
            age(&t.join("dep/Cargo.toml"), 100);
            age(&t.join("dev/src/lib.rs"), 300);
            assert!(refusal(&t).contains("dev/src/lib.rs"), "{table}");
        }
    }

    #[test_id(tuk4uay)]
    #[test]
    fn a_package_named_binary_is_judged_by_the_member_that_has_its_main() {
        let t = built_workspace();
        std::fs::write(t.join("target/debug/dep"), "").unwrap();
        age(&t.join("target/debug/dep"), 200);
        std::fs::write(t.join("dep/src/main.rs"), "").unwrap();
        age(&t.join("dep/src/main.rs"), 300);
        let why = std::panic::catch_unwind(|| {
            built_beside(
                &t.join("me"),
                &t.join("target/debug/build/me/1/out/x-1"),
                "dep",
            )
        })
        .unwrap_err();
        let why = why.downcast_ref::<String>().unwrap();
        assert!(
            why.contains("dep/src/main.rs") && why.contains("`cargo build -p dep --bins`"),
            "{why}"
        );
    }

    #[test_id(t5m47cn)]
    #[test]
    fn a_bin_target_outranks_an_earlier_package_of_the_same_name() {
        let t = built_workspace();
        std::fs::write(
            t.join("Cargo.toml"),
            "[workspace]\nmembers = [\"tool\", \"me\", \"dep\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(t.join("tool/src")).unwrap();
        std::fs::write(t.join("tool/Cargo.toml"), "[package]\nname = \"tool\"\n").unwrap();
        std::fs::write(t.join("tool/src/main.rs"), "").unwrap();
        age(&t.join("me/src/main.rs"), 300);
        assert!(refusal(&t).contains("`cargo build -p me --bins`"));
    }

    #[test_id(tr1akxa)]
    #[test]
    fn dep_info_from_another_tree_does_not_clear_a_stale_binary() {
        let t = built_workspace();
        std::fs::write(
            t.join("target/debug/tool.d"),
            "other/tool: other/me/src/main.rs\n",
        )
        .unwrap();
        age(&t.join("me/src/main.rs"), 300);
        assert!(refusal(&t).contains("me/src/main.rs"));
    }

    #[test_id(td932ft)]
    #[test]
    fn dep_info_paths_may_hold_spaces() {
        let abs = TempDir::new("testkit-dep-info").join("c.rs");
        let inputs = dep_info_inputs(
            Path::new("w"),
            &format!("t/a b: s/with\\ space.rs {}\n", abs.display()),
        );
        assert_eq!(
            inputs,
            BTreeSet::from([PathBuf::from("w/s/with space.rs"), abs])
        );
    }

    #[test_id(thx7uke)]
    #[test]
    fn a_binary_is_judged_once_per_process() {
        let t = built_workspace();
        built_tool(&t);
        age(&t.join("me/src/main.rs"), 300);
        built_tool(&t);
    }

    #[test_id(t2qavqi)]
    #[test]
    #[should_panic(expected = "no member of")]
    fn a_binary_no_member_builds_is_refused_not_passed() {
        let t = built_workspace();
        std::fs::write(t.join("target/debug/stray"), "").unwrap();
        built_beside(
            &t.join("me"),
            &t.join("target/debug/build/me/1/out/x-1"),
            "stray",
        );
    }

    #[test_id(tbi73wh)]
    #[test]
    #[should_panic(expected = "cannot read")]
    fn an_unreadable_path_dependency_is_refused_not_skipped() {
        let t = built_workspace();
        std::fs::write(t.join("Cargo.toml"), "[workspace]\nmembers = [\"me\"]\n").unwrap();
        std::fs::remove_file(t.join("dep/Cargo.toml")).unwrap();
        built_tool(&t);
    }

    #[test_id(t3uc07s)]
    #[test]
    #[should_panic(expected = "binary no-such-bin-xyz is not built")]
    fn bin_exe_refuses_a_binary_that_is_not_built() {
        let t = declaring("\"launchd-units\"");
        let me = t.join("me");
        let _g = env(&[("CARGO_MANIFEST_DIR", Some(me.to_str().unwrap()))]);
        bin_exe("no-such-bin-xyz");
    }

    #[test_id(twudxv2)]
    #[test]
    fn a_temp_dir_is_fresh_distinct_and_gone_after_drop() {
        let a = TempDir::new("testkit-td");
        let b = TempDir::new("testkit-td");
        assert_ne!(a.path(), b.path());
        assert!(a.is_dir() && std::fs::read_dir(&a).unwrap().next().is_none());
        std::fs::create_dir_all(a.join("x/y")).unwrap();
        std::fs::write(a.join("x/y/f"), "z").unwrap();
        let p = a.to_path_buf();
        drop(a);
        assert!(!p.exists(), "{} survived its drop", p.display());
        assert!(b.is_dir());
    }

    #[test_id(ts5207n)]
    #[test]
    fn a_panicking_test_still_removes_its_dir() {
        let (tx, rx) = std::sync::mpsc::channel();
        let r = std::thread::spawn(move || {
            let d = TempDir::new("testkit-panic");
            tx.send(d.to_path_buf()).unwrap();
            panic!("the test fails");
        })
        .join();
        assert!(r.is_err());
        let p = rx.recv().unwrap();
        assert!(!p.exists(), "{} survived an unwinding test", p.display());
    }

    #[test_id(tsf2jlu)]
    #[test]
    fn the_running_process_is_alive() {
        assert!(alive(std::process::id()));
    }

    #[test_id(tkrsoya)]
    #[test]
    fn a_child_that_has_exited_and_been_reaped_is_not_alive() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!alive(pid));
    }

    #[test_id(t94omph)]
    #[test]
    fn a_reaped_leader_whose_group_still_has_a_member_is_not_alive() {
        use std::os::unix::process::CommandExt;
        let mut leader = ChildGuard::spawn(std::process::Command::new("sleep").arg("600"));
        let pid = leader.id();
        let mut member = std::process::Command::new("sleep")
            .arg("600")
            .process_group(pid as i32)
            .spawn()
            .unwrap();
        // Kills the group and reaps the leader; the member stays a zombie until waited for.
        leader.kill();
        assert!(!alive(pid));
        member.wait().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test_id(tzqqz0g)]
    #[test]
    #[should_panic(expected = "watch ")]
    fn a_thread_that_is_not_a_process_is_an_error_not_a_dead_process() {
        let (tell, told) = std::sync::mpsc::channel();
        let (_hold, held) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            // SAFETY: gettid takes nothing.
            tell.send(unsafe { libc::gettid() } as u32).unwrap();
            let _ = held.recv();
        });
        alive(told.recv().unwrap());
    }

    #[test_id(tkwjzwz)]
    #[test]
    fn a_child_that_has_exited_and_not_been_reaped_is_not_alive() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        assert!(gone(child.id()));
        assert!(!alive(child.id()));
        child.wait().unwrap();
    }

    #[test_id(t8rp0zx)]
    #[test]
    fn an_executable_of_a_large_body_is_written_whole_and_runs() {
        let dir = TempDir::new("exe-large");
        let exe = dir.join("big");
        let comment = "# ".to_string() + &"x".repeat(1 << 20) + "\n";
        write_exe(&exe, &format!("#!/bin/sh\n{comment}echo ran\n"));
        let out = std::process::Command::new(&exe).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ran\n");
        assert_eq!(
            std::fs::metadata(&exe).unwrap().len(),
            10 + 2 + (1 << 20) + 1 + 9
        );
    }

    #[test_id(tr12fvs)]
    #[test]
    #[should_panic(expected = "could not write")]
    fn an_executable_that_cannot_be_written_fails_the_test() {
        let dir = TempDir::new("exe-missing");
        write_exe(dir.join("no-such-dir/x"), "#!/bin/sh\n");
    }

    #[test_id(tdr89zv)]
    #[test]
    fn a_process_that_stays_alive_is_not_gone_at_the_deadline() {
        assert!(!gone_in(std::process::id(), Duration::from_millis(10)));
    }

    #[test_id(tpy0l7h)]
    #[test]
    fn a_killed_child_nobody_has_reaped_is_gone() {
        // SAFETY: the child only calls `pause` and `_exit`, both async-signal-safe.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe {
                libc::pause();
                libc::_exit(0)
            };
        }
        assert!(pid > 0, "fork: {}", std::io::Error::last_os_error());
        // SAFETY: a signal to the child forked above, which nothing has reaped.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        let dead = gone(pid as u32);
        let mut status = 0;
        // SAFETY: `waitpid` writes only into `status`.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(dead, "the killed child {pid} was reported alive");
    }

    #[test_id(te7fyfs)]
    #[test]
    fn a_wait_returns_once_its_signal_fires() {
        let count = std::sync::Arc::new(Signal::new(0));
        let teller = std::sync::Arc::clone(&count);
        let (looked, first_look) = std::sync::mpsc::channel();
        // The probe runs under the state's lock, so the change lands only once the waiter sleeps.
        let t = std::thread::spawn(move || {
            first_look.recv().unwrap();
            teller.tell(|n| *n += 1);
        });
        let seen = count.wait(Duration::from_secs(30), |n| {
            let _ = looked.send(());
            (*n > 0).then_some(*n).ok_or("the count never moved".into())
        });
        t.join().unwrap();
        assert_eq!(seen, 1);
    }

    #[test_id(tbko36w)]
    #[test]
    #[should_panic(expected = "the count never reached 1")]
    fn a_wait_whose_signal_never_fires_fails_at_its_deadline_naming_what_never_came() {
        Signal::new(0).wait(Duration::from_millis(10), |n| {
            (*n > 0)
                .then_some(())
                .ok_or("the count never reached 1".into())
        });
    }

    #[test_id(t37h4tu)]
    #[test]
    fn a_wait_for_a_marker_returns_once_it_is_written() {
        let dir = TempDir::new("testkit-marker");
        let mut written = false;
        // Written only after the first look found nothing, so only an event can answer.
        let said = await_file(&dir.join("m"), Duration::from_secs(30), |p| {
            if written {
                return std::fs::read_to_string(p).ok();
            }
            std::fs::write(p, "done").unwrap();
            written = true;
            None
        });
        assert_eq!(said, "done");
    }

    #[test_id(ttwncde)]
    #[test]
    #[should_panic(expected = "never-written never came")]
    fn a_wait_for_a_marker_nobody_writes_fails_at_its_deadline_naming_it() {
        let dir = TempDir::new("testkit-marker");
        await_file(&dir.join("never-written"), Duration::from_millis(10), |p| {
            p.exists().then_some(())
        });
    }

    #[test_id(tb39apy)]
    #[test]
    fn an_exited_child_nobody_has_reaped_is_gone() {
        // SAFETY: the child only calls `_exit`, which is async-signal-safe.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe { libc::_exit(0) };
        }
        assert!(pid > 0, "fork: {}", std::io::Error::last_os_error());
        let dead = gone(pid as u32);
        // SAFETY: `waitpid` writes only into `status`.
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(pid, &mut status, 0) },
            pid,
            "the zombie was there to be reaped"
        );
        assert!(dead, "the unreaped child {pid} was reported alive");
    }

    #[test_id(ttlppva)]
    #[test]
    fn a_git_started_through_the_script_path_is_the_one_in_spira_env() {
        let own = std::env::var_os("PATH").unwrap();
        let pinned = std::env::split_paths(&own)
            .find(|d| is_spira_env_bin(d))
            .expect("spira-env/bin on this run's PATH");
        let out = std::process::Command::new(system_paths::BIN_SH)
            .args(["-c", "command -v git && git --version"])
            .env_cleared()
            .env("PATH", script_path())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{said}");
        assert_eq!(
            said.lines().next().map(Path::new),
            Some(pinned.join("git").as_path())
        );
    }

    #[cfg(target_os = "linux")]
    #[test_id(tm3k8rv)]
    #[test]
    fn the_script_path_takes_spira_env_by_its_store_name_too_and_is_the_system_s_without_one() {
        let system = system_paths::SYSTEM_PATH_MIN;
        let dir = TempDir::new("testkit-spira-env");
        let absent = dir.join(".local/lib/spira-env/bin");
        let store = dir.join("0a-spira-env/bin");
        std::fs::create_dir_all(&store).unwrap();
        let path = std::env::join_paths([Path::new("a/bin"), &absent, &store]).unwrap();
        let linked = script_path_from(&path);
        assert_eq!(linked, format!("{}:{system}", store.display()));
        assert_eq!(script_path_from("a/bin:b/spira-env".as_ref()), system);
    }
}

/// A child's cleared environment.
pub trait ClearedEnv {
    /// `env_clear`, but for the temp folder of a Mac's test: the sandbox there has no `/tmp` of
    /// its own to give, so a child that is not told of the folder has none.
    fn env_cleared(&mut self) -> &mut Self;
}

impl ClearedEnv for std::process::Command {
    fn env_cleared(&mut self) -> &mut Self {
        self.env_clear();
        if cfg!(target_os = "macos") {
            self.env("TMPDIR", std::env::temp_dir());
        }
        self
    }
}

/// This process's PATH after a folder of `dir` holding a `busybox`, which a probe of a container
/// daemon copies into its image; no Mac has one.
pub fn with_busybox(dir: &Path) -> String {
    let tools = dir.join("busybox-only");
    std::fs::create_dir_all(&tools).unwrap();
    write_exe(tools.join("busybox"), "#!/bin/sh\n");
    format!("{}:{}", tools.display(), std::env::var("PATH").unwrap())
}

/// Gives `home` the pinned tools an installation puts there, which a program of the release looks
/// for ahead of the system's: a Mac's own are too old, or absent.
pub fn pinned_tools_in(home: &Path) {
    if cfg!(target_os = "macos") {
        let pinned = script_path();
        let bin = pinned
            .split(':')
            .next()
            .expect("the pinned folder is first");
        let env = home.join(".local/lib/spira-env");
        if env.join("bin").exists() {
            return;
        }
        std::fs::create_dir_all(&env).unwrap();
        std::os::unix::fs::symlink(bin, env.join("bin")).unwrap();
    }
}

/// The PATH of a script run as a round would run it: the pinned tools' folder, which this
/// process's PATH holds, then the system's folders.
pub fn script_path() -> String {
    script_path_from(&std::env::var_os("PATH").unwrap_or_default())
}

fn script_path_from(path: &std::ffi::OsStr) -> String {
    let system = system_paths::SYSTEM_PATH_MIN;
    let mut dirs = std::env::split_paths(path);
    let pinned = if cfg!(target_os = "linux") {
        // An image with its tools in the system's folders has no spira-env to name.
        dirs.find(|d| is_spira_env_bin(d))
    } else {
        // A Mac's own shell and tools are not the ones the scripts are written for.
        Some(
            dirs.find(|d| d.join("bash").is_file() && d != Path::new(system_paths::BIN))
                .expect("a bash of the pinned toolchain on PATH"),
        )
    };
    match pinned {
        Some(dir) => format!("{}:{system}", dir.display()),
        None => system.to_string(),
    }
}

/// An installation's or a round's `spira-env/bin`, or the store folder either links to. The test
/// sandbox names the installation's on PATH even where only the round's exists.
fn is_spira_env_bin(dir: &Path) -> bool {
    dir.ends_with("bin")
        && dir.is_dir()
        && dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n.to_string_lossy().ends_with("spira-env"))
}

/// Whether the kernel lists a flock request queued behind the one held on the file at `lock`.
#[cfg(target_os = "linux")]
pub fn flock_has_waiter(lock: &Path) -> bool {
    let inode = format!(":{}", std::fs::metadata(lock).unwrap().ino());
    let locks = std::fs::read_to_string(Path::new(system_paths::PROC).join("locks")).unwrap();
    locks
        .lines()
        .any(|l| l.contains("->") && l.split_whitespace().any(|f| f.ends_with(&inode)))
}

/// Whether anyone but the holder has the file at `lock` open, which is the last thing a waiter
/// does before it asks: macOS lists no queued request.
#[cfg(target_os = "macos")]
pub fn flock_has_waiter(lock: &Path) -> bool {
    use spira_provider_sdk::process;
    let lock = std::fs::canonicalize(lock).unwrap();
    let me = std::process::id();
    let mine = process::all()
        .into_iter()
        .filter(|p| *p == me || process::info(*p).is_some_and(|i| i.parent == me));
    mine.filter_map(|p| process::open_files(p).ok())
        .flatten()
        .filter(|f| *f == lock)
        .count()
        > 1
}

/// A fixture OTLP/HTTP metrics endpoint: accepts every push, answers 204 and keeps the bodies.
pub mod otlp {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::Signal;

    pub struct Sink {
        pub addr: String,
        got: Arc<Signal<Vec<u8>>>,
    }

    impl Sink {
        pub fn start() -> Sink {
            let l = TcpListener::bind("127.0.0.1:0").expect("bind the fixture sink");
            let addr = l.local_addr().expect("sink addr").to_string();
            let got = Arc::new(Signal::new(Vec::new()));
            let keep = Arc::clone(&got);
            std::thread::spawn(move || {
                for c in l.incoming().flatten() {
                    let keep = Arc::clone(&keep);
                    std::thread::spawn(move || serve(c, &keep));
                }
            });
            Sink { addr, got }
        }

        /// Every body pushed so far.
        pub fn received(&self) -> String {
            String::from_utf8_lossy(&self.got.read()).into_owned()
        }

        /// The bodies pushed so far, as bytes: concatenated OTLP requests decode as one request.
        pub fn raw(&self) -> Vec<u8> {
            self.got.read().clone()
        }

        /// Waits up to `within` for every needle to appear in the pushed bodies; panics naming the missing ones.
        pub fn expect(&self, needles: &[&str], within: Duration) -> String {
            self.got.wait(within, |got| {
                let text = String::from_utf8_lossy(got).into_owned();
                let missing: Vec<&&str> = needles.iter().filter(|n| !text.contains(**n)).collect();
                if missing.is_empty() {
                    Ok(text)
                } else {
                    Err(format!("the sink never received {missing:?}; got {text:?}"))
                }
            })
        }
    }

    fn serve(mut c: std::net::TcpStream, keep: &Signal<Vec<u8>>) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let Ok(n) = c.read(&mut chunk) else { return };
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
            let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
            let len: usize = head
                .split("content-length: ")
                .nth(1)
                .and_then(|s| s.split("\r\n").next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            if buf.len() >= i + 4 + len {
                keep.tell(|got| got.extend_from_slice(&buf[i + 4..]));
                let _ = c.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                return;
            }
        }
    }
}

/// Load allowance for tests that open a real store and whose reads are not under test: the
/// default 100 ms `max_read_ms` ends a read on a loaded host. Tuned on the round corpus at the
/// width the round VM runs (sp-b0w0ox, sp-y6ipza); tests about the read limit set their own.
/// `spira/testlib/complete.toml` carries the same value as `lc_max_read_ms` for every test-started
/// serve; a spira-config test pins the two.
pub const LOADED_HOST_MAX_READ_MS: u64 = 120_000;

pub fn mkdirs(dirs: &[PathBuf]) {
    for dir in dirs {
        std::fs::create_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod own_loopback_tests {
    use super::own_loopback;

    #[test_id(tig5jfz)]
    #[test]
    fn each_address_is_distinct_loopback_and_below_the_ephemeral_range() {
        let (a, b) = (own_loopback(), own_loopback());
        assert_ne!(a, b);
        assert!(a.ip().is_loopback() && a.port() < 32768);
        std::net::TcpListener::bind(a).expect("the address is ours to bind");
    }
}

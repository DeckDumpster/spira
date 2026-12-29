//! `testenv --suites unit-tests <tip> <repo>`: the Rust unit tests of the crates a tip's diff
//! affects, run in the fixture container by `spira/unit-tests.sh`. The host computes the crate
//! list (the container has no history) and leaves it in the tree for the script.

use spira_config::bounded::Counted as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The name callers use; the script that runs it is [`SCRIPT`].
pub const NAME: &str = "unit-tests";
pub const SCRIPT: &str = "unit-tests.sh";
pub const CRATES_REL: &str = "target/unit-tests.crates";
/// The script's copy of its clean's report: the host cannot read the container's target volume.
pub const CLEAN_REPORT_REL: &str = "target/unit-tests.clean.json";
/// Written by the script once its compile steps end and before its first test binary runs.
pub const BUILT_REL: &str = "target/unit-tests.built";
/// The reason of a run whose compile outlived [`HANG_KEY`].
pub const BUILD_HANG: &str = "build-hang";
pub const HANG_KEY: &str = spira_config::unit_tier::COMPILE_HANG_KEY;
pub const BINS_REL: &str = "target/unit-tests.bins";
pub const BUILD_REL: &str = "target/unit-tests.build";
pub const FILTER_REL: &str = "target/unit-tests.filter";
pub const DENY_REL: &str = "target/unit-tests.deny";
/// The round's test step; when present the script `exec`s it in place of `cargo test`.
pub const RUN_REL: &str = "target/unit-tests.run";
/// The build of nextest's per-test wrapper, one word per line, run among the compile steps.
pub const WRAPPER_REL: &str = "target/unit-tests.wrapper";
const MAX_FAILING: usize = 5;
const MAX_DETAIL: usize = 3;
const MAX_LINE: usize = 160;

pub fn resolve(list: &str) -> String {
    list.split(',')
        .map(|n| if n.trim() == NAME { SCRIPT } else { n })
        .collect::<Vec<_>>()
        .join(",")
}

pub fn selected(names: &[String]) -> bool {
    names.iter().any(|n| n == SCRIPT)
}

pub fn crates_path(tree: &Path) -> PathBuf {
    tree.join(CRATES_REL)
}

pub fn bins_path(tree: &Path) -> PathBuf {
    tree.join(BINS_REL)
}

/// Leaves an empty copy file for the script, in place of any an earlier run left. The
/// container's user cannot create a file in the checkout, only rewrite one its mode lets it.
pub fn prepare_clean_report(tree: &Path) -> Result<(), String> {
    empty_for_script(tree, CLEAN_REPORT_REL)
}

fn empty_for_script(tree: &Path, rel: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let path = tree.join(rel);
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir_all(path.parent().unwrap_or(tree))
        .and_then(|_| std::fs::write(&path, ""))
        // Set after the write: the umask narrows a mode given at creation.
        .and_then(|_| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The time spent compiling so far, shared with whoever enforces a `--deadline`, which a
/// compile does not spend.
#[derive(Debug, Clone, Default)]
pub struct CompileTime(Arc<Mutex<(Duration, Option<Instant>)>>);

impl CompileTime {
    /// A compile that has already spent `spent`, with none running.
    #[cfg(test)]
    pub(crate) fn spent(spent: Duration) -> CompileTime {
        CompileTime(Arc::new(Mutex::new((spent, None))))
    }

    pub(crate) fn begin(&self) {
        self.0.lock().unwrap().1 = Some(Instant::now());
    }

    fn end(&self) {
        let mut t = self.0.lock().unwrap();
        if let Some(since) = t.1.take() {
            t.0 += since.elapsed();
        }
    }

    pub fn total(&self) -> Duration {
        let t = self.0.lock().unwrap();
        t.0 + t.1.map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// `deadline`, moved later by the compiling done so far.
    pub fn push(&self, deadline: Instant) -> Instant {
        deadline + self.total()
    }
}

impl PartialEq for CompileTime {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CompileTime {}

/// What the container runner needs to start a [`BuildWatch`] on the thread that runs the script.
#[derive(Clone)]
pub struct BuildGuard {
    pub tree: PathBuf,
    pub hang: Duration,
    pub cap: crate::cap::Handle,
    pub compile: CompileTime,
}

impl BuildGuard {
    pub fn watch(&self) -> Result<BuildWatch, String> {
        self.cap.clone().adopt();
        watch_compile(&self.tree, self.hang, self.compile.clone())
    }
}

/// While the script compiles, the cap armed on this thread does not count; a compile still
/// running after `hang` cuts the run. Started as the script is: it empties any old marker, and
/// a marker with something in it means the compile is over.
pub fn hold_until_built(tree: &Path, hang: Duration) -> Result<BuildWatch, String> {
    watch_compile(tree, hang, CompileTime::default())
}

fn watch_compile(tree: &Path, hang: Duration, compile: CompileTime) -> Result<BuildWatch, String> {
    empty_for_script(tree, BUILT_REL)?;
    let marker = tree.join(BUILT_REL);
    let (done, hung) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (stop, cut) = (done.clone(), hung.clone());
    let cap = crate::cap::handle();
    let held = crate::cap::hold();
    let began = Instant::now();
    compile.begin();
    let counted = compile.clone();
    let thread = std::thread::spawn(move || {
        // Counted before the release, so no reader sees this compile as queueing.
        let release = |held| {
            counted.end();
            cap.compiled_for(cap.lapse(began));
            drop(held);
        };
        while !stop.load(Ordering::SeqCst) {
            if std::fs::metadata(&marker).is_ok_and(|m| m.len() > 0) {
                break;
            }
            if began.elapsed() >= hang {
                cut.store(true, Ordering::SeqCst);
                cap.cut(
                    BUILD_HANG,
                    format!(
                        "unit-tests: compile still running at the {}s hang guard ({HANG_KEY}) after {}s — a hang, not a test verdict",
                        hang.as_secs(),
                        began.elapsed().as_secs()
                    ),
                );
                // Held until the script is gone: the unwind is not the suite cap's time.
                while !stop.load(Ordering::SeqCst) {
                    std::thread::park_timeout(Duration::from_millis(50));
                }
                break;
            }
            std::thread::park_timeout(Duration::from_millis(50));
        }
        release(held);
    });
    Ok(BuildWatch {
        done,
        hung,
        thread: Some(thread),
        compile,
    })
}

/// Lives as long as the script does.
pub struct BuildWatch {
    done: Arc<AtomicBool>,
    hung: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    compile: CompileTime,
}

impl BuildWatch {
    pub fn compile(&self) -> CompileTime {
        self.compile.clone()
    }

    /// Ends the watch; whether it cut the run for a hung compile.
    pub fn finish(mut self) -> bool {
        self.stop();
        self.hung.load(Ordering::SeqCst)
    }

    fn stop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl Drop for BuildWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Pushes the report the unit run's clean left, in the lease's and release's series, and removes
/// the copy. It records only: no report and a failed push change nothing.
pub fn push_clean_report(
    tree: &Path,
    target: &str,
    item: &str,
    repo: &str,
    sink: &spira_otel::metrics::MetricsSink,
) {
    let path = tree.join(CLEAN_REPORT_REL);
    if let Some(report) = spira_config::build_dir::clean_report_at(&path) {
        let series = spira_config::build_dir::clean_series(
            &report,
            Path::new(target),
            "unit-tests",
            item,
            Some(repo),
        );
        let _ = sink.try_push_series(&series);
    }
    let _ = std::fs::remove_file(path);
}

/// Leaves `--tests`' names for the script, one per line, or removes a filter an earlier run
/// left in this tree, so an unfiltered run is never quietly filtered.
pub fn write_filter(tree: &Path, tests: Option<&[String]>) -> Result<(), String> {
    let path = tree.join(FILTER_REL);
    match tests {
        Some(names) => std::fs::create_dir_all(path.parent().unwrap_or(tree)).and_then(|_| {
            std::fs::write(
                &path,
                names.iter().map(|n| format!("{n}\n")).collect::<String>(),
            )
        }),
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
    .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// `::<id>` for each `test:` row of the deny list, the substring `unit-tests.sh` skips; the file
/// is removed when there are none. Returns the names written.
pub fn write_deny(
    tree: &Path,
    deny: &spira_config::unit_tier::DenyList,
) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = Vec::new();
    for (_, id, _) in deny.test_rows() {
        let name = format!("::{id}");
        if !names.contains(&name) {
            names.push(name);
        }
    }
    write_names(&tree.join(DENY_REL), tree, &names)?;
    Ok(names)
}

fn write_names(path: &Path, tree: &Path, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("cannot remove {}: {e}", path.display()))
            }
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(path.parent().unwrap_or(tree))
        .and_then(|_| {
            std::fs::write(
                path,
                names.iter().map(|n| format!("{n}\n")).collect::<String>(),
            )
        })
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn clip(l: &str) -> String {
    let l = l.trim();
    if l.chars().count() > MAX_LINE {
        format!("{}…", l.chars().take(MAX_LINE).collect::<String>())
    } else {
        l.to_string()
    }
}

/// Each failing test's name and the first lines of what it said: a nextest red's from its panic,
/// a libtest one's from its `---- name stdout ----` block.
pub fn failing(output: &str) -> Vec<(String, Vec<String>)> {
    let nextest = gate::parse::failed_nextest(output);
    if !nextest.is_empty() {
        let said = spira_config::ejection::failures(output);
        return nextest
            .into_iter()
            .map(|n| {
                let detail = said
                    .iter()
                    .find(|f| f.test == n)
                    .map(|f| f.tail.iter().take(MAX_DETAIL).map(|l| clip(l)).collect())
                    .unwrap_or_default();
                (n, detail)
            })
            .collect();
    }
    let lines: Vec<&str> = output.lines().collect();
    let mut names: Vec<String> = Vec::new();
    for n in lines
        .iter()
        .filter_map(|l| l.trim().strip_prefix("test ")?.strip_suffix(" ... FAILED"))
    {
        if !names.iter().any(|seen| seen == n) {
            names.push(n.to_string());
        }
    }
    names
        .into_iter()
        .map(|n| {
            let head = format!("---- {n} stdout ----");
            let detail = lines
                .iter()
                .position(|l| l.trim() == head)
                .map(|i| {
                    lines[i + 1..]
                        .iter()
                        .take_while(|l| !l.starts_with("---- ") && !l.starts_with("failures:"))
                        .filter(|l| !l.trim().is_empty())
                        .take(MAX_DETAIL)
                        .map(|l| clip(l))
                        .collect()
                })
                .unwrap_or_default();
            (n, detail)
        })
        .collect()
}

/// The log lines that name a red run's failing tests, at most [`MAX_FAILING`] of them.
pub fn failing_report(output: &str) -> Vec<String> {
    let failed = failing(output);
    if failed.is_empty() {
        return Vec::new();
    }
    let mut out = vec![format!("unit-tests: {} failing test(s):", failed.len())];
    for (name, detail) in failed.iter().take(MAX_FAILING) {
        out.push(format!("  {name}"));
        out.extend(detail.iter().map(|d| format!("    {d}")));
    }
    if failed.len() > MAX_FAILING {
        out.push(format!("  (+{} more)", failed.len() - MAX_FAILING));
    }
    out
}

/// The tests the run reports it ran: nextest's status lines, tier by tier, else libtest's
/// `test <name> ... ok|FAILED` lines; an ignored or skipped test did not run. A `failures:`
/// section is a failed test's captured output, never a report.
pub fn tests_ran(output: &str) -> Vec<String> {
    let lines: Vec<&str> = output.lines().collect();
    let nextest: Vec<String> = lines
        .split(|l| l.starts_with(gate::compose::SUBSTEP_MARK))
        .flat_map(|tier| spira_config::unit_tier::results(&tier.join("\n")))
        .filter(|t| t.outcome != spira_otel::testresult::Outcome::Skipped)
        .map(|t| t.name)
        .collect();
    if !nextest.is_empty() {
        return nextest;
    }
    let mut in_failures = false;
    output
        .lines()
        .filter(|l| {
            if *l == "failures:" {
                in_failures = true;
            } else if l.starts_with("test result: ") {
                in_failures = false;
            }
            !in_failures
        })
        .filter_map(|l| {
            let (name, result) = l.strip_prefix("test ")?.split_once(" ... ")?;
            (result.starts_with("ok") || result.starts_with("FAILED")).then(|| name.to_string())
        })
        .collect()
}

/// The names of the tests the run's output reports as skipped.
fn skipped(output: &str) -> Vec<String> {
    let lines: Vec<&str> = output.lines().collect();
    lines
        .split(|l| l.starts_with(gate::compose::SUBSTEP_MARK))
        .flat_map(|tier| spira_config::unit_tier::results(&tier.join("\n")))
        .filter(|t| t.outcome == spira_otel::testresult::Outcome::Skipped)
        .map(|t| t.name)
        .collect()
}

/// Whether the deny list (its `::<id>` words) left out a test `filter` names, so that the
/// filter matching no run test is the list's doing.
pub fn denied(output: &str, filter: &str, deny: &[String]) -> bool {
    skipped(output)
        .iter()
        .any(|n| n.contains(filter) && deny.iter().any(|d| n.ends_with(d.as_str())))
}

/// The tests marked as needing nested containers that the run's output reports as skipped: left
/// out, so neither run nor passed. `filters` is `--tests`: a skip no filter selected was not asked
/// for. Two marked tests of one name are an error naming it, since a name selects both.
pub fn left_out(output: &str, filters: Option<&[String]>) -> Result<Vec<String>, String> {
    let mut paths: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        Default::default();
    for path in skipped(output) {
        if filters.is_some_and(|f| !f.iter().any(|f| path.contains(f.as_str()))) {
            continue;
        }
        if let Some(name) = spira_config::unit_tier::nested_containers_name(&path) {
            paths.entry(name.to_string()).or_default().insert(path);
        }
    }
    if let Some((name, at)) = paths.iter().find(|(_, at)| at.len() > 1) {
        let at: Vec<&str> = at.iter().map(String::as_str).collect();
        return Err(format!(
            "marked as needing nested containers in {} places: {name}: {}",
            at.len(),
            at.join(" ")
        ));
    }
    Ok(paths.into_keys().collect())
}

/// Workspace crates whose binaries the selected crates' tests launch, declared as
/// `[package.metadata.spira] test-bins = [..]`; sorted, each once.
pub fn test_bins(metadata_json: &str, crates: &[String]) -> Result<Vec<String>, String> {
    let v: serde_json::Value =
        serde_json::from_str(metadata_json).map_err(|e| format!("cargo metadata: {e}"))?;
    let mut out = std::collections::BTreeSet::new();
    for p in v["packages"].as_array().into_iter().flatten() {
        if !p["name"]
            .as_str()
            .is_some_and(|n| crates.iter().any(|c| c == n))
        {
            continue;
        }
        let name = p["name"].as_str().unwrap_or_default();
        for b in gate::compose::package_test_bins(p)? {
            if !v["packages"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|q| q["name"] == b.as_str())
            {
                return Err(format!(
                    "{name}: test-bins names {b}, which is not a workspace crate"
                ));
            }
            out.insert(b);
        }
    }
    Ok(out.into_iter().collect())
}

/// The test-bins of `packages` in `tree`; a name that is not a workspace crate adds nothing.
pub fn tree_test_bins(tree: &Path, packages: &[String]) -> Result<Vec<String>, String> {
    test_bins(&workspace_metadata(tree)?, packages)
}

fn output(cmd: &mut Command) -> Result<Vec<u8>, String> {
    // batch-job: part of a testenv trial, bounded by the trial deadline
    let o = cmd
        .stdin(Stdio::null())
        .counted()
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(o.stdout)
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

/// The crates the unit tier runs: `affected` is what the diff selects (touched plus every
/// transitive dependent); `crates` is what is written for the script, the same list, or under
/// `--tests` only the affected crates that hold a named test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub affected: Vec<String>,
    pub crates: Vec<String>,
}

/// Writes the crates the tier runs, one per line, the test-bins those crates declare, and the
/// build line the gate runs for the same crates ([`gate::compose::unit_build_words`], one word
/// per line, read by the script); an
/// empty file means the diff touches no crate. Under `--tests` the list is narrowed to the
/// affected crates that hold a named test ([`holding`]), so `cargo test -p` builds those
/// crates and their dependencies, never every dependent of the diff.
pub fn write_crates(
    repo: &Path,
    base: &str,
    rev: &str,
    tree: &Path,
    tests: Option<&[String]>,
    transitive: bool,
) -> Result<Picked, String> {
    let diff = output(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "diff",
                "--raw",
                "-z",
                "--no-renames",
                &format!("{base}...{rev}"),
            ])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE"),
    )
    .map_err(|e| format!("git diff {base}...{rev}: {e}"))?;
    let meta = workspace_metadata(tree)?;
    let picked = pick(&diff, &meta, tree, tests, transitive)?;
    write_picked(tree, &meta, picked)
}

/// The setup's exit when the inner podman cannot start: no test was judged.
pub const NESTED_SETUP_RC: i32 = 69;

/// What the tests of a container that runs containers need, ahead of them: the variable they
/// require, no target runner, an inner podman that stores without overlayfs, and the images the
/// drills start without pulling.
const NESTED_SETUP: &str = r#"export SPIRA_VM_CONTAINER_TEST=1 CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER=env
mkdir -p "$HOME/.config/containers" && printf '[storage]\ndriver = "vfs"\n' > "$HOME/.config/containers/storage.conf" || exit 69
for image in $(sed -n 's/^VM_IMAGE=//p;s/^GRAFANA_IMAGE=//p' spira/metrics/stack.env); do
    podman pull -q "$image" >/dev/null || { echo "unit-tests: the inner podman cannot pull $image" >&2; exit 69; }
done
"#;

/// Makes the script's test step the round's unit run ([`gate::compose::unit_test_phase`]): one
/// process per test under nextest and its per-test deadlines. The script's filters and skips
/// arrive as its arguments. It replaces the script's process, so no test has a script for an
/// ancestor, and therefore stamps the target itself.
pub fn write_test_step(
    tree: &Path,
    metadata_json: &str,
    unit_deadline: (u64, u64),
    integration_deadline: (u64, u64),
    threads: u64,
    nested: bool,
) -> Result<(), String> {
    let read = |rel: &str| {
        std::fs::read_to_string(tree.join(rel)).map_err(|e| format!("cannot read {rel}: {e}"))
    };
    let crates: Vec<String> = read(CRATES_REL)?.lines().map(str::to_string).collect();
    let members = gate::compose::parse_metadata(metadata_json)?;
    let deny = spira_config::unit_tier::DenyList::default();
    // Serial when nested: every test drives the one inner podman, and removes by shared labels.
    let (ignored, threads) = match nested {
        true => (" --run-ignored all", 1),
        false => ("", threads),
    };
    let mut phase = gate::compose::unit_test_phase(
        &crates,
        gate::compose::targets_of(&crates, &members),
        &deny,
        &format!(r#"{ignored} --no-tests=pass --test-threads={threads} -- "$@""#),
    );
    // The test sandbox is offline and nextest reads the metadata of every crate in the lock.
    let mut setup = "cargo fetch --locked --quiet >&2 || :\n";
    if nested {
        // The container is the isolation: the test sandbox has no network and one uid, and a
        // container needs both.
        phase = phase.replace(&format!("{} ", gate::compose::AROUND), "");
        setup = NESTED_SETUP;
    }
    let config = spira_config::unit_tier::nextest_config(
        unit_deadline,
        integration_deadline,
        &deny,
        "debug",
    );
    let mut words = spira_config::unit_tier::wrapper_build_words(None);
    if selects_unifier(&crates) {
        words.push_str(&format!(" -p {}", spira_config::unit_tier::UNIFIER_PACKAGE));
    }
    let wrapper: String = std::iter::once("cargo".to_string())
        .chain(words.split_whitespace().map(String::from))
        .map(|w| format!("{w}\n"))
        .collect();
    let run = format!(
        "{setup}({phase}); _rc=$?; bash spira/target-clean.sh --stamp \"$PWD\" || exit 2; exit $_rc\n"
    );
    for (rel, body) in [
        (gate::compose::NEXTEST_CONFIG, config),
        (WRAPPER_REL, wrapper),
        (RUN_REL, run),
    ] {
        std::fs::write(tree.join(rel), body).map_err(|e| format!("cannot write {rel}: {e}"))?;
    }
    Ok(())
}

fn selects_unifier(crates: &[String]) -> bool {
    crates
        .iter()
        .any(|c| c == spira_config::unit_tier::UNIFIER_PACKAGE)
}

pub fn workspace_metadata(tree: &Path) -> Result<String, String> {
    let meta = output(Command::new("cargo").current_dir(tree).args([
        "metadata",
        "--format-version",
        "1",
        "--no-deps",
        "--offline",
    ]))
    .map_err(|e| format!("cargo metadata: {e}"))?;
    Ok(String::from_utf8_lossy(&meta).into_owned())
}

/// Like [`write_crates`] for a list the caller named: the diff selects nothing.
pub fn write_named(
    tree: &Path,
    named: &[String],
    tests: Option<&[String]>,
) -> Result<Picked, String> {
    let meta = workspace_metadata(tree)?;
    let picked = pick_named(&meta, tree, named, tests)?;
    write_picked(tree, &meta, picked)
}

/// For a diff that touches no crate: every workspace member whose own sources name one of
/// `tests`.
pub fn write_holding(tree: &Path, tests: &[String]) -> Result<Picked, String> {
    let meta = workspace_metadata(tree)?;
    let members = gate::compose::parse_metadata(&meta)?;
    let all: Vec<String> = members.iter().map(|m| m.name.clone()).collect();
    let crates = holding(tree, &members, &all, tests);
    write_picked(
        tree,
        &meta,
        Picked {
            affected: all,
            crates,
        },
    )
}

fn write_picked(tree: &Path, meta: &str, mut picked: Picked) -> Result<Picked, String> {
    gate::compose::with_unifier(&mut picked.crates, &gate::compose::parse_metadata(meta)?);
    let crates = &picked.crates;
    for stale in [RUN_REL, WRAPPER_REL] {
        write_names(&tree.join(stale), tree, &[])?;
    }
    let path = crates_path(tree);
    let body: String = crates.iter().map(|c| format!("{c}\n")).collect();
    std::fs::create_dir_all(path.parent().unwrap_or(tree))
        .and_then(|_| std::fs::write(&path, body))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let mut built = test_bins(meta, crates)?;
    if !built.is_empty() && selects_unifier(crates) {
        built.push(spira_config::unit_tier::UNIFIER_PACKAGE.into());
    }
    let bins: String = built.iter().map(|c| format!("{c}\n")).collect();
    let path = bins_path(tree);
    std::fs::write(&path, bins).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let words: String = gate::compose::unit_build_words(crates)
        .iter()
        .map(|w| format!("{w}\n"))
        .collect();
    let path = tree.join(BUILD_REL);
    std::fs::write(&path, words).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(picked)
}

/// The crates a diff selects: touched plus their dependents (every transitive one, or only the
/// direct ones), narrowed under `--tests` to those holding a named test.
pub fn pick(
    diff: &[u8],
    meta: &str,
    tree: &Path,
    tests: Option<&[String]>,
    transitive: bool,
) -> Result<Picked, String> {
    let affected = gate::compose::select_crates(diff, meta, tree, transitive)?;
    let crates = match tests {
        Some(names) => {
            let members = gate::compose::parse_metadata(meta)?;
            // A name none of them holds may be another crate's: take every crate that holds one.
            let elsewhere = !affected.is_empty()
                && names.iter().any(|n| {
                    holding(tree, &members, &affected, std::slice::from_ref(n)).is_empty()
                });
            let among: Vec<String> = match elsewhere {
                true => members.iter().map(|m| m.name.clone()).collect(),
                false => affected.clone(),
            };
            holding(tree, &members, &among, names)
        }
        None => affected.clone(),
    };
    Ok(Picked { affected, crates })
}

/// The crates a caller named, each checked to be a workspace member, narrowed under `--tests`
/// like a diff's.
pub fn pick_named(
    meta: &str,
    tree: &Path,
    named: &[String],
    tests: Option<&[String]>,
) -> Result<Picked, String> {
    let members = gate::compose::parse_metadata(meta)?;
    crate::cli::check_crates(
        named,
        &members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
    )?;
    let crates = match tests {
        Some(names) => holding(tree, &members, named, names),
        None => named.to_vec(),
    };
    Ok(Picked {
        affected: named.to_vec(),
        crates,
    })
}

/// The crates of `crates` whose own Rust sources name one of `tests`, in their order. A name
/// is cargo's substring filter over a test's path, so its last `::` segment is part of the
/// test function's name or of a module's, and either appears in the crate's sources or, for a
/// module a build script generates from a file stem, in a source path: a crate where neither
/// contains it holds no test the name can match. A nested member's directory and `target/`
/// are not the crate's sources. A name with no segment (`::`) matches every test, so it keeps
/// every crate.
pub fn holding(
    tree: &Path,
    members: &[gate::compose::Member],
    crates: &[String],
    tests: &[String],
) -> Vec<String> {
    let needles: Vec<&str> = tests
        .iter()
        .filter_map(|t| t.rsplit("::").find(|s| !s.is_empty()))
        .collect();
    if needles.len() < tests.len() {
        return crates.to_vec();
    }
    crates
        .iter()
        .filter(|c| {
            let Some(m) = members.iter().find(|m| &m.name == *c) else {
                return true;
            };
            let others: Vec<PathBuf> = members
                .iter()
                .filter(|o| o.name != m.name)
                .map(|o| tree.join(&o.dir))
                .collect();
            names_any(&tree.join(&m.dir), &others, &needles)
        })
        .cloned()
        .collect()
}

fn names_any(dir: &Path, others: &[PathBuf], needles: &[&str]) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        let named = || needles.iter().any(|n| name.contains(n));
        match e.file_type() {
            Ok(t) if t.is_dir() => {
                name != "target"
                    && !name.starts_with('.')
                    && !others.contains(&path)
                    && (named() || names_any(&path, others, needles))
            }
            Ok(t) if t.is_file() && name.ends_with(".rs") => {
                named()
                    || std::fs::read_to_string(&path)
                        .is_ok_and(|src| needles.iter().any(|n| src.contains(n)))
            }
            _ => false,
        }
    })
}

/// Why a crate list that came out empty cannot be believed, or None for a diff that genuinely
/// touches no crate (docs, scripts). An empty diff is a base that is the tip itself, and a Rust
/// source or manifest outside every crate is a selection that missed it.
pub fn no_crate_doubt(repo: &Path, base: &str, rev: &str) -> Result<Option<String>, String> {
    let names = output(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                &format!("{base}...{rev}"),
            ])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE"),
    )
    .map_err(|e| format!("git diff {base}...{rev}: {e}"))?;
    let paths: Vec<String> = names
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    Ok(doubt(&paths))
}

fn doubt(paths: &[String]) -> Option<String> {
    if paths.is_empty() {
        return Some("selects no crate and is empty".into());
    }
    let rust: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|p| p.ends_with(".rs") || p.rsplit('/').next() == Some("Cargo.toml"))
        .collect();
    (!rust.is_empty()).then(|| {
        format!(
            "selects no crate but touches Rust sources: {}",
            rust.join(" ")
        )
    })
}

/// Seconds cargo spent building, summed over its `Finished ... in 1m 06s` / `in 7.92s` lines
/// (the bins build and the test build each print one); None when it printed none.
pub fn build_seconds(output: &str) -> Option<f64> {
    let secs: Vec<f64> = output
        .lines()
        .filter(|l| l.trim_start().starts_with("Finished "))
        .filter_map(|l| duration_secs(l.rsplit_once(" in ")?.1))
        .collect();
    (!secs.is_empty()).then(|| (secs.iter().sum::<f64>() * 10.0).round() / 10.0)
}

fn duration_secs(text: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut any = false;
    for word in text.split_whitespace() {
        let (num, unit) = word.split_at(word.find(|c: char| c.is_alphabetic())?);
        let n: f64 = num.parse().ok()?;
        total += n * match unit {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            _ => return None,
        };
        any = true;
    }
    any.then_some(total)
}

/// The record fields a run's `.out` text states: what was compiled, built and failed.
pub fn read_back(output: &str, rec: &mut gate::unitrecord::UnitRecord) {
    let count = |p: &str| {
        output
            .lines()
            .filter(|l| l.trim_start().starts_with(p))
            .count() as u64
    };
    rec.compiled = Some(count("Compiling "));
    rec.fresh = Some(count("Fresh ")).filter(|n| *n > 0);
    rec.build_s = build_seconds(output);
    rec.failing = failing(output).into_iter().map(|(n, _)| n).collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: &str = "running 2 tests\ntest a::ok ... ok\ntest a::bad ... FAILED\n\nfailures:\n\n---- a::bad stdout ----\nthread 'a::bad' panicked at src/a.rs:9:5:\nassertion `left == right` failed\n  left: 1\n right: 2\n\nfailures:\n    a::bad\n\nVERDICT RED ran=1 red=unit-tests.sh\n";

    const NEXTEST_RED: &str = "    Starting 2 tests across 1 binary\n        PASS [   0.010s] (1/2) a m::ok::taaaaaa\n        FAIL [   0.020s] (2/2) a m::bad::tbbbbbb\n  stdout ───\n    running 1 test\n    test m::bad::tbbbbbb ... FAILED\n  stderr ───\n    thread 'm::bad::tbbbbbb' panicked at src/a.rs:9:5:\n    no broker\n────────────\n     Summary [   0.030s] 2 tests run: 1 passed, 1 failed, 0 skipped\n        FAIL [   0.020s] (2/2) a m::bad::tbbbbbb\ngate-substep unit secs=1\n        SKIP [         ] (───) a::it s::left_out::tcccccc\n        PASS [   0.010s] (1/1) a::it s::fine::tdddddd\n     Summary [   0.010s] 1 test run: 1 passed, 1 skipped\ngate-substep integration secs=1\n";

    #[test_id(tgm5d1a)]
    #[test]
    fn a_filtered_run_left_out_only_the_marked_tests_its_filters_select() {
        let out = "  SKIP [         ] (───) c::it m::boxed_one::needs_nested_containers::t000000\n  SKIP [         ] (───) c::it m::slow_one::t000001\n";
        let f = |w: &str| left_out(out, Some(&[w.to_string()])).unwrap();
        assert_eq!(f("m::"), ["boxed_one"]);
        assert!(f("other").is_empty());
        assert_eq!(left_out(out, None).unwrap(), ["boxed_one"]);
    }

    #[test_id(tok26jn)]
    #[test]
    fn two_marked_tests_of_one_name_are_named_as_an_error() {
        let out = "  SKIP [         ] (───) c::it a::same::needs_nested_containers::t000000\n  SKIP [         ] (───) c::it b::same::needs_nested_containers::t000001\n  SKIP [         ] (───) c::it a::same::needs_nested_containers::t000000\n";
        let e = left_out(out, None).unwrap_err();
        assert!(e.contains("same") && e.contains("2 places"), "{e}");
    }

    #[test_id(t67ut3s)]
    #[test]
    fn a_nextest_runs_tests_are_read_from_both_tiers_and_its_red_is_named_with_its_panic() {
        assert_eq!(
            tests_ran(NEXTEST_RED),
            ["m::ok::taaaaaa", "m::bad::tbbbbbb", "s::fine::tdddddd"]
        );
        let red = failing(NEXTEST_RED);
        assert_eq!(red.len(), 1, "{red:?}");
        assert_eq!(red[0].0, "m::bad::tbbbbbb");
        assert!(red[0].1[1].contains("no broker"), "{red:?}");
    }

    #[test_id(t8ip3hx)]
    #[test]
    fn a_nextest_run_that_matched_no_test_ran_none() {
        let none = "    Starting 0 tests across 1 binary\n     Summary [   0.000s] 0 tests run: 0 passed, 3 skipped\ngate-substep unit secs=0\n";
        assert!(tests_ran(none).is_empty());
    }

    #[test_id(to4ooud)]
    #[test]
    fn a_red_output_names_the_failing_test_and_its_first_three_lines() {
        let f = failing(RED);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].0, "a::bad");
        assert_eq!(f[0].1.len(), 3);
        assert!(f[0].1[1].contains("assertion"));
        assert_eq!(failing_report(RED)[0], "unit-tests: 1 failing test(s):");
        assert_eq!(
            failing("test a ... FAILED\ntest b ... FAILED\ntest a ... FAILED\n").len(),
            2
        );
    }

    #[test_id(tqtcqrc)]
    #[test]
    fn direct_selects_the_touched_crate_and_its_direct_dependents_only() {
        let pkg = |n: &str, dep: Option<&str>| {
            let deps = dep
                .map(|d| format!(r#"{{"path":"/w/{d}"}}"#))
                .unwrap_or_default();
            format!(
                r#"{{"id":"{n}","name":"{n}","manifest_path":"/w/{n}/Cargo.toml","dependencies":[{deps}]}}"#
            )
        };
        let meta = format!(
            r#"{{"workspace_root":"/w","workspace_members":["leaf","mid","top"],"packages":[{},{},{}]}}"#,
            pkg("leaf", None),
            pkg("mid", Some("leaf")),
            pkg("top", Some("mid"))
        );
        let diff = b":100644 100644 aaa bbb M\0leaf/src/lib.rs\0";
        let root = testkit::TempDir::new("unit-pick");
        let tree = &root.join("nonexistent");
        let names = |transitive| pick(diff, &meta, tree, None, transitive).unwrap().crates;
        assert_eq!(names(false), vec!["leaf", "mid"]);
        assert_eq!(names(true), vec!["leaf", "mid", "top"]);
    }

    #[test_id(tq4nm7c)]
    #[test]
    fn a_named_test_no_affected_crate_holds_takes_the_crate_that_does() {
        let pkg = |n: &str| {
            format!(
                r#"{{"id":"path+file:///w/{n}#0.1.0","name":"{n}","manifest_path":"/w/{n}/Cargo.toml","dependencies":[],"targets":[]}}"#
            )
        };
        let meta = format!(
            r#"{{"workspace_root":"/w","workspace_members":["path+file:///w/near#0.1.0","path+file:///w/far#0.1.0"],"packages":[{},{}]}}"#,
            pkg("near"),
            pkg("far")
        );
        let diff = b":100644 100644 aaa bbb M\0near/src/lib.rs\0";
        let root = testkit::TempDir::new("unit-pick-elsewhere");
        for (krate, body) in [("near", "fn here() {}"), ("far", "fn yonder() {}")] {
            let src = root.join(krate).join("src");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("lib.rs"), body).unwrap();
        }
        let crates = |t: &[&str]| {
            let t: Vec<String> = t.iter().map(|s| s.to_string()).collect();
            pick(diff, &meta, root.path(), Some(&t), true)
                .unwrap()
                .crates
        };
        assert_eq!(crates(&["here"]), ["near"]);
        assert_eq!(crates(&["here", "yonder"]), ["far", "near"]);
        assert!(crates(&["nowhere"]).is_empty());
    }

    #[test_id(t7va1xb)]
    #[test]
    fn named_crates_are_written_whatever_the_diff_touches_and_a_stranger_is_refused() {
        let t = testkit::TempDir::new("testenv-unit-named");
        let tree = t.path();
        let members = ["mail", "queue", "round-vm"];
        let list: String = members
            .iter()
            .map(|m| format!("\"{m}\""))
            .collect::<Vec<_>>()
            .join(", ");
        std::fs::write(
            tree.join("Cargo.toml"),
            format!("[workspace]\nresolver = \"2\"\nmembers = [{list}]\n"),
        )
        .unwrap();
        for m in members {
            std::fs::create_dir_all(tree.join(m).join("src")).unwrap();
            std::fs::write(
                tree.join(m).join("Cargo.toml"),
                format!("[package]\nname = \"{m}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            )
            .unwrap();
            std::fs::write(tree.join(m).join("src/lib.rs"), "").unwrap();
        }
        let named = ["mail".to_string(), "queue".to_string()];
        let picked = write_named(tree, &named, None).unwrap();
        assert_eq!(picked.crates, ["mail", "queue"]);
        assert_eq!(
            std::fs::read_to_string(crates_path(tree)).unwrap(),
            "mail\nqueue\n"
        );
        let e = write_named(tree, &["nosuch".to_string()], None).unwrap_err();
        assert!(e.contains("nosuch"), "{e}");
    }

    #[test_id(tz1fr95)]
    #[test]
    fn every_cargo_call_the_tier_writes_selects_the_workspaces_unifier() {
        let u = spira_config::unit_tier::UNIFIER_PACKAGE;
        let t = testkit::TempDir::new("testenv-unit-unifier");
        let tree = t.path();
        std::fs::write(
            tree.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\", \"unify\"]\n",
        )
        .unwrap();
        for (dir, name, rest) in [
            ("a", "a", "[package.metadata.spira]\ntest-bins = [\"b\"]\n"),
            ("b", "b", ""),
            ("unify", u, ""),
        ] {
            std::fs::create_dir_all(tree.join(dir).join("src")).unwrap();
            std::fs::write(
                tree.join(dir).join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}"
                ),
            )
            .unwrap();
            std::fs::write(tree.join(dir).join("src/lib.rs"), "").unwrap();
        }
        write_named(tree, &["a".to_string()], None).unwrap();
        let meta = workspace_metadata(tree).unwrap();
        write_test_step(tree, &meta, (1, 1), (1, 1), 1, false).unwrap();
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(crates_path(tree)), format!("a\n{u}\n"));
        assert_eq!(read(bins_path(tree)), format!("b\n{u}\n"));
        let wrapper = read(tree.join(WRAPPER_REL));
        assert!(wrapper.contains(&format!("-p\n{u}\n")), "{wrapper}");
    }

    #[test_id(tzngm9p)]
    #[test]
    fn write_holding_writes_the_members_whose_sources_name_the_test() {
        let t = testkit::TempDir::new("testenv-unit-holding");
        let tree = t.path();
        std::fs::write(
            tree.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n",
        )
        .unwrap();
        for m in ["a", "b"] {
            std::fs::create_dir_all(tree.join(m).join("src")).unwrap();
            std::fs::write(
                tree.join(m).join("Cargo.toml"),
                format!("[package]\nname = \"{m}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            )
            .unwrap();
            std::fs::write(
                tree.join(m).join("src/lib.rs"),
                if m == "b" {
                    "#[test] fn only_in_b() {}"
                } else {
                    ""
                },
            )
            .unwrap();
        }
        let p = write_holding(tree, &["only_in_b".to_string()]).unwrap();
        assert_eq!(p.crates, ["b"]);
        assert_eq!(std::fs::read_to_string(crates_path(tree)).unwrap(), "b\n");
        let p = write_holding(tree, &["nowhere".to_string()]).unwrap();
        assert!(p.crates.is_empty());
        assert_eq!(std::fs::read_to_string(crates_path(tree)).unwrap(), "");
    }

    #[test_id(tbne6ze)]
    #[test]
    fn the_build_line_the_tier_writes_is_the_one_the_gate_runs() {
        let git = |dir: &Path, args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        let t = testkit::TempDir::new("testenv-unit-build-line");
        let repo = t.path();
        std::fs::create_dir_all(repo.join("spira-sim/src")).unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"spira-sim\"]\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("spira-sim/Cargo.toml"),
            "[package]\nname = \"spira-sim\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("spira-sim/src/lib.rs"), "").unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(
            repo,
            &["-c", "user.name=t", "-c", "user.email=t@t", "add", "."],
        );
        git(
            repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "base",
            ],
        );
        git(repo, &["checkout", "-q", "-b", "work"]);
        std::fs::write(repo.join("spira-sim/src/lib.rs"), "// changed\n").unwrap();
        git(
            repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qam",
                "change",
            ],
        );

        let picked = write_crates(repo, "main", "work", repo, None, true).unwrap();
        assert_eq!(picked.crates, ["spira-sim"]);
        let written: Vec<String> = std::fs::read_to_string(repo.join(BUILD_REL))
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        let [gate_build, _] = gate::compose::unit_commands(
            &["spira-sim".into()],
            Default::default(),
            7,
            &Default::default(),
        );
        assert_eq!(
            gate_build.1.strip_prefix("CARGO_BUILD_JOBS=7 ").unwrap(),
            written.join(" ")
        );
    }

    #[test_id(txeiznx)]
    #[test]
    fn a_green_output_names_no_failing_test() {
        assert!(failing("test a::ok ... ok\ntest result: ok.\n").is_empty());
        assert!(failing_report("test a::ok ... ok\n").is_empty());
    }

    #[test_id(tapvgok)]
    #[test]
    fn write_deny_turns_test_rows_into_id_suffixes_and_removes_the_file_when_none() {
        let dir = testkit::TempDir::new("deny");
        let path = dir.path().join(DENY_REL);
        let d = spira_config::unit_tier::DenyList::parse("disabled\ttest:t0aaaaa\tsp-x\t9999999999\nquarantined\ttest:t0bbbbb\tsp-x\t9999999999\ndisabled\tsuite:test-x.sh\tsp-x\t9999999999\n").unwrap();
        assert_eq!(
            write_deny(dir.path(), &d).unwrap(),
            ["::t0aaaaa", "::t0bbbbb"]
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "::t0aaaaa\n::t0bbbbb\n"
        );
        write_deny(dir.path(), &spira_config::unit_tier::DenyList::default()).unwrap();
        assert!(!path.exists());
    }

    #[test_id(tc4f3k9)]
    #[test]
    fn an_empty_crate_list_is_doubted_for_an_empty_diff_or_a_rust_path_and_believed_for_docs() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(doubt(&[]).as_deref(), Some("selects no crate and is empty"));
        assert_eq!(
            doubt(&p(&["notes.md", "tools/gen.rs", "x/Cargo.toml"])).as_deref(),
            Some("selects no crate but touches Rust sources: tools/gen.rs x/Cargo.toml")
        );
        assert_eq!(
            doubt(&p(&["notes.md", "spira/x.sh", "Cargo.toml.md"])),
            None
        );
    }

    #[test_id(tavddip)]
    #[test]
    fn the_caller_name_resolves_to_the_script_and_other_names_pass_through() {
        assert_eq!(resolve("unit-tests"), "unit-tests.sh");
        assert_eq!(resolve("test-a.sh, unit-tests"), "test-a.sh,unit-tests.sh");
        assert_eq!(resolve("test-a.sh"), "test-a.sh");
        assert!(selected(&["unit-tests.sh".to_string()]));
        assert!(!selected(&["test-a.sh".to_string()]));
    }

    const META: &str = r#"{"packages":[
        {"name":"rt","metadata":{"spira":{"test-bins":["lc"]}}},
        {"name":"lc","metadata":null},
        {"name":"plain","metadata":null},
        {"name":"bad","metadata":{"spira":{"test-bins":["ghost"]}}}]}"#;

    #[test_id(tuefyll)]
    #[test]
    fn a_selected_crate_declaring_test_bins_names_them_and_one_declaring_nothing_adds_none() {
        assert_eq!(
            test_bins(META, &["rt".into(), "plain".into()]).unwrap(),
            ["lc"]
        );
        assert!(test_bins(META, &["plain".into()]).unwrap().is_empty());
        assert!(test_bins(META, &["lc".into()]).unwrap().is_empty());
    }

    #[test_id(ttlfbx8)]
    #[test]
    fn the_tests_libtest_ran_are_its_ok_and_failed_lines_and_never_an_ignored_one() {
        let out = "running 3 tests\n\
            test tests::one_name ... ok\n\
            test tests::two_name ... FAILED\n\
            test tests::slow_one ... ignored, needs a database\n\
            test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out\n\
            test src/lib.rs - doc (line 3) ... ok\n";
        assert_eq!(
            tests_ran(out),
            [
                "tests::one_name",
                "tests::two_name",
                "src/lib.rs - doc (line 3)"
            ]
        );
        let failing = "test tests::real ... FAILED\n\nfailures:\n\n---- tests::real stdout ----\ntest tests::printed ... ok\n\nfailures:\n    tests::real\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n";
        assert_eq!(tests_ran(failing), ["tests::real"]);
        assert!(tests_ran("running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out\n").is_empty());
    }

    #[test_id(tb2k8a5)]
    #[test]
    fn a_crate_holds_a_name_its_own_sources_or_source_paths_contain_and_never_one_only_a_nested_member_or_target_contains(
    ) {
        let t = testkit::TempDir::new("testenv-unit-holding");
        let put = |rel: &str, body: &str| {
            let p = t.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        put("outer/src/lib.rs", "mod sweep;\n");
        put(
            "outer/src/sweep/tests.rs",
            "#[test]\nfn a_stale_slot_is_swept() {}\n",
        );
        put(
            "outer/inner/src/lib.rs",
            "#[test]\nfn only_inner_has_this() {}\n",
        );
        put(
            "outer/target/debug/build/gen.rs",
            "fn only_target_has_this() {}\n",
        );
        put(
            "plain/src/lib.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/rules.rs\"));\n",
        );
        put("plain/src/rules/no_raw_pr.rs", "#[test]\nfn refused() {}\n");
        let m = |name: &str, dir: &str| gate::compose::Member {
            name: name.into(),
            dir: dir.into(),
            deps: vec![],
            build_deps: vec![],
            targets: Default::default(),
            test_bins: vec![],
            bins: vec![],
            tested_bins: vec![],
            test_wrapper: false,
            integration: false,
            reads: vec![],
        };
        let members = [
            m("outer", "outer"),
            m("inner", "outer/inner"),
            m("plain", "plain"),
        ];
        let crates: Vec<String> = ["outer", "inner", "plain"].map(String::from).to_vec();
        let held = |names: &[&str]| {
            holding(
                t.path(),
                &members,
                &crates,
                &names.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(held(&["sweep::tests::a_stale_slot"]), ["outer"]);
        assert_eq!(held(&["sweep"]), ["outer"]);
        assert_eq!(held(&["only_inner_has_this"]), ["inner"]);
        assert!(held(&["only_target_has_this"]).is_empty());
        assert_eq!(
            held(&["a_stale_slot_is_swept", "only_inner_has_this"]),
            ["outer", "inner"]
        );
        // a module a build script makes from a file stem is named by the path alone
        assert_eq!(held(&["rules::no_raw_pr"]), ["plain"]);
        assert_eq!(held(&["::"]), ["outer", "inner", "plain"]);
    }

    #[test_id(tqflkvz)]
    #[test]
    fn a_test_bin_that_is_not_a_workspace_crate_is_refused() {
        assert!(test_bins(META, &["bad".into()])
            .unwrap_err()
            .contains("ghost"));
    }

    #[test_id(tiestaa)]
    #[test]
    fn the_finished_line_gives_the_build_seconds_and_no_finished_line_gives_none() {
        let fin = |t: &str| {
            format!("   Compiling a v0.1.0\n    Finished `dev` profile [unoptimized] target(s) in {t}\n")
        };
        assert_eq!(build_seconds(&fin("1m 06s")), Some(66.0));
        assert_eq!(build_seconds(&fin("7.92s")), Some(7.9));
        assert_eq!(
            build_seconds(&format!("{}{}", fin("1m 06s"), fin("4.0s"))),
            Some(70.0)
        );
        assert_eq!(
            build_seconds("   Compiling a v0.1.0\nerror: could not compile\n"),
            None
        );
    }

    #[test_id(t0l3asb)]
    #[test]
    fn read_back_counts_compiled_units_and_names_the_failing_tests() {
        let out = "   Compiling a v1\n   Compiling b v1\n    Finished x in 2.0s\ntest m::bad ... FAILED\n";
        let mut r = gate::unitrecord::UnitRecord::default();
        read_back(out, &mut r);
        assert_eq!((r.compiled, r.fresh, r.build_s), (Some(2), None, Some(2.0)));
        assert_eq!(r.failing, vec!["m::bad".to_string()]);
    }

    /// Spins until the cap's clock has had `span` of wall time to move in.
    fn pass(span: Duration) {
        let began = Instant::now();
        while began.elapsed() < span {
            // clock-safe: the cap meters Instant and takes no injected clock; this is the time it must or must not count
            std::thread::yield_now();
        }
    }

    #[test_id(tcpwolh)]
    #[test]
    fn the_cap_stands_still_while_the_script_compiles_and_runs_once_the_marker_is_written() {
        let tree = testkit::TempDir::new("testenv-build-watch");
        let armed = crate::cap::arm(crate::cap::Cap {
            secs: 600,
            source: "test",
        });
        let watch = hold_until_built(tree.path(), Duration::from_secs(600)).unwrap();
        let (before, shown) = (crate::cap::left().unwrap(), crate::cap::remaining());
        pass(Duration::from_millis(100));
        let held = crate::cap::left().unwrap();
        assert!(
            before - held.min(before) < Duration::from_millis(50),
            "{before:?} -> {held:?}"
        );
        assert_eq!(crate::cap::remaining(), shown);
        std::fs::write(tree.path().join(BUILT_REL), "built\n").unwrap();
        // clock-safe: waits for the watch's signal, its released hold
        while !crate::cap::armed_here() {
            std::thread::yield_now();
        }
        let built = crate::cap::left().unwrap();
        pass(Duration::from_millis(100));
        assert!(built - crate::cap::left().unwrap() >= Duration::from_millis(100));
        assert!(!watch.finish());
        armed.finish();
    }

    #[test_id(tiu9i90)]
    #[test]
    fn a_new_watch_empties_the_marker_an_earlier_run_left() {
        let tree = testkit::TempDir::new("testenv-build-watch-old");
        std::fs::create_dir_all(tree.path().join("target")).unwrap();
        std::fs::write(tree.path().join(BUILT_REL), "built\n").unwrap();
        let watch = hold_until_built(tree.path(), Duration::from_secs(600)).unwrap();
        assert_eq!(
            std::fs::read_to_string(tree.path().join(BUILT_REL)).unwrap(),
            ""
        );
        assert!(!watch.finish());
    }
}

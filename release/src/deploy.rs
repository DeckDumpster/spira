//! The deployment adapter: an operator's program that says which unit files and environment
//! files a release needs on this host, in place of the built-in unit templates. The exchange is
//! documented in `release/README.md` ("Deployment adapter").

use crate::fsutil;
use crate::local_units::{self, LocalUnits};
use crate::machine::Ready;
use crate::systemctl::{Systemctl, Watch};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

pub const KEY: &str = "SPIRA_DEPLOY_ADAPTER";
pub const READY_KEY: &str = "SPIRA_DEPLOY_READY_SECS";
const CONFIG_KEY: &str = "spira.deploy_adapter";
const RECORD: &str = "deployed";
const DEADLINE: &str = "60";
pub const SPIRA_DROPINS: [&str; 2] = ["50-spira-intake.conf", "cadence.conf"];
const UNIT_TYPES: [&str; 6] = ["service", "socket", "timer", "path", "target", "slice"];
const UNIT_SECTIONS: [&str; 7] = [
    "Unit", "Service", "Socket", "Timer", "Path", "Install", "Slice",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Unit,
    Environment,
    DropIn,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Unit => "unit",
            Kind::Environment => "environment",
            Kind::DropIn => "drop-in",
        }
    }
}

/// One file a plan wants. Never printed with its content.
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub kind: Kind,
    pub content: String,
    pub mode: u32,
    pub enabled: bool,
}

impl Entry {
    /// The unit's file name.
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} (mode {:o}, {} bytes)",
            self.kind.word(),
            self.path.display(),
            self.mode,
            self.content.len()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub entries: Vec<Entry>,
}

impl Plan {
    pub fn units(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.kind == Kind::Unit)
    }

    fn has(&self, path: &Path) -> bool {
        self.entries.iter().any(|e| e.path == path)
    }
}

/// What the adapter is told: one JSON object on stdin.
pub struct Request<'a> {
    pub sha: &'a str,
    pub release: &'a Path,
    pub instance: &'a str,
    pub unit_dir: &'a Path,
    pub config: &'a str,
}

impl Request<'_> {
    fn json(&self) -> String {
        json!({
            "sha": self.sha,
            "release": self.release,
            "instance": self.instance,
            "unit_dir": self.unit_dir,
            "config": self.config,
        })
        .to_string()
    }
}

/// What the adapter's readiness probe is told: one JSON object on stdin.
pub struct ReadyRequest<'a> {
    pub sha: &'a str,
    pub release: &'a Path,
    pub instance: &'a str,
    pub units: &'a [String],
}

impl ReadyRequest<'_> {
    fn json(&self) -> String {
        json!({
            "sha": self.sha,
            "release": self.release,
            "instance": self.instance,
            "units": self.units,
        })
        .to_string()
    }
}

/// Runs `<program> render` and `<program> ready`. A seam so a test can answer without a process.
pub trait Adapter {
    /// The adapter's stdout when it exits 0; otherwise why not, without its stdout.
    fn render(&self, program: &Path, request: &str) -> Result<String, String>;

    /// `Ok` when `<program> ready` exits 0 within `deadline`; otherwise why not: the last line it
    /// wrote to stderr, that it overran, or that it could not be run.
    fn ready(&self, program: &Path, request: &str, deadline: Duration) -> Result<(), String>;
}

/// Asks the adapter whether the release is ready; every way of not being so is a reason.
pub fn ready(
    adapter: &dyn Adapter,
    program: &Path,
    request: &ReadyRequest,
    deadline: Duration,
) -> Ready {
    match adapter.ready(program, &request.json(), deadline) {
        Ok(()) => Ready::Yes,
        Err(why) => Ready::No(why),
    }
}

pub struct RealAdapter {
    pub deadline_secs: String,
}

impl Default for RealAdapter {
    fn default() -> Self {
        RealAdapter {
            deadline_secs: DEADLINE.into(),
        }
    }
}

impl Adapter for RealAdapter {
    fn render(&self, program: &Path, request: &str) -> Result<String, String> {
        let out = Self::run(program, "render", &self.deadline_secs, request)?;
        match out.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            Some(spira_config::bounded::EXIT_DEADLINE) => Err(format!(
                "{} render overran its deadline of {} s",
                program.display(),
                self.deadline_secs
            )),
            _ => Err(format!(
                "{} render failed ({}): {}",
                program.display(),
                out.status,
                first_line(&String::from_utf8_lossy(&out.stderr))
            )),
        }
    }

    fn ready(&self, program: &Path, request: &str, deadline: Duration) -> Result<(), String> {
        let secs = deadline.as_secs_f64();
        let out = Self::run(program, "ready", &format!("{secs}s"), request)?;
        match out.status.code() {
            Some(0) => Ok(()),
            Some(spira_config::bounded::EXIT_DEADLINE) => Err(format!(
                "{} ready overran its deadline of {secs} s",
                program.display()
            )),
            _ => Err(last_line(&String::from_utf8_lossy(&out.stderr))),
        }
    }
}

impl RealAdapter {
    fn run(
        program: &Path,
        verb: &str,
        deadline: &str,
        request: &str,
    ) -> Result<std::process::Output, String> {
        // batch-job: the adapter's own wait, bounded by the deadline passed in
        let mut cmd = spira_config::bounded::bounded_for(program, deadline);
        cmd.arg(verb)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_tree();
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot run {} {verb}: {e}", program.display()))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(request.as_bytes());
        }
        child.wait_with_output().map_err(|e| {
            format!(
                "cannot read the answer of {} {verb}: {e}",
                program.display()
            )
        })
    }
}

fn last_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .rev()
        .find(|l| !l.is_empty())
        .unwrap_or("it said nothing")
        .chars()
        .take(200)
        .collect()
}

fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("it said nothing")
        .chars()
        .take(200)
        .collect()
}

/// The adapter `value` names, `None` when it is empty (the built-in renderer).
pub fn adapter_path(value: &str) -> Result<Option<PathBuf>, String> {
    if value.is_empty() {
        return Ok(None);
    }
    let p = Path::new(value);
    if p.is_absolute() && fsutil::is_executable(p) {
        return Ok(Some(p.to_path_buf()));
    }
    Err(format!("{KEY} ({CONFIG_KEY}) is {value:?}, which is not the absolute path of an executable file; the built-in renderer is not used in its place; nothing changed"))
}

/// The probe's deadline: a positive whole number of seconds, or why it cannot be had. A probe
/// with no deadline would judge nothing.
pub fn ready_deadline(value: &str, refusal: &str) -> Result<Duration, String> {
    if !refusal.is_empty() {
        return Err(format!(
            "cannot tell how long the readiness probe may take ({READY_KEY}), so none is run; nothing changed: {refusal}"
        ));
    }
    match value.trim().parse::<u64>() {
        Ok(n) if n > 0 => Ok(Duration::from_secs(n)),
        _ => Err(format!(
            "{READY_KEY} is {value:?}, which is not a whole number of seconds above zero; nothing changed"
        )),
    }
}

/// What a plan is judged against.
pub struct Rules<'a> {
    pub unit_dir: &'a Path,
    pub releases: &'a Path,
    pub run: Option<&'a Path>,
    pub config_files: Vec<PathBuf>,
    /// Installed units the built-in renderer would manage here.
    pub managed: BTreeSet<String>,
    /// The local-units manifest as the operator keeps it: where it is, and its declarations or why they cannot be read.
    pub local_units: LocalManifest,
}

pub struct LocalManifest {
    pub path: String,
    pub declared: Result<LocalUnits, String>,
}

impl LocalManifest {
    /// The manifest at `path` (`SPIRA_LOCAL_UNITS`), judged by the rules the drift check uses.
    pub fn at(path: &str) -> LocalManifest {
        LocalManifest {
            path: path.to_string(),
            declared: local_units::read(path).map(|t| local_units::local_units(&t)),
        }
    }

    /// As [`LocalManifest::at`], or unreadable when the key itself could not be resolved.
    pub fn of(path: &str, refusal: &str) -> LocalManifest {
        if refusal.is_empty() {
            return LocalManifest::at(path);
        }
        LocalManifest {
            path: path.to_string(),
            declared: Err(refusal.to_string()),
        }
    }

    pub fn none() -> LocalManifest {
        LocalManifest::at("")
    }
}

/// Asks the adapter for `request`'s plan and judges it; the refusal lists every problem.
pub fn render(
    adapter: &dyn Adapter,
    program: &Path,
    request: &Request,
    rules: &Rules,
) -> Result<Plan, String> {
    let refused = |problems: Vec<String>| {
        format!(
            "the deployment adapter's plan for {} is refused; nothing changed:\n  {}",
            request.sha,
            problems.join("\n  ")
        )
    };
    let said = adapter
        .render(program, &request.json())
        .map_err(|e| refused(vec![e]))?;
    let plan = parse(&said).map_err(refused)?;
    let problems = judge(&plan, rules);
    if problems.is_empty() {
        Ok(plan)
    } else {
        Err(refused(problems))
    }
}

fn parse(text: &str) -> Result<Plan, Vec<String>> {
    let doc: Value = serde_json::from_str(text)
        .map_err(|e| vec![format!("the adapter's answer is not JSON: {e}")])?;
    let Some(files) = doc.get("files").and_then(Value::as_array) else {
        return Err(vec![
            "the adapter's answer is not a plan: it has no \"files\" list".into(),
        ]);
    };
    let mut problems = Vec::new();
    let mut entries = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let at = format!("files[{i}]");
        let text = |k: &str| f.get(k).and_then(Value::as_str);
        let (Some(path), Some(kind), Some(content), Some(mode)) =
            (text("path"), text("kind"), text("content"), text("mode"))
        else {
            problems.push(format!("{at}: needs a string path, kind, content and mode"));
            continue;
        };
        let kind = match kind {
            "unit" => Kind::Unit,
            "environment" => Kind::Environment,
            "drop-in" => Kind::DropIn,
            _ => {
                problems.push(format!("{at}: kind must be unit, environment or drop-in"));
                continue;
            }
        };
        let mode = match u32::from_str_radix(mode, 8) {
            Ok(m) if m <= 0o7777 && !mode.is_empty() => m,
            _ => {
                problems.push(format!(
                    "{at}: mode must be an octal string such as \"0644\""
                ));
                continue;
            }
        };
        let enabled = match (kind, f.get("enabled").and_then(Value::as_bool)) {
            (Kind::Unit, None) => {
                problems.push(format!("{at}: a unit must say whether it is enabled"));
                continue;
            }
            (Kind::DropIn, _) => false,
            (_, e) => e.unwrap_or(false),
        };
        entries.push(Entry {
            path: PathBuf::from(path),
            kind,
            content: content.to_string(),
            mode,
            enabled,
        });
    }
    if problems.is_empty() {
        Ok(Plan { entries })
    } else {
        Err(problems)
    }
}

fn normal(p: &Path) -> bool {
    p.is_absolute()
        && !p.as_os_str().as_encoded_bytes().contains(&b'\n')
        && p.components()
            .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
}

fn canonical_parent(p: &Path) -> Option<PathBuf> {
    fs::canonicalize(p.parent()?)
        .ok()
        .map(|d| d.join(p.file_name().unwrap_or_default()))
}

/// Whether `path` is `dir` or lies under it, as written or as the filesystem resolves them.
fn within(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir)
        || matches!((canonical_parent(path), fs::canonicalize(dir)), (Some(p), Ok(d)) if p.starts_with(&d))
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((canonical_parent(a), canonical_parent(b)), (Some(x), Some(y)) if x == y)
}

fn valid_unit_name(name: &str) -> bool {
    let Some((stem, ty)) = name.rsplit_once('.') else {
        return false;
    };
    UNIT_TYPES.contains(&ty)
        && !stem.is_empty()
        && !stem.starts_with('.')
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '\\' | '@' | '-'))
}

fn is_unit_file(content: &str) -> bool {
    let mut sections = 0;
    let mut continued = false;
    for line in content.lines() {
        let t = line.trim();
        let was = std::mem::replace(&mut continued, t.ends_with('\\'));
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') || was {
            continue;
        }
        if let Some(name) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            if !UNIT_SECTIONS.contains(&name) {
                return false;
            }
            sections += 1;
        } else if sections == 0 || !t.contains('=') {
            return false;
        }
    }
    sections > 0
}

/// Why `path` cannot be written by an activation, or `None`.
fn target_problem(path: &Path) -> Option<String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Some(format!(
                "{} is a symlink (an operator's mask)",
                path.display()
            ))
        }
        Ok(m) if !m.is_file() => return Some(format!("{} is not a regular file", path.display())),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Some(format!("cannot look at {}: {e}", path.display())),
    }
    unwritable(path.parent()?)
}

fn unwritable(dir: &Path) -> Option<String> {
    let writable = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes())
        .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) } == 0)
        && dir.is_dir();
    (!writable).then(|| format!("the directory {} cannot be written", dir.display()))
}

fn judge_unit(e: &Entry, rules: &Rules, problems: &mut Vec<String>) {
    let direct = e.path.parent() == Some(rules.unit_dir)
        || matches!((canonical_parent(&e.path), canonical_parent(&rules.unit_dir.join(e.name()))), (Some(a), Some(b)) if a == b);
    if !direct {
        problems.push(format!(
            "unit {} is not directly in the unit directory {}",
            e.path.display(),
            rules.unit_dir.display()
        ));
        return;
    }
    if !valid_unit_name(&e.name()) {
        problems.push(format!("{} is not a valid unit name", e.name()));
    }
    if !is_unit_file(&e.content) {
        problems.push(format!("the content of {} is not a unit file", e.name()));
    }
}

fn judge_environment(e: &Entry, rules: &Rules, problems: &mut Vec<String>) {
    let at = e.path.display();
    let forbidden = [
        (Some(rules.unit_dir), "the unit directory"),
        (Some(rules.releases), "the releases directory"),
        (rules.run, "the run directory"),
    ];
    for (dir, what) in forbidden {
        if dir.is_some_and(|d| within(&e.path, d)) {
            problems.push(format!("environment file {at} is in {what}"));
        }
    }
    if rules.config_files.iter().any(|c| same_file(&e.path, c)) {
        problems.push(format!(
            "environment file {at} is a file of the operator's config"
        ));
    }
}

fn valid_fragment_name(name: &str) -> bool {
    name.strip_suffix(".conf").is_some_and(|stem| {
        !stem.is_empty()
            && !stem.starts_with('.')
            && stem.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '\\' | '@' | '-')
            })
    })
}

/// The `<unit_dir>/<unit>.d/<fragment>.conf` shape of a drop-in's path: the directory and the parent unit's name.
fn dropin_dir<'p>(path: &'p Path, unit_dir: &Path) -> Option<(&'p Path, String)> {
    let dir = path.parent()?;
    let dirname = dir.file_name()?.to_string_lossy().into_owned();
    let direct = dir.parent() == Some(unit_dir)
        || matches!((canonical_parent(dir), canonical_parent(&unit_dir.join(&dirname))), (Some(a), Some(b)) if a == b);
    direct.then(|| {
        (
            dir,
            dirname.strip_suffix(".d").unwrap_or(&dirname).to_string(),
        )
    })
}

/// The parent unit a drop-in at `path` belongs to.
pub fn dropin_parent(path: &Path) -> Option<String> {
    let dirname = path.parent()?.file_name()?.to_string_lossy().into_owned();
    dirname.strip_suffix(".d").map(str::to_string)
}

fn judge_dropin(e: &Entry, plan: &Plan, rules: &Rules, problems: &mut Vec<String>) {
    let at = e.path.display();
    let Some((dir, parent)) = dropin_dir(&e.path, rules.unit_dir) else {
        problems.push(format!(
            "drop-in {at} is not exactly {}/<unit>.d/<fragment>.conf",
            rules.unit_dir.display()
        ));
        return;
    };
    let dirname = dir.file_name().unwrap_or_default().to_string_lossy();
    if !dirname.ends_with(".d") || !valid_unit_name(&parent) {
        problems.push(format!(
            "drop-in {at}: {dirname} is not <valid unit name>.d"
        ));
    } else if !plan.units().any(|u| u.name() == parent) {
        problems.push(format!(
            "drop-in {at} belongs to {parent}, which is not a unit of this plan: another owner's unit, or none, so the plan does not own its drop-in"
        ));
    }
    let name = e.name();
    if !valid_fragment_name(&name) {
        problems.push(format!(
            "drop-in {at}: {name} is not a fragment name (<name>.conf, not starting with a dot)"
        ));
    }
    if SPIRA_DROPINS.contains(&name.as_str()) {
        problems.push(format!(
            "drop-in {at} is {name}, which another Spira mechanism owns"
        ));
    }
    if !is_unit_file(&e.content) {
        problems.push(format!("the content of drop-in {at} is not a unit file"));
    }
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_symlink() => {
            problems.push(format!("drop-in directory {} is a symlink", dir.display()))
        }
        Ok(m) if !m.is_dir() => problems.push(format!(
            "drop-in directory {} is not a directory",
            dir.display()
        )),
        _ => {}
    }
    if let (Ok(declared), Ok(rel)) = (
        &rules.local_units.declared,
        e.path.strip_prefix(rules.unit_dir),
    ) {
        if declared.declares_exact(&rel.to_string_lossy()) {
            problems.push(format!(
                "drop-in {at} is declared by the operator in {}: remove either the declaration or the plan entry",
                rules.local_units.path
            ));
        }
    }
}

/// Why a drop-in cannot be written: its file is a symlink or not a regular file, or the directory it lands in (the unit directory when `<unit>.d` is not made yet) cannot be written.
fn dropin_target_problem(path: &Path, unit_dir: &Path) -> Option<String> {
    let dir = path.parent()?;
    match fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => target_problem(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => unwritable(unit_dir),
        _ => None,
    }
}

fn judge(plan: &Plan, rules: &Rules) -> Vec<String> {
    let mut problems = Vec::new();
    if plan.units().next().is_none() {
        problems.push("the plan has no unit".into());
    }
    let mut seen = BTreeSet::new();
    for (i, e) in plan.entries.iter().enumerate() {
        if !seen.insert(e.path.clone())
            || plan.entries[..i].iter().any(|o| {
                o.kind == Kind::DropIn && e.kind == Kind::DropIn && same_file(&o.path, &e.path)
            })
        {
            problems.push(format!("{} is named twice", e.path.display()));
        } else if !normal(&e.path) {
            problems.push(format!(
                "{} is not a normalised absolute path",
                e.path.display()
            ));
        } else {
            match e.kind {
                Kind::Unit => judge_unit(e, rules, &mut problems),
                Kind::Environment => judge_environment(e, rules, &mut problems),
                Kind::DropIn => judge_dropin(e, plan, rules, &mut problems),
            }
            problems.extend(match e.kind {
                Kind::DropIn => dropin_target_problem(&e.path, rules.unit_dir),
                _ => target_problem(&e.path),
            });
        }
    }
    if let (Err(why), true) = (
        &rules.local_units.declared,
        plan.entries.iter().any(|e| e.kind == Kind::DropIn),
    ) {
        problems.push(format!(
            "the plan has a drop-in, and whether the operator declares it cannot be told: {why}"
        ));
    }
    let named: BTreeSet<String> = plan.units().map(Entry::name).collect();
    for m in rules.managed.difference(&named) {
        problems.push(format!("{m} is installed and the built-in renderer would manage it, but the plan omits it: add it to the plan or remove it from the host"));
    }
    problems
}

/// Where an activation keeps its records, under the run directory `run`.
pub fn state_dir(run: &Path) -> PathBuf {
    run.join("release")
}

/// [`expected`] for the host's configuration: `SPIRA_DEPLOY_ADAPTER` and `SPIRA_RUN`.
pub fn expected_here() -> Result<Expected, String> {
    let value = spira_config::process::cfg(KEY)?;
    if value.is_empty() {
        return Ok(Expected::Builtin);
    }
    let run = spira_config::process::cfg("SPIRA_RUN")?;
    expected(&value, &state_dir(Path::new(&run)))
}

/// One file the last plan activation placed. The record holds a digest and the mode, never the
/// content: an environment file can carry a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub kind: Kind,
    pub path: PathBuf,
    pub digest: String,
    pub mode: u32,
    pub enabled: bool,
}

impl Placed {
    fn of(e: &Entry) -> Placed {
        Placed {
            kind: e.kind,
            path: e.path.clone(),
            digest: fsutil::sha256_bytes(e.content.as_bytes()),
            mode: e.mode,
            enabled: e.enabled,
        }
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// How the file on the host differs from what was placed, or `None` when it does not.
    fn departure(&self) -> Option<(&'static str, String)> {
        let what = self.kind.word();
        let Ok(bytes) = fs::read(&self.path) else {
            return Some(("MISSING", format!("planned {what}, not on the host")));
        };
        let mode = fs::metadata(&self.path).map(|m| m.mode() & 0o7777).ok();
        let same = fsutil::sha256_bytes(&bytes) == self.digest && mode == Some(self.mode);
        (!same).then(|| {
            (
                "DIFFERS",
                format!("planned {what}, changed since the activation placed it"),
            )
        })
    }
}

/// The files the last plan activation placed, in the plan's order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Record {
    pub files: Vec<Placed>,
}

impl Record {
    pub fn of_plan(plan: &Plan) -> Record {
        Record {
            files: plan.entries.iter().map(Placed::of).collect(),
        }
    }

    /// `None` when no plan activation has been recorded.
    pub fn load(state: &Path) -> Result<Option<Record>, String> {
        let p = state.join(RECORD);
        let text = match fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read {}: {e}", p.display())),
        };
        let bad = |l: &str| format!("{} holds {l:?}, which is not a placed file", p.display());
        let mut files = Vec::new();
        for l in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut f = l.splitn(5, ' ');
            let (Some(kind), Some(digest), Some(mode), Some(enabled), Some(path)) =
                (f.next(), f.next(), f.next(), f.next(), f.next())
            else {
                return Err(bad(l));
            };
            let kind = match kind {
                "unit" => Kind::Unit,
                "environment" => Kind::Environment,
                "drop-in" => Kind::DropIn,
                _ => return Err(bad(l)),
            };
            let enabled = match (kind, enabled) {
                (Kind::Unit, "enabled") => true,
                (Kind::Unit, "disabled") | (Kind::Environment | Kind::DropIn, "-") => false,
                _ => return Err(bad(l)),
            };
            let mode = u32::from_str_radix(mode, 8).map_err(|_| bad(l))?;
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad(l));
            }
            files.push(Placed {
                kind,
                path: PathBuf::from(path),
                digest: digest.into(),
                mode,
                enabled,
            });
        }
        Ok(Some(Record { files }))
    }

    /// The record of a host that names an adapter: one that is missing, or lists no unit, cannot
    /// be answered from.
    pub fn read(state: &Path) -> Result<Record, String> {
        Record::load(state)?
            .filter(|r| r.units().next().is_some())
            .ok_or_else(|| {
                format!(
                    "{} is missing or lists no unit: no activation has recorded the plan the deployment adapter placed, so the units this host should have cannot be told",
                    state.join(RECORD).display()
                )
            })
    }

    pub fn units(&self) -> impl Iterator<Item = &Placed> {
        self.files.iter().filter(|f| f.kind == Kind::Unit)
    }

    pub fn environment_files(&self) -> impl Iterator<Item = &Placed> {
        self.files.iter().filter(|f| f.kind == Kind::Environment)
    }

    pub fn drop_ins(&self) -> impl Iterator<Item = &Placed> {
        self.files.iter().filter(|f| f.kind == Kind::DropIn)
    }

    /// The names of the planned units that are enabled.
    pub fn enabled_units(&self) -> Vec<String> {
        self.units()
            .filter(|u| u.enabled)
            .map(Placed::name)
            .collect()
    }

    pub fn has_unit(&self, name: &str) -> bool {
        self.units().any(|u| u.name() == name)
    }

    /// One `(verb, path, why)` per planned file that is missing or was changed afterwards. Reads
    /// the host only; never names the content of a file.
    pub fn departures(&self) -> Vec<(&'static str, PathBuf, String)> {
        self.files
            .iter()
            .filter_map(|f| f.departure().map(|(v, why)| (v, f.path.clone(), why)))
            .collect()
    }

    fn placed(&self) -> Vec<(Kind, PathBuf)> {
        self.files
            .iter()
            .map(|f| (f.kind, f.path.clone()))
            .collect()
    }

    /// Writes the record under `state`.
    pub fn save(&self, state: &Path) -> Result<(), String> {
        fsutil::write_atomic(&state.join(RECORD), &self.text())
    }

    fn text(&self) -> String {
        self.files
            .iter()
            .map(|f| {
                let enabled = match (f.kind, f.enabled) {
                    (Kind::Environment | Kind::DropIn, _) => "-",
                    (Kind::Unit, true) => "enabled",
                    (Kind::Unit, false) => "disabled",
                };
                format!(
                    "{} {} {:04o} {enabled} {}\n",
                    f.kind.word(),
                    f.digest,
                    f.mode,
                    f.path.display()
                )
            })
            .collect()
    }
}

/// The paths the last plan placed, for the activation that supersedes it.
pub fn read_record(state: &Path) -> Result<Vec<(Kind, PathBuf)>, String> {
    Ok(Record::load(state)?.map(|r| r.placed()).unwrap_or_default())
}

/// Which units a host should have: the plan its last activation placed when it names an adapter,
/// the built-in manifest when it names none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    Builtin,
    Planned(Record),
}

/// `adapter_value` is `SPIRA_DEPLOY_ADAPTER`. With an adapter named, an unreadable record is an
/// error, never `Builtin`.
pub fn expected(adapter_value: &str, state: &Path) -> Result<Expected, String> {
    match adapter_path(adapter_value)? {
        None => Ok(Expected::Builtin),
        Some(_) => Record::read(state).map(Expected::Planned),
    }
}

/// The recorded files this activation takes away: those the plan omits, and with no plan those
/// `managed` does not claim. A target that cannot be removed is a problem, before anything changes.
pub fn removals(
    record: &[(Kind, PathBuf)],
    plan: Option<&Plan>,
    managed: &dyn Fn(Kind, &Path) -> bool,
) -> Result<Vec<(Kind, PathBuf)>, String> {
    let gone: Vec<(Kind, PathBuf)> = record
        .iter()
        .filter(|(k, p)| match plan {
            Some(plan) => !plan.has(p),
            None => !managed(*k, p),
        })
        .cloned()
        .collect();
    let problems: Vec<String> = gone
        .iter()
        .filter_map(|(k, p)| match k {
            Kind::DropIn if p.symlink_metadata().is_err() => None,
            _ => target_problem(p),
        })
        .collect();
    if problems.is_empty() {
        Ok(gone)
    } else {
        Err(format!(
            "the files the last activation placed cannot all be removed; nothing changed:\n  {}",
            problems.join("\n  ")
        ))
    }
}

/// Writes `content` at `path` with `mode`, never readable more widely than `mode`: the file is
/// created with it, not given it afterwards.
pub fn write_file(path: &Path, content: &[u8], mode: u32) -> Result<(), String> {
    let tmp = path.with_file_name(format!(
        ".{}.new",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = fs::remove_file(&tmp);
    let wrote = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(content)?;
            f.set_permissions(fs::Permissions::from_mode(mode))
        })
        .and_then(|()| fs::rename(&tmp, path));
    wrote.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot write {}: {e}", path.display())
    })
}

struct Prior {
    path: PathBuf,
    content: Option<Vec<u8>>,
    mode: u32,
}

struct UnitPrior {
    unit: String,
    enabled: bool,
    up: bool,
}

/// What the files a switch touches held before it, so an undo puts every one back.
pub struct Snapshot {
    priors: Vec<Prior>,
    removed: Vec<UnitPrior>,
    added: Vec<String>,
    new_dirs: Vec<PathBuf>,
    record_before: Option<String>,
    record: PathBuf,
}

impl Snapshot {
    /// Reads the earlier state of every planned and removed path, and of each removed unit.
    pub fn take(
        sc: &dyn Systemctl,
        watch: &mut Watch,
        state: &Path,
        plan: Option<&Plan>,
        removals: &[(Kind, PathBuf)],
    ) -> Result<Snapshot, String> {
        let planned = plan.map(|p| p.entries.as_slice()).unwrap_or_default();
        let paths = planned
            .iter()
            .map(|e| &e.path)
            .chain(removals.iter().map(|(_, p)| p));
        let mut priors = Vec::new();
        for path in paths {
            let prior = match fs::read(path) {
                Ok(content) => Prior {
                    path: path.clone(),
                    content: Some(content),
                    mode: fs::metadata(path)
                        .map_err(|e| format!("cannot look at {}: {e}", path.display()))?
                        .mode()
                        & 0o7777,
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Prior {
                    path: path.clone(),
                    content: None,
                    mode: 0,
                },
                Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
            };
            priors.push(prior);
        }
        let mut removed = Vec::new();
        for (_, path) in removals.iter().filter(|(k, _)| *k == Kind::Unit) {
            let unit = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            removed.push(UnitPrior {
                enabled: sc.is_enabled(&unit)?,
                up: matches!(
                    watch
                        .state(&unit)
                        .map_err(|e| format!("cannot read the state of {unit}: {e}"))?
                        .active
                        .as_str(),
                    "active" | "activating" | "reloading"
                ),
                unit,
            });
        }
        let added = planned
            .iter()
            .filter(|e| e.kind == Kind::Unit)
            .filter(|e| {
                priors
                    .iter()
                    .any(|p| p.path == e.path && p.content.is_none())
            })
            .map(Entry::name)
            .collect();
        let new_dirs = planned
            .iter()
            .filter(|e| e.kind == Kind::DropIn)
            .filter_map(|e| e.path.parent())
            .filter(|d| !d.exists())
            .map(Path::to_path_buf)
            .collect();
        let record = state.join(RECORD);
        Ok(Snapshot {
            priors,
            removed,
            added,
            new_dirs,
            record_before: fs::read_to_string(&record).ok(),
            record,
        })
    }

    /// Writes every planned file.
    pub fn place(&self, plan: &Plan) -> Result<(), String> {
        for e in &plan.entries {
            if e.kind == Kind::DropIn {
                if let Some(dir) = e.path.parent() {
                    fs::create_dir_all(dir)
                        .map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
                }
            }
            write_file(&e.path, e.content.as_bytes(), e.mode)?;
        }
        Ok(())
    }

    /// Stops, disables and removes each omitted unit, and removes each omitted file.
    pub fn take_away(
        &self,
        sc: &dyn Systemctl,
        removals: &[(Kind, PathBuf)],
    ) -> Result<(), String> {
        for (kind, path) in removals {
            if *kind == Kind::Unit {
                let unit = path.file_name().unwrap_or_default().to_string_lossy();
                sc.disable_now(&unit)
                    .map_err(|e| format!("cannot stop and disable {unit}: {e}"))?;
            }
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot remove {}: {e}", path.display())),
            }
        }
        Ok(())
    }

    /// Enables and starts each new unit the plan says is enabled.
    pub fn enable_new(&self, sc: &dyn Systemctl, plan: &Plan) -> Result<Vec<String>, String> {
        let mut started = Vec::new();
        for e in plan.units().filter(|e| e.enabled) {
            let name = e.name();
            if self.added.contains(&name) {
                sc.enable_now(&name)
                    .map_err(|e| format!("cannot enable and start {name}: {e}"))?;
                started.push(name);
            }
        }
        Ok(started)
    }

    /// Records the placed files: kind, digest, mode and whether enabled.
    pub fn write_record(&self, plan: Option<&Plan>) -> Result<(), String> {
        let record = plan.map(Record::of_plan).unwrap_or_default();
        if record.files.is_empty() {
            return match fs::remove_file(&self.record) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("cannot clear {}: {e}", self.record.display())),
            };
        }
        fsutil::write_atomic(&self.record, &record.text())
    }

    /// Before the files go back: stops and disables each unit this switch added.
    pub fn undo_added(&self, sc: &dyn Systemctl) -> Vec<String> {
        self.added
            .iter()
            .filter_map(|u| {
                sc.disable_now(u)
                    .err()
                    .map(|e| format!("stop and disable {u}: {e}"))
            })
            .collect()
    }

    /// Puts every touched path and the record back: earlier content and mode, or absent.
    pub fn restore_files(&self) -> Vec<String> {
        let mut errs = Vec::new();
        for p in &self.priors {
            let done = match &p.content {
                Some(c) => write_file(&p.path, c, p.mode),
                None => match fs::remove_file(&p.path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!("cannot remove {}: {e}", p.path.display())),
                },
            };
            errs.extend(done.err());
        }
        for d in &self.new_dirs {
            let _ = fs::remove_dir(d);
        }
        let record = match &self.record_before {
            Some(t) => fsutil::write_atomic(&self.record, t),
            None => match fs::remove_file(&self.record) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("cannot remove {}: {e}", self.record.display())),
            },
        };
        errs.extend(record.err());
        errs
    }

    /// After the reload: units this switch removed or stopped return to their earlier state.
    pub fn restore_units(&self, sc: &dyn Systemctl) -> Vec<String> {
        let mut errs = Vec::new();
        for u in &self.removed {
            let done = match (u.enabled, u.up) {
                (true, true) => sc.enable_now(&u.unit),
                (true, false) => sc.enable(&u.unit),
                (false, true) => sc.restart(&u.unit),
                (false, false) => Ok(()),
            };
            errs.extend(done.err().map(|e| format!("bring back {}: {e}", u.unit)));
        }
        errs
    }
}

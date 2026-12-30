//! `release smoke` and `release smoke-local`: install fresh from a tarball, land one item in a
//! scratch repository with the stub agent, and say PASS or FAIL. The external world is reached
//! only through [`Host`], so the whole run is unit-tested against a fake host and clock.

pub use annotate::main as annotate_main;
mod annotate;
pub mod glibc;
pub mod host;
mod local;
#[cfg(test)]
mod tests;

pub use host::{Cmd, Host, Out, RealHost};
pub use local::{local_main, run_local, LocalArgs};

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

pub const USAGE: &str =
    "usage: release smoke --tarball <path> [--agent <path>] [--executor <path>]\n       release smoke-local <tree>";

/// Everything after the install starts is cut here.
pub const BUDGET_SECS: u64 = 900;

/// The longest any one wait runs on its own, inside the budget.
const WAIT_SECS: u64 = 300;
const POLL_SECS: u64 = 5;
const KICK_SECS: u64 = 120;

pub const SCRATCH_NAME: &str = "smoke-repo";
const EXECUTOR_NAME: &str = "independent";
const EXECUTOR_PERSONA: &str = "builder";
const EXECUTOR_PREFIX: &str = "executor ";
/// The scratch repository's one crate, added for the box drill's `work test`, with the tool's own
/// sandbox runner and a cargo config that names it as the target runner.
const PROBE: &str = "drill-probe";
const PROBE_FILES: [(&str, &str); 6] = [
    (".gitignore", "target\n"),
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"drill-probe\"]\nresolver = \"2\"\n",
    ),
    (
        "Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"drill-probe\"\nversion = \"0.0.0\"\n",
    ),
    (
        "tools/test-sandbox/runner",
        include_str!("../../../tools/test-sandbox/runner"),
    ),
    (
        "tools/test-sandbox/cargo-config.toml",
        include_str!("../../../tools/test-sandbox/cargo-config.toml"),
    ),
    (
        ".cargo/config.toml",
        include_str!("../../../.cargo/config.toml"),
    ),
];
/// The probe's member crate and check row, written into `repo`. Its spawn of a program no release
/// holds has the row's `deps-lint` read its sources. Where `home` holds the pinned environment,
/// its test asks that the sandbox kept that directory on PATH, under the box's other HOME.
fn write_probe(repo: &Path, home: &Path) -> Result<(), String> {
    let put = |file: &str, body: &str| {
        let at = repo.join(file);
        at.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&at, body))
            .map_err(|e| format!("{}: {e}", at.display()))
    };
    let pinned = PathBuf::from(spira_config::spira_env_bin(&home.display().to_string()));
    let kept = match pinned.is_dir() {
        true => format!(
            "    let path = std::env::var_os(\"PATH\").unwrap_or_default();\n    \
             assert!(std::env::split_paths(&path).any(|d| d == std::path::Path::new({pinned:?})), \"{{path:?}}\");\n"
        ),
        false => String::new(),
    };
    put(
        "drill-probe/Cargo.toml",
        "[package]\nname = \"drill-probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )?;
    // Split, or this tree's own deps-lint reads the spawn here.
    let spawn = concat!("std::process::Command::new", "(\"drill-probe-program\")");
    put(
        "drill-probe/src/lib.rs",
        &format!(
            "pub fn probe_spawn() {{\n    let _ = {spawn};\n}}\n#[test]\nfn probe() {{\n{kept}}}\n"
        ),
    )?;
    put(
        ".spira/checks.toml",
        "[[check]]\nname = \"spira-lint\"\nrun = \"spira-lint --only deps-lint\"\nbudget_ms = 300000\n",
    )
}

/// How much of a session's own record a failure shows, from the end.
const SAID_BYTES: usize = 4000;
/// The container backend the smoke's config declares.
const CONTAINER_BACKEND: &str = "podman";
const LANDED_LIFECYCLE: [&str; 5] = ["READY", "WORKING", "SUBMITTED", "CERTIFIED", "LANDED"];

#[derive(Debug, Clone)]
pub struct Opts {
    pub tarball: PathBuf,
    pub agent: Option<PathBuf>,
    /// A built registered executor to land a second item through.
    pub executor: Option<PathBuf>,
    pub home: PathBuf,
    pub xdg_config: PathBuf,
    pub tmp: PathBuf,
    /// This binary: the `release` that runs `install-tarball`.
    pub release_bin: PathBuf,
    pub base_path: String,
    pub managed_settings: PathBuf,
}

impl Opts {
    fn releases(&self) -> PathBuf {
        self.tmp.join("releases")
    }
    fn current(&self) -> PathBuf {
        self.releases().join("current")
    }
    fn toml(&self) -> PathBuf {
        spira_config::toml_path_at(&self.xdg_config.join("spira"))
    }
    fn scratch(&self) -> PathBuf {
        self.home.join(SCRATCH_NAME)
    }
    fn db(&self) -> PathBuf {
        self.home.join(".local/share/spira/db")
    }
    fn agent(&self) -> PathBuf {
        self.agent
            .clone()
            .unwrap_or_else(|| self.current().join("spira/acceptance-agent.sh"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub pass: u32,
    pub fail: u32,
    pub lines: Vec<String>,
}

impl Verdict {
    pub fn code(&self) -> u8 {
        u8::from(self.fail > 0)
    }
}

/// Parse `release smoke`'s arguments; `Err` is a usage error.
pub fn parse_args(argv: &[String]) -> Result<(PathBuf, Option<PathBuf>, Option<PathBuf>), String> {
    let (mut tarball, mut agent, mut executor) = (None, None, None);
    let mut it = argv.iter();
    while let Some(x) = it.next() {
        let (name, inline) = match x.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (x.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("{name} needs a value"))
        };
        match name {
            "--tarball" => tarball = Some(PathBuf::from(value()?)),
            "--agent" => agent = Some(PathBuf::from(value()?)),
            "--executor" => executor = Some(PathBuf::from(value()?)),
            _ => return Err(format!("unknown argument {x}")),
        }
    }
    Ok((
        tarball.ok_or("--tarball <path> is required")?,
        agent,
        executor,
    ))
}

fn past_model(state: &str) -> bool {
    matches!(
        state,
        "SUBMITTED" | "CERTIFIED" | "IN_DELIVERY" | "QUEUED" | "BATCHED" | "LANDED" | "DONE"
    )
}

/// The bead id from `content create`'s "Created issue: <id>" line, past any warning printed
/// ahead of it.
fn extract_bead_id(out: &str) -> Option<String> {
    let rest = &out[out.find("Created issue: ")? + "Created issue: ".len()..];
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        .collect();
    let (p, s) = id.split_once('-')?;
    let s: String = s
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    (!p.is_empty() && !s.is_empty()).then(|| format!("{p}-{s}"))
}

/// A `--json` reply as a list of objects: warning lines before the first line starting with
/// `[` or `{` are dropped; a single object is a one-element list.
fn listed_json(out: &str) -> Option<Vec<serde_json::Value>> {
    let start = out
        .lines()
        .position(|l| l.starts_with('[') || l.starts_with('{'))?;
    let body: Vec<&str> = out.lines().skip(start).collect();
    match serde_json::from_str::<serde_json::Value>(&body.join("\n")).ok()? {
        serde_json::Value::Array(v) => Some(v),
        v @ serde_json::Value::Object(_) => Some(vec![v]),
        _ => None,
    }
}

/// The states a bead passed through per `spira-lc history <id>`: the first applied event's
/// `from_state`, then every applied event's `to_state`, consecutive repeats collapsed. The store
/// returns `applied` as the string "1".
fn lifecycle_states(history_json: &str) -> Vec<String> {
    fn push(out: &mut Vec<String>, s: &str) {
        if out.last().map(String::as_str) != Some(s) {
            out.push(s.to_string());
        }
    }
    let mut out: Vec<String> = Vec::new();
    for e in listed_json(history_json).unwrap_or_default() {
        let applied = e.get("applied").is_some_and(|a| {
            a.as_i64() == Some(1)
                || a.as_bool() == Some(true)
                || a.as_str().is_some_and(|x| x == "1" || x == "true")
        });
        if !applied {
            continue;
        }
        if let (true, Some(f)) = (out.is_empty(), e.get("from_state").and_then(|s| s.as_str())) {
            push(&mut out, f);
        }
        if let Some(s) = e.get("to_state").and_then(|s| s.as_str()) {
            push(&mut out, s);
        }
    }
    out
}

/// The first of `want` that is not found, in order, in `got`; `None` when it all is.
fn missing_in_order<'a>(want: &[&'a str], got: &[String]) -> Option<&'a str> {
    let mut it = got.iter();
    want.iter().copied().find(|w| !it.any(|g| g == w))
}

enum Wait {
    Met,
    TimedOut,
    Cut,
}

struct Smoke<'h> {
    h: &'h dyn Host,
    o: &'h Opts,
    pass: u32,
    fail: u32,
    lines: Vec<String>,
    deadline: Option<u64>,
    /// Why every later check is not reached: the first failure, or the budget.
    blocked: Option<String>,
    item: Option<String>,
    kicks: RefCell<Vec<String>>,
    /// Put before the name of each check of the item landed through the registered executor.
    prefix: &'static str,
}

fn cut_reason() -> String {
    format!("cut at the {BUDGET_SECS} s budget")
}

fn whole(o: &Out) -> String {
    format!("exit {}\n{}", o.rc, o.text)
}

impl<'h> Smoke<'h> {
    fn emit(&mut self, line: String) {
        println!("{line}");
        self.lines.push(line);
    }

    fn ok(&mut self, name: &str) {
        self.pass += 1;
        self.emit(format!("  ok    {name}"));
    }

    fn bad(&mut self, name: &str, reason: &str) {
        self.fail += 1;
        self.emit(format!("  FAIL  {name}: {reason}"));
        self.blocked.get_or_insert_with(|| format!("{name} failed"));
    }

    fn over(&self) -> bool {
        self.deadline.is_some_and(|d| self.h.now() >= d)
    }

    /// Whether `name` may run; when not, it is printed as not reached.
    fn begin(&mut self, name: &str) -> bool {
        let first_cut = self.over() && self.blocked.is_none();
        if self.over() {
            self.blocked = Some(cut_reason());
        }
        match self.blocked.clone() {
            Some(why) => {
                let hist = self
                    .item
                    .clone()
                    .filter(|_| first_cut)
                    .map(|id| self.item_failure(&id))
                    .unwrap_or_default();
                self.fail += 1;
                self.emit(format!("  FAIL  {name}: not reached — {why}{hist}"));
                false
            }
            None => true,
        }
    }

    fn cut(&mut self, name: &str, id: &str) {
        self.blocked = Some(cut_reason());
        let hist = self.item_failure(id);
        self.fail += 1;
        self.emit(format!(
            "  FAIL  {name}: not reached — {}{hist}",
            cut_reason()
        ));
    }

    fn wait(&self, own: u64, mut cond: impl FnMut() -> bool) -> Wait {
        let start = self.h.now();
        loop {
            if self.over() {
                return Wait::Cut;
            }
            if cond() {
                return Wait::Met;
            }
            let now = self.h.now();
            if now.saturating_sub(start) >= own {
                return Wait::TimedOut;
            }
            let left = self.deadline.map_or(own, |d| d.saturating_sub(now));
            self.h.sleep(POLL_SECS.min(left).max(1));
        }
    }

    fn s(p: &Path) -> String {
        p.display().to_string()
    }

    fn launcher_env(&self) -> Vec<(String, String)> {
        let cur = self.o.current();
        vec![
            ("SPIRA_TOML".into(), Self::s(&self.o.toml())),
            ("SPIRA_RELEASE".into(), Self::s(&cur)),
            (
                "PATH".into(),
                format!(
                    "{}:{}:{}",
                    Self::s(&cur.join("bin")),
                    Self::s(&cur.join("spira")),
                    self.o.base_path
                ),
            ),
        ]
    }

    fn tool(&self, name: &str) -> Cmd {
        Cmd::new(name).envs(&self.launcher_env())
    }

    fn install_env(&self) -> Vec<(String, String)> {
        let mut e = self.launcher_env();
        e.extend([
            ("SPIRA_OPERATED".to_string(), "0".to_string()),
            ("SPIRA_RELEASES".into(), Self::s(&self.o.releases())),
            ("SPIRA_HOME_REPO".into(), SCRATCH_NAME.into()),
            ("SPIRA_AGENT".into(), Self::s(&self.o.agent())),
        ]);
        e
    }

    fn git(&self, args: &[&str]) -> Cmd {
        Cmd::new("git")
            .arg("-C")
            .arg(Self::s(&self.o.scratch()))
            .args(args.iter().copied())
    }

    fn answers_text(&self) -> String {
        let o = self.o;
        let db = o.db();
        let data = db.parent().unwrap_or(Path::new("/")).to_path_buf();
        let mut c = String::from("instance = prod\nid_prefix = sp\n");
        c.push_str(&format!(
            "home_repo = {SCRATCH_NAME}\nhome_repo_path = {}\n",
            Self::s(&o.scratch())
        ));
        c.push_str(&format!(
            "db = {}\nrun = {}\n",
            Self::s(&db),
            Self::s(&data.join("run"))
        ));
        c.push_str(&format!(
            "releases = {}\ndolt_data = {}\n",
            Self::s(&o.releases()),
            Self::s(&data.join("dolt"))
        ));
        c.push_str("cr_tz = UTC\ncr_open_hour = 6\ntailscale = false\n");
        c.push_str(&format!("container_backend = {CONTAINER_BACKEND}\n"));
        c.push_str("operated = 0\nmetrics_flush_minutes = 60\ngate_target_cap_mib = 81920\n");
        c.push_str(&format!(
            "metrics_data = {}\nmetrics_grafana_addr = 127.0.0.1:3000\n",
            Self::s(&data.join("metrics"))
        ));
        c.push_str(&format!(
            "release_repo = {}\nagent = {}\n",
            Self::s(&o.tmp.join("release-source")),
            Self::s(&o.agent())
        ));
        c
    }

    fn conf_value(&self, key: &str, extra: &[(&str, &str)]) -> Result<String, String> {
        let conf_sh = self.o.current().join("spira/conf.sh");
        let mut c = Cmd::new("bash")
            .arg("-c")
            .arg(format!(". \"$1\"; printf '%s' \"${{{key}:-}}\""))
            .arg("_")
            .arg(Self::s(&conf_sh))
            .envs(&self.launcher_env())
            .env("SPIRA_CONF_LOADED", "");
        for (k, v) in extra {
            c = c.env(*k, *v);
        }
        let out = self.h.run(&c);
        if out.rc == 0 && !out.out.is_empty() {
            Ok(out.out)
        } else {
            Err(format!(
                "{key}: sourcing conf.sh gave exit {} and {:?}; its output:\n{}",
                out.rc, out.out, out.text
            ))
        }
    }

    fn history(&self, id: &str) -> Out {
        self.h.run(&self.tool("spira-lc").args(["history", id]))
    }

    fn show(&self, id: &str) -> Out {
        self.h.run(&self.tool("spira-lc").args(["show", id]))
    }

    /// The item's lifecycle record, the scheduler's answer and every kick so far, each with
    /// the command that produced it.
    fn item_failure(&self, id: &str) -> String {
        let mut text = String::new();
        let show = self.show(id);
        let hist = self.history(id);
        let sched = self
            .h
            .run(&self.tool("world").args(["scheduler-status", "--json"]));
        let call_state = self.h.run(
            &self
                .tool("world")
                .args(["scheduler-state", "sentinel-call"]),
        );
        for (line, o) in [
            (format!("spira-lc show {id}"), &show),
            (format!("spira-lc history {id}"), &hist),
            ("world scheduler-status --json".to_string(), &sched),
            (
                "world scheduler-state sentinel-call".to_string(),
                &call_state,
            ),
        ] {
            text.push_str(&format!("\n  {line}: exit {}\n{}", o.rc, o.text));
        }
        for k in self.kicks.borrow().iter() {
            text.push_str(&format!("\n  {k}"));
        }
        text.push_str(&self.session_said(id));
        text
    }

    /// What the item's session last said, and the notes that say why it was released.
    fn session_said(&self, id: &str) -> String {
        let run = self.o.db().with_file_name("run");
        let mut text = String::new();
        for ext in ["log", "saga", "executor-failure"] {
            let file = run.join(format!("{id}.{ext}"));
            match fs::read(&file) {
                Ok(b) => {
                    let tail = &b[b.len().saturating_sub(SAID_BYTES)..];
                    text.push_str(&format!(
                        "\n  end of {}:\n{}",
                        file.display(),
                        String::from_utf8_lossy(tail)
                    ));
                }
                Err(e) => text.push_str(&format!("\n  {}: {e}", file.display())),
            }
        }
        let notes = self
            .h
            .run(&self.tool("spira-lc").args(["content", "notes", id]));
        text.push_str(&format!(
            "\n  spira-lc content notes {id}: exit {}\n{}",
            notes.rc, notes.text
        ));
        text
    }

    fn unit_files(&self, glob: &str) -> Vec<String> {
        let o = self.h.run(&Cmd::new("systemctl").args([
            "--user",
            "list-unit-files",
            glob,
            "--output=json",
        ]));
        let rows: Vec<serde_json::Value> = serde_json::from_str(&o.out).unwrap_or_default();
        rows.iter()
            .filter_map(|r| r["unit_file"].as_str().map(str::to_string))
            .collect()
    }

    /// Make the loop take its next step: start the scheduler unit and wait until `task` fires.
    /// What it did is kept for the failure text.
    fn kick(&self, task: &str) {
        let fired = |s: &Smoke| {
            spira_config::scheduler_link::last_fired_ms(
                &s.h.run(&s.tool("world").args(["scheduler-status", "--json"]))
                    .out,
                task,
            )
        };
        let before = fired(self);
        let watchers = self.unit_files("spira-runtime*-watch*.service");
        let unit = self
            .unit_files("spira-sentinel*.service")
            .into_iter()
            .next()
            .or_else(|| {
                self.unit_files("spira-runtime*.service")
                    .into_iter()
                    .find(|u| watchers.iter().all(|w| w != u))
            });
        let Some(unit) = unit else {
            self.kicks.borrow_mut().push(format!("kick {task}: no spira-sentinel or spira-runtime service unit file is installed, so nothing was started"));
            return;
        };
        let start = self
            .h
            .run(&Cmd::new("systemctl").args(["--user", "start", &unit]));
        let state = self.h.run(&Cmd::new("systemctl").args([
            "--user",
            "show",
            &unit,
            "-p",
            "ActiveState,SubState,Result,ExecMainStatus,Environment,FragmentPath,ExecStart",
        ]));
        let verdict = match self.wait(KICK_SECS, || {
            let now = fired(self);
            now.is_some() && now != before
        }) {
            Wait::Met => format!("{task} fired"),
            Wait::TimedOut => format!("{task} did not fire within {KICK_SECS} s of the kick"),
            Wait::Cut => format!("the {BUDGET_SECS} s budget ended the wait before {task} fired"),
        };
        self.kicks.borrow_mut().push(format!(
            "kick {task}: `systemctl --user start {unit}` exit {}, output {:?}; unit state {}; {verdict}",
            start.rc,
            start.text,
            state.text.split_whitespace().collect::<Vec<_>>().join(" ")
        ));
    }

    /// The PATH the installed release's tools search: the unit templates' PATH plus the tail
    /// `conf.sh` appends. The smoke answers no `spira.path`.
    fn installed_path(&self) -> String {
        let (current, home) = (Self::s(&self.o.current()), Self::s(&self.o.home));
        let units = spira_config::release_env::launcher_path(Some(&current), Some(&home), "")
            .expect("release and home are set and the tail is empty");
        spira_config::env_bootstrap::path_tail(&units, "", &home)
    }

    fn prerequisites(&self) -> Vec<String> {
        let mut missing = Vec::new();
        for (tool, fix) in [
            ("dolt", "install dolt and put it on PATH"),
            ("git", "install git and put it on PATH"),
            ("claude", "install the claude client (or its stub) on PATH"),
        ] {
            if !self.h.on_path(tool) {
                missing.push(format!("{tool} is not on PATH: {fix}"));
            }
        }
        // The install and its metrics units never see this process's PATH.
        let path = self.installed_path();
        if !self.h.found_on("podman", &path) {
            missing.push(format!("podman is not on PATH as the installed release searches it ({path}): install podman from the host's packages"));
        }
        let sd = self
            .h
            .run(&Cmd::new("systemctl").args(["--user", "is-system-running"]));
        if sd.rc == 127 || sd.out.is_empty() {
            missing.push("`systemctl --user is-system-running` gives no answer: start a systemd user session (loginctl enable-linger, XDG_RUNTIME_DIR set)".into());
        }
        if !self.o.managed_settings.is_file() {
            missing.push(format!("{} does not exist: install spira/claude-plugins/managed-settings.json there as root", self.o.managed_settings.display()));
        }
        if !self.o.tarball.is_file() {
            missing.push(format!(
                "tarball {} does not exist: pass the path of a spira-*.tar.gz",
                self.o.tarball.display()
            ));
        }
        missing
    }

    fn setup_scratch(&mut self) {
        let name = "scratch repository";
        let (repo, bare) = (
            self.o.scratch(),
            self.o.home.join(format!("{SCRATCH_NAME}.git")),
        );
        let steps = [
            Cmd::new("git").args(["init", "--bare", "--initial-branch=main", &Self::s(&bare)]),
            Cmd::new("git").args(["clone", &Self::s(&bare), &Self::s(&repo)]),
            self.git(&["config", "user.email", "smoke@spira.local"]),
            self.git(&["config", "user.name", "Spira Smoke"]),
            self.git(&["commit", "--allow-empty", "-m", "init"]),
            // outside-door: the drill's own scratch origin, on this disk.
            self.git(&["push", "origin", "main"]),
        ];
        for c in &steps {
            let o = self.h.run(c);
            if o.rc != 0 {
                return self.bad(name, &format!("`{}` {}", c.line(), whole(&o)));
            }
        }
        let row = format!(
            "{SCRATCH_NAME} | {} | push | origin/main | |\n",
            Self::s(&repo)
        );
        let map = spira_config::repos::map_path_at(&self.o.xdg_config.join("spira"));
        let wrote = map
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&map, row));
        match wrote {
            Ok(()) => self.ok(name),
            Err(e) => self.bad(name, &format!("{}: {e}", map.display())),
        }
    }

    fn command_check(&mut self, name: &str, c: &Cmd) {
        if !self.begin(name) {
            return;
        }
        let o = self.h.run(c);
        if o.rc == 0 {
            self.ok(name);
        } else {
            self.bad(name, &format!("`{}` {}", c.line(), whole(&o)));
        }
    }

    fn install(&mut self) {
        self.deadline = Some(self.h.now() + BUDGET_SECS);
        let answers = self.o.tmp.join("answers");
        if let Err(e) = fs::write(&answers, self.answers_text()) {
            return self.bad("install-tarball", &format!("{}: {e}", answers.display()));
        }
        let c = Cmd::new(Self::s(&self.o.release_bin))
            .args(["install-tarball", "--skip-restart"])
            .arg(Self::s(&self.o.tarball))
            .arg("--answers")
            .arg(Self::s(&answers))
            .env("SPIRA_TOML", Self::s(&self.o.toml()))
            .env("SPIRA_RELEASES", Self::s(&self.o.releases()))
            .env("SPIRA_RUN", Self::s(&self.o.tmp.join("run")));
        self.command_check("install-tarball", &c);
        let c = Cmd::new(Self::s(&self.o.current().join("bin/spira-install")))
            .envs(&self.install_env());
        self.command_check("spira-install", &c);
        self.command_check("doctor", &self.tool("doctor"));
        self.world();
        self.glibc();
    }

    fn world(&mut self) {
        let name = "world";
        if !self.begin(name) {
            return;
        }
        let sched = self
            .h
            .run(&self.tool("world").args(["scheduler-status", "--json"]));
        if sched.rc != 0 {
            return self.bad(
                name,
                &format!("`world scheduler-status --json` {}", whole(&sched)),
            );
        }
        let st = self.h.run(&self.tool("world").arg("status"));
        match st
            .text
            .lines()
            .find(|l| l.contains("HALTED") || l.contains("STOPPED"))
        {
            Some(l) if st.rc == 0 => {
                self.bad(name, &format!("the world is not running: {l}\n{}", st.text))
            }
            _ if st.rc != 0 => self.bad(name, &format!("`world status` {}", whole(&st))),
            _ => self.ok(name),
        }
    }

    fn file_item(&mut self) -> Option<String> {
        let name = &format!("{}item filed", self.prefix);
        if !self.begin(name) {
            return None;
        }
        let plan = self.conf_value("SPIRA_PLAN_LABEL", &[("SPIRA_HOME_REPO", SCRATCH_NAME)]);
        let scope = self.conf_value("SPIRA_SCOPE_LABEL", &[]);
        let (Ok(plan), Ok(scope)) = (&plan, &scope) else {
            let conf = self.o.current().join("spira/conf.sh");
            let why: Vec<String> = [&plan, &scope]
                .into_iter()
                .filter_map(|r| r.as_ref().err().cloned())
                .collect();
            self.bad(name, &format!("{} gives no SPIRA_PLAN_LABEL or SPIRA_SCOPE_LABEL, so the item cannot be labelled for a builder\n{}", conf.display(), why.join("\n")));
            return None;
        };
        let labels = format!("{plan},{scope},repo:{SCRATCH_NAME}");
        let body = "Smoke test: prove an item lands end to end.\n\n## Build\n\nCreate smoke-probe-<bead-id>.txt at the root of this repository containing the bead id, commit it on the bead's branch, and submit.\n";
        let create = self
            .tool("spira-lc")
            .args([
                "content",
                "create",
                "--title",
                "smoke: trivial land proof",
                "--labels",
                &labels,
                "--type",
                "task",
                "--body-file",
                "-",
            ])
            .stdin(body);
        let out = self.h.run(&create);
        let Some(id) = extract_bead_id(&out.text) else {
            self.bad(name, &format!("`{}` {}", create.line(), whole(&out)));
            return None;
        };
        let create_bead =
            self.tool("spira-lc")
                .args(["create-bead", &id, "--repo", SCRATCH_NAME, "--ready"]);
        let mut last = self.h.run(&create_bead);
        if last.rc != 0 {
            // The store answers late right after an install; create-bead is idempotent.
            self.wait(30, || {
                last = self.h.run(&create_bead);
                last.rc == 0
            });
        }
        if last.rc != 0 {
            self.bad(
                name,
                &format!(
                    "{id} was created but `{}` {}\ncontent create said:\n{}",
                    create_bead.line(),
                    whole(&last),
                    out.text
                ),
            );
            return None;
        }
        self.ok(&format!("{name} ({id})"));
        self.item = Some(id.clone());
        Some(id)
    }

    fn states(&self, id: &str) -> Vec<String> {
        let h = self.history(id);
        let applied = if h.rc == 0 {
            lifecycle_states(&h.out)
        } else {
            Vec::new()
        };
        if !applied.is_empty() {
            return applied;
        }
        let shown = self.show(id);
        let state = if shown.rc == 0 {
            listed_json(&shown.out).and_then(|v| {
                v.first()
                    .and_then(|b| b["bead"]["state"].as_str().map(str::to_string))
            })
        } else {
            None
        };
        state.into_iter().collect()
    }

    /// One wait of the item's chain: its own failure, or the budget, ends the check.
    fn step(
        &mut self,
        name: &str,
        id: &str,
        what: &str,
        own: u64,
        mut cond: impl FnMut(&Smoke) -> bool,
    ) -> bool {
        let name = &format!("{}{name}", self.prefix);
        if !self.begin(name) {
            return false;
        }
        match self.wait(own, || cond(self)) {
            Wait::Met => {
                self.ok(name);
                true
            }
            Wait::Cut => {
                self.cut(name, id);
                false
            }
            Wait::TimedOut => {
                let hist = self.item_failure(id);
                self.bad(name, &format!("{what} not seen within {own} s{hist}"));
                false
            }
        }
    }

    fn item(&mut self, id: &str, base: &str) {
        self.kick("sentinel-call");
        let claimed = |s: &Smoke| {
            s.states(id)
                .iter()
                .any(|x| spira_store::lc_state::is_working(x) || past_model(x))
        };
        self.step("claimed", id, "the item reaching WORKING", WAIT_SECS, |s| {
            claimed(s)
        });

        let branch = format!("spira/{id}");
        self.step(
            "built",
            id,
            &format!("a commit naming {id} on {branch}"),
            WAIT_SECS,
            |s| {
                s.h.run(&s.git(&["log", "--oneline", &branch]))
                    .out
                    .contains(id)
            },
        );

        let mut kicked = false;
        let certified = |s: &Smoke, kicked: &mut bool| {
            let st = s.states(id);
            if !*kicked && st.iter().any(|x| past_model(x)) {
                *kicked = true;
                s.kick("landing");
            }
            st.iter().any(|x| x == "CERTIFIED" || x == "LANDED")
        };
        self.step("gated", id, "the item reaching CERTIFIED", WAIT_SECS, |s| {
            certified(s, &mut kicked)
        });

        let landed = |s: &Smoke| {
            s.h.run(&s.git(&["fetch", "origin"]));
            let on_origin =
                s.h.run(&s.git(&["log", "--format=%s", &format!("{base}..origin/main")]))
                    .out
                    .contains(id);
            on_origin && missing_in_order(&LANDED_LIFECYCLE, &s.states(id)).is_none()
        };
        if self.step(
            "landed",
            id,
            &format!(
                "a commit naming {id} on origin/main with {} in the history",
                LANDED_LIFECYCLE.join(" -> ")
            ),
            WAIT_SECS,
            |s| landed(s),
        ) {
            return;
        }
        let got = self.states(id);
        if let Some(m) = missing_in_order(&LANDED_LIFECYCLE, &got) {
            self.emit(format!(
                "        history misses {m}: saw [{}]",
                got.join(", ")
            ));
        }
    }
}

/// Run the smoke against `o`; `Err` is the list of missing prerequisites.
pub fn run(h: &dyn Host, o: &Opts) -> Result<Verdict, Vec<String>> {
    let mut s = Smoke {
        h,
        o,
        pass: 0,
        fail: 0,
        lines: Vec::new(),
        deadline: None,
        blocked: None,
        item: None,
        kicks: RefCell::new(Vec::new()),
        prefix: "",
    };
    let missing = s.prerequisites();
    if !missing.is_empty() {
        return Err(missing);
    }
    s.ok("prerequisites");
    s.setup_scratch();
    if s.blocked.is_some() {
        s.install_unreached();
    } else {
        s.install();
    }
    let base =
        s.h.run(&s.git(&["rev-parse", "origin/main"]))
            .out
            .trim()
            .to_string();
    match s.file_item() {
        Some(id) => s.item(&id, &base),
        None => {
            for n in ["claimed", "built", "gated", "landed"] {
                s.begin(n);
            }
        }
    }
    if let Some(exe) = o.executor.as_deref() {
        s.executor_item(exe);
    }
    s.box_drill();
    let verdict = format!(
        "{} passed, {} failed\nverdict: {}",
        s.pass,
        s.fail,
        if s.fail == 0 { "PASS" } else { "FAIL" }
    );
    println!("{verdict}");
    s.lines.push(verdict);
    Ok(Verdict {
        pass: s.pass,
        fail: s.fail,
        lines: s.lines,
    })
}

impl Smoke<'_> {
    /// Registers the built executor for the builder persona and lands a second item through it.
    fn executor_item(&mut self, exe: &Path) {
        self.prefix = EXECUTOR_PREFIX;
        let registered = format!("{EXECUTOR_PREFIX}registered");
        let state = self.o.tmp.join("executor-state");
        let host_bin = self.o.tmp.join("executor-host");
        // The executor's host holds the program that prints a saga and nothing else of the release.
        let path = format!("PATH={}:{}", Self::s(&host_bin), system_paths::SYSTEM_PATH);
        let env = format!("{}/env", system_paths::USR_BIN);
        let command =
            serde_json::json!([env, path, Self::s(exe), "--state", Self::s(&state)]).to_string();
        let toml = Self::s(&self.o.toml());
        let sets = [
            self.tool("spira-config").args([
                "set",
                &format!("executor.{EXECUTOR_NAME}.command"),
                &command,
                &toml,
            ]),
            self.tool("spira-config").args([
                "set",
                &format!("persona.{EXECUTOR_PERSONA}.executor"),
                EXECUTOR_NAME,
                &toml,
            ]),
        ];
        if self.begin(&registered) {
            let adapter = spira_provider_sdk::adapter::PROGRAM;
            let held = fs::create_dir_all(&host_bin).and_then(|()| {
                fs::copy(
                    self.o.current().join("bin").join(adapter),
                    host_bin.join(adapter),
                )
            });
            let failed = held
                .err()
                .map(|e| format!("{adapter} could not be put on the executor's host: {e}"))
                .or_else(|| {
                    sets.iter().find_map(|c| {
                        let o = self.h.run(c);
                        (o.rc != 0).then(|| format!("`{}` {}", c.line(), whole(&o)))
                    })
                });
            match failed {
                Some(why) => self.bad(&registered, &why),
                None => self.ok(&registered),
            }
        }
        let base = self
            .h
            .run(&self.git(&["rev-parse", "origin/main"]))
            .out
            .trim()
            .to_string();
        match self.file_item() {
            Some(id) => self.item(&id, &base),
            None => {
                for n in ["claimed", "built", "gated", "landed"] {
                    self.begin(&format!("{EXECUTOR_PREFIX}{n}"));
                }
            }
        }
        let ran = format!("{EXECUTOR_PREFIX}session recorded");
        if self.begin(&ran) {
            let found = self.h.run(&Cmd::new("find").args([
                Self::s(&state.join("attempts")),
                "-name".into(),
                "started".into(),
            ]));
            if found.rc == 0 && !found.out.trim().is_empty() {
                self.ok(&ran);
            } else {
                self.bad(
                    &ran,
                    &format!("the executor holds no finished session under {}: the item did not run through it\n{}", state.display(), found.text),
                );
            }
        }
    }

    /// Every `work` command a builder needs, in the box of the installed release, with a stand-in
    /// for the tool's review.
    fn box_drill(&mut self) {
        let name = "box drill";
        if !self.begin(name) {
            return;
        }
        if let Err(why) = self.add_probe() {
            return self.bad(name, &why);
        }
        let test = format!("-p {PROBE}");
        let c = self.tool("dwarf").args([
            "box-drill",
            "--stand-in",
            "--repo",
            SCRATCH_NAME,
            "--test",
            &test,
        ]);
        let o = self.h.run(&c);
        if o.rc == 0 {
            return self.ok(name);
        }
        let refused: Vec<&str> = o
            .out
            .lines()
            .filter(|l| l.contains(": refused: "))
            .collect();
        match refused.is_empty() {
            true => self.bad(name, &format!("`{}` {}", c.line(), whole(&o))),
            false => self.bad(name, &refused.join("\n")),
        }
    }

    fn add_probe(&self) -> Result<(), String> {
        let repo = self.o.scratch();
        write_probe(&repo, &self.o.home)?;
        for (file, body) in PROBE_FILES {
            let at = repo.join(file);
            at.parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(&at, body))
                .map_err(|e| format!("{}: {e}", at.display()))?;
        }
        let steps = [
            self.git(&["pull", "--rebase", "origin", "main"]),
            self.git(&["add", "-A"]),
            self.git(&["update-index", "--chmod=+x", "tools/test-sandbox/runner"]),
            self.git(&["commit", "-m", "the box drill's crate"]),
            // outside-door: the drill's own scratch origin, on this disk.
            self.git(&["push", "origin", "main"]),
        ];
        let runner = repo.join("tools/test-sandbox/runner");
        fs::set_permissions(&runner, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", runner.display()))?;
        for c in &steps {
            let o = self.h.run(c);
            if o.rc != 0 {
                return Err(format!("`{}` {}", c.line(), whole(&o)));
            }
        }
        Ok(())
    }

    fn install_unreached(&mut self) {
        for n in [
            "install-tarball",
            "spira-install",
            "doctor",
            "world",
            "glibc",
        ] {
            self.begin(n);
        }
    }
}

/// `release smoke <argv>`: 0 PASS, 1 FAIL, 2 usage or a missing prerequisite.
pub fn main(argv: &[String]) -> u8 {
    let (tarball, agent, executor) = match parse_args(argv) {
        Ok(a) => a,
        Err(m) => {
            eprintln!("release smoke: {m}\n{USAGE}");
            return 2;
        }
    };
    let env = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
    let home = PathBuf::from(env("HOME").unwrap_or_else(|| "/".into()));
    let release_bin = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("release smoke: cannot resolve this binary's own path: {e}");
            return 2;
        }
    };
    let tmp = std::env::temp_dir().join(format!(
        "release-smoke-{}-{}",
        std::process::id(),
        crate::fsutil::now_secs()
    ));
    if let Err(e) = fs::create_dir_all(&tmp) {
        eprintln!("release smoke: cannot make {}: {e}", tmp.display());
        return 2;
    }
    let o = Opts {
        tarball: fs::canonicalize(&tarball).unwrap_or(tarball),
        agent,
        executor,
        xdg_config: env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config")),
        home,
        tmp: tmp.clone(),
        release_bin,
        base_path: std::env::var("PATH").unwrap_or_default(),
        managed_settings: Path::new(system_paths::ETC).join("claude-code/managed-settings.json"),
    };
    let code = match run(&RealHost, &o) {
        Ok(v) => v.code(),
        Err(missing) => {
            for m in &missing {
                eprintln!("release smoke: prerequisite missing — {m}");
            }
            2
        }
    };
    crate::fsutil::make_writable(&tmp);
    let _ = fs::remove_dir_all(&tmp);
    code
}

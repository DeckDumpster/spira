//! systemd's unit files, as far as the harness's own use them: one description of a service
//! serves both platforms.

use std::path::{Path, PathBuf};

use crate::calendar::Calendar;
use crate::mac::{failed, Cmd, Fault, Kind, Restart, Spec, Timer};

/// What a service is held to on Linux and no Mac can hold it to. It runs without.
const NOT_HELD: [&str; 12] = [
    "CPUQuota",
    "MemoryMax",
    "IOWeight",
    "User",
    "Group",
    "Delegate",
    "NoNewPrivileges",
    "CapabilityBoundingSet",
    "AmbientCapabilities",
    "FileDescriptorStoreMax",
    "FileDescriptorStorePreserve",
    "RuntimeDirectoryPreserve",
];

/// Where, in the runtime folder, drop-ins that do not outlast a login are.
pub(crate) const RUNTIME_UNITS: &str = "systemd/user";
/// Settings here stand in for the same ones of `[Service]`; systemd reads no `X-` section.
const OURS: &str = "X-Launchd";

/// Lines of a unit file by section, a drop-in's after the file's own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lines(Vec<(String, String, String)>);

impl Lines {
    pub fn parse(&mut self, text: &str) {
        let mut section = String::new();
        let mut held = String::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with(['#', ';']) {
                continue;
            }
            if let Some(part) = line.strip_suffix('\\') {
                held += part;
                held.push(' ');
                continue;
            }
            let whole = std::mem::take(&mut held) + line;
            if let Some(name) = whole.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.to_string();
            } else if let Some((k, v)) = whole.split_once('=') {
                let (k, v) = (k.trim().to_string(), v.trim().to_string());
                self.0.push((section.clone(), k, v));
            }
        }
    }

    /// Each value of `key`; an empty one takes back those before it.
    pub fn all(&self, section: &str, key: &str) -> Vec<&str> {
        let ours = self.0.iter().any(|(s, k, _)| s == OURS && k == key);
        let section = match section {
            "Service" if ours => OURS,
            other => other,
        };
        let mut out = Vec::new();
        for (s, k, v) in &self.0 {
            if s == section && k == key {
                if v.is_empty() {
                    out.clear();
                } else {
                    out.push(v.as_str());
                }
            }
        }
        out
    }

    pub fn last(&self, section: &str, key: &str) -> Option<&str> {
        self.all(section, key).last().copied()
    }

    fn words(&self, section: &str, key: &str) -> Vec<String> {
        let all = self.all(section, key).into_iter();
        all.flat_map(str::split_whitespace)
            .map(String::from)
            .collect()
    }
}

/// What `%h`, `%t` and the like stand for.
#[derive(Clone, Debug)]
pub struct Place {
    pub home: PathBuf,
    /// Where sockets live: a socket's whole path may be 104 bytes.
    pub runtime: PathBuf,
}

/// One installed unit, read.
#[derive(Clone, Debug)]
pub struct UnitFile {
    pub name: String,
    /// Its own file, then its drop-ins.
    pub files: Vec<PathBuf>,
    pub lines: Lines,
    place: Place,
}

/// `sub@.service` and `x` of `sub@x.service`.
pub fn template(name: &str) -> Option<(String, &str)> {
    let (stem, rest) = name.split_once('@')?;
    let (instance, kind) = rest.rsplit_once('.')?;
    (!instance.is_empty()).then(|| (format!("{stem}@.{kind}"), instance))
}

impl UnitFile {
    /// `name` in `dir`, with its drop-ins; none when it is not installed.
    pub fn read(dir: &Path, name: &str, place: &Place) -> Result<Option<UnitFile>, Fault> {
        let general = template(name).map(|(t, _)| t);
        let named = |n: &String| dir.join(n).exists();
        let own = Some(name.to_string()).filter(named);
        let Some(source) = own.or(general.clone().filter(named)) else {
            return Ok(None);
        };
        let file = dir.join(&source);
        let read =
            |f: &Path| std::fs::read_to_string(f).map_err(|e| failed(&f.display().to_string(), e));
        let mut lines = Lines::default();
        lines.parse(&read(&file)?);
        let mut files = vec![file];
        let runtime = place.runtime.join(RUNTIME_UNITS);
        let owners = general.iter().map(String::as_str).chain([name]);
        for (owner, dir) in owners.flat_map(|o| [(o, dir), (o, runtime.as_path())]) {
            let drop = std::fs::read_dir(dir.join(format!("{owner}.d")));
            let mut parts: Vec<PathBuf> = drop
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "conf"))
                .collect();
            parts.sort();
            for p in parts {
                lines.parse(&read(&p)?);
                files.push(p);
            }
        }
        Ok(Some(UnitFile {
            name: name.into(),
            files,
            lines,
            place: place.clone(),
        }))
    }

    /// A unit that stands in no file.
    pub fn of_text(name: &str, text: &str, place: &Place) -> UnitFile {
        let mut lines = Lines::default();
        lines.parse(text);
        UnitFile {
            name: name.into(),
            files: vec![name.into()],
            lines,
            place: place.clone(),
        }
    }

    pub fn masked(&self) -> bool {
        std::fs::canonicalize(&self.files[0])
            .is_ok_and(|p| p == Path::new(spira_provider_sdk::paths::DEV_NULL))
    }

    pub fn wanted_by(&self) -> Vec<String> {
        self.lines.words("Install", "WantedBy")
    }

    /// The units started before this one is.
    pub fn needs(&self) -> Vec<String> {
        let mut out = self.lines.words("Unit", "Wants");
        out.extend(self.lines.words("Unit", "Requires"));
        out.retain(|u| u.ends_with(".service"));
        out.into_iter().map(|u| self.fill(&u)).collect()
    }

    pub fn refuses_stop(&self) -> bool {
        self.lines.last("Unit", "RefuseManualStop").is_some_and(yes)
    }

    pub fn description(&self) -> String {
        self.fill(self.lines.last("Unit", "Description").unwrap_or(&self.name))
    }

    /// The settings it carries that a Mac does not hold it to.
    pub fn not_held(&self) -> Vec<&'static str> {
        NOT_HELD
            .into_iter()
            .filter(|k| self.lines.last("Service", k).is_some())
            .collect()
    }

    fn fill(&self, s: &str) -> String {
        let mut out = String::new();
        let mut rest = s.chars();
        while let Some(c) = rest.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match rest.next() {
                Some('%') => out.push('%'),
                Some('h') => out += &self.place.home.to_string_lossy(),
                Some('t') => out += &self.place.runtime.to_string_lossy(),
                Some('n') => out += &self.name,
                Some('N') => out += self.name.rsplit_once('.').map_or(&self.name, |(n, _)| n),
                Some('i' | 'I') => out += template(&self.name).map_or("", |(_, i)| i),
                Some(other) => out.extend(['%', other]),
                None => out.push('%'),
            }
        }
        out
    }

    fn span(&self, section: &str, key: &str, or: Option<u64>) -> Result<Option<u64>, Fault> {
        match self.lines.last(section, key) {
            None => Ok(or),
            Some("infinity") => Ok(None),
            Some(v) => span_ms(v).map(Some).ok_or_else(|| self.bad(key, v)),
        }
    }

    fn bad(&self, key: &str, v: &str) -> Fault {
        Fault::Refused(format!("{}: {key}={v} is not understood", self.name))
    }

    fn commands(&self, key: &str) -> Result<Vec<Cmd>, Fault> {
        let all = self.lines.all("Service", key).into_iter();
        all.map(|line| {
            let may_fail = line.starts_with('-');
            let argv = split(line.trim_start_matches('-')).ok_or_else(|| self.bad(key, line))?;
            let argv: Vec<String> = argv.iter().map(|w| self.fill(w)).collect();
            if argv.is_empty() {
                return Err(self.bad(key, line));
            }
            Ok(Cmd { argv, may_fail })
        })
        .collect()
    }

    fn output(&self, key: &str) -> Result<Option<PathBuf>, Fault> {
        match self.lines.last("Service", key) {
            None | Some("journal" | "inherit") => Ok(None),
            Some("null") => Ok(Some(spira_provider_sdk::paths::DEV_NULL.into())),
            Some(v) => match v.strip_prefix("append:") {
                Some(p) => Ok(Some(self.fill(p).into())),
                None => Err(self.bad(key, v)),
            },
        }
    }

    pub fn timer(&self) -> Result<Timer, Fault> {
        let mut calendars = Vec::new();
        for c in self.lines.all("Timer", "OnCalendar") {
            Calendar::parse(c).ok_or_else(|| self.bad("OnCalendar", c))?;
            calendars.push(c.to_string());
        }
        let stem = Path::new(&self.name).with_extension("service");
        let unit = self.lines.last("Timer", "Unit").map(|u| self.fill(u));
        let t = Timer {
            unit: unit.unwrap_or_else(|| stem.display().to_string()),
            calendars,
            boot_ms: self.span("Timer", "OnBootSec", None)?,
            start_ms: match self.span("Timer", "OnActiveSec", None)? {
                Some(ms) => Some(ms),
                None => self.span("Timer", "OnStartupSec", None)?,
            },
            every_ms: self.span("Timer", "OnUnitActiveSec", None)?,
            persistent: self.lines.last("Timer", "Persistent").is_some_and(yes),
            random_ms: self.span("Timer", "RandomizedDelaySec", None)?.unwrap_or(0),
        };
        if t.calendars.is_empty() && t.boot_ms.or(t.start_ms).or(t.every_ms).is_none() {
            return Err(Fault::Refused(format!("{} never elapses", self.name)));
        }
        Ok(t)
    }

    /// What a supervisor runs for this unit.
    pub fn spec(&self) -> Result<Spec, Fault> {
        let mut spec = Spec {
            name: self.name.clone(),
            installed: true,
            stop_ms: 90_000,
            ..Spec::default()
        };
        if self.name.ends_with(".timer") {
            spec.timer = Some(self.timer()?);
            return Ok(spec);
        }
        let get = |k| self.lines.last("Service", k);
        spec.kind = match get("Type") {
            None | Some("simple" | "exec") => Kind::Simple,
            Some("notify") => Kind::Notify,
            Some("oneshot") => Kind::Oneshot,
            Some(other) => return Err(self.bad("Type", other)),
        };
        let mut main = self.commands("ExecStart")?.into_iter();
        let first = main.next();
        let first = first.ok_or_else(|| self.bad("ExecStart", ""))?;
        spec.argv = first.argv;
        spec.more = main.collect();
        if !spec.more.is_empty() && spec.kind != Kind::Oneshot {
            return Err(self.bad("ExecStart", "more than one"));
        }
        spec.pre = self.commands("ExecStartPre")?;
        spec.post = self.commands("ExecStartPost")?;
        spec.stop = self.commands("ExecStop")?;
        let after = self.commands("ExecStopPost")?;
        spec.stop_post = after.into_iter().map(|c| c.argv).collect();
        for line in self.lines.all("Service", "Environment") {
            for w in split(line).ok_or_else(|| self.bad("Environment", line))? {
                let w = self.fill(&w);
                let (k, v) = w
                    .split_once('=')
                    .ok_or_else(|| self.bad("Environment", line))?;
                spec.env.push((k.into(), v.into()));
            }
        }
        let files = self.lines.all("Service", "EnvironmentFile");
        spec.env_files = files.into_iter().map(|f| self.fill(f)).collect();
        spec.cwd = get("WorkingDirectory").map(|d| self.fill(d).into());
        spec.output_append = self.output("StandardOutput")?;
        spec.error_append = self.output("StandardError")?;
        spec.restart = match get("Restart") {
            None | Some("no") => Restart::No,
            Some("always") => Restart::Always,
            Some("on-failure") => Restart::OnFailure,
            Some(other) => return Err(self.bad("Restart", other)),
        };
        let or = |ms| Some(ms);
        spec.restart_ms = self.span("Service", "RestartSec", or(100))?.unwrap_or(0);
        spec.limit_ms = self
            .span("Unit", "StartLimitIntervalSec", or(10_000))?
            .unwrap_or(0);
        spec.limit_burst = match self.lines.last("Unit", "StartLimitBurst") {
            Some(v) => v.parse().map_err(|_| self.bad("StartLimitBurst", v))?,
            None => 5,
        };
        let oneshot = spec.kind == Kind::Oneshot;
        let start = or(90_000).filter(|_| !oneshot);
        spec.start_ms = self.span("Service", "TimeoutStartSec", start)?;
        spec.stop_ms = self
            .span("Service", "TimeoutStopSec", or(90_000))?
            .unwrap_or(u64::from(u32::MAX));
        spec.runtime_max_ms = self.span("Service", "RuntimeMaxSec", None)?;
        spec.watchdog_ms = self.span("Service", "WatchdogSec", None)?;
        spec.main_first = match get("KillMode") {
            None | Some("control-group") => false,
            Some("mixed") => true,
            Some(other) => return Err(self.bad("KillMode", other)),
        };
        match get("KillSignal") {
            None | Some("SIGTERM") => {}
            Some(other) => return Err(self.bad("KillSignal", other)),
        }
        if let Some(n) = get("Nice") {
            let n: i32 = n.parse().map_err(|_| self.bad("Nice", n))?;
            spec.nice = n.max(0);
        }
        if let Some(w) = get("CPUWeight") {
            let w = w.parse().map_err(|_| self.bad("CPUWeight", w))?;
            spec.nice = spec.nice.max(nice_of(w));
        }
        spec.background_io = get("IOSchedulingClass") == Some("idle");
        spec.remain = get("RemainAfterExit").is_some_and(yes);
        let mode = get("RuntimeDirectoryMode").unwrap_or("0755");
        let mode = u32::from_str_radix(mode, 8);
        let mode = mode.map_err(|_| self.bad("RuntimeDirectoryMode", ""))?;
        for d in self.lines.words("Service", "RuntimeDirectory") {
            let d = self.place.runtime.join(self.fill(&d));
            spec.runtime_dirs.push((d, mode));
        }
        for p in self.lines.all("Unit", "ConditionPathExists") {
            spec.only_if.push(self.fill(p));
        }
        let runtime = self.place.runtime.to_string_lossy().into_owned();
        spec.env.insert(0, ("XDG_RUNTIME_DIR".into(), runtime));
        Ok(spec)
    }
}

/// systemd's own default share.
pub const EVEN_WEIGHT: u64 = 100;

/// The nice value that gives about `weight`'s share against an even one: each step is a factor
/// of 1.25. A greater share than even takes root.
pub fn nice_of(weight: u64) -> i32 {
    let ratio = EVEN_WEIGHT as f64 / weight.max(1) as f64;
    (ratio.ln() / 1.25f64.ln()).round().clamp(0.0, 20.0) as i32
}

fn yes(v: &str) -> bool {
    matches!(v, "yes" | "true" | "on" | "1")
}

/// `90`, `5min`, `1h 30s`: a span of time in milliseconds.
pub fn span_ms(v: &str) -> Option<u64> {
    let mut total = 0f64;
    let mut rest = v.trim();
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit() && c != '.');
        let (n, after) = rest.split_at(digits.unwrap_or(rest.len()));
        let after = after.trim_start();
        let letters = after.find(|c: char| !c.is_ascii_alphabetic());
        let (unit, after) = after.split_at(letters.unwrap_or(after.len()));
        let each = match unit {
            "" | "s" | "sec" | "second" | "seconds" => 1_000.0,
            "ms" | "msec" => 1.0,
            "m" | "min" | "minute" | "minutes" => 60_000.0,
            "h" | "hr" | "hour" | "hours" => 3_600_000.0,
            "d" | "day" | "days" => 86_400_000.0,
            "w" | "week" | "weeks" => 604_800_000.0,
            _ => return None,
        };
        total += n.parse::<f64>().ok()? * each;
        rest = after.trim_start();
    }
    Some(total as u64)
}

/// A command line as systemd splits it: quotes group, a backslash escapes. `$` is left alone.
fn split(line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (_, '\\') => {
                let next = match chars.next()? {
                    'n' => '\n',
                    't' => '\t',
                    's' => ' ',
                    other => other,
                };
                word.get_or_insert_default().push(next);
            }
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    quote.is_none().then_some(out)
}

/// `argv` with systemd's variables put in: `${X}` anywhere, a whole word `$X` as its words, and
/// `$$` for a dollar.
pub fn expand(argv: &[String], get: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut out = Vec::new();
    for word in argv {
        if let Some(name) = word.strip_prefix('$') {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
            if !name.is_empty() && name.chars().all(plain) {
                let value = get(name).unwrap_or_default();
                out.extend(value.split_whitespace().map(String::from));
                continue;
            }
        }
        let mut done = String::new();
        let mut rest = word.as_str();
        while let Some(at) = rest.find('$') {
            done += &rest[..at];
            let after = &rest[at + 1..];
            if let Some(tail) = after.strip_prefix('$') {
                done.push('$');
                rest = tail;
            } else if let Some((name, tail)) =
                after.strip_prefix('{').and_then(|a| a.split_once('}'))
            {
                done += &get(name).unwrap_or_default();
                rest = tail;
            } else {
                done.push('$');
                rest = after;
            }
        }
        out.push(done + rest);
    }
    out
}

/// The variables an `EnvironmentFile=` sets.
pub fn env_file(text: &str) -> Vec<(String, String)> {
    let lines = text.lines().map(str::trim);
    lines
        .filter(|l| !l.is_empty() && !l.starts_with(['#', ';']))
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().into(), split(v)?.join(" ")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(name: &str, text: &str) -> UnitFile {
        let place = Place {
            home: "h".into(),
            runtime: "r".into(),
        };
        UnitFile::of_text(name, text, &place)
    }

    #[test_id(t9kohk7)]
    #[test]
    fn a_service_is_read_whole() {
        let text = "[Unit]\nDescription=Sub %i\nStartLimitIntervalSec=300\nStartLimitBurst=5\nWants=a.service x.target\n\
            [Service]\n# no\nEnvironment=A=1 \"B=two words\"\nEnvironment=\"C=%%x\"\nEnvironmentFile=-%h/e\nType=notify\n\
            ExecStartPre=-bin/rm -f %t/s\nExecStart=bin/x --as %i \\\n  'a b'\nExecStop=bin/sh -c 'echo $$${MAINPID:-0}'\n\
            Restart=always\nRestartSec=5\nTimeoutStopSec=1min 30s\nWatchdogSec=30\nKillMode=mixed\nRuntimeDirectory=lc\n\
            RuntimeDirectoryMode=0700\nStandardOutput=append:l\nCPUQuota=5%\n[X-Spira]\nPlane=o\n";
        let u = unit("sub@one.service", text);
        let s = u.spec().unwrap();
        assert_eq!(s.argv, ["bin/x", "--as", "one", "a b"]);
        let env: Vec<String> = s.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(env, ["XDG_RUNTIME_DIR=r", "A=1", "B=two words", "C=%x"]);
        assert_eq!(s.env_files, ["-h/e"]);
        assert!(s.pre[0].may_fail && s.pre[0].argv == ["bin/rm", "-f", "r/s"]);
        assert_eq!(s.stop[0].argv[2], "echo $$${MAINPID:-0}");
        assert_eq!((s.kind, s.restart), (Kind::Notify, Restart::Always));
        assert_eq!(
            (s.restart_ms, s.limit_ms, s.limit_burst),
            (5_000, 300_000, 5)
        );
        assert_eq!((s.stop_ms, s.watchdog_ms), (90_000, Some(30_000)));
        assert_eq!(s.runtime_dirs, [("r/lc".into(), 0o700)]);
        assert!(s.main_first);
        assert_eq!(s.output_append, Some("l".into()));
        assert_eq!(u.needs(), ["a.service"]);
        assert_eq!(u.not_held(), ["CPUQuota"]);
        assert_eq!(u.description(), "Sub one");
    }

    #[test_id(tnp6l4l)]
    #[test]
    fn what_is_not_understood_is_refused_not_dropped() {
        for bad in [
            "Type=forking",
            "Restart=on-abort",
            "KillMode=none",
            "RestartSec=soon",
        ] {
            let text = format!("[Service]\nExecStart=bin/x\n{bad}\n");
            assert!(
                matches!(unit("a.service", &text).spec(), Err(Fault::Refused(_))),
                "{bad}"
            );
        }
    }

    #[test_id(tfot964)]
    #[test]
    fn variables_are_put_in_as_systemd_puts_them() {
        let get = |n: &str| (n == "A").then(|| "1 2".to_string());
        let argv = ["$A", "${A}x", "$$A", "p$B", "$B", "${MAINPID:-0}"].map(String::from);
        assert_eq!(expand(&argv, &get), ["1", "2", "1 2x", "$A", "p$B", ""]);
    }

    #[test_id(tavpf8h)]
    #[test]
    fn what_a_mac_needs_otherwise_stands_in_for_the_service_section() {
        let text = "[Service]\nType=notify\nExecStart=a\n[X-Launchd]\nType=simple\n";
        let s = unit("a.service", text).spec().unwrap();
        assert_eq!((s.kind, s.argv[0].as_str()), (Kind::Simple, "a"));
    }

    #[test_id(tdwxoks)]
    #[test]
    fn an_empty_value_takes_back_those_before_it() {
        let u = unit(
            "a.service",
            "[Service]\nExecStart=a\nExecStart=\nExecStart=b\n",
        );
        assert_eq!(u.spec().unwrap().argv, ["b"]);
    }
}

//! The impure boundary: the capacity pause (shared, cross-process state this crate must
//! not re-derive — `dwarf` reads and writes the same pause file, `dwarf::capacity` is now
//! both crates' shared implementation, wave 4.26), the two external tools archivist.sh
//! shells out to (`archive.sh`, `mail`), the `ctx-meter` library it calls in process, and the agent process
//! itself. Production shells out for real (except capacity, in-process now); every test
//! in this crate runs against a recording `FakeSeam`.

use spira_config::bounded::Counted as _;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct AgentSpec<'a> {
    pub agent_bin: &'a str,
    pub timeout_secs: u64,
    pub system_flag: &'a str,
    pub sysfile: &'a Path,
    pub model: &'a str,
    pub wiki_dir: Option<&'a str>,
    pub task_stdin: &'a str,
    pub logfile: &'a Path,
    pub cwd: &'a Path,
    pub mail_from: &'a str,
    pub claude_config_dir: Option<&'a Path>,
}

pub trait Seam {
    /// `capacity_paused` — `Some(seconds_left)` while the account's window is shut,
    /// `None` once it has reopened (or was never shut).
    fn capacity_paused(&self) -> Option<i64>;
    /// `capacity_pause_set <epoch> <reason>`.
    fn capacity_pause_set(&self, at: i64, why: &str);
    /// `capacity_reset_at <logfile>` — `Some(epoch)` if the session ended because the
    /// account refused it, `None` for anything else (including "cannot tell").
    fn capacity_reset_at(&self, logfile: &Path) -> Option<i64>;
    /// A resolved `SPIRA_*` config key (e.g. `SPIRA_ARCHIVIST_EVERY`), after sourcing
    /// lib.sh/conf.sh. Empty if unset.
    fn conf(&self, key: &str) -> String;
    /// Every `SPIRA_*` shell variable after sourcing lib.sh — exported or not. No longer
    /// `main`'s route to this crate's own config: `crate::config::resolve` now reads every
    /// registered key straight through `spira_config::process::cfg`/`cfg_parse` (one source
    /// of config, per Ryan 2026-10-05), which does not depend on lib.sh having exported
    /// anything. Kept on the `Seam` trait as a still-correct general capability; unused by
    /// this crate's own binary today.
    fn probe(&self) -> HashMap<String, String>;
    /// `ctx-meter env <transcript>`'s `KEY=value` lines, computed in process.
    fn ctx_meter_env(&self, transcript: &Path) -> HashMap<String, String>;
    /// `archive.sh lineage <session> --json`, raw JSON-lines rows.
    fn archive_lineage(&self, session: &str) -> String;
    /// `mail send operator --from "Archivist <archivist@spira>" --subject <subject>
    /// --kind note --digest`, body on stdin. `Ok(true)`: sent. `Ok(false)`: refused by
    /// mail's own lint (not this crate's concern to retry). `Err`: could not run it.
    fn mail_send_digest(&self, subject: &str, body: &str) -> Result<bool, String>;
    /// Run the agent once, stdout+stderr both to `spec.logfile`, stdin `spec.task_stdin`.
    /// Returns the process exit code (124 is `timeout`'s own convention for "killed by
    /// the clock", unchanged from the bash this replaces).
    fn run_agent(&self, spec: &AgentSpec) -> i32;
    /// `TZ=<tz> date +%F` — today's date in the configured timezone, for the digest's
    /// once-a-calendar-day dedup. Shelled out rather than re-implemented: the IANA tz
    /// database's DST rules are exactly the kind of thing this crate should not carry a
    /// second, partial copy of.
    fn today(&self, tz: &str) -> String;
}

pub const DIGEST_FROM: &str = "Archivist <archivist@spira>";

pub struct RealSeam {
    pub lib_sh: PathBuf,
    pub meter: ctx_meter::Config,
    pub own_dir: Option<PathBuf>,
}

/// The pause an archivist refusal is recorded in and read from: its own file once it has its
/// own sign-in, the default one otherwise.
pub fn pause_file(default: &Path, own: Option<&Path>) -> PathBuf {
    dwarf::capacity::pause_path(default, crate::config::RUNE, own)
}

impl RealSeam {
    /// `SPIRA_CAPACITY_PAUSE`/`SPIRA_CAPACITY_BACKOFF`/`SPIRA_TRACE_MARK`: lib.sh
    /// literals, not spira-config registry keys (wave4-decomposition.md (b)), so they
    /// come from `conf()` (still a bash round trip — `RealSeam`'s wider "retire conf
    /// re-import seams" is bead 8, not this one) with the same defaults lib.sh always
    /// applied.
    fn capacity_pause_file(&self, run: &str) -> PathBuf {
        let v = self.conf("SPIRA_CAPACITY_PAUSE");
        let default = if v.is_empty() { PathBuf::from(run).join("capacity-pause") } else { PathBuf::from(v) };
        pause_file(&default, self.own_dir.as_deref())
    }
    fn capacity_backoff(&self) -> i64 {
        self.conf("SPIRA_CAPACITY_BACKOFF").trim().parse().unwrap_or(900)
    }
    fn trace_mark(&self) -> String {
        let v = self.conf("SPIRA_TRACE_MARK");
        if v.is_empty() { "=== spira attempt".to_string() } else { v }
    }

    fn lib_call(&self, body: &str) -> Result<(bool, String), String> {
        // Sourcing's own stdout goes to OUR stderr (never silently dropped — conf.sh's
        // warnings live here) and is inherited so it
        // still reaches whoever is reading this process's output, the same seam idiom
        // `sentinel::seams::PROBE` uses (`. "$LIB" >&2 || exit 97`).
        let script = format!(r#". "$0" >&2 || exit 97; {body}"#);
        // batch-job: runs a gate, build or forge script that takes as long as its work
        let o = Command::new("bash")
            .arg("-c")
            .arg(script)
            .arg(&self.lib_sh)
            // law-a-binary-resolves-the-config-it-reads (sp-kgzql): this binary's own
            // release's bin/+spira/ on the CHILD's PATH, never only inherited.
            .envs(spira_config::release_env::child_path_env_for_process()?)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .counted().output()
            .map_err(|e| format!("lib.sh: {e}"))?;
        Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()))
    }
}

impl Seam for RealSeam {
    // wave 4.26: family K (capacity pause) moved to `dwarf::capacity`, called in-process
    // here instead of shelling into lib.sh. dwarf is the probe's one owner now
    // (wave4-decomposition.md (c)3) — this is a pure READ (never `capacity_probe_maybe`,
    // never a file removal), so a refusal archivist's own session hits still gets
    // recorded (`capacity_pause_set`, below — recording evidence is not probing), but the
    // early-lift probe itself runs only from dwarf's own call sites.
    fn capacity_paused(&self) -> Option<i64> {
        // SPIRA_RUN is a registered config key (spira/conf.d) — the one source of config,
        // through `spira_config::process::cfg`, not this seam's own `conf()`. An
        // unresolvable config fails exactly like `PauseState::Unknown`, below: closed,
        // never open.
        let run = match spira_config::process::cfg("SPIRA_RUN") {
            Ok(r) => r,
            Err(e) => {
                eprintln!("archivist: {e}");
                return Some(self.capacity_backoff());
            }
        };
        let now = dwarf::util::now_epoch();
        match dwarf::capacity::pause_state_in(&self.capacity_pause_file(&run), self.own_dir.as_deref(), now) {
            dwarf::capacity::PauseState::Paused { until, .. } => Some(until - now),
            // Fail closed (never "OK"/None on an unreadable file — wave4-decomposition.md
            // (c)3): treat as paused for at least one backoff interval, never as open.
            dwarf::capacity::PauseState::Unknown => Some(self.capacity_backoff()),
            _ => None,
        }
    }

    fn capacity_pause_set(&self, at: i64, why: &str) {
        // SPIRA_RUN is a registered config key — through `spira_config::process::cfg`.
        // Recording evidence is best-effort already (the write below is `let _ =`'d), so an
        // unresolvable config is just one more reason this particular write does not happen.
        let Ok(run) = spira_config::process::cfg("SPIRA_RUN") else { return };
        let pause = self.capacity_pause_file(&run);
        let ledger = PathBuf::from(&run).join("dwarf-ledger.log");
        let now = dwarf::util::now_epoch();
        let _ = dwarf::capacity::pause_set_in(&pause, self.own_dir.as_deref(), &ledger, now, self.capacity_backoff(), at, why);
    }

    fn capacity_reset_at(&self, logfile: &Path) -> Option<i64> {
        dwarf::capacity::reset_at(logfile, &self.trace_mark())
    }

    fn conf(&self, key: &str) -> String {
        self.lib_call(&format!(r#"printf '%s' "${{{key}:-}}""#)).map(|(_, out)| out).unwrap_or_default()
    }

    fn probe(&self) -> HashMap<String, String> {
        // See `lib_call`: sourcing's stdout goes to our stderr, inherited, so conf.sh's
        // own warnings are never silently dropped just because this process happens to be
        // reading lib.sh's variables.
        let script = r#". "$0" >&2 || exit 97; for _v in $(compgen -v SPIRA_); do printf '%s\0' "$_v=${!_v:-}"; done"#;
        let Ok(envs) = spira_config::release_env::child_path_env_for_process() else { return HashMap::new() };
        // batch-job: runs a gate, build or forge script that takes as long as its work
        let o = Command::new("bash")
            .arg("-c")
            .arg(script)
            .arg(&self.lib_sh)
            .envs(envs)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .counted().output();
        let mut m = HashMap::new();
        if let Ok(o) = o {
            for entry in o.stdout.split(|b| *b == 0) {
                if entry.is_empty() {
                    continue;
                }
                let s = String::from_utf8_lossy(entry);
                if let Some((k, v)) = s.split_once('=') {
                    m.insert(k.to_string(), v.to_string());
                }
            }
        }
        m
    }

    fn ctx_meter_env(&self, transcript: &Path) -> HashMap<String, String> {
        ctx_meter::env(&self.meter, dwarf::util::now_epoch(), Some(transcript)).iter().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn archive_lineage(&self, session: &str) -> String {
        spira_config::bounded::bounded("archive.sh")
            .args(["lineage", session, "--json"])
            .stdin(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    fn mail_send_digest(&self, subject: &str, body: &str) -> Result<bool, String> {
        let mut child = spira_config::bounded::bounded("mail")
            .args(["send", "operator", "--from", DIGEST_FROM, "--subject", subject, "--kind", "note", "--digest"])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("mail: {e}"))?;
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(body.as_bytes());
        }
        let st = child.wait().map_err(|e| format!("mail: {e}"))?;
        Ok(st.success())
    }

    fn run_agent(&self, spec: &AgentSpec) -> i32 {
        let log = match std::fs::File::create(spec.logfile) {
            Ok(f) => f,
            Err(_) => return 1,
        };
        let log_err = match log.try_clone() {
            Ok(f) => f,
            Err(_) => return 1,
        };
        let mut c = Command::new("timeout");
        c.arg(spec.timeout_secs.to_string()).arg(spec.agent_bin).args(crate::run::agent_args(spec.sysfile, spec.model, spec.wiki_dir));
        c.env_remove("SPIRA_WIKI");
        if let Some(w) = spec.wiki_dir {
            c.env("SPIRA_WIKI", w);
        }
        if let Some(d) = spec.claude_config_dir {
            let (k, v) = dwarf::restrict::sign_in_pair(d);
            c.env(k, v);
        }
        c.current_dir(spec.cwd)
            .env("SPIRA_MAIL_FROM", spec.mail_from)
            // The persona `work` sends to the broker (sp-st0mm): the archivist is bound to no
            // bead, so it runs only lane verbs, under its own row of the broker's allow table.
            .env("SPIRA_WORK_ACTOR", "archivist")
            .env_remove("SPIRA_RUNE")
            .stdin(Stdio::piped())
            .stdout(log)
            .stderr(log_err);
        let mut child = match c.counted().spawn() {
            Ok(c) => c,
            Err(_) => return 1,
        };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(spec.task_stdin.as_bytes());
        }
        child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
    }

    fn today(&self, tz: &str) -> String {
        // SPIRA_TZ's own declared meaning for empty is "the host's own" (spira/conf.d/
        // SPIRA_TZ) — NOT UTC: `TZ=""` in the child's environment is glibc's own spelling
        // for UTC, so an empty `tz` must leave `TZ` unset entirely (never exported, never
        // removed from a real ambient one — `date` then reads /etc/localtime) rather than
        // setting it to the empty string.
        let mut c = spira_config::bounded::bounded("date");
        c.arg("+%F");
        if tz.is_empty() {
            c.env_remove("TZ");
        } else {
            c.env("TZ", tz);
        }
        c.stdin(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }
}

/// `SPIRA_HOME` from the environment, else the first directory holding `lib.sh` among
/// the release and cargo layouts around this executable.
pub fn locate_home(env_home: Option<&str>, exe: &Path) -> Option<PathBuf> {
    if let Some(h) = env_home.filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(h));
    }
    let dir = exe.parent()?;
    [dir.join("../spira"), dir.join("../../spira"), dir.join("../../../spira")]
        .into_iter()
        .find(|c| c.join("lib.sh").is_file())
        .map(|c| c.canonicalize().unwrap_or(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0a9ktr)]
    #[test]
    fn the_archivists_pause_is_its_own_file_only_once_it_has_its_own_sign_in() {
        let default = Path::new("run/capacity-pause");
        let own = Path::new("acct");
        assert_eq!(pause_file(default, Some(own)), spira_config::claude_usage::pause_file(default, "archivist", own));
        assert_eq!(pause_file(default, None), default);
    }

    #[test_id(tj1n8o9)]
    #[test]
    fn the_real_seam_measures_a_transcript_in_process_with_the_runs_thresholds() {
        let dir = testkit::TempDir::new("archivist-seam");
        let row = |n: usize| format!("{{\"message\":{{\"id\":\"m{n}\",\"usage\":{{\"input_tokens\":1000,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":{}}}}}}}\n", 250_000 + n * 1000);
        let tp = dir.join("s1.jsonl");
        std::fs::write(&tp, (0..3).map(row).collect::<String>()).unwrap();
        let meter = ctx_meter::Config { warn: 300_000, high: 900_000, limit: 2_000_000, projects: dir.join("projects"), run: dir.join("run"), scheduler_socket: Default::default(), status: Default::default(), idle: 7, hhmm: ctx_meter::fmt::local_hhmm };
        let seam = RealSeam { lib_sh: dir.join("lib.sh"), meter, own_dir: None };
        let env = seam.ctx_meter_env(&tp);
        assert_eq!(env.get("SP_CTX_NOW").map(String::as_str), Some("253000"));
        assert_eq!(env.get("SP_CTX_TURNS").map(String::as_str), Some("3"));
        assert_eq!(env.get("SP_CTX_NEXT").map(String::as_str), Some("warn"), "the run's own warn line, not the shipped default");
        assert_eq!(env.get("SP_CTX_HEADROOM").map(String::as_str), Some("47000"));
        assert!(seam.ctx_meter_env(&dir.join("absent.jsonl")).get("SP_CTX_NOW").is_some_and(|v| v == "-"));
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    pub struct FakeSeam {
        pub paused: RefCell<Option<i64>>,
        pub pause_calls: RefCell<Vec<(i64, String)>>,
        pub reset_at: RefCell<Option<i64>>,
        pub confs: RefCell<HashMap<String, String>>,
        pub ctx_env: RefCell<HashMap<String, HashMap<String, String>>>,
        pub lineage: RefCell<HashMap<String, String>>,
        pub digests_sent: RefCell<Vec<(String, String)>>,
        pub digest_accepts: RefCell<bool>,
        pub agent_rc: RefCell<i32>,
        pub agent_calls: RefCell<Vec<String>>,
        pub agent_dirs: RefCell<Vec<Option<PathBuf>>>,
        pub today_value: RefCell<String>,
        pub agent_writes: RefCell<Vec<(PathBuf, String)>>,
    }

    impl FakeSeam {
        pub fn new() -> FakeSeam {
            let s = FakeSeam::default();
            *s.digest_accepts.borrow_mut() = true;
            s
        }
    }

    impl Seam for FakeSeam {
        fn capacity_paused(&self) -> Option<i64> {
            *self.paused.borrow()
        }
        fn capacity_pause_set(&self, at: i64, why: &str) {
            self.pause_calls.borrow_mut().push((at, why.to_string()));
        }
        fn capacity_reset_at(&self, _logfile: &Path) -> Option<i64> {
            *self.reset_at.borrow()
        }
        fn conf(&self, key: &str) -> String {
            self.confs.borrow().get(key).cloned().unwrap_or_default()
        }
        fn probe(&self) -> HashMap<String, String> {
            self.confs.borrow().clone()
        }
        fn ctx_meter_env(&self, transcript: &Path) -> HashMap<String, String> {
            self.ctx_env.borrow().get(&transcript.to_string_lossy().into_owned()).cloned().unwrap_or_default()
        }
        fn archive_lineage(&self, session: &str) -> String {
            self.lineage.borrow().get(session).cloned().unwrap_or_default()
        }
        fn mail_send_digest(&self, subject: &str, body: &str) -> Result<bool, String> {
            self.digests_sent.borrow_mut().push((subject.to_string(), body.to_string()));
            Ok(*self.digest_accepts.borrow())
        }
        fn run_agent(&self, spec: &AgentSpec) -> i32 {
            self.agent_calls.borrow_mut().push(spec.task_stdin.to_string());
            self.agent_dirs.borrow_mut().push(spec.claude_config_dir.map(Path::to_path_buf));
            for (p, text) in self.agent_writes.borrow().iter() {
                std::fs::write(p, text).unwrap();
            }
            *self.agent_rc.borrow()
        }
        fn today(&self, _tz: &str) -> String {
            self.today_value.borrow().clone()
        }
    }
}

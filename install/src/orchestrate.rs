//! The root installer (`install.sh`, in Rust): nine phases — preflight, conflicts, config,
//! build, database, units, hooks, cockpit, verify. Every phase that shells to a tool not yet
//! ported (`doctor.sh`, `build.sh`, `seed.sh`, `mail.sh`,
//! `release session-hook`, `release intake`, `exclude.sh`, `ready.sh`, `loginctl`) does
//! so through [`Deps`], by bare name on the launcher `PATH` (sp-gypjk) — none of those tools
//! move in this bead; wave 6a is `install.sh`, `systemd/install.sh`, `unit-ensure.sh`,
//! `units.sh` and `render.py` only.

use crate::guards;
use crate::install_units::{self, Ctx};
use crate::manifest::Manifest;
use crate::systemctl::Systemctl;
use crate::values::HostValues;
use std::path::{Path, PathBuf};

/// Every external side effect this phase sequence needs, behind a trait so the sequencing
/// itself — which phase runs, in what order, and what a refusal or `--dry-run` skips — is
/// tested without doctor.sh, a real dolt server or systemd.
pub trait Deps {
    /// Run a bare-name tool; `Ok(stdout+stderr combined)` iff it exited 0.
    fn tool(&self, name: &str, args: &[&str], env: &[(&str, &str)]) -> Result<String, String>;
    fn tcp_up(&self, port: u16) -> bool;
    fn now_secs(&self) -> u64;
    fn sleep_secs(&self, n: u64);
}

#[derive(Default)]
pub struct Opts {
    pub instance: Option<String>,
    pub dry_run: bool,
    pub ephemeral: bool,
    pub skip_build: bool,
    pub no_session_hook: bool,
    pub system_user: bool,
    pub conflict_considered: bool,
}

/// Exit codes (install.sh's own contract, DESIGN.md "Contract"): 0 ready, 1 preflight
/// refused, 2 a phase failed, 3 installed but not ready, 5 conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
}

pub fn fail(code: i32) -> Outcome {
    Outcome { code }
}
pub const READY: Outcome = Outcome { code: 0 };

/// Everything phase 0.5's five conflict checks need, pre-resolved by the caller (real
/// `/proc`, real `flock`, a real TCP probe) into the plain values [`crate::guards`] decides
/// over.
#[derive(Debug, Default)]
pub struct ConflictInputs {
    pub our_unit_dir: String,
    pub installed_foreign_exec_dir: Option<String>,
    pub our_home: String,
    pub dwarf_cmdlines: Vec<(String, String)>,
    pub gate_lock_path: String,
    pub gate_lock_held: bool,
    pub conf_instance: Option<String>,
    pub conf_file: String,
    pub our_sentinel_unit: String,
    pub other_sentinel_run_dirs: Vec<(String, String)>,
    pub run_dir: String,
    pub dolt_data: String,
    pub dolt_port: u16,
    pub dolt_listening: bool,
    pub dolt_servers: Vec<(String, String)>,
}

pub fn phase_0_5_conflicts(instance: &str, c: &ConflictInputs) -> Result<(), guards::Conflict> {
    guards::conflict_foreign(
        instance,
        c.installed_foreign_exec_dir.as_deref(),
        &c.our_home,
    )?;
    guards::conflict_dwarf(
        &[c.our_home.as_str()],
        c.dwarf_cmdlines
            .iter()
            .map(|(p, s)| (p.as_str(), s.as_str())),
    )?;
    guards::conflict_lock(&c.gate_lock_path, c.gate_lock_held)?;
    guards::conflict_instance_arg(instance, c.conf_instance.as_deref(), &c.conf_file)?;
    guards::conflict_instance_run(
        &c.run_dir,
        &c.our_sentinel_unit,
        c.other_sentinel_run_dirs
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str())),
    )?;
    guards::conflict_dolt(
        &c.dolt_data,
        c.dolt_port,
        c.dolt_listening,
        c.dolt_servers.iter().map(|(a, b)| (a.as_str(), b.as_str())),
    )?;
    Ok(())
}

/// Phase 3 waits for the server to answer a real query before it creates the store: the port
/// accepts before dolt can serve.
pub fn wait_for_dolt_query_ready(deps: &dyn Deps, port: u16, max_secs: u64) -> bool {
    let start = deps.now_secs();
    loop {
        if deps
            .tool(
                "dolt",
                &[
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &port.to_string(),
                    "--no-tls",
                    "--user",
                    "root",
                    "--password",
                    "",
                    "sql",
                    "-q",
                    "select 1",
                ],
                &[],
            )
            .is_ok()
        {
            return true;
        }
        if deps.now_secs().saturating_sub(start) >= max_secs {
            return false;
        }
        deps.sleep_secs(1);
    }
}

pub fn wait_for_tcp(deps: &dyn Deps, port: u16, max_secs: u64) -> bool {
    let start = deps.now_secs();
    loop {
        if deps.tcp_up(port) {
            return true;
        }
        if deps.now_secs().saturating_sub(start) >= max_secs {
            return false;
        }
        deps.sleep_secs(1);
    }
}

/// What both waits for the beads store ask `spira-lc`.
pub const STORE_PING: [&str; 2] = ["admin-store", "ping"];

/// Until the beads store answers `<lc> admin-store ping`, or `max_secs` pass.
pub fn wait_for_store(deps: &dyn Deps, lc: &str, max_secs: u64) -> bool {
    let start = deps.now_secs();
    loop {
        if deps.tool(lc, &STORE_PING, &[]).is_ok() {
            return true;
        }
        if deps.now_secs().saturating_sub(start) >= max_secs {
            return false;
        }
        deps.sleep_secs(1);
    }
}

/// A read `spira-lc` forwards to the service's socket, as every statute write is. [`STORE_PING`]
/// is an admin verb that never goes there: it answers with the service down.
pub const SERVICE_READ: [&str; 3] = ["content", "memories", "--json"];

/// The unit that serves the store's socket, and that socket.
pub struct StoreService<'a> {
    pub unit: &'a str,
    pub socket: &'a str,
}

/// Until `<lc> content memories --json` is answered, or `max_secs` pass.
pub fn wait_for_service(
    deps: &dyn Deps,
    lc: &str,
    service: &StoreService,
    max_secs: u64,
) -> Result<(), String> {
    let start = deps.now_secs();
    loop {
        let Err(answer) = deps.tool(lc, &SERVICE_READ, &[]) else {
            return Ok(());
        };
        if deps.now_secs().saturating_sub(start) >= max_secs {
            let said = Some(answer.trim())
                .filter(|a| !a.is_empty())
                .unwrap_or("nothing within the call's bound");
            return Err(format!("{} did not answer spira-lc content memories on {} within {max_secs}s; it said: {said}", service.unit, service.socket));
        }
        deps.sleep_secs(1);
    }
}

/// The install's one seed: `seed` runs `seed.sh`, and only once the service its writes go
/// through answers.
pub fn seed_statutes(
    deps: &dyn Deps,
    lc: &str,
    service: &StoreService,
    max_secs: u64,
    seed: &mut dyn FnMut() -> i32,
) -> Result<(), String> {
    wait_for_service(deps, lc, service, max_secs)?;
    match seed() {
        0 => Ok(()),
        rc => Err(format!("seed.sh exited {rc} — statutes not seeded")),
    }
}

const STORE_LOG_LINES: usize = 20;
/// The restart of a `Type=notify` store service returns only once the store answers.
const STORE_RESTART_SECS: &str = "30";

/// Phase 4.5's start of the store service, once the control store exists. The failed state is
/// cleared first: a unit past its start limit refuses a restart. `log` is the unit's
/// `StandardError=append:` target, so a failure quotes it.
pub fn start_store_service(
    systemctl: &dyn Systemctl,
    deps: &dyn Deps,
    unit: &str,
    log: &Path,
    max_secs: u64,
) -> Result<(), String> {
    // Neither refusal decides: whether the unit is active does.
    let _ = systemctl.reset_failed(unit);
    let restarted = systemctl.restart_within(unit, STORE_RESTART_SECS);
    let start = deps.now_secs();
    while !systemctl.is_active(unit) {
        if deps.now_secs().saturating_sub(start) >= max_secs {
            let refused = restarted
                .err()
                .map(|e| e.trim().to_string())
                .filter(|e| !e.is_empty())
                .map(|e| format!("; the restart said: {e}"))
                .unwrap_or_default();
            return Err(format!("{unit} is not active {max_secs}s after its restart on the control store{refused}; {}", last_lines(log, STORE_LOG_LINES)));
        }
        deps.sleep_secs(1);
    }
    Ok(())
}

fn last_lines(log: &Path, n: usize) -> String {
    match watchdog::log_tail(log, n) {
        Ok(lines) => format!("the last lines of {}:\n{}", log.display(), lines.join("\n")),
        Err(e) => format!("its log could not be read: {e}"),
    }
}

type Step<'a> = &'a mut dyn FnMut() -> Result<(), String>;

/// What follows the units, in the only order a fresh host can run: a statute is written through
/// the service, as the content writer, into the control store. A failure names its phase and
/// ends the sequence.
pub fn store_phases(
    content_users: Step,
    control_store: Step,
    statutes: Step,
) -> Result<(), (&'static str, String)> {
    content_users().map_err(|e| ("content reader", e))?;
    control_store().map_err(|e| ("control store", e))?;
    statutes().map_err(|e| ("units", e))
}

const CREATE_TRIES: u32 = 3;

/// Runs `spira-lc admin-create-beads` through `run` (its exit code and output). A refusal is
/// final. Any other failure is retried up to [`CREATE_TRIES`] runs, and `drop_partial` is called only when
/// the run said it had begun creating, so a database it found holding anything is never dropped.
pub fn create_beads(
    deps: &dyn Deps,
    run: &mut dyn FnMut() -> (i32, String),
    drop_partial: &mut dyn FnMut(),
) -> Result<(), String> {
    let mut ran = 0;
    loop {
        ran += 1;
        let (code, out) = run();
        if code == 0 {
            return Ok(());
        }
        if out
            .lines()
            .any(|l| l.starts_with(spira_store::lifecycle_row::CREATING_BEADS_DATABASE))
        {
            drop_partial();
        }
        if code == spira_store::lc_call::REFUSED || ran >= CREATE_TRIES {
            return Err(out);
        }
        deps.sleep_secs(2 * u64::from(ran));
    }
}

/// The cell of `admin-store sql --json`'s `SELECT COUNT(*) AS n`, or `?` for anything else.
pub fn bead_count(json: &str) -> String {
    let rows = serde_json::from_str::<serde_json::Value>(json).unwrap_or_default();
    rows[0]["n"].as_str().unwrap_or("?").to_string()
}

/// The port-close wait before phase 4 starts the unit: `true` once nothing listens, `false` when
/// the bound runs out with the temporary server still holding it.
pub fn wait_for_tcp_closed(deps: &dyn Deps, port: u16, max_secs: u64) -> bool {
    let start = deps.now_secs();
    loop {
        if !deps.tcp_up(port) {
            return true;
        }
        if deps.now_secs().saturating_sub(start) >= max_secs {
            return false;
        }
        deps.sleep_secs(1);
    }
}

/// What phase 4's unit install did.
pub enum Phase4 {
    Installed(install_units::Report),
    /// A deployment adapter owns the units: nothing was installed; the line says so.
    Aside(String),
}

/// Phase 4's per-instance unit install, wired up from already-resolved host values and a
/// pre-built manifest — the same [`install_units::run`] `units-install` calls, invoked here
/// in-process rather than as a subprocess. It installs no unit while the deployment adapter
/// `adapter` (`SPIRA_DEPLOY_ADAPTER`) owns them.
#[allow(clippy::too_many_arguments)]
pub fn phase_4_units(
    unit_dir: &Path,
    templates_dir: &Path,
    host: &HostValues,
    manifest: &Manifest,
    systemctl: &dyn Systemctl,
    suspended: &dyn Fn(&str) -> bool,
    world_halted: bool,
    adapter: &str,
) -> Result<Phase4, String> {
    if let Some(line) = crate::adapter::aside("install", adapter)? {
        return Ok(Phase4::Aside(line));
    }
    let ctx = Ctx {
        unit_dir,
        templates_dir,
        host,
        manifest,
        systemctl,
        suspended,
        world_halted,
    };
    Ok(Phase4::Installed(install_units::run(&ctx)))
}

fn configured_path() -> String {
    let doc = spira_config::discover(None).and_then(|p| spira_config::load(&p).ok());
    doc.and_then(|d| d.spira)
        .and_then(|s| spira_config::said(s.get_str("SPIRA_PATH")))
        .unwrap_or_default()
}

/// Where the installed unit directory and the release's own PATH tail live — resolved once,
/// here, in-process, refusing what [`checked_tail`] refuses.
pub fn path_tail() -> Result<String, String> {
    let tail = std::env::var("SPIRA_PATH")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(configured_path);
    checked_tail(tail)
}

/// `tail` as a unit PATH may carry it, or every reason it may not.
pub fn checked_tail(tail: String) -> Result<String, String> {
    let refusals = spira_config::tail_refusals(&tail);
    if !refusals.is_empty() {
        return Err(refusals.join("; "));
    }
    Ok(tail)
}

/// Default unit directory (`$XDG_CONFIG_HOME/systemd/user`, else `$HOME/.config/systemd/user`).
pub fn default_unit_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env("XDG_CONFIG_HOME")
        .map(|x| PathBuf::from(x).join("systemd/user"))
        .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".config/systemd/user")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tcrftuu)]
    #[test]
    fn conflicts_run_in_order_and_the_first_hit_wins() {
        let mut c = ConflictInputs {
            our_home: "home".into(),
            ..Default::default()
        };
        c.installed_foreign_exec_dir = Some("other".into());
        c.dwarf_cmdlines = vec![("1".into(), "rel/bin/dwarf\0--home\0home\0builder".into())];
        let err = phase_0_5_conflicts("prod", &c).unwrap_err();
        assert!(
            err.message.contains("foreign") || err.message.contains("exec from"),
            "{}",
            err.message
        );
    }

    #[test_id(taqhhr6)]
    #[test]
    fn a_clean_box_has_no_conflicts() {
        let c = ConflictInputs {
            our_home: "home".into(),
            our_unit_dir: "u".into(),
            ..Default::default()
        };
        assert!(phase_0_5_conflicts("prod", &c).is_ok());
    }

    struct FakeDeps {
        queries_ok_after: std::cell::Cell<u32>,
        clock: std::cell::Cell<u64>,
    }
    impl Deps for FakeDeps {
        fn tool(
            &self,
            name: &str,
            _args: &[&str],
            _env: &[(&str, &str)],
        ) -> Result<String, String> {
            if name == "dolt" {
                let n = self.queries_ok_after.get();
                if n == 0 {
                    Ok(String::new())
                } else {
                    self.queries_ok_after.set(n - 1);
                    Err("invalid connection".into())
                }
            } else {
                Ok(String::new())
            }
        }
        fn tcp_up(&self, _port: u16) -> bool {
            true
        }
        fn now_secs(&self) -> u64 {
            self.clock.get()
        }
        fn sleep_secs(&self, n: u64) {
            self.clock.set(self.clock.get() + n);
        }
    }

    #[test_id(ttsb7g0)]
    #[test]
    fn dolt_query_ready_retries_until_the_port_answers_real_queries() {
        let d = FakeDeps {
            queries_ok_after: std::cell::Cell::new(2),
            clock: std::cell::Cell::new(0),
        };
        assert!(wait_for_dolt_query_ready(&d, 3307, 30));
    }

    #[test_id(to50c1x)]
    #[test]
    fn dolt_query_ready_gives_up_at_the_bound() {
        let d = FakeDeps {
            queries_ok_after: std::cell::Cell::new(9999),
            clock: std::cell::Cell::new(0),
        };
        assert!(!wait_for_dolt_query_ready(&d, 3307, 5));
    }

    struct Listener {
        up_from: u64,
        up_until: u64,
        clock: std::cell::Cell<u64>,
    }
    impl Deps for Listener {
        fn tool(&self, _: &str, _: &[&str], _: &[(&str, &str)]) -> Result<String, String> {
            Ok(String::new())
        }
        fn tcp_up(&self, _port: u16) -> bool {
            (self.up_from..self.up_until).contains(&self.clock.get())
        }
        fn now_secs(&self) -> u64 {
            self.clock.get()
        }
        fn sleep_secs(&self, n: u64) {
            self.clock.set(self.clock.get() + n);
        }
    }

    fn listener(up_from: u64, up_until: u64) -> Listener {
        Listener {
            up_from,
            up_until,
            clock: std::cell::Cell::new(0),
        }
    }

    // covers: UC-config-store-preflight-24
    #[test_id(tf0zxe4)]
    #[test]
    fn phase_4_waits_for_the_store_port_to_open_and_gives_up_exactly_at_the_bound() {
        let late = listener(3, u64::MAX);
        assert!(
            wait_for_tcp(&late, 3307, 10),
            "a port that opens inside the window passes"
        );
        assert_eq!(
            late.clock.get(),
            3,
            "and the wait stops the moment it opens"
        );

        let never = listener(u64::MAX, u64::MAX);
        assert!(
            !wait_for_tcp(&never, 3307, 5),
            "positive control: a port that never opens is a timeout"
        );
        assert_eq!(
            never.clock.get(),
            5,
            "the wait is bounded by the timeout, not open-ended"
        );
    }

    // covers: UC-config-store-preflight-24
    #[test_id(txo1mk5)]
    #[test]
    fn phase_4_waits_for_the_temporary_server_to_release_the_port_before_starting_the_unit() {
        let dying = listener(0, 2);
        assert!(
            wait_for_tcp_closed(&dying, 3307, 10),
            "a server that goes away inside the window clears the wait"
        );
        assert_eq!(dying.clock.get(), 2);

        let stuck = listener(0, u64::MAX);
        assert!(
            !wait_for_tcp_closed(&stuck, 3307, 4),
            "a server that never releases the port is reported, bounded"
        );
        assert_eq!(stuck.clock.get(), 4);
    }

    /// `spira-lc admin-store ping` answers once `ok_from` seconds have passed.
    struct Pinged {
        ok_from: u64,
        clock: std::cell::Cell<u64>,
        asked: std::cell::RefCell<Vec<String>>,
    }
    impl Deps for Pinged {
        fn tool(&self, name: &str, args: &[&str], _env: &[(&str, &str)]) -> Result<String, String> {
            self.asked
                .borrow_mut()
                .push(format!("{name} {}", args.join(" ")));
            if self.clock.get() >= self.ok_from {
                Ok(String::new())
            } else {
                Err("connecting: refused".into())
            }
        }
        fn tcp_up(&self, _port: u16) -> bool {
            true
        }
        fn now_secs(&self) -> u64 {
            self.clock.get()
        }
        fn sleep_secs(&self, n: u64) {
            self.clock.set(self.clock.get() + n);
        }
    }

    #[test_id(tqpg3y7)]
    #[test]
    fn the_store_wait_asks_admin_store_ping_until_it_answers_and_gives_up_at_the_bound() {
        let pinged = |ok_from| Pinged {
            ok_from,
            clock: Default::default(),
            asked: Default::default(),
        };
        let late = pinged(3);
        assert!(wait_for_store(&late, "lc", 10));
        assert_eq!(late.clock.get(), 3);
        assert!(
            late.asked
                .borrow()
                .iter()
                .all(|a| a == "lc admin-store ping"),
            "{:?}",
            late.asked.borrow()
        );
        let never = pinged(u64::MAX);
        assert!(!wait_for_store(&never, "lc", 5));
        assert_eq!(never.clock.get(), 5);
    }

    /// Runs [`seed_statutes`] against a service that answers from `ok_from` on: the result, when
    /// the seed ran, and what the wait asked.
    fn seeding(ok_from: u64, seed_code: i32) -> (Result<(), String>, Vec<u64>, Vec<String>, u64) {
        let d = Pinged {
            ok_from,
            clock: Default::default(),
            asked: Default::default(),
        };
        let mut seeded = Vec::new();
        let service = StoreService {
            unit: "lc-serve.service",
            socket: "run/lc.sock",
        };
        let out = seed_statutes(&d, "lc", &service, 5, &mut || {
            seeded.push(d.clock.get());
            seed_code
        });
        (out, seeded, d.asked.into_inner(), d.clock.get())
    }

    #[test_id(tix93lv)]
    #[test]
    fn the_statutes_are_seeded_only_once_the_service_answers_a_forwarded_read() {
        let (out, seeded, asked, _) = seeding(3, 0);
        assert_eq!((out, seeded), (Ok(()), vec![3]));
        assert!(
            asked.iter().all(|a| a == "lc content memories --json"),
            "an admin verb never reaches the socket: {asked:?}"
        );
    }

    #[test_id(t9f1vwp)]
    #[test]
    fn a_service_that_never_answers_is_named_at_the_bound_and_nothing_is_seeded() {
        let (out, seeded, _, waited) = seeding(u64::MAX, 0);
        assert!(seeded.is_empty(), "{seeded:?}");
        assert_eq!(waited, 5);
        let why = out.unwrap_err();
        assert!(
            why.contains("lc-serve.service")
                && why.contains("run/lc.sock")
                && why.contains("within 5s")
                && why.contains("connecting: refused"),
            "{why}"
        );
    }

    #[test_id(tz9oyrm)]
    #[test]
    fn a_failed_seed_fails_the_install() {
        assert!(seeding(0, 1).0.unwrap_err().contains("seed.sh exited 1"));
    }

    /// Runs [`start_store_service`] on a virtual clock: its result and the seconds it waited.
    fn starting(sc: &crate::systemctl::FakeSystemctl, log: &Path) -> (Result<(), String>, u64) {
        let d = Pinged {
            ok_from: 0,
            clock: Default::default(),
            asked: Default::default(),
        };
        let out = start_store_service(sc, &d, "lc-serve.service", log, 20);
        (out, d.clock.get())
    }

    #[test_id(tsunmoi)]
    #[test]
    fn a_store_service_that_gave_up_is_cleared_before_it_is_restarted() {
        let sc = crate::systemctl::FakeSystemctl::default();
        sc.failed.borrow_mut().insert("lc-serve.service".into());
        let (out, waited) = starting(&sc, Path::new("unread.log"));
        assert_eq!((out, waited), (Ok(()), 0));
        assert_eq!(
            *sc.order.borrow(),
            ["reset_failed lc-serve.service", "restart lc-serve.service"]
        );
    }

    /// A unit that reads inactive on every poll.
    fn never_active() -> crate::systemctl::FakeSystemctl {
        let sc = crate::systemctl::FakeSystemctl::default();
        sc.finishes_after_polls
            .borrow_mut()
            .insert("lc-serve.service".into(), 0);
        sc
    }

    #[test_id(t2arsen)]
    #[test]
    fn a_store_service_that_stays_down_is_reported_in_its_own_last_log_lines() {
        let td = testkit::TempDir::new("store-service-log");
        let log = td.path().join("spira-lc.log");
        let body: String = (1..=30).map(|n| format!("line {n};\n")).collect();
        std::fs::write(&log, format!("{body}no control store at /x\n")).unwrap();
        let (out, waited) = starting(&never_active(), &log);
        let why = out.unwrap_err();
        assert!(why.contains("no control store at /x"), "{why}");
        assert!(
            why.contains("lc-serve.service")
                && why.contains("line 12;")
                && !why.contains("line 11;"),
            "the last 20 lines alone: {why}"
        );
        assert_eq!(waited, 20);
    }

    #[test_id(td9j3ob)]
    #[test]
    fn a_store_service_log_that_cannot_be_read_is_said_with_the_reason() {
        let td = testkit::TempDir::new("store-service-nolog");
        let (out, _) = starting(&never_active(), &td.path().join("absent.log"));
        let why = out.unwrap_err();
        assert!(
            why.contains("could not be read")
                && why.contains("absent.log")
                && why.contains("No such file"),
            "{why}"
        );
    }

    #[test_id(tmrd5r8)]
    #[test]
    fn a_refused_restart_of_a_store_service_that_stays_down_is_quoted() {
        let sc = never_active();
        sc.restart_refusals.borrow_mut().insert(
            "lc-serve.service".into(),
            "start request repeated too quickly\n".into(),
        );
        let why = starting(&sc, Path::new("absent.log")).0.unwrap_err();
        assert!(
            why.contains("; the restart said: start request repeated too quickly;"),
            "{why}"
        );
    }

    /// A fresh host: the forwarded read is answered only once the content users and the control
    /// store both exist.
    struct FreshHost<'a>(
        &'a std::cell::RefCell<Vec<&'static str>>,
        std::cell::Cell<u64>,
    );
    impl Deps for FreshHost<'_> {
        fn tool(&self, _: &str, _: &[&str], _: &[(&str, &str)]) -> Result<String, String> {
            let done = self.0.borrow();
            if done.contains(&"users") && done.contains(&"store") {
                Ok(String::new())
            } else {
                Err("store not running".into())
            }
        }
        fn tcp_up(&self, _port: u16) -> bool {
            true
        }
        fn now_secs(&self) -> u64 {
            self.1.get()
        }
        fn sleep_secs(&self, n: u64) {
            self.1.set(self.1.get() + n);
        }
    }

    /// [`store_phases`] on a fresh host, with the named step failing: the result and what ran.
    fn fresh_host(failing: &str) -> (Result<(), (&'static str, String)>, Vec<&'static str>) {
        let ran = std::cell::RefCell::new(Vec::new());
        let step = |name: &'static str| {
            if name == failing {
                Err("broke".to_string())
            } else {
                ran.borrow_mut().push(name);
                Ok(())
            }
        };
        let host = FreshHost(&ran, Default::default());
        let service = StoreService {
            unit: "lc-serve.service",
            socket: "run/lc.sock",
        };
        let out = store_phases(&mut || step("users"), &mut || step("store"), &mut || {
            seed_statutes(&host, "lc", &service, 5, &mut || {
                ran.borrow_mut().push("seed");
                0
            })
        });
        (out, ran.into_inner())
    }

    #[test_id(tym4yep)]
    #[test]
    fn a_fresh_host_is_seeded_after_its_content_users_and_control_store_exist() {
        assert_eq!(fresh_host(""), (Ok(()), vec!["users", "store", "seed"]));
    }

    #[test_id(tt4631b)]
    #[test]
    fn a_failed_store_step_names_its_phase_and_nothing_is_seeded() {
        assert_eq!(
            fresh_host("users"),
            (Err(("content reader", "broke".into())), vec![])
        );
        assert_eq!(
            fresh_host("store"),
            (Err(("control store", "broke".into())), vec!["users"])
        );
    }

    /// Runs [`create_beads`] over `answers`, in order: its result, how often it ran, how often it dropped.
    fn creating(answers: &[(i32, &str)]) -> (Result<(), String>, usize, usize) {
        let mut ran = 0;
        let mut dropped = 0;
        let out = create_beads(
            &Pinged {
                ok_from: 0,
                clock: Default::default(),
                asked: Default::default(),
            },
            &mut || {
                let (code, out) = answers[ran];
                ran += 1;
                (code, out.to_string())
            },
            &mut || dropped += 1,
        );
        (out, ran, dropped)
    }

    const BEGAN: &str = "admin-create-beads: creating database d\nadmin-create-beads: lost";

    #[test_id(t0snudv)]
    #[test]
    fn a_creation_cut_after_it_began_is_dropped_and_retried_up_to_the_bound() {
        assert_eq!(creating(&[(2, BEGAN), (0, "")]), (Ok(()), 2, 1));
        let (out, ran, dropped) = creating(&[(2, BEGAN), (124, BEGAN), (2, BEGAN)]);
        assert_eq!((ran, dropped), (3, 3));
        assert!(out.unwrap_err().contains("lost"));
    }

    #[test_id(tc2t2cd)]
    #[test]
    fn a_database_this_run_never_began_to_create_is_never_dropped() {
        let (out, ran, dropped) =
            creating(&[(3, "admin-create-beads: database d is a partial beads store")]);
        assert_eq!((ran, dropped), (1, 0), "a refusal is final");
        assert!(out.unwrap_err().contains("partial"));
        assert_eq!(
            creating(&[(2, "connecting: refused"), (0, "")]),
            (Ok(()), 2, 0)
        );
    }

    #[test_id(t2g8lef)]
    #[test]
    fn the_bead_count_is_the_sql_counts_cell_or_unknown() {
        assert_eq!(bead_count(r#"[{"n":"12"}]"#), "12");
        for bad in ["", "[]", "Error 1146", r#"[{"x":"1"}]"#] {
            assert_eq!(bead_count(bad), "?", "{bad:?}");
        }
    }
}

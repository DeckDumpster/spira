//! world.sh — stop and start Spira as a whole. Replaces spira/world.sh (bash).
//!
//! THE LOOP IS THE SCHEDULER. Every loop unit is a task inside `spira-runtime serve`, so
//! `stop` is `scheduler halt <reason>` (every task's effects held, observation
//! continues); `drain` refuses new dwarves and halts nothing. `start` and `resume` are `scheduler resume`, on the control socket
//! `SPIRA_RUNTIME_SOCKET`; `status` reads `scheduler status`. The `world.halted` stamps are
//! still written by the same action for every reader not yet converted. The keep list
//! (`spira_world::scheduler::KEEP`: the scheduler, lc-serve's socket, dolt) is
//! never stopped. `resume` never lifts a stopped world; `start` does. A `start` of the work
//! plane is refused while `doctor --needs` fails.
//!
//!   world.sh stop [--why "..."] [--work] [--observability] [--maintenance] [--all]
//!                 [--hard] [--round-drain] [--round-drain-timeout SECS]
//!   world.sh start [--work] [--observability] [--maintenance] [--all] [--if-held] [--without-restored-stops WHY]
//!   world.sh drain [--until WHAT] [--owner O] [--owner-pid PID | --owner-unit UNIT]
//!                  [--timeout SECS | --for SECS | --deadline SECS]
//!   world.sh drain-check
//!   world.sh resume
//!   world.sh pause --repo R [--lanes claims,rounds,publish] --reason WHY --until CONDITION [--owner O]
//!   world.sh pause --reserve BEAD[,BEAD...] --reason WHY [--until CONDITION] [--owner O]
//!   world.sh unpause --repo R [--lanes ...] | --reserve BEAD[,BEAD...]
//!   world.sh hold-incoming --why TEXT [--review-by ISO] [--owner O]   (every item born or promoted is held)
//!   world.sh release-incoming   (turns it off and lifts the holds it placed)
//!   world.sh cutover-mode --rev REV --reason WHY [--owner O]
//!   world.sh status
//!   world.sh scheduler-status [--json]   (exit 0 running, 1 not answering, 2 halted)
//!   world.sh scheduler-firings [--since SECS] [--json]   (runs per task by what began them; exit 0 answered, 1 not answering)
//!   world.sh scheduler-look (--task NAME | --all) --reason WHY   (runs the task, or every task, once now; exit 0 taken, 1 refused or not answering, 64 bad arguments)
//!   world.sh scheduler-state TASK   (the task's carried state body; exit codes as scheduler-status)
//!   world.sh cockpit-age  (seconds the cockpit's writer is overdue for a wake it is owed; 1 when unknown)
//!
//! CUTOVER MODE holds a stopped world with scoped stops instead of the halt stamp
//! (`spira_world::cutover`): every lane but `rounds` stopped on every registered repo, the
//! dwarves kept slain, `world.halted` removed so a round driver passes the halt check. Only
//! `world stop` leaves it; `start` refuses while it holds.
//!
//! THE ACTIVE-INSTALLATION LEASE, where `lease_url` is set, is taken by `start` before it lifts
//! anything (`spira_world::lease`).
//!
//! SCOPED PAUSES are recorded state (`spira_config::scoped_stop`), never halts: one repo's
//! claims, rounds or publish lane, or named beads no dwarf may claim. Running work is never
//! touched, and every reader treats a stop as deliberate.
//!
//! PLANES. Every unit declares `Plane=work|observability|maintenance` in its own
//! `[X-Spira]` section; world reads that, never a list of its own. A plane flag selects
//! exactly those planes. With none, `stop` halts `work` and `start` starts `work` and
//! `observability` — detectors stay on through a halt, and read the `world.halted` stamp
//! (the work plane's) as idle. `maintenance` has its own switch. `--hard` is `work` +
//! `observability`. A unit with no declaration is `work`.
//!
//! WHAT IT DOES NOT TOUCH, deliberately: dolt-beads*.service (the databases — a halt must
//! never risk the data, and a stopped server makes every diagnostic fail) and cockpit*/
//! concierge (halting the loop must not blind the operator reading it). Nothing here ever
//! stops Dolt.
//!
//! A ROUND ON THE ROUND VM IS NAMED, NEVER SILENTLY INTERRUPTED (sp-2bkpn). `status` and
//! `stop` both read `round-vm status`; `stop` prints what it finds before doing anything
//! else, and `--round-drain` waits (up to `--round-drain-timeout`, default 1800s) for it to
//! clear first — the same shape `drain` already gives live dwarves. See `spira_world::round`
//! for exactly what this can and cannot see.
//!
//! DWARVES ARE STOPPED THROUGH slay, never killed directly — a bare kill leaves the bead
//! held until its lease expires and charges the attempt anyway, which is how a halt for an
//! unrelated reason walks a bead toward poison. Spawned by its real binary name, `slay`,
//! not the `slay.sh` compat alias — this is harness-to-harness, not an operator typing a
//! remembered name, and it must not depend on a release having built the compat symlink
//! table correctly (sp-6onps-compat: production's bin/ had neither for a cycle). `slay.sh`
//! is invoked as an external process, exactly as bash `world.sh` always called it — the
//! two tools share no Rust code at that boundary, only the binary's name on PATH.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use spira_pub::report::Reporter;
use spira_pub::standing;
use std::collections::BTreeSet;
use std::env;
use std::path::PathBuf;
use std::process::Command;

use spira_world::scheduler::{self, Control};
use spira_world::spira_prod_or_home;
use spira_world::sysctl::{self, Plane, PLANES};

/// sp-ivfu3: `spira.run`/`spira.instance` are resolved in-process through `spira_config`
/// (`spira_world::spira_run`/`instance`/`instance_suffix`/`halt_stamp`/`drain_stamp`), which
/// REFUSE with a named error rather than fall back to a literal when they cannot resolve.
/// This prints that refusal and exits — world.sh has no sensible "guess and keep going"
/// here, the same reason `supervise`/`broker` already exit rather than default a missing
/// `SPIRA_RUN`.
fn die(msg: &str) -> ! {
    eprintln!("spira: FATAL world: {msg}");
    spira_otel::metrics::process::finish_and_exit(1);
}

fn run_or_die() -> PathBuf {
    spira_world::spira_run().unwrap_or_else(|e| die(&e))
}

fn instance_or_die() -> String {
    spira_world::instance().unwrap_or_else(|e| die(&e))
}

fn sfx_or_die() -> String {
    spira_world::instance_suffix().unwrap_or_else(|e| die(&e))
}

fn halt_stamp_or_die() -> PathBuf {
    spira_world::halt_stamp().unwrap_or_else(|e| die(&e))
}

fn drain_stamp_or_die() -> PathBuf {
    spira_world::drain_stamp().unwrap_or_else(|e| die(&e))
}

/// `SPIRA_PROD`'s declared value, resolved once here and handed to [`spira_prod_or_home`] —
/// never read from the environment inside that pure function.
fn resolved_prod(home: &std::path::Path) -> PathBuf {
    let prod = spira_config::process::cfg("SPIRA_PROD").unwrap_or_else(|e| die(&e));
    spira_prod_or_home(home, &prod)
}

fn publisher() -> Reporter {
    Reporter::new("world")
}

/// `world/state` as the stamps now stand.
fn say_world(by: &str, why: &str) {
    standing::world(&publisher(), &run_or_die(), by, why);
}

fn record_stop(
    kind: tsd::stop::Kind,
    reason: tsd::stop::Reason,
    actor: &str,
    repo: Option<&str>,
    bead: Option<&str>,
    detail: &str,
) {
    if let Err(e) = spira_world::stoprec::record(
        &run_or_die(),
        now_epoch(),
        kind,
        reason,
        actor,
        repo,
        bead,
        detail,
    ) {
        eprintln!("spira: WARNING — this {} is not in the loop-stop family, so goodput cannot charge it: {e}", kind.as_str());
    }
}

fn cause_or_die(args: &[String], default: tsd::stop::Reason) -> tsd::stop::Reason {
    spira_world::stoprec::cause(args, default).unwrap_or_else(|e| die(&e))
}

fn now_iso() -> String {
    spira_world::clock::utc_iso(spira_world::clock::now())
}

/// The planes a `stop`/`start` acts on: exactly the ones named by flag, or `default` when
/// none is. `--hard` names work and observability.
fn selected_planes(args: &[String], default: &[Plane]) -> BTreeSet<Plane> {
    let mut named = BTreeSet::new();
    for a in args {
        match a.as_str() {
            "--work" => {
                named.insert(Plane::Work);
            }
            "--observability" => {
                named.insert(Plane::Observability);
            }
            "--maintenance" => {
                named.insert(Plane::Maintenance);
            }
            "--hard" => {
                named.insert(Plane::Work);
                named.insert(Plane::Observability);
            }
            "--all" => named.extend(PLANES),
            _ => {}
        }
    }
    if named.is_empty() {
        default.iter().copied().collect()
    } else {
        named
    }
}

/// `world.halted` is the work plane's stamp; the others carry `world.halted.<plane>`, a
/// different file, so a detector checking `world.halted` reads only a work halt.
fn plane_stamp(plane: Plane) -> PathBuf {
    let base = halt_stamp_or_die();
    if plane == Plane::Work {
        return base;
    }
    let mut name = base.into_os_string();
    name.push(format!(".{}", plane.name()));
    PathBuf::from(name)
}

fn plane_names(planes: &BTreeSet<Plane>) -> String {
    planes
        .iter()
        .map(|p| p.name())
        .collect::<Vec<_>>()
        .join("+")
}

/// `SPIRA_RUNTIME_SOCKET`'s declared value: the door `scheduler status|halt|resume` answers on.
fn runtime_socket_or_die() -> PathBuf {
    spira_config::process::cfg("SPIRA_RUNTIME_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|e| die(&e))
}

/// `scheduler halt <why>` on the runtime's control socket, said in one line either way.
fn halt_scheduler(c: &dyn Control, why: &str) -> bool {
    let actor = spira_config::holds::actor().unwrap_or_else(|_| spira_world::stoprec::ACTOR.into());
    match scheduler::halt(c, &format!("{why} (set by {actor})")) {
        Ok(reply) => {
            println!("  scheduler halted ({reply}) — effects held, observation continues");
            true
        }
        Err(e) => {
            eprintln!("  WARNING: scheduler halt not journaled — {e}");
            false
        }
    }
}

/// Writes the drain stamp and says whether the scheduler is running. A drain sends the
/// scheduler nothing: it refuses new dwarves and holds no effect.
fn engage_drain(c: &dyn Control, stamp: &std::path::Path, text: &str) -> String {
    let _ = std::fs::write(stamp, text);
    match scheduler::report(c) {
        (scheduler::RC_RUNNING, _) => "scheduler RUNNING".to_string(),
        (scheduler::RC_HALTED, _) => "scheduler is HALTED by a stop, not by this drain".to_string(),
        (_, lines) => format!("scheduler UNKNOWN — {}", lines.join(" ")),
    }
}

/// `scheduler resume`, except while the work plane's stamp stands: a stopped world is lifted
/// by `start`, so the scheduler stays halted and nothing is sent.
fn lift_scheduler(c: &dyn Control, stopped: bool) -> Option<Result<String, String>> {
    (!stopped).then(|| scheduler::resume(c))
}

/// Says in one line either way how a `scheduler resume` went.
fn say_resumed(r: Result<String, String>) -> bool {
    match r {
        Ok(reply) => {
            println!("  scheduler resumed ({reply})");
            true
        }
        Err(e) => {
            eprintln!("  WARNING: scheduler resume not journaled — {e}");
            false
        }
    }
}

fn work_services(planes: &BTreeSet<Plane>) -> Vec<String> {
    let sfx = sfx_or_die();
    // A oneshot is `activating` for as long as its ExecStart runs; `--state=active` alone
    // skips exactly those. The keep list is never stopped, whatever plane it declares.
    let listing = sysctl::run_lines(&[
        "list-units",
        "spira-*.service",
        "--state=active,activating,reloading",
        "--no-legend",
    ]);
    sysctl::stoppable_work_units(&listing, &sfx, planes, sysctl::plane_of)
}

fn dwarf_pidfiles() -> Vec<PathBuf> {
    let run = run_or_die();
    let Ok(rd) = std::fs::read_dir(&run) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("dwarf-") && n.ends_with(".pid"))
                .unwrap_or(false)
        })
        .collect();
    v.sort();
    v
}

fn dwarf_lease_running(pf: &std::path::Path) -> bool {
    hel::reap::dwarf_alive(pf)
}

fn live_dwarf_pidfiles() -> Vec<PathBuf> {
    dwarf_pidfiles()
        .into_iter()
        .filter(|p| dwarf_lease_running(p))
        .collect()
}

/// `dwarf-<rune>-<bead>.pid` -> `<bead>` (drop the `dwarf-` prefix, then everything up to
/// and including the first remaining `-`), matching world.sh's own
/// `bead="${bead#dwarf-}"; bead="${bead#*-}"`.
fn bead_of_pidfile(path: &std::path::Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let rest = stem.strip_prefix("dwarf-").unwrap_or(stem);
    match rest.split_once('-') {
        Some((_, bead)) => bead.to_string(),
        None => String::new(),
    }
}

fn mail_root_or_die() -> PathBuf {
    spira_config::process::cfg("SPIRA_MAIL")
        .map(PathBuf::from)
        .unwrap_or_else(|e| die(&e))
}

fn live_beads() -> Vec<String> {
    let mut v = Vec::new();
    for pf in dwarf_pidfiles() {
        let bead = bead_of_pidfile(&pf);
        if !bead.is_empty() && dwarf_lease_running(&pf) {
            v.push(bead);
        }
    }
    v
}

fn deadline_utc(secs_from_now: u64) -> String {
    spira_world::clock::utc_hms(spira_world::clock::now() + secs_from_now as i64)
}

fn notify_dwarves(
    notifier: &mut spira_world::notice::Notifier,
    what: &str,
    elapsed: u64,
    limit: u64,
    live: &[String],
) {
    let mail = mail_root_or_die();
    notifier.tick(elapsed, limit, live, |bead, stage, remaining| {
        let body = spira_world::notice::message(stage, what, remaining, &deadline_utc(remaining));
        if spira_world::notice::send(&mail, bead, &body) {
            println!("  noticed {bead}: {remaining}s remain");
        }
    });
}

const USAGE: &str = "usage: world.sh {stop [--why \"...\"] [--cause operator|incident|deploy|reboot|drain|landing] [--work|--observability|--maintenance|--all|--hard] [--round-drain] [--round-drain-timeout SECS] [--grace SECS] | drain [--until WHAT] [--owner O] [--owner-pid PID | --owner-unit UNIT] [--reboot] [--timeout SECS | --deadline SECS] | drain-check | resume | start [--work|--observability|--maintenance|--all] [--if-held] [--without-restored-stops WHY] | pause --repo R [--lanes claims,rounds,publish] [--bead B] [--cause C] --reason WHY --until COND [--owner O] | pause --reserve BEADS --reason WHY [--owner O] | unpause --repo R [--lanes L] | unpause --reserve BEADS | hold-incoming --why TEXT [--review-by ISO] [--owner O] | release-incoming | cutover-mode --rev REV --reason WHY [--owner O] | status | scheduler-status [--json] | scheduler-firings [--since SECS] [--json] | scheduler-look (--task NAME | --all) --reason WHY | scheduler-state TASK | cockpit-age | thaw-store | store-maintenance --owner O --why WHY -- COMMAND [ARGS...]}";

fn cmd_stop(args: &[String]) -> i32 {
    let cause = cause_or_die(args, tsd::stop::Reason::Operator);
    let mut why = String::new();
    let planes = selected_planes(args, &[Plane::Work]);
    let halts_work = planes.contains(&Plane::Work);
    let mut round_drain = false;
    let mut grace: u64 = 0;
    // batch-job: the drain waits for in-flight round work to finish
    let mut round_drain_timeout = std::time::Duration::from_secs(1800);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--why" => {
                why = flag_value(args, i, "--why")
                    .unwrap_or_else(|e| die(&e))
                    .to_string();
                i += 2;
            }
            "--cause" => i += 2,
            "--grace" => {
                grace = number_flag(args, i, "--grace").unwrap_or_else(|e| die(&e));
                i += 2;
            }
            "--round-drain" => {
                round_drain = true;
                i += 1;
            }
            "--round-drain-timeout" => {
                round_drain_timeout = std::time::Duration::from_secs(
                    number_flag(args, i, "--round-drain-timeout").unwrap_or_else(|e| die(&e)),
                );
                i += 2;
            }
            "--work" | "--observability" | "--maintenance" | "--all" | "--hard" => i += 1,
            other => {
                eprintln!("spira: stop: unrecognised argument {other:?} — a reason is given as --why \"...\", never positionally; nothing was stopped");
                eprintln!("{USAGE}");
                return 64;
            }
        }
    }

    // sp-2bkpn: a halt used to interrupt an in-flight Concierge round on the round VM
    // (batcher-cut, round-vm run) without ever knowing one existed. Name it before doing
    // anything else, and — with --round-drain — wait for it to clear first, the same shape
    // `drain` already gives live dwarves.
    if let Some(desc) = spira_world::round::read()
        .filter(|_| halts_work)
        .and_then(|s| spira_world::round::in_flight_description(&s))
    {
        eprintln!("spira: {desc}");
        if round_drain {
            eprintln!(
                "spira: --round-drain given — waiting up to {}s for it to clear before halting",
                round_drain_timeout.as_secs()
            );
            let cleared = spira_world::round::wait_for_clear(
                round_drain_timeout,
                // batch-job: poll interval of the round drain wait
                std::time::Duration::from_secs(10),
                std::thread::sleep,
                std::time::Instant::now,
                spira_world::round::read,
            );
            if !cleared {
                eprintln!("spira: round-vm still provisioning after {}s — halting anyway (it was not blocking, only named); rerun with a longer --round-drain-timeout to wait further", round_drain_timeout.as_secs());
            } else {
                eprintln!("spira: round-vm clear — proceeding with the halt");
            }
        } else {
            eprintln!("spira: proceeding without --round-drain — this halt may interrupt it. Use --round-drain to wait first.");
        }
    }

    println!("spira: halting {}", plane_names(&planes));
    // Stamp before stopping anything: a dwarf exiting under the slay calls its successor
    // from ExecStopPost, and only a stamp already in place gates that. The stamp stays for
    // every reader not yet converted to `scheduler status`.
    let run = run_or_die();
    let _ = std::fs::create_dir_all(&run);
    for plane in &planes {
        let _ = std::fs::write(
            plane_stamp(*plane),
            format!(
                "{}\nwhy: {}\n",
                now_iso(),
                if why.is_empty() { "unstated" } else { &why }
            ),
        );
    }
    if halts_work {
        record_stop(
            tsd::stop::Kind::Halt,
            cause,
            spira_world::stoprec::ACTOR,
            None,
            None,
            &why,
        );
    }
    // The loop is the scheduler's tasks: a work halt is one `scheduler halt`, which holds
    // every task's effects and keeps observing. The scheduler has no per-plane halt.
    let halt_failed = halts_work
        && !halt_scheduler(
            &scheduler::Socket(&runtime_socket_or_die()),
            if why.is_empty() { "world stop" } else { &why },
        );
    say_world(
        spira_world::stoprec::ACTOR,
        if why.is_empty() { "unstated" } else { &why },
    );
    if halts_work {
        let held = spira_world::cutover::read(&run).ok().flatten();
        let left = spira_world::cutover::leave(&run);
        for o in held.iter().flat_map(|r| &r.stops) {
            standing::repo_stop(&publisher(), &run, &o.repo);
        }
        match left {
            Ok(Some(rec)) => println!(
                "spira: left cutover mode (store revision {}): lifted its stops on {} repo(s)",
                rec.rev,
                rec.stops.len()
            ),
            Ok(None) => {}
            Err(e) => {
                eprintln!("spira: stop INCOMPLETE — the world is halted but cutover mode could not be left: {e}");
                return 1;
            }
        }
    }

    if halts_work && grace > 0 {
        let mut notifier = spira_world::notice::Notifier::default();
        let mut elapsed = 0;
        loop {
            let live = live_beads();
            if live.is_empty() {
                break;
            }
            notify_dwarves(&mut notifier, "stopping", elapsed, grace, &live);
            if elapsed >= grace {
                println!("spira: grace of {grace}s elapsed — slaying what remains");
                break;
            }
            let step = (grace - elapsed).min(10);
            std::thread::sleep(std::time::Duration::from_secs(step));
            elapsed += step;
        }
    }

    let svc_failed = !sysctl::stop_all(&work_services(&planes), |svc| {
        let ok = sysctl::run_ok(&["stop", svc]);
        if ok {
            println!("  stopped {svc}");
        } else {
            eprintln!("  WARNING: could not stop {svc} — still running");
        }
        ok
    })
    .is_empty();

    if halts_work {
        let mut n = 0u32;
        for pf in dwarf_pidfiles() {
            let pid = std::fs::read_to_string(&pf)
                .unwrap_or_default()
                .trim()
                .to_string();
            if !dwarf_lease_running(&pf) {
                let _ = std::fs::remove_file(&pf);
                let _ = std::fs::remove_file(unit_model::fleet::start_record(&pf));
                continue;
            }
            let bead = bead_of_pidfile(&pf);
            if bead.is_empty() {
                continue;
            }
            println!("  slaying {bead} (pid {pid})");
            let why_text = if why.is_empty() {
                "the world was stopped".to_string()
            } else {
                why.clone()
            };
            let ok = spira_config::release_env::tool("slay")
                .map_err(|e| eprintln!("    {e}"))
                .is_ok_and(|slay| {
                    // FORK-EDGE: sibling binary slay (bin/slay.rs holds its logic, not the library).
                    Command::new(slay)
                        .args(["--bead", &bead, "--keep-work", "--why", &why_text])
                        .output()
                        .is_ok_and(|o| o.status.success())
                });
            if !ok {
                println!(
                    "    slay.sh could not stop {bead} — left running, say so rather than pretend"
                );
            }
            n += 1;
        }

        let mut stray = 0u32;
        for pf in live_dwarf_pidfiles() {
            let bead = bead_of_pidfile(&pf);
            println!("  WARNING: {bead} — its identity lease is still running; slay did not stop it; run: slay.sh --bead {bead}");
            stray += 1;
        }
        let units = sysctl::live_dwarf_units();
        if stray == 0 && !units.is_empty() {
            for u in &units {
                println!("  WARNING: {u} is live under systemd — not stopped; inspect: systemctl --user status {u}");
            }
            stray = units.len() as u32;
        }
        if n == 0 && stray == 0 {
            println!("  no live dwarves");
        }
    }

    if svc_failed {
        eprintln!(
            "spira: stop INCOMPLETE — work service(s) could not be stopped (see warnings above)"
        );
        return 1;
    }
    if halt_failed {
        eprintln!("spira: stop INCOMPLETE — the scheduler did not take the halt (see the warning above); the stamp is written, rerun: world.sh stop");
        return 1;
    }
    let left: Vec<&str> = PLANES
        .iter()
        .filter(|p| !planes.contains(p))
        .map(|p| p.name())
        .collect();
    println!(
        "spira: STOPPED ({}). Dolt and the cockpit are untouched.{} Restart with: world.sh start",
        plane_names(&planes),
        if left.is_empty() {
            String::new()
        } else {
            format!(" Still running: {}.", left.join(", "))
        }
    );
    0
}

/// One git call for each live tip and a few store calls for each item started again.
const RESTORE_SECS: &str = "600";

/// The store refuses claims in a repository this could not look up, so a failure only warns.
fn look_up_restored() {
    // FORK-EDGE: the lookup runs git, which lc-serve may not start.
    let run = spira_config::bounded::bounded_for("spira-lc", RESTORE_SECS)
        .args(["admin-restore", "check", "--apply"])
        .output();
    match run {
        Ok(out) => {
            for stream in [&out.stdout, &out.stderr] {
                for line in String::from_utf8_lossy(stream).lines() {
                    if !line.is_empty() {
                        println!("  restore: {line}");
                    }
                }
            }
            if !out.status.success() {
                eprintln!("  WARNING: the restored items were not all looked up ({}); rerun: spira-lc admin-restore check --apply", out.status);
            }
        }
        Err(e) => eprintln!("  WARNING: the restored items could not be looked up: {e}"),
    }
}

/// `doctor --needs` prints each lack with its command. A doctor that cannot run refuses too.
fn machine_has_what_it_needs() -> Result<(), String> {
    let doctor = spira_config::release_env::tool("doctor")?;
    let out = spira_config::bounded::bounded_for(doctor, "600s")
        .arg("--needs")
        .output()
        .map_err(|e| format!("cannot run doctor --needs: {e}"))?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(())
    } else {
        Err("this machine lacks something the report above names (doctor --needs)".to_string())
    }
}

/// Nothing where no lease is configured. `if_held` asks for no lease it does not already hold.
fn take_lease(if_held: bool) -> Result<(), String> {
    if spira_config::process::cfg("SPIRA_LEASE_URL")?.is_empty() {
        return Ok(());
    }
    let client =
        spira_store::lc_call::LcClient::socket(spira_config::process::cfg("SPIRA_LC_SOCKET")?);
    let ask = |verb: &str| {
        client
            .call(&["lease", verb])
            .map(|r| (r.code, r.out))
            .map_err(|e| e.to_string())
    };
    if if_held {
        let (code, said) = ask("check")?;
        return match code {
            0 => Ok(()),
            _ => Err(said.trim().to_string()),
        };
    }
    spira_world::lease::take(
        || ask("acquire"),
        std::thread::sleep,
        |line| println!("spira: {line}"),
    )
}

fn cmd_start(args: &[String]) -> i32 {
    let planes = selected_planes(args, &[Plane::Work, Plane::Observability]);
    match spira_world::cutover::read(&run_or_die()) {
        Ok(None) => {}
        Ok(Some(rec)) => {
            eprintln!("spira: REFUSING to start — the world is in cutover mode (store revision {}); leave it with world stop first", rec.rev);
            return 1;
        }
        Err(e) => {
            eprintln!("spira: REFUSING to start — the cutover-mode record cannot be read: {e}");
            return 1;
        }
    }
    if planes.contains(&Plane::Work) {
        if let Err(e) = machine_has_what_it_needs() {
            eprintln!("spira: REFUSING to start — {e}");
            return 1;
        }
        if let Err(why) = pass_restore_refusal(&run_or_die(), flag(args, WITHOUT_STOPS)) {
            eprintln!("spira: REFUSING to start — {why}");
            return 1;
        }
        if let Err(why) = take_lease(args.iter().any(|a| a == "--if-held")) {
            eprintln!("spira: REFUSING to start — the active-installation lease: {why}");
            return 1;
        }
    }
    println!("spira: starting {}", plane_names(&planes));

    // Lift before resuming: a reader not yet converted to `scheduler status` still gates on
    // the stamp, so the scheduler's first act after the resume must already find it gone.
    for plane in &planes {
        let _ = std::fs::remove_file(plane_stamp(*plane));
    }
    if planes.contains(&Plane::Work) {
        record_stop(
            tsd::stop::Kind::Release,
            tsd::stop::Reason::Operator,
            spira_world::stoprec::ACTOR,
            None,
            None,
            "world start",
        );
    }
    if planes.contains(&Plane::Work) {
        let stamp = spira_config::carried_stops::started_path(&run_or_die());
        if let Err(e) = std::fs::write(&stamp, now_iso()) {
            eprintln!("spira: REFUSING to start — {}: {e}", stamp.display());
            return 1;
        }
    }
    // Before the scheduler claims: after a restore, items whose commits are missing start again.
    if planes.contains(&Plane::Work) {
        look_up_restored();
    }
    let mut degraded = Vec::new();
    if planes.contains(&Plane::Work)
        && !say_resumed(scheduler::resume(&scheduler::Socket(
            &runtime_socket_or_die(),
        )))
    {
        degraded.push(format!("the scheduler did not take the resume; check: systemctl --user status spira-runtime{}.service", sfx_or_die()));
    }
    say_world(spira_world::stoprec::ACTOR, "world start");
    degraded.extend(start_timers());

    if planes.contains(&Plane::Work) {
        let (lifted, failed) = spira_world::checkpoint::lift_all();
        for b in &lifted {
            println!("  resumable {b} (checkpoint lifted)");
        }
        for b in &failed {
            eprintln!("  WARNING: checkpoint hold on {b} not lifted — `spira-lc unhold {b} wait` (it expires on its own)");
        }
    }
    degraded.extend(start_services(&planes));
    if !degraded.is_empty() {
        eprintln!("spira: RUNNING (DEGRADED: {})", degraded.join("; "));
        return 1;
    }
    println!("spira: RUNNING");
    0
}

fn suspensions() -> spira_ctrl::CtrlData {
    spira_config::process::cfg("SPIRA_CTRL")
        .and_then(|p| spira_ctrl::read(std::path::Path::new(&p)).map_err(|e| e.to_string()))
        .unwrap_or_else(|_| spira_ctrl::CtrlData::new())
}

/// Enables and starts every timer the installer enables, so none waits on the scheduler to notice
/// it is off; a suspended one is left. Returns what could not be done.
fn start_timers() -> Vec<String> {
    let instance = match spira_world::instance() {
        Ok(i) => i,
        Err(e) => return vec![format!("the timers were not started: {e}")],
    };
    let ctrl = suspensions();
    let mut failed = Vec::new();
    for timer in install::manifest::timers(&instance) {
        if spira_ctrl::unit_suspended(&ctrl, &timer, &instance) {
            println!("  left suspended {timer}");
        } else if sysctl::run_ok(&["enable", "--now", &timer]) {
            println!("  started {timer}");
        } else {
            failed.push(format!(
                "{timer} was not started; check: systemctl --user status {timer}"
            ));
        }
    }
    failed
}

const WITHOUT_STOPS: &str = "--without-restored-stops";

/// A restore that could not read what was stopped holds the work plane until a person says why
/// it may start without that, which is recorded.
fn pass_restore_refusal(run: &std::path::Path, accepted: Option<&str>) -> Result<(), String> {
    use spira_config::carried_stops as carried;
    let Some(why) = carried::refusal(run)? else {
        return Ok(());
    };
    let Some(accepted) = accepted.filter(|a| !a.trim().is_empty()) else {
        return Err(format!(
            "{why}. Set by hand what was reserved or stopped (world pause), then: world start {WITHOUT_STOPS} WHY"
        ));
    };
    let detail = format!("world start without the restored stops: {accepted} ({why})");
    let actor = spira_config::holds::actor().unwrap_or_else(|_| spira_world::stoprec::ACTOR.into());
    let log = run.join("landing.log");
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .and_then(|mut f| {
            use std::io::Write;
            writeln!(
                f,
                "WORLD RESTORE-ACCEPTED {} by={actor} {detail}",
                now_iso()
            )
        })
        .map_err(|e| format!("cannot record that you went on: {}: {e}", log.display()))?;
    record_stop(
        tsd::stop::Kind::Release,
        tsd::stop::Reason::Operator,
        &actor,
        None,
        None,
        &detail,
    );
    let path = carried::refusal_path(run);
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// How long `start` waits for the services it asked for; a first start may still be pulling.
const SERVICE_SETTLE: std::time::Duration = std::time::Duration::from_secs(60);

/// Enables and starts every service the installer enables whose shipped unit declares one of
/// `planes`; a suspended or kept one is left. Returns what is not active.
fn start_services(planes: &BTreeSet<Plane>) -> Vec<String> {
    let found = spira_world::instance().and_then(|i| {
        let home = spira_config::resolve::locate_home_for_process()?;
        Ok((i, home.join("../systemd")))
    });
    let (instance, templates) = match found {
        Ok(found) => found,
        Err(e) => return vec![format!("the services were not started: {e}")],
    };
    let sfx = sfx_or_die();
    let ctrl = suspensions();
    let mut failed = Vec::new();
    let mut asked = Vec::new();
    for (template, unit) in install::manifest::services(&instance) {
        let path = templates.join(&template);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                failed.push(format!("{unit} was not started: {}: {e}", path.display()));
                continue;
            }
        };
        let in_plane = sysctl::plane_from_unit_text(&text).is_some_and(|p| planes.contains(&p));
        if !in_plane || scheduler::is_kept(&unit, &sfx) {
            continue;
        }
        if spira_ctrl::unit_suspended(&ctrl, &unit, &instance) {
            println!("  left suspended {unit}");
        } else if sysctl::run_ok(&["enable", "--now", "--no-block", &unit]) {
            asked.push(unit);
        } else {
            failed.push(format!(
                "{unit} was not started; check: systemctl --user status {unit}"
            ));
        }
    }
    if asked.is_empty() {
        return failed;
    }
    let until = std::time::Instant::now() + SERVICE_SETTLE;
    let down = sysctl::not_active(&asked, sysctl::service_state, || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        std::time::Instant::now() < until
    });
    for unit in &asked {
        if !down.iter().any(|d| d.starts_with(&format!("{unit} "))) {
            println!("  started {unit}");
        }
    }
    failed.extend(down);
    failed
}

/// The seconds a drain runs under when no flag gives a limit.
fn default_drain_timeout() -> Result<u64, String> {
    spira_config::process::cfg_parse("SPIRA_DRAIN_TTL")
}

struct DrainArgs {
    timeout: Option<u64>,
    for_secs: Option<u64>,
    slay: bool,
    reboot: bool,
    until: Option<String>,
    owner: Option<String>,
    owner_pid: Option<u32>,
    owner_unit: Option<String>,
}

enum DrainParse {
    Help,
    Args(DrainArgs),
}

/// A flag's value: the next token, unless it is absent or begins with `-`.
fn flag_value<'a>(args: &'a [String], i: usize, flag: &str) -> Result<&'a str, String> {
    match args.get(i + 1) {
        Some(v) if !v.starts_with('-') => Ok(v),
        _ => Err(format!("{flag} needs a value")),
    }
}

fn number_flag<T: std::str::FromStr>(args: &[String], i: usize, flag: &str) -> Result<T, String> {
    let v = flag_value(args, i, flag)?;
    v.parse()
        .map_err(|_| format!("{flag} wants a number, not {v:?}"))
}

fn is_help(a: &str) -> bool {
    a == "--help" || a == "-h"
}

fn parse_drain_args(args: &[String]) -> Result<DrainParse, String> {
    if args.iter().any(|a| is_help(a)) {
        return Ok(DrainParse::Help);
    }
    let mut out = DrainArgs {
        timeout: None,
        for_secs: None,
        slay: false,
        reboot: false,
        until: None,
        owner: None,
        owner_pid: None,
        owner_unit: None,
    };
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--reboot" => {
                out.reboot = true;
                i += 1;
                continue;
            }
            "--until" => out.until = Some(flag_value(args, i, flag)?.to_string()),
            "--owner" => out.owner = Some(flag_value(args, i, flag)?.to_string()),
            "--owner-unit" => out.owner_unit = Some(flag_value(args, i, flag)?.to_string()),
            "--owner-pid" => out.owner_pid = Some(number_flag(args, i, flag)?),
            "--timeout" => out.timeout = Some(number_flag(args, i, flag)?),
            "--for" => out.for_secs = Some(number_flag(args, i, flag)?),
            "--deadline" => {
                out.timeout = Some(number_flag(args, i, flag)?);
                out.slay = true;
            }
            other => return Err(format!("unrecognised argument {other:?}")),
        }
        i += 2;
    }
    Ok(DrainParse::Args(out))
}

/// Prints the usage and returns 0 for help; refuses a bad argument with 64 before any state is touched.
fn cmd_drain(args: &[String]) -> i32 {
    match parse_drain_args(args) {
        Ok(DrainParse::Help) => {
            println!("{USAGE}");
            0
        }
        Ok(DrainParse::Args(parsed)) => drain(parsed),
        Err(why) => {
            eprintln!("spira: drain: {why}; nothing was drained\n{USAGE}");
            64
        }
    }
}

fn drain(parsed: DrainArgs) -> i32 {
    let ttl = default_drain_timeout().unwrap_or_else(|e| die(&e));
    let for_given = parsed.for_secs.is_some();
    let dslay = parsed.slay;
    let dtimeout = parsed.timeout.unwrap_or(ttl);
    let dfor = parsed.for_secs.unwrap_or(ttl);
    let reboot = parsed.reboot;
    let until = parsed.until.unwrap_or_default();
    let owner = parsed.owner.unwrap_or_else(|| "concierge".into());
    let owner_pid = parsed.owner_pid;
    let owner_unit = parsed.owner_unit.filter(|v| !v.is_empty());

    let run = run_or_die();
    let _ = std::fs::create_dir_all(&run);
    let exe = env::args().next().unwrap_or_else(|| "world.sh".to_string());
    let exe_name = exe.clone();
    let drain = spira_world::drain::Drain {
        owner,
        until: if until.is_empty() {
            format!("{exe_name} resume")
        } else {
            until
        },
        owner_pid,
        owner_unit,
        cap_secs: Some(if dslay || !for_given { dtimeout } else { dfor }),
        since_epoch: Some(now_epoch()),
    };
    let sock = runtime_socket_or_die();
    push_draining_since(drain.since_epoch);
    let scheduler_line = engage_drain(
        &scheduler::Socket(&sock),
        &drain_stamp_or_die(),
        &spira_world::drain::stamp_text(
            &spira_world::clock::local_stamp(spira_world::clock::now()),
            &exe,
            spira_world::DRAIN_HOLDS_UNTIL_RESUME,
            &drain,
        ),
    );
    if reboot {
        let marker = spira_world::reboot_marker().unwrap_or_else(|e| die(&e));
        let _ = std::fs::write(
            &marker,
            format!(
                "{}\nplanned reboot; lift with: cockpit.sh resume\n",
                now_iso()
            ),
        );
    }
    let drain_reason = if reboot {
        tsd::stop::Reason::Reboot
    } else {
        tsd::stop::Reason::Drain
    };
    record_stop(
        tsd::stop::Kind::Halt,
        drain_reason,
        &drain.owner,
        None,
        None,
        &drain.until,
    );
    println!(
        "spira: draining — {}; live dwarves finish",
        spira_world::drain::REFUSES
    );
    println!("  {scheduler_line}");
    let drain_why = format!("world drain: {}", drain.until);
    say_world(&drain.owner, &drain_why);

    let limit = if dslay { dtimeout } else { dfor };
    let mut notifier = spira_world::notice::Notifier::default();
    let mut waited: u64 = 0;
    let captured = live_beads();
    if !captured.is_empty() {
        println!(
            "spira: waiting for {} dwarf(s): {}",
            captured.len(),
            captured.join(" ")
        );
    }
    let mut ended: BTreeSet<String> = BTreeSet::new();
    loop {
        let now_live = live_beads();
        for b in &captured {
            if !now_live.contains(b) && ended.insert(b.clone()) {
                println!("  {b} ended ({waited}s)");
            }
        }
        let n = if captured.is_empty() {
            let procs = live_dwarf_pidfiles().len() as u64;
            procs.max(sysctl::live_dwarf_units().len() as u64)
        } else {
            captured.iter().filter(|b| now_live.contains(b)).count() as u64
        };
        if n == 0 {
            break;
        }
        let pending: Vec<String> = captured
            .iter()
            .filter(|b| now_live.contains(b))
            .cloned()
            .collect();
        notify_dwarves(&mut notifier, "draining", waited, limit, &pending);
        if waited >= dtimeout {
            if dslay {
                eprintln!("spira: drain deadline reached — slaying {n} dwarf(s)");
                for pf in dwarf_pidfiles() {
                    let pid = std::fs::read_to_string(&pf)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if !dwarf_lease_running(&pf) {
                        let _ = std::fs::remove_file(&pf);
                        let _ = std::fs::remove_file(unit_model::fleet::start_record(&pf));
                        continue;
                    }
                    let bead = bead_of_pidfile(&pf);
                    if bead.is_empty() {
                        continue;
                    }
                    println!("  slaying {bead} (pid {pid})");
                    let ok = spira_config::release_env::tool("slay")
                        .map_err(|e| eprintln!("    {e}"))
                        .is_ok_and(|slay| {
                            // FORK-EDGE: sibling binary slay (bin/slay.rs holds its logic, not the library).
                            Command::new(slay)
                                .args([
                                    "--bead",
                                    &bead,
                                    "--keep-work",
                                    "--reopen",
                                    "--why",
                                    "drain deadline reached",
                                ])
                                .output()
                                .is_ok_and(|o| o.status.success())
                        });
                    if !ok {
                        eprintln!("    slay.sh could not stop {bead} — left running");
                    }
                }
                println!("spira: DRAINED — dwarves slain at deadline. Calls remain gated.");
                println!("spira: resume with: {exe} resume");
                return 0;
            }
            eprintln!(
                "spira: NOT DRAINED — {n} dwarf(s) still live after {dtimeout}s: {}",
                pending.join(" ")
            );
            eprintln!("spira: calls REMAIN GATED. Lift with: {exe} resume");
            return 1;
        }
        if waited.is_multiple_of(60) && waited > 0 {
            println!("  {n} dwarf(s) still working ({waited}s elapsed)");
        }
        std::thread::sleep(std::time::Duration::from_secs(10));
        waited += 10;
    }

    println!("spira: DRAINED — no dwarf running; new dwarves are refused, the scheduler runs");
    println!("spira: resume with: {exe} resume");
    0
}

fn owner_alive(d: &spira_world::drain::Drain) -> Option<bool> {
    if let Some(pid) = d.owner_pid {
        return Some(spira_config::proc_table::exists_named(&pid.to_string()));
    }
    d.owner_unit
        .as_deref()
        .map(|u| sysctl::run(&["is-active", u]) == "active")
}

const DRAINING_SINCE: &str = "spira_world_draining_since";

fn push_draining_since(since: Option<u64>) {
    if let Some(since) = since {
        push_draining(since as f64);
    }
}

/// One unlabelled series: the run's own gauge is labelled by subcommand, so a resume's 0 would
/// never supersede the drain's start.
fn push_draining(value: f64) {
    use spira_otel::metrics::{process, MetricsSink, Series};
    let endpoint = spira_config::process::metrics_endpoint();
    // Fire and forget, as the run's own metrics are.
    let _ = MetricsSink::new(endpoint.as_deref(), "spira-world", process::deadline())
        .try_push_series(&[Series {
            name: DRAINING_SINCE.into(),
            value,
            labels: vec![],
            at: std::time::SystemTime::now(),
        }]);
}

fn cmd_drain_check() -> i32 {
    match std::fs::read_to_string(drain_stamp_or_die()) {
        Ok(text) => push_draining_since(spira_world::drain::Drain::parse(&text).since_epoch),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("spira: drain-check could not read the drain stamp: {e}");
            return 1;
        }
    }
    0
}

fn cmd_resume() -> i32 {
    let _ = std::fs::remove_file(spira_world::reboot_marker().unwrap_or_else(|e| die(&e)));
    let was_draining = drain_stamp_or_die().is_file();
    if was_draining {
        let _ = std::fs::remove_file(drain_stamp_or_die());
    }
    // Keyed on the stamp, not the exit code: nothing pushes again once it is gone.
    if !drain_stamp_or_die().is_file() {
        push_draining(0.0);
    }
    // A stopped world is lifted by `start`, never by `resume`.
    let lifted = lift_scheduler(
        &scheduler::Socket(&runtime_socket_or_die()),
        halt_stamp_or_die().is_file(),
    );
    if lifted.is_none() {
        say_world(spira_world::stoprec::ACTOR, "world resume: still stopped");
        println!(
            "spira: {} — the world is stopped; the scheduler stays halted until: world.sh start",
            if was_draining {
                "drain lifted"
            } else {
                "was not draining"
            }
        );
        return 0;
    }
    if was_draining {
        record_stop(
            tsd::stop::Kind::Release,
            tsd::stop::Reason::Operator,
            spira_world::stoprec::ACTOR,
            None,
            None,
            "world resume",
        );
    }
    let resumed = say_resumed(lifted.expect("a stopped world returned above"));
    say_world(spira_world::stoprec::ACTOR, "world resume");
    if was_draining {
        println!("spira: calls resumed");
    } else {
        println!("spira: was not draining — nothing to resume");
    }
    if resumed {
        0
    } else {
        1
    }
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn ids_of(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn cmd_pause(args: &[String]) -> i32 {
    let run = run_or_die();
    let owner = flag(args, "--owner").unwrap_or("concierge");
    let reason = flag(args, "--reason").unwrap_or("");
    let until = flag(args, "--until").unwrap_or("");
    let now = now_epoch();
    match (flag(args, "--repo"), flag(args, "--reserve")) {
        (Some(repo), None) => {
            let lanes = match spira_config::scoped_stop::parse_lanes(
                flag(args, "--lanes").unwrap_or("claims,rounds,publish"),
            ) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("spira: world pause: {e}");
                    return 64;
                }
            };
            let cause = cause_or_die(args, tsd::stop::Reason::Operator);
            let paused = spira_config::scoped_stop::pause_repo_typed(
                &run,
                repo,
                &lanes,
                owner,
                reason,
                until,
                now,
                cause,
                flag(args, "--bead"),
            );
            // Said on a failure too: the stop can be in force with only its record lost.
            standing::repo_stop(&publisher(), &run, repo);
            match paused {
                Ok(s) => {
                    println!("spira: paused {} lane(s) of {repo}: now stopped [{}]; lift with: world.sh unpause --repo {repo}", lanes.join(","), s.lanes.join(","));
                    0
                }
                Err(e) => {
                    eprintln!("spira: world pause: {e}");
                    64
                }
            }
        }
        (None, Some(csv)) => {
            let ids = ids_of(csv);
            if ids.is_empty() {
                eprintln!("spira: world pause: --reserve names no bead");
                return 64;
            }
            for id in &ids {
                if let Err(e) =
                    spira_config::scoped_stop::reserve(&run, id, owner, reason, until, now)
                {
                    eprintln!("spira: world pause: {e}");
                    return 64;
                }
                standing::reservation(&publisher(), &run, id);
                println!("spira: reserved {id}: no dwarf will claim it; lift with: world.sh unpause --reserve {id}");
            }
            0
        }
        _ => {
            eprintln!("{USAGE}");
            64
        }
    }
}

fn cmd_unpause(args: &[String]) -> i32 {
    let run = run_or_die();
    match (flag(args, "--repo"), flag(args, "--reserve")) {
        (Some(repo), None) => {
            let lanes = match flag(args, "--lanes") {
                Some(l) => match spira_config::scoped_stop::parse_lanes(l) {
                    Ok(l) => l,
                    Err(e) => {
                        eprintln!("spira: world unpause: {e}");
                        return 64;
                    }
                },
                None => Vec::new(),
            };
            let lifted = spira_config::scoped_stop::unpause_repo(&run, repo, &lanes);
            standing::repo_stop(&publisher(), &run, repo);
            match lifted {
                Ok(None) => println!("spira: {repo} has no scoped stop — nothing to lift"),
                Ok(Some(left)) if left.is_empty() => println!("spira: {repo}: scoped stop lifted"),
                Ok(Some(left)) => println!("spira: {repo}: still stopped [{}]", left.join(",")),
                Err(e) => {
                    eprintln!("spira: world unpause: {e}");
                    return 1;
                }
            }
            0
        }
        (None, Some(csv)) => {
            for id in ids_of(csv) {
                let lifted = spira_config::scoped_stop::unreserve(&run, &id);
                standing::reservation(&publisher(), &run, &id);
                match lifted {
                    Ok(true) => println!("spira: {id}: reservation lifted"),
                    Ok(false) => println!("spira: {id} was not reserved"),
                    Err(e) => {
                        eprintln!("spira: world unpause: {e}");
                        return 1;
                    }
                }
            }
            0
        }
        _ => {
            eprintln!("{USAGE}");
            64
        }
    }
}

fn cmd_cutover_mode(args: &[String]) -> i32 {
    let run = run_or_die();
    match spira_config::carried_stops::refusal(&run) {
        Ok(None) => {}
        Ok(Some(why)) | Err(why) => {
            eprintln!("spira: cutover-mode refused: {why}");
            return 1;
        }
    }
    let stamp = halt_stamp_or_die();
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_else(|e| die(&e));
    let repos = spira_config::repos::Registry::from_env(env::vars().collect(), &home).all();
    let mut live = live_beads();
    live.extend(sysctl::live_dwarf_units());
    let e = spira_world::cutover::Enter {
        run: &run,
        halt_stamp: &stamp,
        repos: &repos,
        live_dwarves: &live,
        rev: flag(args, "--rev").unwrap_or(""),
        reason: flag(args, "--reason").unwrap_or(""),
        owner: flag(args, "--owner").unwrap_or("concierge"),
        now: now_epoch(),
    };
    match spira_world::cutover::enter(&e) {
        Ok(rec) => {
            for o in &rec.stops {
                standing::repo_stop(&publisher(), &run, &o.repo);
            }
            say_world(
                &rec.owner,
                &format!("cutover mode to store revision {}: {}", rec.rev, rec.reason),
            );
            for o in &rec.stops {
                println!(
                    "  held {} [{}]",
                    o.repo,
                    spira_world::cutover::LANES.join(",")
                );
            }
            println!("spira: CUTOVER MODE (store revision {}) — world.halted lifted; rounds run, nothing else lands, claims or remediates. Leave with: world stop", rec.rev);
            0
        }
        Err(err) => {
            eprintln!("spira: cutover-mode refused: {err}");
            1
        }
    }
}

/// The lifecycle store, not waited for when its socket is absent: `status` must answer while
/// the store is down.
fn store_client() -> Result<spira_store::lc_call::LcClient, String> {
    spira_store::lc_call::LcClient::configured()
        .map(|c| c.not_running_wait(std::time::Duration::ZERO))
}

fn cmd_hold_incoming(args: &[String]) -> i32 {
    let (mut why, mut review_by, mut owner) = (None, None, None);
    let mut it = args.iter();
    while let Some(f) = it.next() {
        let slot = match f.as_str() {
            "--why" => &mut why,
            "--review-by" => &mut review_by,
            "--owner" => &mut owner,
            other => {
                eprintln!("spira: hold-incoming: unrecognised argument {other:?}; nothing was changed\n{USAGE}");
                return 64;
            }
        };
        *slot = it.next().cloned().filter(|v| !v.trim().is_empty());
        if slot.is_none() {
            eprintln!("spira: hold-incoming: {f} needs a value; nothing was changed\n{USAGE}");
            return 64;
        }
    }
    let Some(why) = why else {
        eprintln!("spira: hold-incoming: --why is required; nothing was changed\n{USAGE}");
        return 64;
    };
    let review_by = review_by.unwrap_or_else(|| {
        let secs = spira_config::process::cfg_parse::<u64>("SPIRA_SCOPED_STOP_REVIEW_SECS")
            .unwrap_or_else(|e| die(&e));
        spira_world::clock::utc_iso(spira_world::clock::now() + secs as i64)
    });
    let owner = owner.unwrap_or_else(|| "concierge".into());
    let set =
        store_client().and_then(|c| spira_world::incoming::hold(&c, &owner, &why, &review_by));
    match set {
        Ok(s) => {
            standing::incoming(&publisher(), serde_json::to_value(&s).ok());
            println!("{}", spira_world::incoming::describe_set(&s));
            0
        }
        Err(e) => {
            eprintln!("spira: hold-incoming: {e}");
            1
        }
    }
}

fn cmd_release_incoming() -> i32 {
    let client = match store_client() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("spira: release-incoming: nothing changed — {e}");
            return 1;
        }
    };
    let actor = spira_config::holds::actor().unwrap_or_else(|_| "concierge".into());
    spira_world::incoming::release(&client, &actor, &mut |line| println!("{line}"), &mut || {
        standing::incoming(&publisher(), None)
    })
}

fn print_scoped_stops() {
    let run = run_or_die();
    let review = spira_config::process::cfg_parse::<u64>("SPIRA_SCOPED_STOP_REVIEW_SECS")
        .unwrap_or_else(|e| die(&e));
    let now = now_epoch();
    for s in spira_config::scoped_stop::repo_stops(&run) {
        println!(
            "spira: {}",
            spira_config::scoped_stop::describe_stop(&s, now, review)
        );
    }
    for r in spira_config::scoped_stop::reservations(&run) {
        println!(
            "spira: {}",
            spira_config::scoped_stop::describe_reservation(&r, now, review)
        );
    }
}

fn cmd_status() -> i32 {
    match spira_world::cutover::read(&run_or_die()) {
        Ok(Some(rec)) => println!("spira: {}", rec.describe(now_epoch())),
        Ok(None) => {}
        Err(e) => println!("spira: CUTOVER MODE record unreadable: {e}"),
    }
    print_scoped_stops();
    match spira_config::carried_stops::refusal(&run_or_die()) {
        Ok(Some(why)) => println!("spira: NOT STARTABLE — {why}"),
        Ok(None) => {}
        Err(e) => println!("spira: restore refusal UNKNOWN — {e}"),
    }
    match store_client() {
        Ok(c) => {
            for line in spira_world::incoming::status_lines(&c) {
                println!("{line}");
            }
        }
        Err(e) => println!("spira: incoming hold UNKNOWN — {e}"),
    }
    if drain_stamp_or_die().is_file() {
        let text = std::fs::read_to_string(drain_stamp_or_die()).unwrap_or_default();
        let mut lines = text.lines();
        println!("spira: DRAINING since {}", lines.next().unwrap_or(""));
        if let Some(l2) = lines.next() {
            println!("{l2}");
        }
        let d = spira_world::drain::Drain::parse(&text);
        let alive = match owner_alive(&d) {
            Some(true) => " (alive)",
            Some(false) => " (DEAD — orphaned drain; still in force)",
            None => "",
        };
        println!("  {}{alive}", d.describe(now_epoch()));
    }
    if spira_world::reboot_marker()
        .unwrap_or_else(|e| die(&e))
        .is_file()
    {
        println!(
            "spira: REBOOT-DRAIN — drained for a planned reboot; lift with: cockpit.sh resume"
        );
    }
    let halted = halt_stamp_or_die().is_file();
    if halted {
        let text = std::fs::read_to_string(halt_stamp_or_die()).unwrap_or_default();
        let mut lines = text.lines();
        println!("spira: HALTED since {}", lines.next().unwrap_or(""));
        if let Some(l2) = lines.next() {
            println!("{l2}");
        }
    } else {
        println!("spira: not halted by world.sh");
    }
    for plane in PLANES {
        let state = if plane_stamp(plane).is_file() {
            "STOPPED"
        } else {
            "RUNNING"
        };
        println!("spira: plane {}: {state}", plane.name());
    }

    // The loop is the scheduler's tasks: their halt state and per-task last fired, next due
    // and lag come from `scheduler status`, not from a timer list.
    let sock = runtime_socket_or_die();
    match scheduler::Socket(&sock)
        .call(&["scheduler", "status"])
        .and_then(|d| scheduler::parse_status(&d))
    {
        Ok(s) => {
            println!("{}", scheduler::headline(&s));
            if let Some(m) = scheduler::mismatch(halted, &s) {
                println!("{m}");
            }
            for t in &s.tasks {
                println!("{}", scheduler::task_line(t, s.at));
            }
        }
        Err(e) => {
            println!("spira: scheduler UNKNOWN — {e}");
        }
    }
    let sfx = sfx_or_die();
    for u in scheduler::keep_units(&sfx) {
        let state = sysctl::run(&["is-active", &u]);
        let result = scheduler::timer_service(&u)
            .map(|svc| sysctl::run(&["show", &svc, "-p", "Result", "--value"]))
            .unwrap_or_default();
        println!("{}", scheduler::keep_row(&u, &state, &result));
    }
    for line in sysctl::run_lines(&[
        "list-units",
        "spira-*.service",
        "--state=active",
        "--no-legend",
    ]) {
        let Some(svc) = sysctl::first_field(&line) else {
            continue;
        };
        if scheduler::is_kept(svc, &sfx) || svc.starts_with("spira-loom") {
            continue;
        }
        println!("  {:<30} {}", svc, sysctl::run(&["is-active", svc]));
    }

    match spira_world::locate_home() {
        Some(home) => {
            let prod = resolved_prod(&home);
            let worker_paths = spira_world::live_worker_paths(&home, &prod);
            let worker_refs: Vec<&str> = worker_paths.iter().map(String::as_str).collect();
            let wcount = spira_world::proc::live_workers(
                &spira_config::proc_table::cmdlines(),
                &worker_refs,
            )
            .len();
            println!("  {:<26} {}", "live workers (/proc)", wcount);
        }
        None => println!(
            "  {:<26} ? (neither SPIRA_HOME nor SPIRA_RELEASE names a harness home)",
            "live workers (/proc)"
        ),
    }

    let a = live_dwarf_pidfiles().len();
    let a = a.max(sysctl::live_dwarf_units().len());
    println!("  live dwarves: {a}");

    // sp-2bkpn: name an in-flight round so a halt is never the first anyone hears of it.
    match spira_world::round::read() {
        Some(s) => match spira_world::round::in_flight_description(&s) {
            Some(desc) => println!("  {desc}"),
            None => println!("  round-vm: no round in flight"),
        },
        None => println!("  round-vm: not on PATH or could not be read — unknown"),
    }
    0
}

struct MaintenanceArgs {
    owner: String,
    why: String,
    command: Vec<String>,
}

fn maintenance_args(rest: &[String]) -> Result<MaintenanceArgs, String> {
    let usage = MAINTENANCE_USAGE;
    let (flags, command) = match rest.iter().position(|a| a == "--") {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, &[][..]),
    };
    let (mut owner, mut why) = (None, None);
    let mut it = flags.iter();
    while let Some(f) = it.next() {
        let slot = match f.as_str() {
            "--owner" => &mut owner,
            "--why" => &mut why,
            other => {
                return Err(format!(
                    "{usage}   (unrecognised argument {other:?}; nothing was changed)"
                ))
            }
        };
        *slot = it
            .next()
            .cloned()
            .filter(|v| !v.is_empty() && !v.starts_with('-'));
        if slot.is_none() {
            return Err(format!(
                "{usage}   ({f} needs a value; nothing was changed)"
            ));
        }
    }
    let (Some(owner), Some(why)) = (owner, why) else {
        return Err(format!(
            "{usage}   (--owner and --why are both required; nothing was changed)"
        ));
    };
    if command.is_empty() {
        return Err(format!(
            "{usage}   (a command after -- is required; nothing was changed)"
        ));
    }
    Ok(MaintenanceArgs {
        owner,
        why,
        command: command.to_vec(),
    })
}

static SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn note_signal(_: libc::c_int) {
    SIGNALLED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Runs the command with inherited stdio. SIGINT and SIGTERM are caught from before the stop
/// (`catch_signals`) and passed to the child, so an interrupted run still reaches the end steps; death by signal is 128+signal.
fn catch_signals() {
    unsafe {
        libc::signal(
            libc::SIGINT,
            note_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            note_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
    }
}

fn run_command(command: &[String]) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    // batch-job: the operator's own command, held for as long as it runs
    let mut child = match Command::new(&command[0]).args(&command[1..]).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("spira: store-maintenance: cannot run {:?}: {e}", command[0]);
            return 127;
        }
    };
    let mut forwarded = false;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0)),
            Ok(None) => {
                if SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) && !forwarded {
                    forwarded = true;
                    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("spira: store-maintenance: waiting for the command: {e}");
                return 1;
            }
        }
    }
}

const MAINTENANCE_USAGE: &str =
    "usage: world store-maintenance --owner O --why WHY -- COMMAND [ARGS...]";

fn cmd_store_maintenance(rest: &[String]) -> i32 {
    let flags_end = rest.iter().position(|a| a == "--").unwrap_or(rest.len());
    if rest[..flags_end].iter().any(|a| is_help(a)) {
        println!("{MAINTENANCE_USAGE}");
        return 0;
    }
    let args = match maintenance_args(rest) {
        Ok(a) => a,
        Err(usage) => {
            eprintln!("{usage}");
            return 2;
        }
    };
    if let Some(e) = sysctl::bus_unreachable() {
        eprintln!("refused: {e}");
        return 1;
    }
    let dir = spira_world::freeze::runtime_unit_dir(spira_config::resolve::current_uid());
    let store = spira_world::freeze::Store::new(dir, &instance_or_die());
    let m = spira_world::freeze::Maintenance {
        owner: args.owner,
        why: args.why,
        since: now_epoch(),
        pid: std::process::id(),
    };
    catch_signals();
    let mut work = || run_command(&args.command);
    match spira_world::freeze::maintain(
        &store,
        &mut spira_world::freeze::Systemd,
        &run_or_die(),
        &m,
        &mut work,
    ) {
        Ok((rc, lines)) => {
            for l in lines {
                eprintln!("{l}");
            }
            rc
        }
        Err(e) => {
            eprintln!("refused: {e}");
            1
        }
    }
}

fn store_args_refusal(name: &str, rest: &[String]) -> Option<String> {
    rest.first()
        .map(|a| format!("usage: world.sh {name}   (takes no arguments; refusing {a:?})"))
}

fn cmd_thaw_store(rest: &[String]) -> i32 {
    if rest.iter().any(|a| is_help(a)) {
        println!("usage: world.sh thaw-store");
        return 0;
    }
    if let Some(usage) = store_args_refusal("thaw-store", rest) {
        eprintln!("{usage}");
        return 2;
    }
    if let Some(e) = sysctl::bus_unreachable() {
        eprintln!("refused: {e}");
        return 1;
    }
    let dir = spira_world::freeze::runtime_unit_dir(spira_config::resolve::current_uid());
    let store = spira_world::freeze::Store::new(dir, &instance_or_die());
    match spira_world::freeze::thaw(&store, &mut spira_world::freeze::Systemd, &run_or_die()) {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("refused: {e}");
            1
        }
    }
}

/// What a verb's arguments may be: bare flags, flags that take a value (some numeric), and
/// how many bare words.
struct Shape {
    flags: &'static [&'static str],
    valued: &'static [&'static str],
    numbers: &'static [&'static str],
    words: usize,
}

const NO_ARGS: Shape = Shape {
    flags: &[],
    valued: &[],
    numbers: &[],
    words: 0,
};

fn shape_of(cmd: &str) -> Option<Shape> {
    let _planes: &[&str] = &["--work", "--observability", "--maintenance", "--all"];
    Some(match cmd {
        "stop" => Shape {
            flags: &[
                "--work",
                "--observability",
                "--maintenance",
                "--all",
                "--hard",
                "--round-drain",
            ],
            valued: &["--why", "--cause", "--grace", "--round-drain-timeout"],
            numbers: &["--grace", "--round-drain-timeout"],
            words: 0,
        },
        "start" => Shape {
            flags: &[
                "--work",
                "--observability",
                "--maintenance",
                "--all",
                "--if-held",
            ],
            valued: &[WITHOUT_STOPS],
            ..NO_ARGS
        },
        "resume" | "drain-check" | "release-incoming" | "status" | "cockpit-age" => NO_ARGS,
        "pause" => Shape {
            valued: &[
                "--repo",
                "--lanes",
                "--bead",
                "--cause",
                "--reason",
                "--until",
                "--owner",
                "--reserve",
            ],
            ..NO_ARGS
        },
        "unpause" => Shape {
            valued: &["--repo", "--lanes", "--reserve"],
            ..NO_ARGS
        },
        "hold-incoming" => Shape {
            valued: &["--why", "--review-by", "--owner"],
            ..NO_ARGS
        },
        "cutover-mode" => Shape {
            valued: &["--rev", "--reason", "--owner"],
            ..NO_ARGS
        },
        "scheduler-status" => Shape {
            flags: &["--json"],
            ..NO_ARGS
        },
        "scheduler-firings" => Shape {
            flags: &["--json"],
            valued: &["--since"],
            numbers: &["--since"],
            words: 0,
        },
        "scheduler-state" => Shape {
            words: 1,
            ..NO_ARGS
        },
        _ => return None,
    })
}

fn vet(args: &[String], shape: &Shape) -> Result<(), String> {
    let (mut i, mut words) = (0, 0);
    while i < args.len() {
        let a = args[i].as_str();
        if shape.flags.contains(&a) {
            i += 1;
        } else if shape.valued.contains(&a) {
            if shape.numbers.contains(&a) {
                number_flag::<u64>(args, i, a)?;
            } else {
                flag_value(args, i, a)?;
            }
            i += 2;
        } else if !a.starts_with('-') && words < shape.words {
            words += 1;
            i += 1;
        } else {
            return Err(format!("unrecognised argument {a:?}"));
        }
    }
    Ok(())
}

enum Vetted {
    Help(&'static str),
    Refused(String),
    Proceed,
}

/// Reads and checks every argument of a verb that vets here, before it reads or changes anything.
fn vet_verb(cmd: &str, rest: &[String]) -> Vetted {
    let help = match cmd {
        "--help" | "-h" => return Vetted::Help(USAGE),
        "scheduler-look" => scheduler::LOOK_HELP,
        _ => USAGE,
    };
    if rest.iter().any(|a| is_help(a))
        && (cmd == "drain" || cmd == "scheduler-look" || shape_of(cmd).is_some())
    {
        return Vetted::Help(help);
    }
    match shape_of(cmd).map(|s| vet(rest, &s)) {
        Some(Err(why)) => {
            Vetted::Refused(format!("spira: {cmd}: {why}; nothing was changed\n{USAGE}"))
        }
        _ => Vetted::Proceed,
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args
        .first()
        .cloned()
        .unwrap_or_else(|| "status".to_string());
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "spira-world",
        &cmd,
    );
    let (rc, helped) = match vet_verb(&cmd, rest) {
        Vetted::Help(text) => {
            println!("{text}");
            (0, true)
        }
        Vetted::Refused(why) => {
            eprintln!("{why}");
            (64, false)
        }
        Vetted::Proceed => (dispatch(&cmd, rest), false),
    };
    if rc == 0
        && !helped
        && matches!(
            cmd.as_str(),
            "stop" | "start" | "drain" | "resume" | "cutover-mode"
        )
    {
        spira_otel::metrics::process::count("spira_world_state_changes", 1, &[("to", &cmd)]);
    }
    spira_otel::metrics::process::finish_and_exit(rc);
}

fn dispatch(cmd: &str, rest: &[String]) -> i32 {
    match cmd {
        "stop" => cmd_stop(rest),
        "start" => cmd_start(rest),
        "drain" => cmd_drain(rest),
        "resume" => cmd_resume(),
        "drain-check" => cmd_drain_check(),
        "pause" => cmd_pause(rest),
        "unpause" => cmd_unpause(rest),
        "hold-incoming" => cmd_hold_incoming(rest),
        "release-incoming" => cmd_release_incoming(),
        "cutover-mode" => cmd_cutover_mode(rest),
        "status" => cmd_status(),
        "thaw-store" => cmd_thaw_store(rest),
        "store-maintenance" => cmd_store_maintenance(rest),
        // `scheduler status` for a shell caller: the headline and task lines, and an exit code
        // that says running (0), not answering (1) or halted (2).
        "cockpit-age" => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            match scheduler::cockpit_age(spira_config::scheduler_link::cockpit_writer_status(), now)
            {
                Ok(age) => {
                    println!("{age}");
                    0
                }
                Err(why) => {
                    eprintln!("{why}");
                    1
                }
            }
        }
        "scheduler-status" => {
            let sock = runtime_socket_or_die();
            if rest.iter().any(|a| a == "--json") {
                let (rc, doc) = scheduler::raw(&scheduler::Socket(&sock));
                if rc == scheduler::RC_UNANSWERED {
                    eprintln!("{doc}");
                } else {
                    println!("{doc}");
                }
                rc
            } else {
                let (rc, lines) = scheduler::report(&scheduler::Socket(&sock));
                for l in lines {
                    println!("{l}");
                }
                rc
            }
        }
        "scheduler-firings" => {
            let Some((since, json)) = scheduler::firings_args(rest) else {
                eprintln!("spira: scheduler-firings: --since wants at least 1; nothing was changed\n{USAGE}");
                return 64;
            };
            let sock = runtime_socket_or_die();
            let (rc, lines) = scheduler::firings(&scheduler::Socket(&sock), since, json);
            for l in lines {
                if rc == scheduler::RC_UNANSWERED {
                    eprintln!("{l}")
                } else {
                    println!("{l}")
                }
            }
            rc
        }
        "scheduler-look" => {
            let args = match scheduler::look_args(rest) {
                Ok(a) => a,
                Err(why) => {
                    eprintln!(
                        "spira: scheduler-look refused — {why} (exit {}); nothing was changed\n{}",
                        scheduler::RC_USAGE,
                        scheduler::LOOK_HELP
                    );
                    return scheduler::RC_USAGE;
                }
            };
            let actor = match spira_config::holds::actor() {
                Ok(a) => a,
                Err(why) => {
                    eprintln!(
                        "spira: scheduler-look refused — {why} (exit {})",
                        scheduler::RC_USAGE
                    );
                    return scheduler::RC_USAGE;
                }
            };
            let sock = runtime_socket_or_die();
            let (rc, lines) = scheduler::look(&scheduler::Socket(&sock), &args, &actor);
            for l in lines {
                if rc == scheduler::RC_RUNNING {
                    println!("{l}")
                } else {
                    eprintln!("{l}")
                }
            }
            rc
        }
        "scheduler-state" => {
            let Some(task) = rest.first() else {
                eprintln!(
                    "spira: scheduler-state: a task name is required; nothing was changed\n{USAGE}"
                );
                return 64;
            };
            let sock = runtime_socket_or_die();
            let (rc, out) = scheduler::state(&scheduler::Socket(&sock), task);
            if rc == scheduler::RC_UNANSWERED {
                eprintln!("{out}");
            } else {
                println!("{out}");
            }
            rc
        }
        other => {
            eprintln!("spira: unknown verb {other:?}\n{USAGE}");
            64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tgg0ls5)]
    #[test]
    fn store_verbs_refuse_help_and_unknown_arguments_without_acting() {
        for arg in ["--help", "-h"] {
            assert_eq!(cmd_thaw_store(&[arg.to_string()]), 0, "{arg}");
        }
        let rest = ["--bogus".to_string()];
        let usage = store_args_refusal("thaw-store", &rest).expect("an argument must be refused");
        assert!(usage.starts_with("usage: world.sh thaw-store"), "{usage}");
        assert_eq!(cmd_thaw_store(&rest), 2);
        assert!(
            store_args_refusal("thaw-store", &[]).is_none(),
            "the bare verb must proceed"
        );
    }

    #[test_id(twaslae)]
    #[test]
    fn store_maintenance_refuses_a_missing_owner_why_or_command_with_exit_2_before_acting() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for bad in [
            a(&["--why", "w", "--", "true"]),
            a(&["--owner", "o", "--", "true"]),
            a(&["--owner", "o", "--why", "w"]),
            a(&["--owner", "o", "--why", "w", "--"]),
            a(&["--owner", "o", "--why", "w", "--bogus", "--", "true"]),
        ] {
            assert!(maintenance_args(&bad).is_err(), "{bad:?}");
            assert_eq!(cmd_store_maintenance(&bad), 2, "{bad:?}");
        }
        let ok = maintenance_args(&a(&[
            "--owner", "o", "--why", "w", "--", "ls", "--owner", "--help",
        ]))
        .unwrap();
        assert_eq!(
            (ok.owner.as_str(), ok.why.as_str(), ok.command),
            ("o", "w", a(&["ls", "--owner", "--help"]))
        );
    }

    #[test_id(te4yok7)]
    #[test]
    fn a_command_killed_by_a_signal_returns_128_plus_the_signal() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(run_command(&a(&["sh", "-c", "exit 3"])), 3);
        assert_eq!(run_command(&a(&["sh", "-c", "kill -9 $$"])), 137);
    }

    #[test_id(tdr6m8x)]
    #[test]
    fn a_draining_world_with_a_running_scheduler_is_not_a_disagreement() {
        let running = scheduler::parse_status(r#"{"at":1,"halted":false,"tasks":[]}"#).unwrap();
        assert_eq!(scheduler::mismatch(false, &running), None);
    }

    struct Recorder(std::cell::RefCell<Vec<String>>);

    impl Control for Recorder {
        fn call(&self, argv: &[&str]) -> Result<String, String> {
            self.0.borrow_mut().push(argv.join(" "));
            Ok(r#"{"at":1,"halted":false,"tasks":[]}"#.into())
        }
    }

    #[test_id(tdr7c2m)]
    #[test]
    fn a_drain_writes_its_stamp_and_sends_the_scheduler_no_halt() {
        let dir = testkit::TempDir::new("world-drain-nohalt");
        let stamp = dir.path().join("world.draining");
        let rec = Recorder(Default::default());
        let line = engage_drain(&rec, &stamp, "stamp text");
        assert_eq!(std::fs::read_to_string(&stamp).unwrap(), "stamp text");
        let sent = rec.0.borrow();
        assert!(!sent.iter().any(|c| c.contains("halt")), "{sent:?}");
        assert!(line.contains("RUNNING"), "{line}");
    }

    #[test_id(tdr8p5q)]
    #[test]
    fn resume_while_the_world_is_stopped_sends_no_scheduler_resume_and_otherwise_sends_one() {
        let rec = Recorder(Default::default());
        assert!(lift_scheduler(&rec, true).is_none());
        assert!(rec.0.borrow().is_empty());
        assert!(lift_scheduler(&rec, false).unwrap().is_ok());
        assert_eq!(*rec.0.borrow(), vec!["scheduler resume".to_string()]);
    }

    #[test_id(tdr9s3w)]
    #[test]
    fn the_stops_halt_goes_to_the_scheduler_as_scheduler_halt() {
        let rec = Recorder(Default::default());
        scheduler::halt(&rec, "world stop").unwrap();
        assert_eq!(
            *rec.0.borrow(),
            vec!["scheduler halt world stop".to_string()]
        );
    }

    #[test_id(t297zbf)]
    #[test]
    fn the_drain_ttl_is_the_declared_value_and_a_missing_key_is_refused_by_name() {
        let dir = testkit::TempDir::new("world-drain-ttl");
        let missing =
            spira_config::process::fixture_toml_without(dir.path(), &[], "SPIRA_DRAIN_TTL");
        {
            let _env = testkit::env(&[("SPIRA_TOML", missing.to_str()), ("SPIRA_DRAIN_TTL", None)]);
            let err = default_drain_timeout().expect_err("a missing key must refuse");
            assert!(err.contains("SPIRA_DRAIN_TTL"), "{err}");
        }
        let set = spira_config::process::fixture_toml(dir.path(), &[("SPIRA_DRAIN_TTL", "7")]);
        let _env = testkit::env(&[("SPIRA_TOML", set.to_str()), ("SPIRA_DRAIN_TTL", None)]);
        assert_eq!(
            spira_config::process::with_fresh(default_drain_timeout).unwrap(),
            Ok(7)
        );
    }
}

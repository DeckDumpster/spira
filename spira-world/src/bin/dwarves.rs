//! dwarves.sh — how many dwarves may run at once, and how many are running. Replaces
//! spira/dwarves.sh (bash).
//!
//!   dwarves.sh                  what the ceiling is, what is live, what the real ceiling is
//!   dwarves.sh set <n>          allow at most <n> dwarves at once, across every persona
//!   dwarves.sh unset            remove the fleet ceiling (back to pool + one per reactive rune)
//!   dwarves.sh pool <n>         set the TASK pool (SPIRA_MAX_DWARVES) — the older, narrower knob
//!   dwarves.sh holds            every standing overload hold (slots a slay for overload keeps empty)
//!   dwarves.sh lift <hold>      lift one overload hold by hand
//!   dwarves.sh usage            each live dwarf's CPU, IO per disk, memory and disk, now
//!   dwarves.sh usage bead <id>  a bead's sessions and totals, from the metrics store
//!
//! `status` always prints BOTH the task pool and the fleet ceiling and the sum they imply
//! — the whole reason this tool exists rather than a line in a file (bash's own header:
//! "anybody reaching for 'one dwarf' has to know that lanes exist... that is a rung-4
//! problem"). Config reads and writes go straight through the `spira-config` crate — the
//! crate that already owns the box's config file (law-config-through-the-cli-only) — never
//! through conf.sh's bash wrapper. The reactive report still needs lib.sh (see
//! `spira_world::seam` for why it is one seam, not a hand-rolled `.rune` parser).

use std::env;
use std::path::PathBuf;

use spira_config::scheduler_link::{self, Limit};
use spira_config::SpiraToml;
use spira_world::{fleet, seam};

fn toml_path() -> Option<PathBuf> {
    env::var_os("SPIRA_TOML_FILE")
        .map(PathBuf::from)
        .or_else(|| spira_config::discover(None))
}

fn config_path() -> Result<PathBuf, String> {
    toml_path().ok_or_else(|| {
        "dwarves.sh: no config file found — SPIRA_TOML_FILE is unset and nothing on the \
            standard search path exists. Legacy spira.conf auto-conversion (conf.sh's \
            spira_toml_write_target) is out of this wave's scope; if this box genuinely predates \
            the toml cutover, run any conf.sh-sourcing tool once to convert it first."
            .to_string()
    })
}

fn load_doc() -> Result<(PathBuf, SpiraToml), String> {
    let path = config_path()?;
    let doc = spira_config::load(&path).map_err(|e| format!("dwarves.sh: {e}"))?;
    Ok((path, doc))
}

fn reactive_caps(lib_sh: Option<&std::path::Path>) -> (u32, String) {
    let Some(lib_sh) = lib_sh else {
        return (0, "?".to_string());
    };
    let (out, ok) = seam::run(
        lib_sh,
        "dwarves-reactive-caps",
        seam::REACTIVE_CAPS,
        &[],
        "",
    );
    if !ok {
        return (0, "?".to_string());
    }
    let pairs = seam::parse_reactive_caps(&out);
    if pairs.is_empty() {
        return (0, "none".to_string());
    }
    let total = pairs.iter().filter(|(_, sf)| *sf).count() as u32;
    let detail = pairs
        .iter()
        .map(|(n, sf)| {
            if *sf {
                format!("{n}=single-flight")
            } else {
                n.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    (total, detail)
}

/// The split the scheduler's last call pass counted, or why there is none.
fn live_split() -> Result<unit_model::fleet::Split, String> {
    let sock = spira_config::process::cfg("SPIRA_RUNTIME_SOCKET")?;
    let sock = sock.trim();
    if sock.is_empty() {
        return Err("no scheduler control socket is configured".into());
    }
    let reply = scheduler_link::call(std::path::Path::new(sock), &["scheduler", "fleet"])?;
    serde_json::from_str(&reply).map_err(|e| {
        format!("the scheduler on {sock} answered `scheduler fleet` with an unreadable split: {e}")
    })
}

fn die(msg: &str) -> ! {
    eprintln!("dwarves.sh: {msg}");
    spira_otel::metrics::process::finish_and_exit(1);
}

fn cmd_status() -> i32 {
    let doc = match load_doc() {
        Ok((_, d)) => Some(d),
        Err(e) => {
            eprintln!("{e}");
            None
        }
    };
    let spira = doc.as_ref().and_then(|d| d.spira.as_ref());
    let file_ceiling = spira.and_then(|s| spira_config::said(s.get_u32("SPIRA_MAX_LIVE_DWARVES")));
    let file_pool = spira.and_then(|s| spira_config::said(s.get_u32("SPIRA_MAX_DWARVES")));
    let limit_ceiling = Limit::read(
        "SPIRA_MAX_LIVE_DWARVES",
        file_ceiling.map(|c| c.to_string()).as_deref(),
    );
    let limit_pool = Limit::read(
        "SPIRA_MAX_DWARVES",
        file_pool.map(|c| c.to_string()).as_deref(),
    );
    let enforced =
        |l: &Limit, file: Option<u32>| l.shown().and_then(|h| h.parse::<u32>().ok()).or(file);
    let ceiling = enforced(&limit_ceiling, file_ceiling);
    let pool = enforced(&limit_pool, file_pool);

    let lib_sh = spira_world::locate_home().map(|h| h.join("lib.sh"));
    let (lt, ld) = reactive_caps(lib_sh.as_deref());
    let split = live_split();
    // Read after the reply, so a pass is never aged from before it was served.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    for line in fleet::live_lines(split, now_ms) {
        println!("{line}");
    }
    match (&limit_ceiling, file_ceiling) {
        (Limit::Unanswered { file: None, .. }, None) => println!("  fleet ceiling     none  (SPIRA_MAX_LIVE_DWARVES unset)"),
        (l, _) => println!("  fleet ceiling     {}   (SPIRA_MAX_LIVE_DWARVES — counts every live dwarf, directed ones included)", l.render()),
    }
    match (&limit_pool, file_pool) {
        (Limit::Unanswered { file: None, .. }, None) => {
            println!("  task pool         ?   (SPIRA_MAX_DWARVES — builders and other task runes)")
        }
        (l, _) => println!(
            "  task pool         {}   (SPIRA_MAX_DWARVES — builders and other task runes)",
            l.render()
        ),
    }
    match spira_world::spira_run()
        .map_err(|e| e.to_string())
        .and_then(|run| {
            spira_config::holds::standing(&run).map(|h| (h, spira_config::holds::read_band(&run)))
        }) {
        Ok((holds, band)) => {
            if let Some(line) = spira_config::holds::status_line(&holds, &band) {
                println!("{line}");
            }
        }
        Err(e) => println!("  held              ?   (the overload holds could not be read: {e})"),
    }
    println!("  reactive          {lt}   ({ld} — planned ahead of the pool; only the ceiling stops them)");
    let pool_n = pool.unwrap_or(0);
    if let Some(c) = ceiling {
        println!(
            "  ---\n  at most {c} dwarf(s) at once. Without the ceiling it would be {} ({pool_n} pool + {lt} reactive).",
            pool_n + lt
        );
    } else {
        println!(
            "  ---\n  at most {} dwarf(s) at once ({pool_n} pool + {lt} reactive). `dwarves.sh set <n>` to cap the total.",
            pool_n + lt
        );
    }
    if let Ok((path, _)) = load_doc() {
        println!("  config            {}", path.display());
    }
    0
}

fn cmd_holds() -> i32 {
    let run = spira_world::spira_run().unwrap_or_else(|e| die(&e.to_string()));
    let holds = spira_config::holds::standing(&run).unwrap_or_else(|e| die(&e));
    if holds.is_empty() {
        println!("no standing holds");
    }
    for h in holds {
        println!(
            "{}\tbead {}\tplaced by {}\tat {} ms\tlifts: host/pressure cpu and io both not over",
            h.id, h.bead, h.placed_by, h.placed_at_ms
        );
    }
    0
}

fn cmd_lift(args: &[String]) -> i32 {
    let [id] = args else {
        die("usage: dwarves.sh lift <hold>   (an id from `dwarves.sh holds`)")
    };
    let run = spira_world::spira_run().unwrap_or_else(|e| die(&e.to_string()));
    let by = spira_config::holds::actor().unwrap_or_else(|e| die(&e));
    let now_ms = spira_config::holds::now_ms().unwrap_or_else(|e| die(&e));
    let lifted = spira_config::holds::lift(
        &run,
        id,
        spira_config::holds::LiftedBy::Explicit { by },
        now_ms,
    );
    spira_pub::standing::hold(&spira_pub::report::Reporter::new("dwarves"), &run, id);
    match lifted {
        Ok(l) => {
            println!(
                "lifted {} (overload slay of {}) — the slot is open on the next sentinel pass",
                l.hold.id, l.hold.bead
            );
            0
        }
        Err(e) => die(&e),
    }
}

fn parse_n(s: Option<&String>, usage: &str) -> u32 {
    match s.and_then(|v| v.parse::<u32>().ok()) {
        Some(n) => n,
        None => die(usage),
    }
}

/// Tells the scheduler `key` changed in the config it runs on and prints what it answered;
/// non-zero when it accepted the connection and did not take the value.
fn tell_scheduler(key: &str) -> i32 {
    let (line, taken) =
        spira_config::scheduler_link::told(spira_config::process::cfg("SPIRA_RUNTIME_SOCKET"), key);
    println!("{line}");
    i32::from(!taken)
}

fn cmd_set(args: &[String]) -> i32 {
    let n = parse_n(
        args.first(),
        "usage: dwarves.sh set <n>   (a whole number; 0 stops calling entirely)",
    );
    let path = config_path().unwrap_or_else(|e| die(&e));
    if let Err(e) = spira_config::set_paths_in_file(
        &path,
        &[("spira.max_live_dwarves", &n.to_string())],
        spira_config::writers::Writer::Operator,
    ) {
        die(&format!("could not write the fleet ceiling: {e}"));
    }
    let told = tell_scheduler("SPIRA_MAX_LIVE_DWARVES");
    if n == 0 {
        println!("NOTE: 0 stops every call. `dwarves.sh unset` or `set <n>` to resume; live dwarves are untouched.");
    }
    if told != 0 {
        return told;
    }
    cmd_status()
}

fn cmd_unset() -> i32 {
    let path = config_path().unwrap_or_else(|e| die(&e));
    if let Err(e) = spira_config::unset_paths_in_file(&path, &["spira.max_live_dwarves"]) {
        die(&format!("could not remove the fleet ceiling: {e}"));
    }
    tell_scheduler("SPIRA_MAX_LIVE_DWARVES")
}

fn cmd_pool(args: &[String]) -> i32 {
    let n = parse_n(args.first(), "usage: dwarves.sh pool <n>");
    let path = config_path().unwrap_or_else(|e| die(&e));
    if let Err(e) = spira_config::set_paths_in_file(
        &path,
        &[("spira.max_dwarves", &n.to_string())],
        spira_config::writers::Writer::Operator,
    ) {
        die(&format!("could not write the task pool: {e}"));
    }
    let told = tell_scheduler("SPIRA_MAX_DWARVES");
    println!("NOTE: reactive runes are planned ahead of the task pool — `dwarves.sh set <n>` is the total.");
    told
}

/// `usage [--interval <secs>]`: every live dwarf and hand scope, read twice `<secs>` apart
/// (1 by default) for the current rates. `usage bead <id> [--days <n>]`: the bead's sessions
/// from the metrics store (30 days by default). Read-only.
fn cmd_usage(args: &[String]) -> i32 {
    let flag = |name: &str, default: f64| -> f64 {
        match args.iter().position(|a| a == name) {
            None => default,
            Some(i) => args
                .get(i + 1)
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| *v > 0.0)
                .unwrap_or_else(|| die(&format!("{name} takes a positive number"))),
        }
    };
    if args.first().map(String::as_str) == Some("bead") {
        let Some(bead) = args.get(1).filter(|b| {
            !b.starts_with('-')
                && b.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        }) else {
            die("usage: dwarves.sh usage bead <id> [--days <n>]")
        };
        let days = flag("--days", 30.0);
        let store =
            spira_otel::query::Store::new(spira_config::process::metrics_endpoint().as_deref())
                .unwrap_or_else(|e| die(&e.to_string()));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let series = store
            .export(
                &spira_world::usage::bead_selector(bead),
                now.saturating_sub((days * 86_400.0) as u64),
            )
            .unwrap_or_else(|e| die(&e.to_string()));
        if series.is_empty() {
            die(&format!(
                "no usage series for {bead} in the last {days} day(s)"
            ));
        }
        print!(
            "{}",
            spira_world::usage::render_bead(bead, &spira_world::usage::bead_totals(&series))
        );
        return 0;
    }
    let interval = flag("--interval", 1.0);
    let run = spira_world::spira_run().unwrap_or_else(|e| die(&e));
    let roots = runtime::usage::Roots::live(&run);
    let before = runtime::usage::sample(&roots);
    let t0 = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_secs_f64(interval)); // waits-on: nothing — the rate is the movement over a fixed --interval; cap --interval
    let after = runtime::usage::sample(&roots);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    print!(
        "{}",
        spira_world::usage::render_live(&before, &after, t0.elapsed().as_secs_f64(), now_ms)
    );
    0
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args
        .first()
        .cloned()
        .unwrap_or_else(|| "status".to_string());
    let rest: Vec<String> = if args.is_empty() {
        Vec::new()
    } else {
        args[1..].to_vec()
    };
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "spira-dwarves",
        &cmd,
    );
    let rc = match cmd.as_str() {
        "status" => cmd_status(),
        "set" => cmd_set(&rest),
        "unset" => cmd_unset(),
        "pool" => cmd_pool(&rest),
        "usage" => cmd_usage(&rest),
        "holds" => cmd_holds(),
        "lift" => cmd_lift(&rest),
        "-h" | "--help" | "help" => {
            println!("dwarves.sh — how many dwarves may run at once, and how many are running.\n");
            println!("  dwarves.sh                  what the ceiling is, what is live, what the real ceiling is");
            println!("  dwarves.sh set <n>          allow at most <n> dwarves at once, across every persona");
            println!("  dwarves.sh unset            remove the fleet ceiling (back to pool + one per reactive rune)");
            println!("  dwarves.sh pool <n>         set the TASK pool (SPIRA_MAX_DWARVES) — the older, narrower knob");
            println!("  dwarves.sh holds            every standing overload hold");
            println!("  dwarves.sh lift <hold>      lift one overload hold by hand");
            println!("  dwarves.sh usage            each live dwarf's CPU, IO per disk, memory and disk, now");
            println!("  dwarves.sh usage bead <id>  a bead's sessions and totals, from the metrics store");
            0
        }
        other => die(&format!("unknown command '{other}' — try: status | set <n> | unset | pool <n> | holds | lift <hold> | usage")),
    };
    spira_otel::metrics::process::finish_and_exit(rc);
}

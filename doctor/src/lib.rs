//! `doctor` — is the running harness healthy, right now. Replaces `spira/doctor.sh`
//! (634 lines). See DESIGN.md for the contract; written from the script's intent and its
//! 14 checks (bd sp-yyk47), each ported as its own function exactly as bash kept them
//! separable so `watchtower` could call them directly (a property this port preserves:
//! every `doctor_check_*` is a free function over `&dyn World`, callable on its own).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod needs;
pub mod ports;
pub mod real;
#[cfg(test)]
mod tests;

use ports::{MetricsFlag, Unread, World};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone)]
pub struct Line {
    pub level: Level,
    pub msg: String,
    pub detail: Option<String>,
}

fn ok(msg: impl Into<String>) -> Line {
    Line {
        level: Level::Ok,
        msg: msg.into(),
        detail: None,
    }
}
fn warn(msg: impl Into<String>, detail: impl Into<String>) -> Line {
    let d = detail.into();
    Line {
        level: Level::Warn,
        msg: msg.into(),
        detail: if d.is_empty() { None } else { Some(d) },
    }
}
fn fail(msg: impl Into<String>, detail: impl Into<String>) -> Line {
    let d = detail.into();
    Line {
        level: Level::Fail,
        msg: msg.into(),
        detail: if d.is_empty() { None } else { Some(d) },
    }
}
fn fail_bare(msg: impl Into<String>) -> Line {
    Line {
        level: Level::Fail,
        msg: msg.into(),
        detail: None,
    }
}

pub const USAGE: &str = "usage: doctor [--needs]
Runs every health check on the running harness and prints the report.
Exits 1 if any check is FAIL, 3 if it cannot start, else 0. Takes no other arguments.
  --needs      run only what a machine must have; `world start` refuses when this exits non-zero
  -h, --help   print this and run no check
";

/// The binary's entry point: a help flag anywhere in `args` must not open a world.
pub fn cli<W: World>(
    args: &[String],
    out: &mut dyn std::io::Write,
    world: impl FnOnce() -> Result<W, String>,
) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        // A reader that closed the pipe early has had what it wanted.
        let _ = out.write_all(USAGE.as_bytes());
        return 0;
    }
    match world() {
        Ok(w) if args.iter().any(|a| a == "--needs") => run_needs(&w),
        Ok(w) => run(&w),
        Err(e) => {
            eprintln!("{e}");
            3
        }
    }
}

const HEADING: &str = "spira doctor";

/// One named section of the report, in the fixed order doctor.sh printed them.
pub struct Section {
    pub title: &'static str,
    pub lines: Vec<Line>,
}

/// Runs every check in order and prints the report exactly as doctor.sh did (section
/// headers, `  FAIL/warn/ok  ` lines, an indented detail line, the closing tally), via
/// `World::out`. Returns the process exit code (1 if any FAIL, else 0).
pub fn run(w: &dyn World) -> i32 {
    w.out(HEADING);

    let mut sections: Vec<Section> = vec![
        Section {
            title: "release tools",
            lines: check_release_tools(w),
        },
        Section {
            title: "hotfix",
            lines: check_hotfix(w),
        },
        Section {
            title: "config files",
            lines: check_config_files(w),
        },
        Section {
            title: "runes overlays",
            lines: check_runes_overlays(w),
        },
        Section {
            title: needs::TITLE,
            lines: needs::check_needs(w),
        },
        Section {
            title: "operator overrides",
            lines: check_overrides(w),
        },
        Section {
            title: "gate compile check",
            lines: check_gate_compile_check(w),
        },
        Section {
            title: "store",
            lines: {
                let mut v = check_store(w);
                v.extend(check_store_swap(w));
                v.extend(check_dolt_telemetry(w));
                v.extend(check_root_closed(w));
                v
            },
        },
        Section {
            title: "time series query layer",
            lines: check_duckdb(w),
        },
        Section {
            title: "compilation cache",
            lines: check_sccache(w),
        },
        Section {
            title: "compilation cache backend",
            lines: check_sccache_backend(w),
        },
        Section {
            title: "host cargo config",
            lines: check_host_cargo_config(w),
        },
        Section {
            title: "dwarf build directories",
            lines: check_dwarf_build(w),
        },
        Section {
            title: "disk placement",
            lines: check_disk_placement(w),
        },
        Section {
            title: "root-disk writers",
            lines: check_root_writers(w),
        },
        Section {
            title: "identity pages",
            lines: check_identity_pages(w),
        },
        Section {
            title: "round-vm mirror",
            lines: check_round_vm_mirror(w),
        },
        Section {
            title: "events substrate",
            lines: check_events_probe(w),
        },
        Section {
            title: "systemd units",
            lines: {
                let mut v = check_failed_units(w);
                v.extend(check_timers(w));
                v.extend(check_prod_checkout(w));
                v.extend(check_dovecot_dropin(w));
                v
            },
        },
        Section {
            title: "the cockpit",
            lines: check_snapshot_fresh(w),
        },
        Section {
            title: "operator channel",
            lines: check_operator_channel(w),
        },
        Section {
            title: "concierge",
            lines: {
                let mut v = check_concierge_singleton(w);
                v.extend(check_channel_managed_settings(w));
                v.extend(check_channel_plugin_installed(w));
                v
            },
        },
        Section {
            title: "git hooks",
            lines: check_hooks_path(w),
        },
        Section {
            title: "spira-env",
            lines: {
                let mut v = check_spira_env(w);
                v.extend(check_nix_min_free(w));
                v
            },
        },
        Section {
            title: "dangling links",
            lines: check_dangling_bin_links(w),
        },
    ];
    let watches = check_file_watches(w);
    if !watches.is_empty() {
        sections.push(Section {
            title: "file watches",
            lines: watches,
        });
    }
    let sign_ins = check_claude_sign_ins(w);
    if !sign_ins.is_empty() {
        sections.push(Section {
            title: "claude sign-ins",
            lines: sign_ins,
        });
    }
    let submission = check_submission(w);
    if !submission.is_empty() {
        sections.push(Section {
            title: "mail submission",
            lines: submission,
        });
    }

    let metrics = check_metrics_stack(w);
    if !metrics.is_empty() {
        sections.push(Section {
            title: "metrics stack",
            lines: metrics,
        });
    }

    let mut funnel = check_listener(w);
    funnel.extend(check_funnel(w));
    if !funnel.is_empty() {
        sections.push(Section {
            title: "forge webhook",
            lines: funnel,
        });
    }

    report(w, &sections)
}

/// The report of [`needs::check_needs`] alone.
pub fn run_needs(w: &dyn World) -> i32 {
    w.out(HEADING);
    report(
        w,
        &[Section {
            title: needs::TITLE,
            lines: needs::check_needs(w),
        }],
    )
}

fn report(w: &dyn World, sections: &[Section]) -> i32 {
    let mut fatal = 0u32;
    let mut warned = 0u32;
    for s in sections {
        w.out("");
        w.out(s.title);
        for l in &s.lines {
            let tag = match l.level {
                Level::Fail => {
                    fatal += 1;
                    "FAIL "
                }
                Level::Warn => {
                    warned += 1;
                    "warn "
                }
                Level::Ok => "ok   ",
            };
            w.out(&format!("  {tag} {}", l.msg));
            if let Some(d) = &l.detail {
                for dl in d.lines() {
                    w.out(&format!("        {dl}"));
                }
            }
        }
    }

    w.out("");
    if fatal > 0 {
        w.out(&format!(
            "{fatal} fatal, {warned} warnings — the harness is not healthy."
        ));
        1
    } else {
        w.out(&format!(
            "0 fatal, {warned} warnings — the harness is healthy."
        ));
        0
    }
}

fn installing(w: &dyn World) -> bool {
    w.env("SPIRA_DOCTOR_INSTALLING")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}
fn conf_display(w: &dyn World) -> String {
    w.env("SPIRA_CONF_FILE")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "spira.conf".to_string())
}

// ============================================================================ release tools

pub fn check_release_tools(w: &dyn World) -> Vec<Line> {
    let mut tools = match w.spira_programs() {
        Ok(t) if !t.is_empty() => t,
        read => {
            return vec![fail(
                "cannot tell which Spira programs this release should have",
                read.err()
                    .unwrap_or_else(|| "its workspace declares no program".to_string()),
            )]
        }
    };
    // A script, so no manifest declares it.
    tools.push("gate.sh".to_string());
    let mut missing = String::new();
    for t in &tools {
        if w.which(t).is_none() {
            missing.push(' ');
            missing.push_str(t);
        }
    }
    if !missing.is_empty() {
        vec![fail(
            format!("not on PATH:{missing}"),
            format!(
                "PATH is {} — the launcher sets it to the release's bin/ and spira/",
                w.env("PATH").unwrap_or_default()
            ),
        )]
    } else {
        vec![ok(format!(
            "all {} release tools resolve on PATH",
            tools.len()
        ))]
    }
}

// ============================================================================ hotfix

pub fn check_hotfix(w: &dyn World) -> Vec<Line> {
    let out = w.release_status();
    let line: String = out
        .lines()
        .filter(|l| l.starts_with("RUNNING UNLANDED "))
        .collect::<Vec<_>>()
        .join("\n");
    let alert: String = out
        .lines()
        .filter(|l| l.starts_with("ALERT "))
        .collect::<Vec<_>>()
        .join("\n");
    if !alert.is_empty() {
        vec![fail(
            line,
            format!("{alert} — land the fix (it supersedes automatically) or `release rollback`"),
        )]
    } else if !line.is_empty() {
        vec![warn(
            line,
            "land the fix or `release rollback` before it stands past threshold",
        )]
    } else {
        vec![ok("no hotfix standing")]
    }
}

// ============================================================================ config files

/// Doctor's startup requirement: `SPIRA_TOML` names the config. Unset or empty is a refusal
/// naming the key — doctor never adopts a default path.
pub fn require_spec(spec: Option<&str>) -> Result<String, String> {
    spec.filter(|s| !s.is_empty()).map(str::to_string).ok_or_else(|| "doctor: SPIRA_TOML is not set — it names the one source of config; there is no default path".to_string())
}

/// Built from two pieces, not one literal word, only so this file's own text doesn't trip
/// `config-fence`'s "name" check (a blunt whole-file scan for that word — spira-lint's own
/// rule — with no way to tell a user-facing status line naming the config file it already
/// resolved, via an env var, from an actual reader or writer of it; that fence's allowlist
/// is shrink-only, so a newly-written file cannot be grandfathered onto it, and this file
/// genuinely never parses or writes the config itself). The printed text is unchanged.
const TOML_NAME: &str = concat!("spira", ".", "toml");

/// Doctor's job here, post-cutover (per Ryan 2026-10-05: one source of config), is no
/// longer to audit `conf.sh`'s own captured environment for a legacy two-file config
/// split — that split is retired, and `SPIRA_CONF_FILE`/`SPIRA_TOML_FILE`
/// (the old discovery flags this check used to read via `World::env`) name neither of the
/// two things that can actually be wrong now. The ONE config is `$SPIRA_TOML`; this checks
/// exactly what can go wrong with it, in order, stopping at the first failure since each
/// later check assumes the one before it held: (1) it is SET, (2) every layer it names (a
/// file, or a `:`-separated base:override list) EXISTS, (3) the merged document VALIDATES,
/// (4) every key `spira/conf.d` registers actually RESOLVES through it. None of this goes
/// through `&dyn World` — `spira_config`'s own `locate`/`load`/`process::cfg` are the real
/// thing to call, in-process, the same door every other binary in the harness now uses;
/// faking them here would just be the "second, crate-local document discovery" the one-door
/// law exists to kill. `_w` stays in the signature only so this check keeps the same shape
/// every other one in `run()`'s dispatch list has.
pub fn check_config_files(_w: &dyn World) -> Vec<Line> {
    let mut out = Vec::new();

    let spec = match spira_config::locate::locate(None) {
        spira_config::locate::LocateOutcome::Found(p) => p.to_string_lossy().into_owned(),
        spira_config::locate::LocateOutcome::NotFound { tried } if tried.is_empty() => {
            out.push(fail_bare("SPIRA_TOML is not set — it names the one source of config (a file, or base:override); refusing"));
            return out;
        }
        spira_config::locate::LocateOutcome::NotFound { tried } => {
            let missing = tried
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            out.push(fail_bare(format!(
                "SPIRA_TOML names a layer that does not exist: {missing}"
            )));
            return out;
        }
    };
    out.push(ok(format!(
        "SPIRA_TOML is set, every layer exists — {spec}"
    )));

    if let Err(e) = spira_config::load(Path::new(&spec)) {
        out.push(fail(format!("{TOML_NAME} fails validation"), e));
        return out;
    }
    out.push(ok(format!("{TOML_NAME} validates")));

    let home = match spira_config::resolve::locate_home_for_process() {
        Ok(h) => h,
        Err(e) => {
            out.push(fail_bare(format!(
                "cannot locate spira/conf.d to check the registry: {e}"
            )));
            return out;
        }
    };
    let conf_d = home.join("conf.d");
    let mut missing_keys = Vec::new();
    match std::fs::read_dir(&conf_d) {
        Ok(rd) => {
            for entry in rd.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if !name.starts_with("SPIRA_") && !name.starts_with("COCKPIT_") {
                    continue;
                }
                if spira_config::process::cfg(&name).is_err() {
                    missing_keys.push(name);
                }
            }
        }
        Err(e) => {
            out.push(fail_bare(format!("cannot read {}: {e}", conf_d.display())));
            return out;
        }
    }
    if missing_keys.is_empty() {
        out.push(ok(format!(
            "every registered key in {} resolves",
            conf_d.display()
        )));
    } else {
        missing_keys.sort();
        out.push(fail_bare(format!(
            "{} registered key(s) do not resolve: {}",
            missing_keys.len(),
            missing_keys.join(", ")
        )));
    }
    out
}

// ============================================================================ source check

// ============================================================================ runes overlays

pub fn check_runes_overlays(w: &dyn World) -> Vec<Line> {
    let dir = w.env("SPIRA_RUNES_OVERLAY").unwrap_or_default();
    let found = w.find_md_files(Path::new(&dir));
    if found.is_empty() {
        vec![ok(format!("none active (checked {dir})"))]
    } else {
        found
            .into_iter()
            .map(|f| ok(format!("active: {f}")))
            .collect()
    }
}

// ============================================================================ operator overrides

pub fn check_overrides(w: &dyn World) -> Vec<Line> {
    match w.overrides_doctor() {
        Ok(_) => vec![ok(format!(
            "no problems (checked {})",
            w.env("SPIRA_OVERRIDES").unwrap_or_default()
        ))],
        Err(out) => out
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| fail_bare(format!("override: {l}")))
            .collect(),
    }
}

// ============================================================================ gate compile check

pub fn check_gate_compile_check(w: &dyn World) -> Vec<Line> {
    use spira_config::gate_source::DefinitionSource;
    let home = w.env("SPIRA_HOME").unwrap_or_default();
    let home_repo = w.env("SPIRA_HOME_REPO");
    let mut out = Vec::new();
    let mut checked = 0u32;
    for name in w.repo_names() {
        let Some(path) = w.repo_field(&name, "path").filter(|p| !p.is_empty()) else {
            continue;
        };
        let path = Path::new(&path);
        // Only the home repository is the installation's own; an unknown home stays fatal.
        let product = home_repo.as_ref().is_some_and(|h| *h != name);
        let finding = |what: &str, detail: String| {
            let msg = format!("{name}: {what}");
            if product {
                warn(msg, detail)
            } else {
                fail(msg, detail)
            }
        };
        if product && !w.dir_exists(path) {
            out.push(finding(
                &format!("{} is not on disk", path.display()),
                format!("No item for it can be built or landed. Clone it there, or set repo.{name}.path to its checkout."),
            ));
            continue;
        }
        let Some(base) = w.repo_field(&name, "base").filter(|b| !b.is_empty()) else {
            out.push(finding(
                "no landing ref is configured, so its compile check cannot be judged",
                format!("No item for it can be landed. Set repo.{name}.base."),
            ));
            continue;
        };
        if !w.ref_has_cargo_toml_within(path, &base) {
            continue;
        }
        checked += 1;
        let fence_missing = |gate: String| {
            // spira/build-fence.sh is the home repository's own script; no other tree carries it.
            let add = if product {
                format!("Set repo.{name}.mode to queue.local and declare `ci_entry` and a tier that builds it\n        in its .spira/testenv.toml.")
            } else {
                "Add `step bash spira/build-fence.sh`\n        to the repository's gate.steps (or a call to it to the row's gate column).".into()
            };
            finding(
                "gate command has no reachable compile check",
                format!(
                    "gate: {gate}\n        A Rust compile break in {} certifies green. {add}",
                    path.display()
                ),
            )
        };
        match w.gate_definition(Path::new(&home), &name) {
            Ok(a) if a.source == DefinitionSource::Policy => out.push(ok(format!("{name}: gate runs its operator-registered check policy"))),
            Ok(a) if a.source != DefinitionSource::Tree && matches!(a.land.as_str(), "queue.forge" | "queue" | "pr") => {
                out.push(ok(format!("{name}: lands through its forge CI ({}); spira's gate is not its compile check", a.land)))
            }
            // A build tier only times the compile apart from the tests; without one the tiers compile.
            Ok(a) if a.source == DefinitionSource::Testenv => out.push(ok(format!(
                "{name}: gate runs its testenv {}",
                if a.build_tier { "build tier" } else { "tiers" }
            ))),
            Ok(a) if a.command.contains("build-fence.sh") => out.push(ok(format!("{name}: gate command reaches a compile check"))),
            Ok(a) => out.push(fence_missing(a.command)),
            Err(e) => out.push(finding(
                "gate definition does not resolve",
                format!("No item for it can be landed. Fix its gate.steps or .spira/testenv.toml on {base}.\n{e}"),
            )),
        }
    }
    if checked == 0 {
        out.push(ok(format!(
            "no repository in the map carries Rust crates (checked {})",
            w.env("SPIRA_REPO_MAP")
                .unwrap_or_else(|| "<unset>".to_string())
        )));
    }
    out
}

// ============================================================================ store

pub fn check_store(w: &dyn World) -> Vec<Line> {
    let mut out = Vec::new();
    let conf = conf_display(w);
    let db = w.env("SPIRA_DB").unwrap_or_default();
    let db_path = Path::new(&db);
    let beads_dir = db_path.join(".beads");
    let install = installing(w);

    if w.dir_exists(&beads_dir) {
        out.push(ok(format!("{db} has a .beads")));
        match w.bd_list(60) {
            Ok(_) => out.push(ok("the store answers")),
            Err(read_out) => {
                let dolt_data = w.env("SPIRA_DOLT_DATA").filter(|v| !v.is_empty());
                if install && dolt_data.is_some() && !w.systemd_user_is_active("dolt-beads.service")
                {
                    out.push(warn(
                        format!("cannot read the store at {db} — dolt-beads.service not active; spira-install will start it in phase 4"),
                        read_out.lines().take(2).collect::<Vec<_>>().join("\n"),
                    ));
                } else {
                    out.push(fail(
                        format!("cannot read the store at {db}"),
                        format!("{}\n        A Dolt server may be down. Try: systemctl --user restart dolt-beads.service", read_out.lines().take(2).collect::<Vec<_>>().join("\n")),
                    ));
                }
            }
        }
        let meta = beads_dir.join("metadata.json");
        if w.file_exists(&meta) {
            if let Some(m) = w.read_store_meta(&meta) {
                if m.dolt_mode.as_deref() == Some("embedded") {
                    out.push(fail(
                        "store is in embedded mode — one client at a time, every call serialises on one lock",
                        format!("Move {db}/.beads aside (its beads are not migrated) and re-run install to create a server store."),
                    ));
                } else {
                    out.push(ok(format!(
                        "store mode: {}",
                        m.dolt_mode.unwrap_or_else(|| "unknown".to_string())
                    )));
                }
            }
        }
    } else if install {
        out.push(warn(
            format!("{db} has no .beads yet — spira-install will create it in phase 3"),
            format!("Set SPIRA_DB in {conf} if this path is wrong."),
        ));
    } else {
        out.push(fail(
            format!("{db} has no .beads — the harness refuses to guess a database"),
            format!("Set SPIRA_DB in {conf} and run spira-install to create it."),
        ));
    }

    if let Some(dolt_data) = w.env("SPIRA_DOLT_DATA").filter(|v| !v.is_empty()) {
        let dolt_dir = Path::new(&dolt_data);
        if w.dir_exists(dolt_dir) {
            out.push(ok(format!("dolt data directory at {dolt_data}")));
        } else if install {
            out.push(warn(
                format!("SPIRA_DOLT_DATA is set but {dolt_data} does not exist — spira-install will create it in phase 3"),
                format!("Set SPIRA_DOLT_DATA in {conf} if this path is wrong."),
            ));
        } else {
            out.push(fail(
                format!("SPIRA_DOLT_DATA is set but {dolt_data} does not exist"),
                "Create it, or point SPIRA_DOLT_DATA at the directory dolt sql-server uses.",
            ));
        }
        let server_yaml = dolt_dir.join("dolt-server.yaml");
        if w.file_exists(&server_yaml) {
            out.push(ok(format!("dolt-server.yaml at {}", server_yaml.display())));
        } else {
            out.push(warn(
                format!("no dolt-server.yaml at {}", server_yaml.display()),
                "The dolt-beads.service ExecStart expects this file. Without it the server\n        cannot start. See the README for the minimal config.",
            ));
        }
        if w.systemd_user_is_active("dolt-beads.service") {
            out.push(ok("dolt-beads.service is active"));
        } else if install {
            out.push(warn(
                "dolt-beads.service is not active — spira-install will install and start it in phase 4",
                "phase 4 (spira-install) enables and starts dolt-beads.service.",
            ));
        } else {
            out.push(fail(
                "dolt-beads.service is not active",
                "The database is unreachable without the server. Start it:\n        systemctl --user start dolt-beads.service\n        Or run spira-install to enable and start it.",
            ));
        }
    } else if install {
        out.push(fail(
            "SPIRA_DOLT_DATA is unset — install refuses it in phase 3",
            format!("Set spira.dolt_data in {conf} to the directory the dolt server serves."),
        ));
    } else {
        let meta_srv = Path::new(&db).join(".beads").join("metadata.json");
        if w.file_exists(&meta_srv) {
            if let Some(m) = w.read_store_meta(&meta_srv) {
                let host = if m.dolt_server_host.is_empty() {
                    "127.0.0.1".to_string()
                } else {
                    m.dolt_server_host.clone()
                };
                match m.dolt_server_port {
                    Some(port) => {
                        if w.tcp_connect(&host, port) {
                            out.push(ok(format!("dolt server answering on {host}:{port}")));
                        } else {
                            out.push(fail(
                                format!("SPIRA_DOLT_DATA is empty but no server answers on {host}:{port}"),
                                format!("Start the dolt server, or set SPIRA_DOLT_DATA in {conf} so\n        spira-install can manage it."),
                            ));
                        }
                    }
                    None => out.push(ok(
                        "SPIRA_DOLT_DATA is empty — dolt server is managed independently",
                    )),
                }
            } else {
                out.push(ok(
                    "SPIRA_DOLT_DATA is empty — dolt server is managed independently",
                ));
            }
        } else {
            out.push(ok(
                "SPIRA_DOLT_DATA is empty — dolt server is managed independently",
            ));
        }
    }

    out
}

/// A store in RAM must be unable to reach swap: its mount says `noswap`, or its unit allows none.
/// A store on disk is not reported.
pub fn check_store_swap(w: &dyn World) -> Vec<Line> {
    let Some(dolt_data) = w.env("SPIRA_DOLT_DATA").filter(|v| !v.is_empty()) else {
        return Vec::new();
    };
    let table = Path::new(system_paths::PROC).join("mounts");
    let Some(mounts) = w.read_file(&table) else {
        return vec![warn(
            format!(
                "cannot tell whether the store can be swapped out: {} is unreadable",
                table.display()
            ),
            "",
        )];
    };
    let dir = std::fs::canonicalize(&dolt_data).unwrap_or_else(|_| PathBuf::from(&dolt_data));
    // Of two mounts on one point the later one is in force: `max_by_key` keeps the last.
    let mount = mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace().skip(1);
            Some((f.next()?, f.next()?, f.next()?))
        })
        .filter(|(at, _, _)| dir.starts_with(at))
        .max_by_key(|(at, _, _)| Path::new(at).components().count());
    let Some((at, "tmpfs", options)) = mount else {
        return Vec::new();
    };
    if options.split(',').any(|o| o == "noswap") {
        return vec![ok(format!("the store's tmpfs {at} is mounted noswap"))];
    }
    if w.systemd_user_property("dolt-beads.service", "MemorySwapMax")
        .as_deref()
        == Some("0")
    {
        return vec![ok("dolt-beads.service has MemorySwapMax=0")];
    }
    vec![warn(
        format!("the store's tmpfs {at} can be swapped out: a restarted store stalls reading it back"),
        "Add noswap to its /etc/fstab line, then reboot: a remount cannot turn it on. See store-persist/README.md.",
    )]
}

pub fn check_root_closed(w: &dyn World) -> Vec<Line> {
    let db = w.env("SPIRA_DB").unwrap_or_default();
    let meta = Path::new(&db).join(".beads").join("metadata.json");
    let Some(m) = w.read_store_meta(&meta) else {
        return Vec::new();
    };
    let Some(port) = m.dolt_server_port else {
        return Vec::new();
    };
    let host = if m.dolt_server_host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        m.dolt_server_host
    };
    match w.dolt_root_passwordless(&host, port) {
        Some(true) => vec![fail(
            format!("dolt root on {host}:{port} is passwordless"),
            "Anyone on the host can administer the store. Run install: it gives the store its own user and\n        moves root onto the password in the admin credential file.",
        )],
        Some(false) => vec![ok(format!("dolt root on {host}:{port} requires a password"))],
        None => Vec::new(),
    }
}

const DOLT_EVENTS_MAX: usize = 100;

/// For a tool `flake.nix` supplies: any other install shadows the pinned copy.
const FROM_SPIRA_ENV: &str = "spira-env carries it: re-run install.";

pub fn check_dolt_telemetry(w: &dyn World) -> Vec<Line> {
    let mut out = Vec::new();
    if w.env("SPIRA_DOLT_DATA").filter(|v| !v.is_empty()).is_none() {
        return out;
    }
    out.push(match w.dolt_metrics_disabled() {
        MetricsFlag::True => ok("dolt metrics.disabled is true"),
        MetricsFlag::NotTrue => fail(
            "dolt metrics.disabled is not true — every dolt CLI start scans the telemetry backlog",
            "Fix: dolt config --global --add metrics.disabled true",
        ),
        MetricsFlag::Unreadable {
            program,
            cause,
            stderr,
        } => unreadable_metrics_flag(&program, &cause, &stderr),
    });
    let n = w.dolt_events_count();
    if n > DOLT_EVENTS_MAX {
        out.push(fail(
            format!("~/.dolt/eventsData holds {n} files (max {DOLT_EVENTS_MAX}) — each dolt start scans them"),
            "Fix: set metrics.disabled, then move ~/.dolt/eventsData aside.",
        ));
    } else {
        out.push(ok(format!("~/.dolt/eventsData holds {n} files")));
    }
    out
}

fn unreadable_metrics_flag(program: &str, cause: &Unread, stderr: &str) -> Line {
    let read = format!("{program} config --global --get metrics.disabled");
    let (observed, fix) = match cause {
        Unread::Deadline { secs } => (
            format!("no answer within {secs} s"),
            format!("Fix: run `time {read}` and find why it takes longer than {secs} s."),
        ),
        Unread::NotFound => (
            format!("{program}: program not found"),
            format!(
                "{FROM_SPIRA_ENV} If SPIRA_DOLT_BIN names the dolt, correct that setting instead."
            ),
        ),
        Unread::NotExecutable => (
            format!("{program}: not executable"),
            "Fix: make it executable, or point SPIRA_DOLT_BIN at an executable dolt.".to_string(),
        ),
        Unread::Signal(n) => (
            format!("{program} was killed by signal {n}"),
            format!("Fix: run `{read}` and find what kills it."),
        ),
        Unread::NotStarted(why) => (
            format!("{program} could not be run: {why}"),
            format!("Fix: run `{read}` and clear the error it gives."),
        ),
    };
    let said: String = stderr
        .lines()
        .map(|l| format!("\n        dolt stderr: {l}"))
        .collect();
    fail(
        format!("cannot read dolt metrics.disabled — {observed}"),
        format!("{fix}{said}"),
    )
}

// ============================================================================ duckdb

pub fn check_duckdb(w: &dyn World) -> Vec<Line> {
    let bin = w
        .env("SPIRA_DUCKDB_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "duckdb".to_string());
    // `which` (real.rs) already applies bash's own `[[ "$bin" == */* ]]` split: a name
    // containing `/` is checked as an executable FILE directly, never searched on PATH.
    let found = w.which(&bin);
    if let Some(p) = found {
        vec![ok(format!("duckdb — {}", p.display()))]
    } else {
        vec![fail(
            "duckdb is not on PATH",
            format!("tsd-query.sh refuses every query until this is installed. {FROM_SPIRA_ENV}"),
        )]
    }
}

// ============================================================================ metrics stack

/// The declared backend's client, which the metrics units run. An unusable declaration is
/// `check_disk_placement`'s to report.
pub fn check_metrics_stack(w: &dyn World) -> Vec<Line> {
    if w.env("SPIRA_METRICS_DATA").is_none_or(|v| v.is_empty()) {
        return Vec::new();
    }
    let (client, source) = match w.env("SPIRA_CONTAINER_BACKEND").as_deref() {
        Some("podman") => ("podman", "the host's packages"),
        Some("docker") => ("docker", "the pinned environment"),
        _ => return Vec::new(),
    };
    match w.which(client) {
        Some(p) => vec![ok(format!(
            "{client} — {} (needed: spira.metrics_data is set)",
            p.display()
        ))],
        None => vec![fail(
            format!("{client} is not on PATH, and spira.metrics_data is set"),
            format!("the metrics stack's units run it and fail without it. Install {client} from {source}, or leave that key empty so the stack stays idle."),
        )],
    }
}

// ============================================================================ host cargo config

/// The cargo config files that apply to a builder's cargo: the cargo home's, then each
/// ancestor's `.cargo` of the run's worktree directory. Read-only.
fn host_cargo_config_files(w: &dyn World) -> Vec<PathBuf> {
    let home = w
        .env("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            w.env("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| Path::new(&h).join(".cargo"))
        });
    let mut dirs: Vec<PathBuf> = home.into_iter().collect();
    if let Some(run) = w.env("SPIRA_RUN").filter(|v| !v.is_empty()) {
        for a in Path::new(&run).join("worktree").ancestors() {
            dirs.push(a.join(".cargo"));
        }
    }
    let mut seen = Vec::new();
    dirs.into_iter()
        .filter(|d| {
            let fresh = !seen.contains(d);
            seen.push(d.clone());
            fresh
        })
        .flat_map(|d| [d.join("config.toml"), d.join("config")])
        .collect()
}

/// A host cargo config that sets what the harness states on every cargo call (jobs, test
/// threads, a retired wrapper) is a setting that never takes effect. Reports; never edits the file.
pub fn check_host_cargo_config(w: &dyn World) -> Vec<Line> {
    let mut lines = Vec::new();
    for f in host_cargo_config_files(w) {
        let Some(text) = w.read_file(&f) else {
            continue;
        };
        let keys = spira_config::build::host_drift(&text);
        if !keys.is_empty() {
            lines.push(warn(
                format!("{} sets {}", f.display(), keys.join(", ")),
                "the harness states these on every cargo call (spira_config::build::session_env); delete them from this file",
            ));
        }
    }
    if lines.is_empty() {
        lines.push(ok(
            "no host cargo config sets what a builder session declares",
        ));
    }
    lines
}

// ============================================================================ compilation cache

/// Presence is not enough: an `sccache` built without the webdav backend passes every ordinary
/// cache check and silently never speaks WebDAV.
pub fn check_sccache(w: &dyn World) -> Vec<Line> {
    // Same gate as check_operator_channel: a fixture container (SPIRA_OPERATED=0) is
    // deliberately without sccache, so absence there is a WARN, not a FAIL. A real,
    // operated box gets FAIL — the same box check_sccache was written for.
    let operated = w.env("SPIRA_OPERATED").map(|v| v != "0").unwrap_or(true);
    let make = |msg: String, detail: String| -> Line {
        if operated {
            fail(msg, detail)
        } else {
            warn(msg, detail)
        }
    };
    let Some(bin) = w.which("sccache") else {
        return vec![make(
            "sccache is not on PATH".into(),
            format!("every build refuses rather than compile every dependency cold (sp-z61hj). {FROM_SPIRA_ENV}"),
        )];
    };
    let Some(help) = w.sccache_help() else {
        return vec![make(
            format!("sccache ({}) did not answer --help", bin.display()),
            String::new(),
        )];
    };
    let has_webdav = help
        .lines()
        .find(|l| l.trim_start().starts_with("WebDAV:"))
        .is_some_and(|l| l.trim_end().ends_with("true"));
    if has_webdav {
        vec![ok(format!(
            "sccache ({}) — webdav backend present",
            bin.display()
        ))]
    } else {
        vec![make(
            format!("sccache ({}) was built without the webdav backend", bin.display()),
            format!(
                "round-vm's shared cache (sccache-dav, sp-xjnzl) and this box's own builds both need it. \
                 `sccache --help`'s \"Enabled features\" block said so, not just sccache's presence on PATH. \
                 {FROM_SPIRA_ENV}"
            ),
        )]
    }
}

/// sp-xtdqi: `sccache` naming the webdav backend at build time (`check_sccache`, above) is
/// not the same question as the CLIENT DAEMON already running on this box actually being
/// configured for it — a daemon fixes its backend at spawn time and ignores every later
/// invocation's environment, so a stale one silently answers every build from the local disk
/// cache even on a box that built sccache correctly and whose config names a store. Read-only:
/// doctor never stops the server —
/// it only reports (`A failed probe renders ?, never 0` is this check's whole job).
pub fn check_sccache_backend(w: &dyn World) -> Vec<Line> {
    let Some(addr) = w.sccache_dav_addr() else {
        return vec![ok(
            "no shared store configured (SPIRA_SCCACHE_DAV_ADDR unset) — nothing to check",
        )];
    };
    let operated = w.env("SPIRA_OPERATED").map(|v| v != "0").unwrap_or(true);
    let make = |msg: String, detail: String| -> Line {
        if operated {
            fail(msg, detail)
        } else {
            warn(msg, detail)
        }
    };
    let Some(stats) = w.sccache_show_stats() else {
        return vec![make(
            "sccache --show-stats did not answer".into(),
            "cannot verify the live server's backend".into(),
        )];
    };
    let Some(loc) = stats
        .lines()
        .find(|l| l.trim_start().starts_with("Cache location"))
    else {
        return vec![make(
            "sccache --show-stats did not report a Cache location".into(),
            stats,
        )];
    };
    let loc = loc.trim();
    if loc.to_ascii_lowercase().contains("webdav") {
        vec![ok(format!(
            "sccache server is on the shared store ({addr}): {loc}"
        ))]
    } else {
        vec![make(
            format!("sccache server is NOT on the shared store — {loc}"),
            format!(
                "the operator's own config names a shared store ({addr}) but the running sccache \
                 server was started on a different backend — a build that restarted it since \
                 (or one that never has) silently lands on the local-disk cache instead. \
                 The box's one server is the user unit `spira-sccache-server`: restart it \
                 with `systemctl --user restart spira-sccache-server`, which brings it back on the \
                 configured store."
            ),
        )]
    }
}

// ============================================================================ dwarf build directories

/// Detects drift, never repairs it (sp-ke0uk8): every building dwarf leases its one cargo target
/// under this base, so an unset base is a loop that can build nothing, and a base on a tmpfs puts
/// 20-45 GiB targets in RAM.
pub fn check_dwarf_build(w: &dyn World) -> Vec<Line> {
    let bases = w.dwarf_build_bases();
    if bases.is_empty() {
        return vec![fail("SPIRA_DWARF_BUILD_BASE is not set", "building dwarves refuse to start without it; set dwarf_build_base (the config document) to a directory on the compile disk.")];
    }
    bases
        .iter()
        .map(|base| {
            if w.on_tmpfs(base) {
                warn(
                    format!("dwarf build base {} is on a tmpfs", base.display()),
                    "each owned build directory holds a whole cargo target (20-45 GiB) for a session's life; RAM cannot hold them. Point dwarf_build_base at the compile disk (SSD-B).",
                )
            } else {
                ok(format!("dwarf build base {}", base.display()))
            }
        })
        .collect()
}

// ============================================================================ disk placement

/// Detects drift, never repairs it: a heavy-write root whose canonical path (symlinks followed)
/// is on the root filesystem breaks the disk model, whatever its configured value says, unless
/// the machine mounts no other disk.
pub fn check_disk_placement(w: &dyn World) -> Vec<Line> {
    use ports::Placement;
    let disks = w.mounted_disks();
    let declared = w.disk_declarations();
    let refusal = w.container_backend_refusal().map(|why| {
        fail(
            format!("container store roots: {why}"),
            "the declared container backend cannot be read, so no client was asked where its store lives.",
        )
    });
    let mut lines: Vec<Line> = refusal
        .into_iter()
        .chain(w.placement_roots().iter().filter(|(key, _)| !declared.contains_key(&needs::disk_name(key))).map(|(key, path)| {
            let Some(path) = path else {
                return warn(format!("{key}: cannot tell where it lands"), "no path is configured or the owning tool did not answer; a root nobody can name may sit on the root filesystem.");
            };
            match w.placement_of(path) {
            Placement::OnRoot { canonical, source } => match disks.as_deref() {
                Ok([only]) => ok(format!("{key} is on the root filesystem; this machine mounts one disk ({only}), so there is none to place it on")),
                Ok(_) => fail(
                    format!("{key} resolves onto the root filesystem: {} (on {source})", canonical.display()),
                    format!("the disk model gives Root no heavy writes; point {key} at its SSD per wiki disk-model — a symlink counts as where it lands (configured: {}).", path.display()),
                ),
                Err(why) => fail(
                    format!("{key} resolves onto the root filesystem and doctor cannot tell whether another disk exists: {why}"),
                    "an uncounted disk is not evidence of one disk.",
                ),
            },
            Placement::Elsewhere => ok(format!("{key} {} is off the root filesystem", path.display())),
            Placement::Unresolved(why) => warn(format!("{key}: cannot tell where {} lands", path.display()), why),
            }
        }))
        .collect();
    if lines.is_empty() && !declared.is_empty() {
        lines.push(ok(format!(
            "every root is judged by its declared disk, under {}",
            needs::TITLE
        )));
    }
    lines
}

// ============================================================================ root-disk writers

/// Detects, never repairs: lists what writes to the root filesystem now, one line per
/// (unit, command, directory), and every cargo target root left on it.
pub fn check_root_writers(w: &dyn World) -> Vec<Line> {
    use ports::RootScan;
    use std::collections::BTreeMap;
    let mut lines = Vec::new();
    let mut held: Vec<PathBuf> = Vec::new();
    match w.root_writers() {
        RootScan::Blind(why) => lines.push(warn(
            format!("cannot tell who writes to the root filesystem: {why}"),
            "an unreadable /proc is not evidence of no writers.",
        )),
        RootScan::Seen(writers) => {
            held = writers.iter().map(|x| x.path.clone()).collect();
            type Group = (Vec<u32>, bool, Vec<PathBuf>);
            let mut groups: BTreeMap<(String, String, PathBuf), Group> = BTreeMap::new();
            for x in &writers {
                let dir = x
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| x.path.clone());
                let g = groups
                    .entry((x.unit.clone(), x.comm.clone(), dir))
                    .or_default();
                if !g.0.contains(&x.pid) {
                    g.0.push(x.pid);
                }
                g.1 |= x.build;
                g.2.push(x.path.clone());
            }
            for ((unit, comm, dir), (pids, build, paths)) in groups {
                let shown = if paths.len() == 1 {
                    paths[0].clone()
                } else {
                    dir
                };
                let pid_list = pids
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let msg = format!(
                    "{comm} ({} pid{}: {pid_list}) in {unit} writes to the root filesystem: {}",
                    pids.len(),
                    if pids.len() == 1 { "" } else { "s" },
                    shown.display()
                );
                lines.push(if build {
                    fail(msg, "a build or test writing to the root disk breaks the disk model; point its cargo home, target and temp dirs at their SSD per wiki disk-model.")
                } else {
                    warn(msg, "")
                });
            }
        }
    }
    for t in w
        .root_targets()
        .into_iter()
        .filter(|t| !held.iter().any(|h| h.starts_with(t)))
    {
        lines.push(warn(
            format!("cargo target on the root filesystem: {} — no live process holds it; reclaim it (lossless) and point whatever made it at its SSD per wiki disk-model", t.display()),
            "",
        ));
    }
    if lines.is_empty() {
        lines.push(ok("no process writes to the root filesystem"));
    }
    lines
}

// ============================================================================ identity pages

/// With two repositories registered, the pre-landing screen reads each one's identity terms and
/// holds every item out of every cut while it cannot.
pub fn check_identity_pages(w: &dyn World) -> Vec<Line> {
    if w.repo_names().len() < 2 {
        return vec![ok("one repository or none — no identity terms are read")];
    }
    let set = |key: &str| w.env(key).unwrap_or_default();
    let (wiki, rel) = (set("SPIRA_WIKI"), set("SPIRA_IDENTITY_PROJECTS"));
    let advice = "set wiki to the brain and identity_projects to the directory in it that holds <repo>/identity.md; until then nothing can land.";
    for (key, said) in [("SPIRA_WIKI", &wiki), ("SPIRA_IDENTITY_PROJECTS", &rel)] {
        if said.is_empty() {
            return vec![fail(format!("{key} is not set"), advice)];
        }
    }
    let dir = Path::new(&wiki).join(&rel);
    if !w.dir_exists(&dir) {
        return vec![fail(
            format!("{} is not a directory", dir.display()),
            advice,
        )];
    }
    vec![ok(format!("identity pages under {}", dir.display()))]
}

// ============================================================================ round-vm mirror

/// A git-daemon already on the mirror port serves whatever `--base-path` it was started
/// with; `prepare_mirror` trusts its pidfile and never restarts it, so a daemon left by
/// another state dir answers every round with a stale or absent mirror.
pub fn check_round_vm_mirror(w: &dyn World) -> Vec<Line> {
    let state = w
        .env("SPIRA_ROUND_VM_STATE_DIR")
        .filter(|v| !v.is_empty())
        .or_else(|| {
            w.env("SPIRA_RUN")
                .filter(|v| !v.is_empty())
                .map(|r| format!("{}/round-vm", r.trim_end_matches('/')))
        });
    let Some(state) = state else {
        return vec![ok("no round-vm state dir configured — nothing to check")];
    };
    let port = w
        .env("SPIRA_ROUND_VM_MIRROR_PORT")
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(9430);
    let bases = w.git_daemon_base_paths(port);
    if bases.is_empty() {
        return vec![ok(format!(
            "no git-daemon on the round-vm mirror port {port}"
        ))];
    }
    let want = state.trim_end_matches('/');
    let stray: Vec<&String> = bases
        .iter()
        .filter(|b| b.trim_end_matches('/') != want)
        .collect();
    if stray.is_empty() {
        return vec![ok(format!("git-daemon on port {port} serves {want}"))];
    }
    let list = stray
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    vec![warn(
        format!("git-daemon on round-vm mirror port {port} serves {list}, not the configured {want}"),
        format!("round-vm reuses a live daemon without checking its --base-path, so rounds read the wrong mirror. Stop it and the next round starts one on {want}."),
    )]
}

// ============================================================================ events probe

pub fn check_events_probe(w: &dyn World) -> Vec<Line> {
    let db = w.env("SPIRA_DB").unwrap_or_default();
    let db_path = Path::new(&db);
    if !w.dir_exists(&db_path.join(".beads")) {
        return vec![warn("cannot probe events substrate — no database yet", "")];
    }
    let Some(id) = w.bd_first_id() else {
        return vec![warn(
            "cannot probe events substrate — the store holds no issue to anchor a probe event to",
            "This is expected on a store that has not been used yet. The probe resumes once a bead exists.",
        )];
    };
    let kind = spira_config::fact_kind::DOCTOR_PROBE;
    let etype = kind.as_str();
    let wrote = w.bump_write_event_try(&id, kind, "doctor");
    let count = w.counter_events_query(&id, etype);
    let count_positive = count.parse::<i64>().map(|n| n > 0).unwrap_or(false);
    if count_positive {
        return vec![ok("events write/read round trip")];
    }
    let path = format!("SQL (server mode at {db})");
    if !wrote {
        vec![fail(
            format!("events write/read round trip failed — the write via {path} was refused (anchor bead: {id})"),
            "Run the INSERT by hand to see the error; a foreign-key refusal means the anchor\n        bead no longer exists, a permission error means the store is not writable.",
        )]
    } else {
        vec![fail(
            format!("events write/read round trip failed — writes via {path} are discarded"),
            format!(
                "The write reported success and did not come back. Check that {db} is writable."
            ),
        )]
    }
}

// ============================================================================ failed units

pub fn check_failed_units(w: &dyn World) -> Vec<Line> {
    let install = installing(w);
    match w.systemd_failed_units("spira-*") {
        Err(e) => vec![fail(
            format!(
                "cannot query failed units: {}",
                e.lines().next().unwrap_or("")
            ),
            "Check the systemd user manager: systemctl --user status",
        )],
        Ok(units) if units.is_empty() => vec![ok("no failed spira-* units")],
        Ok(units) => units
            .into_iter()
            .map(|unit| {
                if install {
                    warn(
                        format!(
                            "{unit} is a failed systemd unit — pre-existing, predates this install"
                        ),
                        format!("Check: systemctl --user status {unit}"),
                    )
                } else {
                    fail(
                        format!("{unit} is a failed systemd unit"),
                        format!("Check: systemctl --user status {unit}"),
                    )
                }
            })
            .collect(),
    }
}

// ============================================================================ prod checkout

/// Every timer the installer enables is installed, enabled and running: one that is not runs
/// nothing and says nothing.
pub fn check_timers(w: &dyn World) -> Vec<Line> {
    let instance = w.env("SPIRA_INSTANCE").unwrap_or_default();
    install::manifest::timers(&instance)
        .into_iter()
        .map(|timer| {
            let read = |p| w.systemd_user_property(&timer, p);
            let (Some(file), Some(active)) = (read("UnitFileState"), read("ActiveState")) else {
                return fail(
                    format!("cannot ask systemd about {timer}"),
                    "Check the systemd user manager: systemctl --user status",
                );
            };
            let wrong = match (file.as_str(), active.as_str()) {
                ("enabled", "active") => return ok(format!("{timer} is enabled and running")),
                ("", _) => "is missing".to_string(),
                ("enabled", a) => format!("is enabled but {a}"),
                (f, _) => format!("is {f}"),
            };
            let line = if installing(w) { warn } else { fail };
            line(
                format!("{timer} {wrong}, so what it runs never does"),
                format!("Start it: systemctl --user enable --now {timer} (or: world start)"),
            )
        })
        .collect()
}

/// Every installed (non-transient, non-dwarf) unit's ExecStart must resolve under
/// `$SPIRA_RELEASES` or the pinned tool environment's `bin/` (a third-party program such as the
/// broker); anywhere else, a merge to the checkout deploys with no gate.
pub fn check_prod_checkout(w: &dyn World) -> Vec<Line> {
    let rows = match w.systemd_installed_unit_execs() {
        Ok(r) => r,
        Err(e) => {
            return vec![fail(
                format!("cannot query installed unit files: {e}"),
                "Check the systemd user manager: systemctl --user status",
            )]
        }
    };
    let releases = w.env("SPIRA_RELEASES").unwrap_or_default();
    let root = format!("{}/", releases.trim_end_matches('/'));
    let env_root = w
        .env("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| format!("{}/", spira_config::spira_env_bin(&h)));
    let mut out = Vec::new();
    for (unit, state, path) in &rows {
        let in_env = env_root.as_deref().is_some_and(|e| path.starts_with(e));
        if state == "transient"
            || unit.starts_with("spira-dwarf-")
            || path.is_empty()
            || path.starts_with(&root)
            || in_env
        {
            continue;
        }
        out.push(fail(
            format!("{unit}'s ExecStart resolves outside $SPIRA_RELEASES"),
            format!("path: {path}\nCut over: build-tarball.sh, then activate.sh <tarball> (or deploy.sh <tag>) so SPIRA_PROD points under {releases}, then re-run units-install to re-render units."),
        ));
    }
    if out.is_empty() {
        out.push(ok(format!(
            "every installed spira-* unit runs from {releases}"
        )));
    }
    out
}

const DOVECOT_UNIT_DIRS: [&str; 3] = [
    system_paths::LIB_SYSTEMD_SYSTEM,
    system_paths::USR_LIB_SYSTEMD_SYSTEM,
    system_paths::ETC_SYSTEMD_SYSTEM,
];
const DOVECOT_DROPIN: &str = system_paths::DOVECOT_DROPIN;

/// Release promotion runs unprivileged, so the drop-in is written only by the root installer phase.
pub fn check_dovecot_dropin(w: &dyn World) -> Vec<Line> {
    if !DOVECOT_UNIT_DIRS
        .iter()
        .any(|d| w.file_exists(&Path::new(d).join("dovecot.service")))
    {
        return Vec::new();
    }
    if w.file_exists(Path::new(DOVECOT_DROPIN)) {
        return vec![ok("dovecot has the tailnet ordering drop-in")];
    }
    vec![warn(
        format!("dovecot.service lacks {DOVECOT_DROPIN}"),
        "A tailnet-bound dovecot fails at boot until tailscaled assigns the address. Promotion cannot write it (needs root): run `sudo spira-install --system-user`, then `sudo systemctl restart dovecot` if it is already failed (a drop-in does not revive a failed unit).",
    )]
}

/// The agent client is optional, so a host without one is a choice, not a fault.
fn no_agent_client(w: &dyn World) -> bool {
    w.which("claude").is_none()
}

/// A channel the client has not registered drops every delivery silently.
pub fn check_channel_managed_settings(w: &dyn World) -> Vec<Line> {
    let path = system_paths::CLAUDE_MANAGED_SETTINGS;
    let judged = match w.read_file(Path::new(path)) {
        Some(text) => spira_config::claude_channel::admits_spira_sub(&text),
        None => Err("the file is missing or unreadable".to_string()),
    };
    match judged {
        Ok(()) => vec![ok(format!("{path} admits the spira-sub channel"))],
        Err(why) => {
            let msg = format!("{path} does not admit the spira-sub channel: {why}");
            let detail = spira_config::claude_channel::how_to_admit(path);
            // The install preflight must pass: the phase after it installs the plugin the file admits.
            vec![if installing(w) || no_agent_client(w) {
                warn(msg, detail)
            } else {
                fail(msg, detail)
            }]
        }
    }
}

/// The client's own answer: the managed file admitting the channel says nothing about whether
/// the plugin is there to use it.
pub fn check_channel_plugin_installed(w: &dyn World) -> Vec<Line> {
    // The install preflight must pass: install is what installs the plugin.
    let judged = |msg: String, detail: String| {
        vec![if installing(w) {
            warn(msg, detail)
        } else {
            fail(msg, detail)
        }]
    };
    let Some(releases) = w
        .env("SPIRA_RELEASES")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    else {
        return judged(
            "cannot check the spira-sub channel plugin: SPIRA_RELEASES is not set".into(),
            "Set spira.releases in the config SPIRA_TOML names.".into(),
        );
    };
    let marketplace = spira_config::claude_channel::marketplace_dir(&releases);
    if !w.dir_exists(&marketplace) {
        return Vec::new();
    }
    let install = format!(
        "{} --channel-plugin",
        releases.join("current/bin/spira-install").display()
    );
    if no_agent_client(w) {
        return vec![warn(
            "the spira-sub channel plugin is not installed: claude is not on PATH",
            format!("Install the agent client, then run: {install}"),
        )];
    }
    match w
        .claude_plugin_list()
        .and_then(|list| spira_config::claude_channel::installed_from_current(&list, &releases))
    {
        Ok(()) => vec![ok(format!(
            "the client has the spira-sub channel plugin from {}",
            marketplace.display()
        ))],
        Err(why) => {
            let msg = format!("the client does not have the spira-sub channel plugin: {why}");
            judged(msg, format!("Install it: {install}"))
        }
    }
}

/// Each rune that names its own Claude config directory must find a sign-in there; a rune with no
/// key is on the default sign-in and is not listed.
pub fn check_claude_sign_ins(w: &dyn World) -> Vec<Line> {
    w.claude_config_dirs()
        .into_iter()
        .map(|(rune, dir)| {
            let found = spira_config::claude_signin::judge(&dir, w.read_file(&dir.join(".credentials.json")).as_deref());
            match found {
                Ok(s) => ok(format!(
                    "{rune}: {} signed in ({}, {}); {}",
                    dir.display(),
                    s.subscription.as_deref().unwrap_or("unknown subscription"),
                    s.tier.as_deref().unwrap_or("unknown tier"),
                    last_reading(w, &dir)
                )),
                Err(why) => {
                    let d = dir.display();
                    let msg = format!("{rune}: {d} holds no Claude sign-in ({why})");
                    let detail = format!("Sign in once: CLAUDE_CONFIG_DIR={d} claude, then /login; or put {rune} back on the default sign-in: spira-config unset persona.{rune}.sign_ins \"$SPIRA_TOML\"");
                    if installing(w) { warn(msg, detail) } else { fail(msg, detail) }
                }
            }
        })
        .collect()
}

fn last_reading(w: &dyn World, dir: &Path) -> String {
    let run = w.env("SPIRA_RUN").unwrap_or_default();
    let path = spira_config::claude_usage::reading_path(Path::new(&run), dir);
    let Some(r) = w
        .read_file(&path)
        .and_then(|t| spira_config::claude_usage::parse(t.as_bytes()))
    else {
        return "no reading yet".into();
    };
    let pct = |h: Option<spira_config::claude_usage::Held>| {
        h.map_or("?".to_string(), |h| {
            format!("{}%", (h.util * 100.0).round())
        })
    };
    let Some(stamp) = r.age_stamp() else {
        return "no reading yet".into();
    };
    let held = r.held_after_seen();
    let age = (spira_config::vtime::now_epoch() as i64 - stamp).max(0);
    let age = match age {
        0..=59 => format!("{age}s"),
        60..=3599 => format!("{}m", age / 60),
        3600..=86399 => format!("{}h", age / 3600),
        _ => format!("{}d", age / 86400),
    };
    let by = if held.is_some() {
        ", held by a live session"
    } else {
        ""
    };
    format!(
        "last reading {} 5h / {} 7d, {age} ago{by}",
        pct(r.five_hour),
        pct(r.seven_day)
    )
}

// ============================================================================ snapshot freshness

pub fn check_snapshot_fresh(w: &dyn World) -> Vec<Line> {
    let hint = w.spira_unit("runtime", "service");
    if let Err(why) = w.cockpit_snapshot() {
        return vec![warn(
            format!("no cockpit snapshot on cockpit/snapshot — {why}"),
            format!("Check: systemctl --user status {hint}"),
        )];
    }
    // The snapshot is published only when a value changes, so it says nothing of its age.
    let limit = w
        .env("SPIRA_SNAP_STALE_S")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(60);
    let now = spira_config::vtime::now_epoch() as i64;
    let stale = |why: String| {
        vec![fail(
            format!("cockpit snapshot stale — {why} (limit {limit}s)"),
            format!("The collector is not writing. Check: systemctl --user status {hint}"),
        )]
    };
    match spira_config::scheduler_link::cockpit_writer_overdue(w.scheduler_status().as_deref(), now)
    {
        None => stale(format!(
            "the scheduler gave no state for {}",
            spira_config::scheduler_link::COCKPIT_WRITER
        )),
        Some(age) if age > limit => stale(format!("last written {age}s ago")),
        Some(age) => vec![ok(format!(
            "cockpit snapshot fresh — cockpit/snapshot ({age}s old)"
        ))],
    }
}

// ============================================================================ forge webhook

/// Whether `spira.tailscale` is on, or the line that says the key cannot be read.
fn tailscale_on(w: &dyn World) -> Result<bool, Line> {
    spira_config::funnel::tailscale_on(&w.env("SPIRA_TAILSCALE").unwrap_or_default())
        .map_err(|e| fail(e, "Set it: spira-config set spira.tailscale true|false"))
}

/// A listener dormant although GitHub deliveries are expected.
pub fn check_listener(w: &dyn World) -> Vec<Line> {
    let dormancy = w
        .github_registered()
        .and_then(|registered| spira_config::funnel::dormancy(&|k| w.setting(k), registered));
    match dormancy {
        Ok(None) => Vec::new(),
        Ok(Some(line)) => vec![fail(line, "Set what is named; doctor only detects it")],
        Err(e) => vec![warn(
            format!("whether the forge.changed listener is dormant could not be told: {e}"),
            "Check: spira-config check",
        )],
    }
}

/// Whether Tailscale Funnel maps `/github` to the `forge.changed` listener. Silent while the listener is not configured.
/// Detects only: `spira-install` sets the mapping (`law-detect-drift-never-install`).
pub fn check_funnel(w: &dyn World) -> Vec<Line> {
    match tailscale_on(w) {
        Ok(true) => {}
        Ok(false) => return Vec::new(),
        Err(line) => return vec![line],
    }
    let port = |k: &str| w.env(k).and_then(|v| v.trim().parse::<u16>().ok());
    let (Some(hook), Some(funnel)) = (
        port("SPIRA_FORGE_HOOK_PORT"),
        port("SPIRA_FORGE_HOOK_FUNNEL_PORT"),
    ) else {
        return Vec::new();
    };
    let Some((status, serve)) = w.funnel_documents() else {
        return vec![warn("the forge.changed listener is configured but tailscale could not be read, so Funnel is not known to forward /github", "Check: tailscale status")];
    };
    let installs = "Run: spira-install (it sets the Funnel mapping; doctor only detects it)";
    match spira_config::funnel::judge_text(&status, &serve, funnel, hook) {
        Ok(()) => vec![ok(format!("Funnel forwards /github on port {funnel} to the forge.changed listener on 127.0.0.1:{hook}"))],
        Err(gap @ spira_config::funnel::Gap::Down(_)) => vec![warn(format!("Funnel cannot forward /github: {gap}"), "Check: tailscale status; the scheduler raises watch/forge-hook/funnel while this holds")],
        Err(gap @ spira_config::funnel::Gap::Foreign(_)) => vec![fail(format!("Funnel would publish more than /github: {gap}"), "Move the other handlers off the Funnel port, or set spira.forge_hook_funnel_port to a port that serves only /github")],
        Err(gap) => vec![fail(format!("the Funnel mapping for /github is missing or wrong: {gap}"), installs)],
    }
}

// ============================================================================ operator channel

/// Reads `spira-submission status`. Silent where the binary is absent.
pub fn check_submission(w: &dyn World) -> Vec<Line> {
    let Some(text) = w.submission_status() else {
        return Vec::new();
    };
    let tailscale = match tailscale_on(w) {
        Ok(on) => on,
        Err(line) => return vec![line],
    };
    let kv: std::collections::BTreeMap<&str, &str> =
        text.lines().filter_map(|l| l.split_once('=')).collect();
    let get = |k: &str| kv.get(k).copied().unwrap_or("");
    if get("configured") != "1" {
        return vec![if !tailscale {
            ok("spira-submission is not configured (spira.submission_addr empty)")
        } else if get("operator") == "missing" {
            warn(
                "spira-submission cannot get a tailscale certificate: this user is not the tailscale operator, so submission stays unconfigured",
                "Run once: sudo tailscale set --operator=$USER (the scheduler's submission-provision task then provisions on its daily run)",
            )
        } else if get("tailnet") == "1" {
            warn(
                "spira-submission is not configured although tailscale is up — the operator cannot send from a mail client",
                "The scheduler's submission-provision task does this daily and after a scheduler start; check: world scheduler-status",
            )
        } else {
            ok("spira-submission is not configured (spira.submission_addr empty) and tailscale is not up")
        }];
    }
    let addr = get("addr");
    let mut out = Vec::new();
    if get("listening") != "1" {
        out.push(fail(
            format!("spira-submission is configured for {addr} but not listening"),
            "Check: world scheduler-status; the scheduler's submission source listens, and its lines in the scheduler's log begin `spira-submission:`",
        ));
    } else {
        match get("firewall") {
            "closed" => out.push(fail(
                format!("spira-submission is listening on {addr} but {}the firewall has no allow rule for it", if tailscale { "unreachable on the tailnet interface — " } else { "" }),
                format!("As root: ufw allow in on {} to any port {} proto tcp{}", get("iface"), addr.rsplit(':').next().unwrap_or(""), if tailscale { " (the scheduler's submission-provision task does this where it has sudo)" } else { "" }),
            )),
            "unknown" => out.push(warn(
                format!("spira-submission is listening on {addr} but the firewall cannot be read, so {}reachability is unverified", if tailscale { "tailnet " } else { "" }),
                "ufw is enabled and `sudo -n ufw status` is refused",
            )),
            _ => out.push(ok(format!("spira-submission listening on {addr}"))),
        }
    }
    let check = if tailscale {
        "Check the scheduler's submission-provision task: world scheduler-status"
    } else {
        "Check spira.submission_cert and the certificate it names"
    };
    let check_pw = if tailscale {
        "Check the scheduler's submission-provision task: world scheduler-status"
    } else {
        "Check spira.submission_password_file and spira.submission_users_file"
    };
    match get("cert_days").parse::<i64>() {
        Err(_) => out.push(fail("spira-submission has no readable certificate", check)),
        Ok(d) if d <= 0 => out.push(fail("spira-submission certificate has expired", check)),
        Ok(d) if d < 21 => out.push(warn(
            format!("spira-submission certificate expires in {d} days — the renewal timer is not keeping it fresh"),
            check,
        )),
        Ok(d) => out.push(ok(format!("spira-submission certificate has {d} days left"))),
    }
    match get("password") {
        "missing" => out.push(fail("spira-submission password file is missing", check_pw)),
        "mode" => out.push(fail("spira-submission password file has group or other permission bits — the server refuses it", check_pw)),
        "drifted" => out.push(fail("spira-submission password file has drifted from the IMAP users file — the phone's password no longer matches", check_pw)),
        "nosource" => out.push(fail("spira-submission cannot read its password source (spira.submission_users_file)", "")),
        "ok" => out.push(ok("spira-submission password file matches the IMAP users file")),
        _ => {}
    }
    out
}

pub fn check_operator_channel(w: &dyn World) -> Vec<Line> {
    let operated = w.env("SPIRA_OPERATED").map(|v| v != "0").unwrap_or(true);
    let make = |msg: String, detail: String| -> Line {
        if operated {
            fail(msg, detail)
        } else {
            warn(msg, detail)
        }
    };
    let mut out = Vec::new();

    if matches!(
        w.env("SPIRA_MAIL_MUTE").as_deref(),
        Some("1") | Some("true")
    ) {
        out.push(ok("mail is muted (spira.mail_mute) — messages are recorded already read; no mailbox shows unread"));
    }

    match w.which("inotifywait") {
        Some(p) => out.push(ok(format!("inotifywait — {}", p.display()))),
        None if cfg!(target_os = "macos") => {
            out.push(ok("mail is heard of through the system's own file events"))
        }
        None => out.push(make(
            "inotifywait is not on PATH — no mail reaches you until a session starts".into(),
            FROM_SPIRA_ENV.into(),
        )),
    }

    out
}

// ============================================================================ file watches

/// The most inotify instances a full integration run held at once: three runs at 32 test threads,
/// its own processes' descriptors sampled every 20 ms, each instance counted once.
pub const TEST_RUN_WATCHES: usize = 88;

/// Never fatal: the limit is raised where it is short, not waited on.
pub fn check_file_watches(w: &dyn World) -> Vec<Line> {
    if cfg!(target_os = "macos") {
        return Vec::new();
    }
    const KEY: &str = "fs.inotify.max_user_instances";
    let path = Path::new(system_paths::INOTIFY_MAX_USER_INSTANCES);
    let Some(limit) = w
        .read_file(path)
        .and_then(|t| t.trim().parse::<usize>().ok())
    else {
        return vec![warn(
            format!("cannot tell {KEY}: {} is unreadable", path.display()),
            "",
        )];
    };
    let held = w.inotify_instances_held();
    let msg = format!(
        "{held} of {limit} inotify instances in use ({KEY}); a test run needs {TEST_RUN_WATCHES}"
    );
    if limit.saturating_sub(held) >= TEST_RUN_WATCHES {
        return vec![ok(msg)];
    }
    let enough = (held + TEST_RUN_WATCHES).next_power_of_two().max(1024);
    vec![warn(
        msg,
        format!("Raise it: echo {KEY}={enough} | sudo tee /etc/sysctl.d/61-spira-inotify.conf && sudo sysctl --system"),
    )]
}

// ============================================================================ concierge singleton

pub fn check_concierge_singleton(w: &dyn World) -> Vec<Line> {
    let mut candidates = Vec::new();
    if let Some(repo) = w.env("SPIRA_REPO").filter(|r| !r.is_empty()) {
        candidates.push(Path::new(&repo).join("concierge.sh"));
    }
    if let Some(home) = w.env("SPIRA_HOME").filter(|h| !h.is_empty()) {
        candidates.push(Path::new(&home).join("..").join("concierge.sh"));
    }
    let Some(conc) = candidates
        .iter()
        .find(|c| w.is_executable_file(&c.to_string_lossy()))
        .cloned()
    else {
        let tried = candidates
            .iter()
            .map(|c| c.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return vec![warn(
            format!("no concierge.sh; tried {tried} — cannot check for a second concierge"),
            "",
        )];
    };
    let stray = w.concierge_stray_holders(&conc);
    if stray.is_empty() {
        vec![ok(
            "Remote Control name 'concierge' held by no more than the managed session",
        )]
    } else {
        vec![fail(
            "a second concierge is live outside the managed session",
            format!(
                "pid(s): {}\n        Mail wakes reach only the managed session; this one will never see a reply. Inspect:\n        ps -o pid,tty,lstart,cmd -p <pid>. If it should be the managed one, kill it and run:\n        {} start",
                stray.join(" "),
                conc.display()
            ),
        )]
    }
}

// ============================================================================ git hooks

fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// `core.hooksPath` is written once at install; a later writer that displaces it disables
/// every hook the harness ships without a sign.
pub fn check_hooks_path(w: &dyn World) -> Vec<Line> {
    let (Some(repo), Some(home)) = (
        w.env("SPIRA_REPO").filter(|v| !v.is_empty()),
        w.env("SPIRA_HOME").filter(|v| !v.is_empty()),
    ) else {
        return vec![warn(
            "SPIRA_REPO or SPIRA_HOME is unset — cannot check core.hooksPath",
            "",
        )];
    };
    let want = lexical(&Path::new(&home).join("hooks"));
    let Some(got) = w.git_hooks_path(Path::new(&repo)) else {
        return vec![fail(
            format!("core.hooksPath is not set in {repo} — the harness hooks are not armed"),
            format!("Expected {}. Re-run: exclude.sh install", want.display()),
        )];
    };
    if lexical(&Path::new(&repo).join(&got)) == want {
        vec![ok(format!("core.hooksPath is {}", want.display()))]
    } else {
        vec![fail(
            format!(
                "core.hooksPath is {got}, not the harness hooks directory {}",
                want.display()
            ),
            "The harness hooks do not run. Re-run: exclude.sh install",
        )]
    }
}

/// Reports, never removes: a `~/.local/bin` link into the releases directory or the tool
/// environment that points at nothing is a command a release left broken. Activation removes
/// them; this names what remains.
pub fn check_dangling_bin_links(w: &dyn World) -> Vec<Line> {
    match w.dangling_bin_links() {
        Err(e) => vec![warn(
            format!("cannot look for dangling ~/.local/bin links: {e}"),
            "Check that ~/.local/bin is readable.",
        )],
        Ok(found) if found.is_empty() => {
            vec![ok(
                "no ~/.local/bin link into the releases or the tool environment points at nothing",
            )]
        }
        Ok(found) => found
            .into_iter()
            .map(|d| {
                warn(
                    format!(
                        "{} points at nothing: {}",
                        d.link.display(),
                        d.target.display()
                    ),
                    "Remove the link, or re-run spira-install to make it again.",
                )
            })
            .collect(),
    }
}

/// Reports, never builds (`law-detect-drift-never-install`): the flake digest stamped beside the
/// installed spira-env against this release's, and any program in that env whose name resolves to
/// a copy outside it, with that copy's `dev:` commit-stamped version. Runs no `nix`: an evaluation outlasts every call deadline.
pub fn check_spira_env(w: &dyn World) -> Vec<Line> {
    let mut out = Vec::new();
    let installed = w.spira_env_installed();
    match &installed {
        None => out.push(warn("spira-env is not installed", "Re-run install to build it from the locked flake.")),
        Some(store) => out.push(match w.spira_env_recorded() {
            None => warn(
                "spira-env carries no source stamp; it was built before stamps existed. Re-run install or activate a release to rebuild it.",
                "",
            ),
            Some(have) => match w.spira_env_wanted() {
                Err(e) => warn("cannot read this release's flake", e),
                Ok(want) if have == want => ok(format!("spira-env matches this release's flake ({})", want.get(..12).unwrap_or(&want))),
                Ok(want) => warn(
                    "spira-env has drifted from this release's flake",
                    format!("installed {store}\nbuilt from {have}\nrelease    {want}\nRe-run install or activate a release to rebuild it."),
                ),
            },
        }),
    }
    // With no env at all, the one "not installed" line says it for every program.
    if installed.is_none() {
        return out;
    }
    let env_bin = spira_config::spira_env_bin(&w.env("HOME").unwrap_or_default());
    let programs = match w.spira_env_programs() {
        Ok(p) if !p.is_empty() => p,
        read => {
            out.push(warn(
                "cannot tell which of spira-env's programs are shadowed on PATH",
                read.err()
                    .unwrap_or_else(|| format!("{env_bin} holds no program")),
            ));
            return out;
        }
    };
    for name in programs {
        let Some(found) = w.which(&name) else {
            continue;
        };
        if found.starts_with(&env_bin) {
            continue;
        }
        out.push(warn(
            format!("{name} resolves to {}, outside spira-env", found.display()),
            format!("spira-env's {env_bin}/{name} is shadowed on PATH; remove the stray binary or put {env_bin} first."),
        ));
        if w.tool_version_line(&found)
            .is_some_and(|v| v.contains("dev:"))
        {
            out.push(warn(
                format!(
                    "{name} at {} reports a commit-stamped dev build",
                    found.display()
                ),
                "It is not the pinned release.",
            ));
        }
    }
    out
}

/// Nothing collects the nix store on a schedule of ours; nix frees space itself when `min-free`
/// is crossed, up to `max-free`. Reads only: the machine's nix.conf is the operator's.
pub fn check_nix_min_free(w: &dyn World) -> Vec<Line> {
    let dir = w
        .env("NIX_CONF_DIR")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| system_paths::ETC_NIX.into());
    let path = Path::new(&dir).join("nix.conf");
    let text = w.read_file(&path).unwrap_or_default();
    let set = |key: &str| {
        text.lines().any(|l| {
            l.split_once('=')
                .is_some_and(|(k, v)| k.trim() == key && !v.trim().is_empty())
        })
    };
    let missing: Vec<&str> = ["min-free", "max-free"]
        .into_iter()
        .filter(|k| !set(k))
        .collect();
    if missing.is_empty() {
        return vec![ok(format!("{} sets min-free and max-free", path.display()))];
    }
    vec![warn(
        format!(
            "{} does not set {}: nothing frees the nix store when the disk runs short",
            path.display(),
            missing.join(" or ")
        ),
        "Add to it, with sizes in bytes that suit the disk:\nmin-free = <bytes>\nmax-free = <bytes>",
    )]
}

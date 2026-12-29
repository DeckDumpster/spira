//! The control store's `section`, `lock` and `rc` verbs and its key layout, as a
//! library: `spira-lc` serves them, and an in-process caller (the simulator's replay) reaches
//! the same dispatch on its own store instead of a hand-written copy of it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
#[cfg(feature = "integration")]
pub mod door;
pub mod effect_ledger;
pub mod goodput;
pub mod keys;
pub mod metrics_handoff;
pub mod rc;
pub mod sections;

pub const CANNOT_TELL: i32 = 2;
pub const REFUSED: i32 = 3;
/// An observation a prepared submit was bound to moved before it was applied.
pub const INVALIDATED: i32 = 4;

/// The refusal for a verb served only over the socket, when it arrives as the command line's own argv.
pub fn cli_refusal(args: &[String]) -> Option<(i32, String)> {
    let verb = args
        .first()
        .filter(|v| matches!(v.as_str(), "dep-add" | "dep-remove"))?;
    Some((
        REFUSED,
        format!(
            "refused: spira-lc {verb} only mirrors an edge the content door has already written; a dependency edge is written through that door. \
             Run `bead.sh dep add <id> <depends-on-id> [--type T]` or `bead.sh dep remove <id> <depends-on-id>`."
        ),
    ))
}

pub fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// The value after each occurrence of `name`, in order.
pub fn flag_values(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|w| w[0] == name)
        .map(|w| w[1].clone())
        .collect()
}

/// Rows per page when an admin verb reads the whole lifecycle table.
pub const PAGE_ROWS: usize = 1_000;

/// Every lifecycle row `filter` keeps, read as pages by cursor through `call` until a short page.
pub fn list_pages(
    filter: &[&str],
    mut call: impl FnMut(&[String]) -> (i32, String),
) -> Result<Vec<serde_json::Value>, String> {
    let mut all: Vec<serde_json::Value> = Vec::new();
    loop {
        let mut args: Vec<String> = std::iter::once("list")
            .chain(filter.iter().copied())
            .map(String::from)
            .collect();
        if let Some(last) = all
            .last()
            .and_then(|r| r.get("bead_id"))
            .and_then(|i| i.as_str())
        {
            args.extend(["--after".into(), last.to_string()]);
        } else if !all.is_empty() {
            return Err("lifecycle list is not a JSON array of rows".into());
        }
        args.extend(["--limit".into(), PAGE_ROWS.to_string()]);
        let (rc, out) = call(&args);
        let rows = match serde_json::from_str::<serde_json::Value>(out.trim()) {
            Ok(serde_json::Value::Array(rows)) if rc == 0 => rows,
            _ => return Err(format!("lifecycle list failed: {}", out.trim())),
        };
        let short = rows.len() < PAGE_ROWS;
        all.extend(rows);
        if short {
            return Ok(all);
        }
    }
}

/// `--after <id> --limit <n>` on a list: the rows after `id` in id order, at most `n`.
pub type Page = (Option<String>, Option<usize>);

/// The page a list asks for, or `None` when neither flag is given.
pub fn page(args: &[String]) -> Result<Option<Page>, String> {
    let after = flag(args, "--after");
    let limit = match flag(args, "--limit") {
        None => None,
        Some(n) => match n.parse::<usize>() {
            Ok(n) if n > 0 => Some(n),
            _ => return Err(format!("--limit must be a positive integer, not {n:?}")),
        },
    };
    Ok((after.is_some() || limit.is_some()).then_some((after, limit)))
}

#[cfg(test)]
mod list_pages_tests {
    use super::*;

    #[test_id(tyircxm)]
    #[test]
    fn a_whole_table_read_is_pages_by_cursor_until_a_short_page() {
        let ids: Vec<String> = (0..PAGE_ROWS + 5).map(|i| format!("sp-{i:05}")).collect();
        let mut sent: Vec<Vec<String>> = Vec::new();
        let rows = list_pages(&[], |args| {
            sent.push(args.to_vec());
            let after = flag(args, "--after");
            let page: Vec<_> = ids
                .iter()
                .filter(|i| after.as_ref().is_none_or(|a| *i > a))
                .take(PAGE_ROWS)
                .map(|i| serde_json::json!({"bead_id": i}))
                .collect();
            (0, serde_json::Value::Array(page).to_string())
        })
        .unwrap();
        assert_eq!(rows.len(), PAGE_ROWS + 5);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], ["list", "--limit", "1000"]);
        assert_eq!(sent[1], ["list", "--after", "sp-00999", "--limit", "1000"]);
        assert!(list_pages(&[], |_| (3, "refused".into())).is_err());
    }
}

#[cfg(test)]
mod cli_refusal_tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tcn2jbm)]
    #[test]
    fn a_hand_typed_edge_verb_is_refused_and_names_the_content_door() {
        for a in [
            &["dep-add", "sp-a", "sp-b"][..],
            &["dep-add", "sp-a", "sp-b", "--type", "blocks"],
            &["dep-remove", "sp-a", "sp-b"],
        ] {
            let got = cli_refusal(&argv(a));
            assert!(
                matches!(&got, Some((REFUSED, m)) if m.contains("bead.sh dep add")),
                "{a:?}: {got:?}"
            );
        }
        for a in [
            &["show", "sp-a"][..],
            &["content", "dep", "add", "sp-a", "sp-b"],
            &["create-bead", "sp-a"],
        ] {
            assert_eq!(cli_refusal(&argv(a)), None, "{a:?}");
        }
    }
}

#[cfg(test)]
mod watch_hold_tests {
    #[test_id(thug090)]
    #[test]
    fn the_clients_watch_hold_is_the_services_cap() {
        assert_eq!(
            spira_store::lc_call::WATCH_HOLD_MS,
            state_store::MAX_WATCH_WAIT_MS
        );
    }
}

extern crate self as spira_lc;

/// The duty verbs on a control store the caller hands in, for `duty`'s tests of its own call
/// path.
pub mod duty_verbs {
    pub use crate::control::store::Store;

    pub fn run<B: state_store::Backend>(
        store: &Store<B>,
        args: &[String],
        now: i64,
        request: &str,
    ) -> (i32, String) {
        let call = crate::control::state::Call {
            now,
            request,
            inputs: &*crate::control::claimable::LIVE,
        };
        crate::control::state::duties::run(store, args, &call)
    }
}

mod ask_note;
mod backfill_claim;
mod backfill_repo;
mod backup_times;
mod bd;
mod callers;
pub use callers::{run as run_caller, Answer as CallerAnswer, Machine as CallerMachine};
#[cfg(test)]
mod child_spans;
mod cite_check;
mod claim_sync;
mod composed;
mod content;
mod content_sql;
mod content_write;
#[cfg(feature = "integration")]
pub use content_write::script_as_read;
mod filings;
// Reached only with SPIRA_LC_STORE_PATH set; parts of it are used only by later verbs yet.
mod admin_create_beads;
mod admin_indexes;
mod admin_login;
mod admin_reader;
mod admin_root;
mod admin_store;
mod admin_writer;
mod client;
mod close_on_land;
mod compact;
#[cfg_attr(not(test), allow(dead_code))]
mod control;
#[cfg(test)]
mod counting;
mod cutover;
mod db;
mod deadline;
mod disk;
mod durability;
mod events;
mod facts;
mod followups;
mod git_evidence;
mod gitobj;
mod history;
mod journal;
mod lease;
mod mend_watch;
mod mending;
mod net;
mod ops;
mod passes;
#[cfg(test)]
mod peak_alloc;
mod plan;
mod plane;
mod proc;
mod reach;
mod reconcile_content;
mod repo_config;
mod republish;
mod restore;
mod restore_check;
mod restored_stops;
mod retire_ops;
mod rows;
mod serve;
mod settle;
mod skew;
mod slow;
mod store_await;
mod store_gauges;
mod store_gc;
mod store_write;
mod task_reads;
#[cfg(test)]
mod verbs_on_store;
mod wire;
mod work;
mod work_hold;

use control::served::Host;
use serde_json::Value;

fn run_deadline(verb: &str, args: &[String]) -> (i32, String) {
    let url = match spira_config::process::cfg("SPIRA_VICTORIALOGS_URL") {
        Ok(url) => url,
        Err(e) => return (CANNOT_TELL, format!("spira-lc deadline: {e}")),
    };
    match (verb, args.split_first()) {
        ("deadline-check", _) => deadline::deadline_check(args, &url),
        ("deadline", Some((sub, rest))) if sub == "lower" => deadline::deadline_lower(rest, &url, &mut deadline::spira_config),
        _ => (CANNOT_TELL, "spira-lc deadline: usage: deadline-check (--ms N [--verb V] | --configured) | deadline lower --ms N --file F".to_string()),
    }
}

type Cli = fn(&[String]) -> i32;
/// A verb of the command line's own; `None` leaves a line it cannot take to the usage refusal.
type Local = fn(&[String]) -> Option<i32>;
type Served = fn(&Host, &[String]) -> (i32, String);

/// Answered before the call is named or refused.
const BEFORE_REFUSAL: &[(&str, Cli)] = &[
    ("check-config", |_| {
        spira_config::process::check_config_verb("spira-lc", &[])
    }),
    ("serve", |args| {
        if let Err(e) = spira_config::process::check_config(&[]) {
            eprintln!("spira-lc: {e}");
            return 1;
        }
        serve::run(&args[1..])
    }),
];

/// Run by the command line itself, never forwarded to the service.
const CLI: &[(&str, Local)] = &[
    // content-landed never touches the lifecycle machine; close-on-land reaches it only
    // through the caller verb `content-on-base`, which reads the switch itself.
    ("close-on-land", |args| Some(close_on_land_verb(args))),
    ("admin-restore", |args| {
        if args.get(1).map(String::as_str) == Some("check") {
            let mut m = Live(control::served::process());
            return Some(said(restore_check::run(
                &args[2..],
                &mut m,
                &mut restore_check::Live,
            )));
        }
        let (code, out) = restore::admin_restore(&args[1..]);
        println!("{out}");
        Some(code)
    }),
    ("admin-drill", |args| {
        let (code, out) = restore::admin_drill(&args[1..], lifecycle_run_dir);
        println!("{out}");
        Some(code)
    }),
    ("admin-store", |args| Some(admin_store::run(&args[1..]))),
    ("admin-history", |args| Some(said(history::run(&args[1..])))),
    ("admin-create-beads", |args| {
        Some(said(admin_create_beads::run(&args[1..])))
    }),
    ("admin-backup-times", |args| {
        let (code, out) = backup_times::run(&args[1..]);
        if !out.is_empty() {
            eprintln!("{out}");
        }
        Some(code)
    }),
    ("admin-store-compact", |args| {
        let (code, out) = compact::admin_store_compact(&args[1..]);
        println!("{out}");
        Some(code)
    }),
    ("admin-store-gc", |args| {
        if let Err(e) = pin_answer_limits(spira_config::process::cfg) {
            eprintln!("spira-lc: admin-store-gc: {e}");
            return Some(2);
        }
        Some(said(store_gc::admin_store_gc(&args[1..])))
    }),
    ("admin-dolt-ship", |args| {
        Some(said(durability::admin_dolt_ship(&args[1..])))
    }),
    ("admin-dolt-assemble", |args| {
        Some(said(restore::admin_dolt_assemble(&args[1..])))
    }),
    ("admin-archive-put", |args| {
        Some(said(
            match spira_config::process::cfg("SPIRA_LC_BACKUP_URL") {
                Ok(url) => durability::admin_archive_put(&args[1..], &url),
                Err(e) => (
                    CANNOT_TELL,
                    format!("admin-archive-put: SPIRA_LC_BACKUP_URL: {e}"),
                ),
            },
        ))
    }),
    ("admin-ship-drain", |_| {
        Some(said(
            match (
                spira_config::process::cfg("SPIRA_LC_BACKUP_URL"),
                spira_config::process::cfg("SPIRA_RUN"),
            ) {
                (Ok(url), Ok(run)) => {
                    let dir = durability::ship_dir(std::path::Path::new(&run));
                    durability::admin_ship_drain(&url, &dir)
                }
                (Err(e), _) | (_, Err(e)) => (CANNOT_TELL, format!("admin-ship-drain: {e}")),
            },
        ))
    }),
    (events::VERB, |args| Some(events::run(&args[1..]))),
    ("deadline-check", |args| {
        Some(said(run_deadline("deadline-check", &args[1..])))
    }),
    ("deadline", |args| {
        Some(said(run_deadline("deadline", &args[1..])))
    }),
    ("work-run", |args| {
        (args.len() == 1).then(|| work::run_queue(&control::served::process()).0)
    }),
    ("work-exec", |args| {
        if args.len() != 2 {
            eprintln!("spira-lc work-exec: usage: work-exec <request-id>");
            return Some(2);
        }
        let (code, out) = work::exec(&control::served::process(), &args[1]);
        if !out.is_empty() {
            eprintln!("{out}");
        }
        Some(code)
    }),
    ("content-landed", |args| {
        if args.len() != 4 {
            eprintln!("spira-lc content-landed: usage: content-landed <repo> <branch> <base>");
            return Some(2);
        }
        let repo = std::path::Path::new(&args[1]);
        Some(i32::from(!git_evidence::content_on_base(
            repo, &args[2], &args[3],
        )))
    }),
    // cite-check reads the bead store itself (bd::LiveBd), never the service socket or `Conn`.
    ("cite-check", |args| {
        let (code, out) = cite_check::run(&control::served::process(), &args[1..]);
        if !out.is_empty() {
            println!("{out}");
        }
        Some(code)
    }),
];

/// An answer as printed: stdout when it succeeded, stderr when not.
fn said((code, out): (i32, String)) -> i32 {
    if code == 0 {
        println!("{out}")
    } else {
        eprintln!("{out}")
    }
    code
}

fn close_on_land_verb(args: &[String]) -> i32 {
    // The landing is recorded through the caller verb `content-on-base`, so the
    // switch and the machine are read exactly as that verb reads them.
    let mut record = |id: &str, proof: &str| {
        let a = vec![id.to_string(), proof.to_string(), "hel".to_string()];
        let ans = callers::run("content-on-base", &a, &mut Live(control::served::process()));
        if !ans.stderr.is_empty() {
            eprint!("{}", ans.stderr);
        }
        ans.code
    };
    // Whether to close is the machine's state (sp-mve9i), read through the primitive
    // `show`, whatever the switch says — never bd's status.
    let mut lc = Live(control::served::process());
    let mut state = |id: &str| {
        let (rc, out) = callers::Machine::call(&mut lc, &["show".to_string(), id.to_string()]);
        if rc != 0 {
            return None;
        }
        spira_store::lc_state::parse_show(&out)
            .ok()
            .flatten()
            .map(|r| r.state)
    };
    close_on_land::run(&args[1..], &mut state, &mut record, &mut |id| {
        close_on_land::show_row_via(id, &mut |a| {
            Some(client::try_socket(a).unwrap_or_else(|| dispatch(a)))
        })
    })
}

/// The verbs [`dispatch`] answers itself, past the control store's.
const SERVED: &[(&str, Served)] = &[
    ("stats", |_, _| (0, slow::stats_json())),
    ("writer-grants", |_, _| (0, admin_writer::grants_json())),
    ("ship-status", |host, _| ship_status(host)),
    ("lease", |_, args| lease::served::verb(&args[1..])),
    (spira_store::lc_call::STORE_AWAIT_VERB, |_, args| {
        store_await::run(&args[1..])
    }),
    ("mend-watch", |host, args| mend_watch::run(host, &args[1..])),
    ("task-reads", |host, _| task_reads::run(host)),
    (republish::VERB, |host, args| {
        republish::run(host, &args[1..])
    }),
    // The attempt and poison history (facts.rs): appended facts, never a transition.
    ("journal", |host, args| journal::dispatch(host, &args[1..])),
    ("fact", |host, args| facts::cmd(host, &args[1..])),
    ("plan", |host, args| plan::cmd_plan(host, &args[1..])),
    // The dwarf semantic layer (design §3.5): a `work` client binds one bead id and
    // forwards here over this same socket — see work.rs's module doc.
    ("work", |host, args| work::dispatch(host, &args[1..])),
    ("submit-prepare", |host, args| {
        work::submit_prepare_verb(host, &args[1..])
    }),
    ("submit-apply", |host, args| {
        work::submit_apply_verb(host, &args[1..])
    }),
    ("admin-create-store", |_, _| control::served::create_store()),
    ("admin-close-root", |_, args| admin_root::run(&args[1..])),
    ("admin-provision-reader", |_, args| {
        admin_reader::run(&args[1..])
    }),
    ("admin-provision-writer", |_, args| {
        admin_writer::run(&args[1..])
    }),
    ("admin-ensure-indexes", |_, args| {
        admin_indexes::run(&args[1..])
    }),
    // The ops read model: a view as JSON.
    ("ops-view", |host, args| ops::cmd_ops_view(host, &args[1..])),
    ("ops-refusals", |host, args| {
        ops::cmd_ops_refusals(host, &args[1..])
    }),
    // The where-stuck read model: the machine's legal edges, from its transition table.
    ("ops-transitions", |host, args| {
        ops::cmd_ops_transitions(host, &args[1..])
    }),
    ("ops-bead", |host, args| ops::cmd_ops_bead(host, &args[1..])),
    ("ops-graph", |_, args| ops::cmd_ops_graph(&args[1..])),
];

/// Every top-level verb `spira-lc` dispatches, gathered from the tables that do the dispatching.
pub fn verbs() -> impl Iterator<Item = &'static str> {
    spira_config::verbs::names(BEFORE_REFUSAL)
        .chain(spira_config::verbs::names(CLI))
        .chain(composed::verbs())
        .chain(control::served::verbs())
        .chain(spira_config::verbs::names(SERVED))
}

/// The `spira-lc` command line: every verb but `serve` runs once in this process, `serve` runs the same dispatch per request.
pub fn run_cli() -> i32 {
    if spira_config::verbs::answered(verbs()) {
        return 0;
    }
    if let Err(e) = spira_config::release_env::ensure_release_path() {
        eprintln!("spira-lc: {e}");
        return 2;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(serve) = args
        .first()
        .and_then(|v| spira_config::verbs::find(BEFORE_REFUSAL, v))
    {
        return serve(&args);
    }

    name_cli_call(&args);
    let host = control::served::process();
    // Here and not in `dispatch`, which serves the content door's mirror.
    if let Some((code, why)) = spira_lc::cli_refusal(&args) {
        eprintln!("{why}");
        return code;
    }

    let served_here = args
        .first()
        .and_then(|v| spira_config::verbs::find(CLI, v))
        .and_then(|serve| serve(&args));
    if let Some(code) = served_here {
        return code;
    }

    let args = cutover::ids_from_stdin(args);

    // The composed verbs (composed.rs) are the service's: this CLI is their client, and runs
    // them itself only in declared direct mode, where no service runs.
    if args.first().is_some_and(|v| composed::is_served(v)) {
        let mut stdin = || {
            let mut t = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)
                .map(|_| t)
                .map_err(|e| e.to_string())
        };
        match client::route() {
            Ok(client::Route::Service(socket)) => {
                let (argv, body) = composed::client_request(&args, &mut stdin);
                let (code, out, err) = client::served(&socket, &argv, body.as_deref());
                return emit(
                    &host,
                    &[],
                    callers::Answer {
                        code,
                        stdout: out,
                        stderr: err,
                        ..Default::default()
                    },
                );
            }
            Ok(client::Route::Direct) => {
                // Read once: a filing that waits out its contract check runs again.
                let mut body = None;
                let ans = serve::parked::settle_here(&mut || {
                    let mut read = || body.get_or_insert_with(&mut stdin).clone();
                    let ports = composed::Ports {
                        m: &mut Live(host.clone()),
                        bd: &mut bd::LiveBd(host.clone()),
                        content: &composed::LiveContent::request(host.clone()),
                        stdin: &mut read,
                        run_dir: &lifecycle_run_dir,
                        now: host.now(),
                        caller: &spira_store::lc_call::guard_vars(std::env::vars()),
                    };
                    composed::run(&args, ports)
                });
                return emit(&host, &args[1..], ans);
            }
            Err(e) => {
                eprintln!("{e}");
                return CANNOT_TELL;
            }
        }
    }

    if let [verb, repo] = args.as_slice() {
        if verb == bead::door::CONTRACT_VERDICT_VERB {
            if let Ok(client::Route::Direct) = client::route() {
                let ans = serve::parked::settle_here(&mut || {
                    composed::contract_verdict(&composed::LiveContent::request(host.clone()), repo)
                });
                return emit(&host, &[], ans);
            }
        }
    }

    // The caller verbs proved from the caller's own git checkout (callers.rs; DESIGN.md §2).
    if let Some(verb) = args.first().filter(|v| callers::is_verb(v)) {
        let ans = callers::run(verb, &args[1..], &mut Live(host.clone()));
        return emit(&host, &args[1..], ans);
    }

    // Every store call goes through the service that owns the store's connections; when it is
    // down the call fails naming it (client.rs). Only a declared-empty socket (direct mode, a
    // fixture with no service) or a verb never forwarded reaches the connection below.
    let args = cutover::inline_stdin_payload(args);
    if let Some(parsed) = journal::parse_sweep_args(&args) {
        let (code, out) = match parsed {
            Ok((dry_run, from)) => journal::sweep_until_done(
                &mut |a| client::try_socket(a).unwrap_or_else(|| dispatch_with(&host, a)),
                dry_run,
                from,
            ),
            Err(refused) => refused,
        };
        spira_store::lc_call::print_answer(code, &out);
        return code;
    }
    if args == ["lease", "release"] {
        if let Err(e) = lease::served::planning_backup_complete() {
            eprintln!("refused: the planning store's backup is not complete: {e}");
            return REFUSED;
        }
    }
    if let Some((mut code, mut out)) = client::try_socket(&args) {
        // A release waits out the outside changes already let through.
        if args == ["lease", "release"] {
            while let Some(secs) = lease::served::release_wait(&out) {
                eprintln!("{out}");
                std::thread::sleep(std::time::Duration::from_secs(secs));
                let Some(again) = client::try_socket(&args) else {
                    break;
                };
                (code, out) = again;
            }
        }
        spira_store::lc_call::print_answer(code, &out);
        return code;
    }

    let (code, out) = dispatch(&args);
    if !out.is_empty() {
        println!("{out}");
    }
    code
}

/// The primitives as a caller verb reaches them: the service socket, or — only in declared
/// direct mode — this process.
struct Live(Host);

impl callers::Machine for Live {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        client::try_socket(args).unwrap_or_else(|| dispatch_with(&self.0, args))
    }
}

/// `text` as printed: its last line ended, and nothing for no text.
fn ended(text: &str) -> String {
    match text {
        "" => String::new(),
        t if t.ends_with('\n') => t.to_string(),
        t => format!("{t}\n"),
    }
}

/// Print a caller verb's answer and write its certification log line; returns the exit code.
fn emit(host: &Host, args: &[String], ans: callers::Answer) -> i32 {
    print!("{}", ended(&ans.stdout));
    eprint!("{}", ended(&ans.stderr));
    let id = args.first().map(String::as_str).unwrap_or("");
    if let Some(e) = composed::write_cert_log(id, &ans, lifecycle_run_dir(), host.now()) {
        eprintln!("{e}");
    }
    if !ans.owed.is_empty() {
        let _ = std::io::Write::flush(&mut std::io::stdout());
        callers::settle_owed_with(&ans.owed, &mut |id, reason| {
            reconcile_content::settle_owed(&mut bd::LiveBd(host.clone()), id, reason)
        });
    }
    ans.code
}

/// `spira.run` (`SPIRA_RUN`), the one source of config (per Ryan 2026-10-05): the value
/// `$SPIRA_TOML` declares, judged against a confined (non-prod) instance's workspace the
/// same way an explicit, env-pinned `SPIRA_RUN` always was — never this process's own
/// environment, and no guessed literal.
pub(crate) fn lifecycle_run_dir() -> Result<std::path::PathBuf, String> {
    let dir = spira_config::process::cfg("SPIRA_RUN")?;
    if dir.is_empty() {
        return Err(
            "spira.run is empty in the config file — refusing to guess a run directory".to_string(),
        );
    }
    let instance = spira_config::process::cfg("SPIRA_INSTANCE")?;
    let workspaces = spira_config::process::cfg("SPIRA_WORKSPACES")?;
    spira_config::containment::check_path(&instance, &workspaces, "SPIRA_RUN", &dir)?;
    Ok(std::path::PathBuf::from(dir))
}

/// The served store's newest revision, as `{"head": N}`, read from the store, so it is right
/// while nothing ships; no control store is a refusal to answer. A process with a shipper adds
/// `oldest_unshipped`: `{"rev": R, "since_ms": T}`, or null with nothing waiting.
fn ship_status(host: &Host) -> (i32, String) {
    match host.store() {
        Ok(store) => ship_status_on(store.contract(), durability::served_oldest_unshipped),
        Err(e) => (CANNOT_TELL, format!("cannot tell: ship-status: {e}")),
    }
}

fn ship_status_on<B: state_store::Backend>(
    store: &state_store::Contract<B>,
    oldest_unshipped: impl Fn(u64) -> Option<Result<Option<(u64, u64)>, String>>,
) -> (i32, String) {
    let said = || -> Result<serde_json::Value, String> {
        let head = store.head().map_err(|e| e.to_string())?;
        let waiting = oldest_unshipped(head).transpose()?;
        Ok(durability::status_json(head, waiting))
    };
    match said() {
        Ok(v) => (0, v.to_string()),
        Err(e) => (CANNOT_TELL, format!("cannot tell: ship-status: {e}")),
    }
}

fn pin_answer_limits(read: impl Fn(&str) -> Result<String, String>) -> Result<(), String> {
    slow::answer_limits_from(read).map(slow::pin_limits)
}

/// Names this process's store calls in the slow-query log: its verb, and who ran it.
fn name_cli_call(args: &[String]) {
    spira_store::lc_call::name_caller_with(|| slow::caller_of_pid(std::process::id() as i32));
    slow::set_verb(args.first().map(String::as_str).unwrap_or("-"));
    slow::set_caller(&slow::caller_of_pid(std::process::id() as i32));
}

/// Every verb but `serve` (which never reaches here — see `main`, and `serve::run`'s own
/// direct dispatch to this same function per request).
pub fn dispatch(args: &[String]) -> (i32, String) {
    dispatch_with(&control::served::process(), args)
}

/// [`dispatch`] on the caller's store and clock.
pub(crate) fn dispatch_with(host: &Host, args: &[String]) -> (i32, String) {
    slow::set_verb(args.first().map(|s| s.as_str()).unwrap_or("-"));
    if args.first().map(String::as_str) == Some("create-bead") {
        let prefix = match cutover::row_prefix() {
            Ok(p) => p,
            Err(e) => return (CANNOT_TELL, format!("cannot tell: create-bead: {e}")),
        };
        if let Some(refused) =
            cutover::refuse_no_record_type(&prefix, &args[1..], &mut |ids| plan::fetch(ids))
        {
            return refused;
        }
    }
    if let Some(answer) = control::served::dispatch(host, args) {
        return plan::with_planning_fields(host, args, answer);
    }
    match args
        .first()
        .and_then(|v| spira_config::verbs::find(SERVED, v))
    {
        Some(serve) => serve(host, args),
        None => (
            CANNOT_TELL,
            format!("usage: spira-lc show <bead-id> | show-batch <batch-id> | batch-progress <batch-id> (JSON on stdin) | list (--live | --state S[,S...] of live states [--bare: lifecycle rows only] | --ids a,b | --after ID --limit N; a bare list is refused) [--delivery] [--state S[,S...]] [--repo NAME] [--ids a,b] [--hold poison|ask|wait|manual] | history <key> [--machine bead|delivery|batch] | event <machine> <key> --expect S --version N --actor A --kind <json> | submit-prepared <bead-id> --attempt A --tip T --observed <json> --actor A | submit-observe <bead-id> | submit-attempt <attempt> | submit-attempt <bead-id> <attempt> (the attempt's answer as applied, rejected, invalidated or unavailable) | submit-prepare <bead-id> --tip T --actor A | submit-apply <bead-id> --attempt ID --actor A [--end-on-reject] (the preparation and its evidence as JSON on stdin) | reject-attempt <bead-id> --attempt A --fence MAIN.SUB --tip T --check C [--message M] [--output-ref R] --actor A | journal <turn|state|open-effects|due|done|has-done|poison|poisoned> ... | journal sweep [--dry-run] [--from <cursor>] (runs every step to the end, from the start or from --from) | fact add <bead-id> --kind K --actor A [--cause C] | fact list [--ids a,b] [--kinds x,y] [--since EPOCH] | create-bead <id> [--repo NAME] [--ready] | promote-filed <id> | plan inflow --window-secs N | plan repo-labels --valid a,b | set-repo <id> <repo>|--clear [--only-if R] | create-ask <id> [--work-bead W] [--subject S] | show-ask <id> | list-asks [--bare] [--ids a,b] [--state S] | close-ask <id> --exit answered|default|withdrawn --quote Q --actor A [--channel C] | class-ask <id> --class <json> --actor A | list-ask-duties-owed | open-ask-duty <ask-id> | list-ask-notes-owed | settle-ask-note <ask-id> | note-ask-answer <ask-id> | reconcile-asks [--apply] [id...] | ops-view <ops_live|ops_round|ops_recent|ops_landed|ops_edges|ops_dwell|ops_dwell_p95> | ops-refusals <window-secs> | ops-transitions [--machine bead|batch] | ops-bead <bead-id> | ops-graph [--machine bead|batch|ask|mending] | cut <batch-id> --repo R --head H --base B --members id:tip,... --actor A [--parent P] | stage <batch-id> --repo R --head H --base B --members id:tip,... --actor A --parent P | promote <batch-id> --head H --base B --actor A | land <batch-id> --expect S --version N --actor A --sha SHA | abandon-batch <batch-id> --expect S --version N --actor A --reason R | eject-member <batch-id> --bead-id ID --expect S --version N --actor A --reason R | batches-of <bead-id> | drop-bead <bead-id> --reason R [--actor A] | drop-row <bead-id> | unland <bead-id> <actor> <why> <evidence> <landing-ref commit> | mend-watch [--seen FILE] | mending pickup|event|sweep|list ... | requeue-orphans --actor A [--apply] [--stale-secs N] | git-fact put range --json (body on stdin) | git-fact get range <repo> <base> <tip> | reconcile-epics [--apply] [id...] | reconcile-content [--apply | --dry-run] [--since-seq N] [id...] | backfill-repo [--apply | --dry-run] [id...] | backfill-claim-inputs [--apply | --dry-run] [id...] | backfill-history-audits [--apply | --dry-run] [id...] | admin-restore (--from D | --latest F | --snapshot F --revlog D) --out P | admin-restore check [--apply] | admin-drill --scratch D [--ship-dir D] | admin-history (move | show <bead-id>) [--dir D] | admin-store-compact --store F | admin-store-gc [--db NAME]... | admin-dolt-ship --url U --db D --sync D --state D --stamp S --head H | admin-dolt-assemble (--from D --db D | (--state D | --manifest F) --files D) --out D | admin-archive-put --file F --key K | admin-backup-times [--backup S F]... [--drill S F]... [--max-age S] | republish-state <bead-id> (its state topic said again) | planning-watermark | republish-dependents --changed a,b (judge again, and publish, the records that wait on or descend from them) | skew-check | event-seq [--since N [--through M] [--limit L] | --head] | watch <prefix> --from-rev N [--wait-ms M] | admin-create-store (an empty control store at SPIRA_LC_STORE_PATH) | admin-create-beads --prefix P --host H --port N --database D (the beads store, from spira-lc/beads-schema.sql) | admin-close-root (root onto the admin credential file's password) | admin-provision-reader (the content reader user, its credential file and SELECT grants) | admin-provision-writer (the content writer user, its credential file and write grants) | admin-ensure-indexes (the window-column indexes on the beads issues table) | {} | work <bead-id> <verb> ... | stats | writer-grants (the startup grant check's verdict, JSON) | ship-status (the served store's head, JSON) | lease show | lease acquire [--force --why W] | lease release | lease check | store-await [--wait-ms N] (holds until the content store accepts a connection) | events --stream S --since ISO --limit N [--until ISO] (one event stream's records; -h) | serve | unclaim <bead-id> <actor> | close <bead-id> (--reason R | --reason-file F|-) [--superseded-by ID] [--actor A] | close-epic <bead-id> <reason> | content <list|show|comments|gate list|memories|state|update --add-label/--remove-label|comments add> … | bd-supersede <bead-id> <successor-id> | bd-note <bead-id> <text> | drop-orphans [--apply | --dry-run] [id...] | caller verbs: hold|unhold|reply|withdraw-ask|release|holder-dead|drop|content-on-base|state|holds|held|list-held|list-state|deliver|certify|resubmit|retip|absolve|renew", spira_lc::rc::USAGE),
        ),
    }
}

pub(crate) fn kind_name(evidence: &Value) -> String {
    match evidence {
        Value::String(s) => s.clone(),
        Value::Object(m) => m
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "unknown".to_string()),
        _ => "unknown".to_string(),
    }
}

pub(crate) fn refusal_name(r: &lifecycle::Refusal) -> String {
    match r {
        lifecycle::Refusal::ExpectMismatch { .. } => "ExpectMismatch".to_string(),
        lifecycle::Refusal::StaleVersion { .. } => "StaleVersion".to_string(),
        lifecycle::Refusal::IllegalTransition { .. } => "IllegalTransition".to_string(),
        lifecycle::Refusal::LateBoundary { .. } => "LateBoundary".to_string(),
        lifecycle::Refusal::TipMismatch { .. } => "TipMismatch".to_string(),
        lifecycle::Refusal::Terminal { .. } => "Terminal".to_string(),
        lifecycle::Refusal::DepthExceeded { .. } => "DepthExceeded".to_string(),
        lifecycle::Refusal::StackStale { .. } => "StackStale".to_string(),
        lifecycle::Refusal::StackTarget { .. } => "StackTarget".to_string(),
        lifecycle::Refusal::AwaitingReply { .. } => "AwaitingReply".to_string(),
        lifecycle::Refusal::HisWordsNeeded => "HisWordsNeeded".to_string(),
        lifecycle::Refusal::PassRunning { .. } => "PassRunning".to_string(),
        lifecycle::Refusal::NotHolder { .. } => "NotHolder".to_string(),
        lifecycle::Refusal::ManualHoldReason { .. } => "ManualHoldReason".to_string(),
        lifecycle::Refusal::EjectedRedTip { .. } => "EjectedRedTip".to_string(),
        lifecycle::Refusal::RedWithdrawn { .. } => "RedWithdrawn".to_string(),
        lifecycle::Refusal::MalformedTip { .. } => "MalformedTip".to_string(),
        lifecycle::Refusal::StackUnchanged { .. } => "StackUnchanged".to_string(),
        lifecycle::Refusal::NotManuallyHeld => "NotManuallyHeld".to_string(),
        lifecycle::Refusal::BreakGlassIncomplete { .. } => "BreakGlassIncomplete".to_string(),
        lifecycle::Refusal::LandingStands { .. } => "LandingStands".to_string(),
        lifecycle::Refusal::DeadlinePassed { .. } => "DeadlinePassed".to_string(),
        lifecycle::Refusal::MendRefused { .. } => "MendRefused".to_string(),
        lifecycle::Refusal::MendCap { .. } => "MendCap".to_string(),
        lifecycle::Refusal::StaleTip { .. } => "StaleTip".to_string(),
        lifecycle::Refusal::TakenOver { .. } => "TakenOver".to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test_id(t73vs7u)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        use spira_config::verbs::find;
        let accepts = |v: &str| {
            find(BEFORE_REFUSAL, v).is_some()
                || find(CLI, v).is_some()
                || composed::is_served(v)
                || callers::is_verb(v)
                || control::served::route(v).is_some()
                || find(SERVED, v).is_some()
        };
        for v in verbs() {
            assert!(accepts(v), "{v}");
        }
        assert!(!accepts("no-such-verb"));
        let (rc, out) = dispatch(&["no-such-verb".to_string()]);
        assert!(rc == CANNOT_TELL && out.starts_with("usage:"), "{out}");
    }

    #[test_id(tj77216)]
    #[test]
    fn printed_text_ends_its_last_line_once_and_no_text_prints_nothing() {
        let printed = ["store not running", "refused\n", ""].map(super::ended);
        assert_eq!(printed, ["store not running\n", "refused\n", ""]);
    }

    #[test_id(tl427wy)]
    #[test]
    fn the_collection_pins_its_waiting_verbs_and_refuses_by_key_when_the_config_errs() {
        let d = testkit::TempDir::new("cli-pin");
        let log = d.join("s.log");
        let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
        pin_answer_limits(|k| {
            Ok(if k == "SPIRA_LC_ANSWER_MS" {
                "100".into()
            } else {
                "watch,admin-store-gc".into()
            })
        })
        .unwrap();
        name_cli_call(&["admin-store-gc".to_string()]);
        slow::record(std::time::Duration::from_millis(5000), "CALL DOLT_GC()");
        assert!(!log.exists());
        let e = pin_answer_limits(|k| Err(format!("{k} unset"))).unwrap_err();
        assert!(e.contains("lc_answer_ms"), "{e}");
    }

    #[test_id(tjok43p)]
    #[test]
    fn an_administrator_verb_names_itself_and_its_caller_in_the_slow_log() {
        let d = testkit::TempDir::new("cli-name");
        let log = d.join("s.log");
        let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
        name_cli_call(&[
            "admin-store-gc".to_string(),
            "--db".to_string(),
            "spira".to_string(),
        ]);
        slow::pin_limits(slow::Limits {
            answer_ms: 100,
            waiting: vec![],
        });
        slow::record(std::time::Duration::from_millis(5000), "CALL DOLT_GC()");
        let got = std::fs::read_to_string(&log).unwrap();
        let f: Vec<&str> = got.trim_end().split('\t').collect();
        assert_eq!(
            (f[1], f[2].to_string()),
            (
                "admin-store-gc",
                slow::caller_of_pid(std::process::id() as i32)
            ),
            "{got}"
        );
        assert_ne!(f[2], "-");
    }

    #[test_id(ts945pl)]
    #[test]
    fn a_served_admin_store_is_not_a_verb_and_runs_nothing() {
        let (code, out) = dispatch(&["admin-store".to_string(), "version".to_string()]);
        assert_ne!(code, 0, "{out}");
        assert!(out.contains("usage"), "{out}");
    }

    use super::*;

    #[test_id(tc2upq1)]
    #[test]
    fn the_deleted_dolt_verbs_are_unknown_and_a_kept_one_still_answers() {
        let argv = |v: &str| vec![v.to_string()];
        for gone in [
            "live-check",
            "backfill-titles",
            "backfill-repos",
            "backfill-deps",
        ] {
            let (rc, out) = dispatch(&argv(gone));
            assert_eq!(rc, CANNOT_TELL, "{gone}");
            assert!(out.starts_with("usage:"), "{gone}: {out}");
        }
        let (rc, out) = dispatch(&argv("ops-graph"));
        assert_eq!(
            rc, 0,
            "the control: a kept verb is not refused as unknown: {out}"
        );
    }

    #[test_id(ths131p)]
    #[test]
    fn every_refusal_name_fits_the_event_column() {
        let s = || String::new();
        let all = vec![
            lifecycle::Refusal::BreakGlassIncomplete {
                missing: "reason (--reason) and more text well past the column".into(),
            },
            lifecycle::Refusal::NotManuallyHeld,
            lifecycle::Refusal::LandingStands {
                why: s(),
                exit: s(),
            },
            lifecycle::Refusal::ManualHoldReason {
                reason: s(),
                exit: s(),
            },
            lifecycle::Refusal::MalformedTip { tip: s() },
            lifecycle::Refusal::EjectedRedTip { tip: s() },
            lifecycle::Refusal::StackUnchanged { prereqs: vec![] },
            lifecycle::Refusal::StackStale { prereqs: vec![] },
            lifecycle::Refusal::StackTarget {
                prereq: s(),
                why: s(),
            },
            lifecycle::Refusal::MendRefused { reasons: vec![] },
            lifecycle::Refusal::DeadlinePassed { deadline: 0, at: 0 },
            lifecycle::Refusal::AwaitingReply {
                event: s(),
                exit: s(),
            },
            lifecycle::Refusal::PassRunning {
                state: s(),
                exit: s(),
            },
            lifecycle::Refusal::NotHolder {
                actor: s(),
                holder: None,
            },
            lifecycle::Refusal::LateBoundary {
                state: s(),
                event: s(),
                pass: 0,
            },
        ];
        for r in all {
            let n = refusal_name(&r);
            assert!(n.len() <= 32 && !n.contains(' '), "{n}");
        }
    }

    #[test_id(t39d0y2)]
    #[test]
    fn a_unit_variant_and_a_struct_variant_are_both_named() {
        let unit = serde_json::to_value(lifecycle::bead::BeadEventKind::Release).unwrap();
        let strukt =
            serde_json::to_value(lifecycle::bead::BeadEventKind::Submit { tip: "abc".into() })
                .unwrap();
        assert_eq!(kind_name(&unit), "Release");
        assert_eq!(kind_name(&strukt), "Submit");
    }
}

#[cfg(test)]
mod deadline_verb_tests {
    #[test_id(t3t5px3)]
    #[test]
    fn the_deadline_verb_reads_the_configured_victorialogs() {
        let logs = spira_otel::vlogs::fake::FakeLogs::start();
        let dir = testkit::TempDir::new("lc-deadline-verb");
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_VICTORIALOGS_URL", &logs.url())],
        );
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let (code, out) = spira_config::process::with_fresh(|| {
            crate::run_deadline("deadline-check", &["--ms".to_string(), "1000".to_string()])
        })
        .unwrap();
        assert_eq!(
            (code, logs.queries().len()),
            (crate::CANNOT_TELL, 1),
            "{out}"
        );
    }
}

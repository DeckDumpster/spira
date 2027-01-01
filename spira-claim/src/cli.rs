//! spira-claim's argument handling, as a library: [`dispatch`] is the binary's whole verb
//! table, and [`dispatch_in`] the same table reading its environment through a caller's
//! lookup, so a caller in another process (the sentinel) asks in-process with the
//! environment it would have handed a child. See DESIGN.md for the contract.

use crate::{
    counters, deadlock, escalation, events, rank, readiness, ready, reopen, store, unpoison,
};
use spira_config::fact_kind::FactKind;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;

use crate::decide::Thresholds;
use crate::verdicts;
use events::EventRow;
use rank::{EpicLookup, LifecycleRow, ReadyRow, Verdict};
pub use store::TickView;
use store::{Config, Store};

pub const USAGE: i32 = 1;
pub const CANNOT_TELL: i32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Outcome {
    fn ok(out: String) -> Self {
        Outcome {
            code: 0,
            out,
            err: String::new(),
        }
    }
    fn usage(msg: impl Into<String>) -> Self {
        Outcome {
            code: USAGE,
            out: String::new(),
            err: format!("spira-claim: {}\n{}", msg.into(), USAGE_TEXT),
        }
    }
    fn cannot_tell(msg: impl Into<String>) -> Self {
        Outcome {
            code: CANNOT_TELL,
            out: String::new(),
            err: format!("spira-claim: cannot tell: {}", msg.into()),
        }
    }
    /// A real error — never `CANNOT_TELL` (callers read that 2 as "no rune / nothing
    /// there", not "something is broken"): code 1, the message, no `USAGE_TEXT`. Per the
    /// Concierge's sp-hh599 decision (2026-10-05): `store::load_config`'s own failure is
    /// this, for every verb, not a per-verb "cannot tell".
    fn error(msg: impl Into<String>) -> Self {
        Outcome {
            code: 1,
            out: String::new(),
            err: format!("spira-claim: {}", msg.into()),
        }
    }
}

const USAGE_TEXT: &str = "usage: spira-claim attempts <bead> [--events F] [--json]
       spira-claim requeues <bead> [--events F] [--json]
       spira-claim epics [--ready F]                       (ready JSON on stdin by default)
       spira-claim select --rune NAME [--ready F] [--epics F] [--resumable F] [--top-tier|--count|--json]
                          [--blockers bd|machine] [--lifecycle F] [--blocker-records F] [--stack-max-depth N]
       spira-claim stack <bead> [--lifecycle F] [--blocker-records F] [--stack-max-depth N]
       spira-claim shared-exclude                                            (ready_shared_exclude)
       spira-claim ready-count <labels> [<exclude-labels>] [--json] [--express]          (ready_count; --json: the rows)
       spira-claim urgent [<rune>...]                                                  (claimable P0 and REWORK beads, less those only full-repository building runes take: id, priority, rework 0|1, express 0|1, tab-separated)
       spira-claim rune-exclude <rune> [own-exclusions]                    (rune_exclude; resolves $SPIRA_HOME in-process, $SPIRA_RUNES)
       spira-claim rune-ready <rune> [--json [--freshness]] [--express]                             (rune_ready; plus $SPIRA_READY_CACHE; --json: the rows themselves, never cached)
       spira-claim bulk-ready-by-rune [--no-publish]                       (bulk_ready_by_rune; the machine's claimable set)
       spira-claim republish-dependents --changed a,b                     (judge and publish the records waiting on or under them)
       spira-claim unpoison --bead ID [--bead ID...] --cause TEXT [--dry-run]
                            [--credit SLUG] [--actor NAME] [--poison-at N]   (the one writer: DESIGN.md §8)
       spira-claim deadlocked [--apply] --merge-status F [--actor NAME]     (§9; the caller does the git check)
       spira-claim write-event <bead> <event-type> [cause]                 (lib.sh _bump_write_event_try's one INSERT; wave 4.18)
       spira-claim count-events <bead> <event-type>                        (lib.sh _counter_events_query: raw COUNT(*), no exemption)
       spira-claim rejections <bead>                                       (JSON: how many times the bead was rejected, and the recorded detail)
       spira-claim lapse-record <bead> <quiet-s> <last-action> <tip>       (lib.sh write_lapse_record)
       spira-claim bead-metadata <bead> <key>                              (lib.sh bead_metadata)
       spira-claim thrash-streak-bump <bead> [tip] [note] [base]                (lib.sh thrash_streak_bump)
       spira-claim counter-label <bead> <prefix> <n>                      (lib.sh counter_label)
       spira-claim ask-clear <bead>                                        (lib.sh poison_asked_clear, retired; unpoison's own step 2)
       spira-claim reopen <bead> [<cause>] [<note>] [<suites>]             (lib.sh bead_reopen; wave 4.19; cause default unrecorded)
       spira-claim release <bead>                                         (lib.sh release_claim; wave 4.19)
       spira-claim deliberate-causes                                      (lib.sh _census_deliberate_reopen_causes; wave 4.19)
       spira-claim deliberate-exempt <cause>                              (lib.sh _census_reopen_admission_exempt; wave 4.19)
  common:     --timeout-s N (15)
  exit: 0 answered, 1 usage, 2 cannot tell (stdout empty); unpoison also 3 = a bead failed;
        stack also 3 = not claimable (its own JSON still names the reason);
        deadlocked also 3 = a candidate was refused or a lift did not verify;
        write-event also 1 = could not write (a no-op on an empty bead/event-type is 0);
        reopen also 1 = the lifecycle reopen/note each separately failed (refused);
        deliberate-exempt is a bare exit code (0 exempt, 1 not), no stdout;
        rune-ready also exits 2 (no rune in the runes) or 1 (query failed);
        a failed ready-count or rune-ready prints no number: stdout is empty, or
        {\"error\":\"<cause>\"} with --json";

/// Parsed flags and positionals. Flags listed in `BOOL_FLAGS` take no value.
struct Args {
    pos: Vec<String>,
    flags: BTreeMap<String, String>,
    /// Every (flag, value) in order, for the repeatable ones (`unpoison --bead`).
    all: Vec<(String, String)>,
}

const RUNE_READY_FLAGS: &[&str] = &[
    "--scope-label",
    "--noloop-label",
    "--json",
    "--express",
    "--freshness",
    "--dropped",
];

/// Whether `spira-claim <raw>` would get past argument parsing; only `rune-ready` is checked.
pub fn accepts(raw: &[String]) -> Result<(), String> {
    let verb = raw.first().map(String::as_str).unwrap_or("");
    let a = Args::parse(raw.get(1..).unwrap_or(&[]))?;
    match verb {
        "rune-ready" => a.check_known(RUNE_READY_FLAGS),
        _ => Err(format!("{verb}: verb not checked by accepts")),
    }
}

const BOOL_FLAGS: &[&str] = &[
    "--json",
    "--top-tier",
    "--count",
    "--dry-run",
    "--apply",
    "--express",
    "--dropped",
    "--no-publish",
];

impl Args {
    fn parse(raw: &[String]) -> Result<Args, String> {
        let mut pos = Vec::new();
        let mut flags = BTreeMap::new();
        let mut all = Vec::new();
        let mut i = 0;
        let mut only_pos = false;
        while i < raw.len() {
            let a = &raw[i];
            if only_pos || !a.starts_with("--") {
                pos.push(a.clone());
            } else if a == "--" {
                only_pos = true;
            } else if BOOL_FLAGS.contains(&a.as_str()) {
                flags.insert(a.clone(), "1".into());
            } else {
                let v = raw.get(i + 1).ok_or_else(|| format!("{a} needs a value"))?;
                flags.insert(a.clone(), v.clone());
                all.push((a.clone(), v.clone()));
                i += 1;
            }
            i += 1;
        }
        Ok(Args { pos, flags, all })
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.flags.get(k).map(String::as_str)
    }
    fn has(&self, k: &str) -> bool {
        self.flags.contains_key(k)
    }
    fn num(&self, k: &str, default: u32) -> Result<u32, String> {
        match self.get(k) {
            None => Ok(default),
            Some(v) => v
                .trim()
                .parse()
                .map_err(|_| format!("{k}: not a non-negative integer: {v:?}")),
        }
    }
    fn every(&self, k: &str) -> Vec<String> {
        self.all
            .iter()
            .filter(|(f, _)| f == k)
            .map(|(_, v)| v.clone())
            .collect()
    }
    fn check_known(&self, known: &[&str]) -> Result<(), String> {
        for k in self.flags.keys() {
            if !known.contains(&k.as_str()) && k != "--timeout-s" {
                return Err(format!("unknown flag {k}"));
            }
        }
        Ok(())
    }
}

/// Where rows come from: the store, or a file/stdin the caller supplied.
struct Env<'a> {
    stdin: &'a mut dyn Read,
    config: Config,
    /// The environment a child would have been handed: the caller's lookup in-process,
    /// this process's own variables from the binary.
    lookup: &'a dyn Fn(&str) -> Option<String>,
}

fn read_source(path: &str, stdin: &mut dyn Read) -> Result<String, String> {
    if path == "-" {
        let mut s = String::new();
        stdin
            .read_to_string(&mut s)
            .map_err(|e| format!("stdin: {e}"))?;
        Ok(s)
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
    }
}

fn store(a: &Args) -> Result<Store, String> {
    let t = a.num("--timeout-s", 15)?;
    Store::new(t as u64)
}

fn load_events(a: &Args, env: &mut Env, ids: &[String]) -> Result<Vec<EventRow>, Outcome> {
    match a.get("--events") {
        Some(p) => {
            let text = read_source(p, env.stdin).map_err(Outcome::cannot_tell)?;
            events::parse_rows(&text).map_err(Outcome::cannot_tell)
        }
        None => {
            let s = store(a).map_err(Outcome::usage)?;
            s.events(ids).map_err(Outcome::cannot_tell)
        }
    }
}

/// The verbs a dwarf or the sentinel asks on the critical path, many times a minute: a success
/// pushes no run metric, so the answer is not held for a network call.
fn is_hot_read(raw: &[String]) -> bool {
    matches!(
        raw.first().map(String::as_str),
        Some("rune-ready" | "ready-count" | "urgent")
    )
}

/// Whether the process discards its run metric instead of pushing it: a successful hot read.
pub fn discards_run_metric(raw: &[String], code: i32) -> bool {
    code == 0 && is_hot_read(raw)
}

/// Every verb, reading this process's own environment — the binary's entry point.
pub fn dispatch(raw: &[String], stdin: &mut dyn Read) -> Outcome {
    dispatch_in(raw, stdin, &|k| std::env::var(k).ok())
}

/// [`dispatch`] with every environment read (`SPIRA_READY_CACHE`, `SPIRA_POISON_AT`,
/// `SPIRA_POISON_ASKED`, `BEADS_ACTOR`, `SPIRA_DWARF`) answered by `env`, so an in-process
/// caller passes what it would have put in a child's environment.
pub fn dispatch_in(
    raw: &[String],
    stdin: &mut dyn Read,
    env: &dyn Fn(&str) -> Option<String>,
) -> Outcome {
    let lookup = env;
    let Some(verb) = raw.first() else {
        return Outcome::usage("missing verb");
    };
    let a = match Args::parse(&raw[1..]) {
        Ok(a) => a,
        Err(e) => return Outcome::usage(e),
    };
    let config = match store::load_config() {
        Ok(c) => c,
        Err(e) => {
            let cause = format!("config: {e}");
            let mut refused = Outcome::error(cause.as_str());
            if matches!(verb.as_str(), "ready-count" | "rune-ready") {
                refused.out = unanswered_out(&a, &cause);
            }
            return refused;
        }
    };
    let mut env = Env {
        stdin,
        config,
        lookup,
    };
    match verb.as_str() {
        "attempts" | "requeues" => cmd_count(verb, &a, &mut env),
        "epics" => cmd_epics(&a, &mut env),
        "select" => cmd_select(&a, &mut env),
        "stack" => cmd_stack(&a, &mut env),
        "shared-exclude" => cmd_shared_exclude(&a, &env),
        "ready-count" => cmd_ready_count(&a, &mut env),
        "urgent" => cmd_urgent(&a, &mut env),
        "rune-exclude" => cmd_rune_exclude(&a, &mut env),
        "rune-ready" => cmd_rune_ready(&a, &mut env),
        "bulk-ready-by-rune" => cmd_bulk_ready_by_rune(&a, &mut env),
        "republish-dependents" => cmd_republish_dependents(&a, &env),
        "unpoison" => cmd_unpoison(&a, &env),
        "deadlocked" => cmd_deadlocked(&a, &mut env),
        "write-event" => cmd_write_event(&a, &env),
        "count-events" => cmd_count_events(&a),
        "rejections" => cmd_rejections(&a),
        "lapse-record" => cmd_lapse_record(&a, &env),
        "bead-metadata" => cmd_bead_metadata(&a),
        "thrash-streak-bump" => cmd_thrash_streak_bump(&a),
        "counter-label" => cmd_counter_label(&a),
        "ask-clear" => cmd_ask_clear(&a, &env),
        "reopen" => cmd_reopen(&a, &env),
        "release" => cmd_release(&a, &env),
        "deliberate-causes" => cmd_deliberate_causes(&a),
        "deliberate-exempt" => cmd_deliberate_exempt(&a),
        "-h" | "--help" | "help" => Outcome::ok(format!("{USAGE_TEXT}\n")),
        other => Outcome::usage(format!("unknown verb {other}")),
    }
}

fn one_bead(a: &Args) -> Result<String, Outcome> {
    match a.pos.as_slice() {
        [b] if !b.is_empty() => Ok(b.clone()),
        _ => Err(Outcome::usage("expected exactly one <bead>")),
    }
}

fn cmd_count(verb: &str, a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&["--events", "--json"]) {
        return Outcome::usage(e);
    }
    let bead = match one_bead(a) {
        Ok(b) => b,
        Err(o) => return o,
    };
    let rows = match load_events(a, env, std::slice::from_ref(&bead)) {
        Ok(r) => r,
        Err(o) => return o,
    };
    let l = events::fold(&bead, &rows);
    if a.has("--json") {
        return Outcome::ok(format!("{}\n", serde_json::to_string_pretty(&l).unwrap()));
    }
    Outcome::ok(format!(
        "{}\n",
        if verb == "attempts" {
            l.attempts
        } else {
            l.requeues
        }
    ))
}

fn read_ready(a: &Args, env: &mut Env) -> Result<Vec<ReadyRow>, Outcome> {
    let text =
        read_source(a.get("--ready").unwrap_or("-"), env.stdin).map_err(Outcome::cannot_tell)?;
    rank::parse_ready(&text).map_err(Outcome::cannot_tell)
}

/// Zero bytes on stdin is a caller that piped nothing, not an empty queue (which is `[]`).
fn read_select_ready(a: &Args, env: &mut Env) -> Result<Vec<ReadyRow>, Outcome> {
    if a.has("--ready") {
        return read_ready(a, env);
    }
    let text = read_source("-", env.stdin).map_err(Outcome::cannot_tell)?;
    if text.trim().is_empty() {
        return Err(Outcome::cannot_tell("select: no ready set on stdin — pipe the rows of `spira-claim rune-ready <rune> --json`, or pass --ready F"));
    }
    rank::parse_ready(&text).map_err(Outcome::cannot_tell)
}

fn fetch_lookup(
    a: &Args,
    rows: &[ReadyRow],
    known: Option<&HashMap<String, LifecycleRow>>,
) -> Result<EpicLookup, Outcome> {
    if rank::parents(rows).is_empty() {
        return Ok(EpicLookup::default());
    }
    fetch_lookup_over(&store(a).map_err(Outcome::usage)?, rows, known)
}

fn fetch_lookup_over(
    s: &Store,
    rows: &[ReadyRow],
    known: Option<&HashMap<String, LifecycleRow>>,
) -> Result<EpicLookup, Outcome> {
    let parents = rank::parents(rows);
    let machine =
        |e: String| Outcome::cannot_tell(format!("epic lookup: {e} (the machine must answer)"));
    let mut epics = s.items_by_ids(&parents).map_err(machine)?;
    epics.retain(|e| e.issue_type.as_deref() == Some("epic"));
    let prio: BTreeMap<String, i64> = epics.iter().map(|e| (e.id.clone(), e.prio())).collect();
    let mut kids_of = Vec::new();
    for p in prio.keys() {
        kids_of.push((p.clone(), s.children(p).map_err(machine)?));
    }
    // A child's progress is its lifecycle row (never bd's status); a machine that cannot
    // answer is cannot-tell, and only the children's own rows are asked for.
    let mut lc = known.cloned().unwrap_or_default();
    let missing: Vec<String> = kids_of
        .iter()
        .flat_map(|(_, k)| k.iter().map(|c| c.id.clone()))
        .filter(|id| !lc.contains_key(id))
        .collect();
    lc.extend(s.lifecycle_of(&missing).map_err(|e| {
        Outcome::cannot_tell(format!(
            "epic lookup: lifecycle rows: {e} (the machine must answer)"
        ))
    })?);
    let started = kids_of
        .into_iter()
        .filter(|(_, kids)| rank::epic_started(kids, &lc))
        .map(|(p, _)| p)
        .collect();
    Ok(EpicLookup { prio, started })
}

fn cmd_epics(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&["--ready"]) {
        return Outcome::usage(e);
    }
    let rows = match read_ready(a, env) {
        Ok(r) => r,
        Err(o) => return o,
    };
    match fetch_lookup(a, &rows, None) {
        Ok(l) => Outcome::ok(format!("{}\n", serde_json::to_string(&l).unwrap())),
        Err(o) => o,
    }
}

fn cmd_select(a: &Args, env: &mut Env) -> Outcome {
    let known = [
        "--rune",
        "--ready",
        "--epics",
        "--resumable",
        "--top-tier",
        "--count",
        "--json",
        "--blockers",
        "--lifecycle",
        "--blocker-records",
        "--stack-max-depth",
    ];
    if let Err(e) = a.check_known(&known) {
        return Outcome::usage(e);
    }
    let Some(rune) = a
        .get("--rune")
        .filter(|f| !f.is_empty())
        .map(str::to_string)
    else {
        return Outcome::usage("select needs --rune <name>");
    };
    if !a.pos.is_empty() {
        return Outcome::usage(
            "select takes no positional arguments (the ready set comes on stdin or --ready)",
        );
    }
    if [a.has("--top-tier"), a.has("--count"), a.has("--json")]
        .iter()
        .filter(|x| **x)
        .count()
        > 1
    {
        return Outcome::usage("--top-tier, --count and --json are exclusive");
    }
    let machine = match a.get("--blockers").unwrap_or("bd") {
        "bd" => false,
        "machine" => true,
        v => return Outcome::usage(format!("--blockers takes bd or machine, not {v:?}")),
    };
    if let Err(e) = a.num("--stack-max-depth", env.config.stack_max_depth) {
        return Outcome::usage(e);
    }
    let mut rows = match read_select_ready(a, env) {
        Ok(r) => r,
        Err(o) => return o,
    };
    let mut machine_lc: Option<HashMap<String, LifecycleRow>> = None;
    let mut groups: Option<Groups> = None;
    if machine {
        let st = match store(a) {
            Ok(s) => s,
            Err(e) => return Outcome::usage(e),
        };
        match machine_filter(a, env, &st, &mut rows) {
            Ok((lc, g)) => {
                machine_lc = Some(lc);
                groups = g;
            }
            Err(o) => return o,
        }
    }

    if a.has("--count") {
        let n = rows
            .iter()
            .filter(|r| !matches!(r.issue_type.as_deref(), Some("epic") | Some("event")))
            .count();
        return Outcome::ok(format!("{n}\n"));
    }
    let lookup = match a.get("--epics") {
        Some(p) => match read_source(p, env.stdin).and_then(|t| rank::parse_lookup(&t)) {
            Ok(l) => l,
            Err(e) => return Outcome::cannot_tell(format!("{rune}: epic lookup: {e}")),
        },
        None => match fetch_lookup(a, &rows, machine_lc.as_ref()) {
            Ok(l) => l,
            Err(o) => return o,
        },
    };
    let rework: BTreeSet<String> = machine_lc
        .iter()
        .flat_map(|m| m.values())
        .filter(|r| {
            r.state == lifecycle::bead::BeadState::Rework && r.tip.is_some() && r.holds.is_empty()
        })
        .map(|r| r.bead_id.clone())
        .collect();
    let grouping = groups.as_ref().map(Groups::grouping);
    if a.has("--top-tier") {
        return Outcome::ok(
            rank::top_tier(&rows, &lookup, &rework, grouping.as_ref())
                .iter()
                .fold(String::new(), |mut s, l| {
                    s.push_str(l);
                    s.push('\n');
                    s
                }),
        );
    }
    let resumable = match a.get("--resumable") {
        Some(p) => match read_source(p, env.stdin) {
            Ok(t) => rank::parse_id_set(&t),
            Err(e) => return Outcome::cannot_tell(e),
        },
        None => BTreeSet::new(),
    };
    let ranked = rank::rank(&rows, &lookup, &resumable, &rework, grouping.as_ref());
    if a.has("--json") {
        return Outcome::ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&ranked).unwrap()
        ));
    }
    Outcome::ok(ranked.iter().fold(String::new(), |mut s, r| {
        s.push_str(&r.tsv());
        s.push('\n');
        s
    }))
}

/// The machine's claimability filter for `select --blockers machine`: keeps the claimable
/// `rows` and returns the lifecycle snapshot the ranking reads its REWORK set from.
fn machine_filter(
    a: &Args,
    env: &mut Env,
    st: &Store,
    rows: &mut Vec<rank::ReadyRow>,
) -> Result<(HashMap<String, LifecycleRow>, Option<Groups>), Outcome> {
    if a.get("--lifecycle").is_none() && a.get("--blocker-records").is_none() {
        let v = viewed(a, env, st).map_err(|e| {
            Outcome::cannot_tell(format!(
                "{}: claim view: {}",
                a.get("--rune").unwrap_or(""),
                first_line(&e)
            ))
        })?;
        let claimable: BTreeSet<&str> = v.rows.iter().map(|r| r.id.as_str()).collect();
        rows.retain(|r| claimable.contains(r.id.as_str()));
        rank::mark_express(rows, &v.express);
        return Ok((v.lifecycle, v.groups));
    }
    let rune = a.get("--rune").unwrap_or("");
    let stack_max = a
        .num("--stack-max-depth", env.config.stack_max_depth)
        .unwrap_or(env.config.stack_max_depth)
        .min(rank::STACK_CEILING);
    let mut ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    ids.extend(rank::all_blockers(rows));
    let lc_text = a.get("--lifecycle").map(|p| read_source(p, env.stdin));
    let lc_rows = match &lc_text {
        Some(t) => t.clone().and_then(|t| rank::parse_lifecycle(&t)),
        None => st.lifecycle_of(&ids),
    };
    let mut lc = match lc_rows {
        Ok(m) => m,
        Err(e) => {
            return Err(Outcome::cannot_tell(format!(
                "{rune}: lifecycle snapshot: {e} (the machine must answer)"
            )))
        }
    };
    rank::mark_stack_conflicts(&mut lc, std::path::Path::new(&env.config.run));
    match lc_text.map_or_else(
        || st.express_ids(),
        |t| t.and_then(|t| rank::express_ids(&t)),
    ) {
        Ok(e) => rank::mark_express(rows, &e),
        Err(e) => return Err(Outcome::cannot_tell(format!("{rune}: express set: {e}"))),
    }
    let wanted = rank::all_blockers(rows);
    let recs = match a.get("--blocker-records") {
        Some(p) => read_source(p, env.stdin).and_then(|t| rank::parse_ready(&t)),
        None if wanted.is_empty() => Ok(Vec::new()),
        None => st.items_by_ids(&wanted),
    };
    let bd = match recs {
        Ok(r) => rank::index_rows(r),
        Err(e) => {
            return Err(Outcome::cannot_tell(format!(
                "{rune}: blocker records: {e}"
            )))
        }
    };
    rows.retain(|r| {
        matches!(
            rank::claimable(
                r,
                &lc,
                &bd,
                rank::stack_cap(
                    r,
                    &env.config.incident_label,
                    &env.config.pilgrim_label,
                    &env.config.skuld_label,
                    stack_max
                )
            ),
            Verdict::Claimable { .. }
        )
    });
    retain_unstopped(rows, std::path::Path::new(&env.config.run));
    retain_unoccupied(rows, std::path::Path::new(&env.config.run));
    let fixture = a.get("--lifecycle").is_some();
    if let Err(e) = retain_uncarried(
        rows,
        &mut lc,
        (!fixture).then_some(st),
        &env.config.queue_dir,
    ) {
        return Err(Outcome::cannot_tell(format!("{rune}: integrations: {e}")));
    }
    Ok((lc, None))
}

/// `stack <bead>`: the same claimability rule `select --blockers machine` applies, but for
/// one already-known candidate and reporting the stack proposal — `{prereq: certified_tip}`
/// — a claim of it would carry, rather than a yes/no filtered out of a ready set. The one
/// caller is the dwarf crate, right after it wins the bd claim: the Claim event and the
/// worktree's own merged base both need the same map, so this is where it is computed once.
fn cmd_stack(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&["--lifecycle", "--blocker-records", "--stack-max-depth"]) {
        return Outcome::usage(e);
    }
    let bead = match one_bead(a) {
        Ok(b) => b,
        Err(o) => return o,
    };
    let stack_max = match a.num("--stack-max-depth", env.config.stack_max_depth) {
        Ok(n) => n.min(rank::STACK_CEILING),
        Err(e) => return Outcome::usage(e),
    };
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    stack_over(a, env, &st, bead, stack_max)
}

fn stack_over(a: &Args, env: &mut Env, st: &Store, bead: String, stack_max: u32) -> Outcome {
    let cand = match st.items_by_ids(std::slice::from_ref(&bead)) {
        Ok(rows) => match rows.into_iter().find(|r| r.id == bead) {
            Some(r) => r,
            None => return Outcome::cannot_tell(format!("{bead}: bd has no record")),
        },
        Err(e) => return Outcome::cannot_tell(format!("{bead}: {e}")),
    };
    let wanted = rank::blockers(&cand);
    let mut lc = {
        let lc_rows = match a.get("--lifecycle") {
            Some(p) => read_source(p, env.stdin).and_then(|t| rank::parse_lifecycle(&t)),
            None => {
                let mut ids = wanted.clone();
                ids.push(bead.clone());
                st.lifecycle_of(&ids)
            }
        };
        match lc_rows {
            Ok(m) => m,
            Err(e) => return Outcome::cannot_tell(format!("{bead}: lifecycle snapshot: {e}")),
        }
    };
    let recs = match a.get("--blocker-records") {
        Some(p) => read_source(p, env.stdin).and_then(|t| rank::parse_ready(&t)),
        None if wanted.is_empty() => Ok(Vec::new()),
        None => st.items_by_ids(&wanted),
    };
    rank::mark_stack_conflicts(&mut lc, std::path::Path::new(&env.config.run));
    let bd = match recs {
        Ok(r) => rank::index_rows(r),
        Err(e) => return Outcome::cannot_tell(format!("{bead}: blocker records: {e}")),
    };
    let mut one = vec![cand.clone()];
    let carried = match retain_uncarried(
        &mut one,
        &mut lc,
        a.get("--lifecycle").is_none().then_some(st),
        &env.config.queue_dir,
    ) {
        Ok(d) => d,
        Err(e) => return Outcome::cannot_tell(format!("{bead}: integrations: {e}")),
    };
    if let Some((_, carrier)) = carried.first() {
        let v = serde_json::json!({"claimable": false, "reason": "Carried", "carrier": carrier});
        return Outcome {
            code: 3,
            out: format!("{v}\n"),
            err: String::new(),
        };
    }
    match rank::stack_plan(
        &cand,
        &lc,
        &bd,
        rank::stack_cap(
            &cand,
            &env.config.incident_label,
            &env.config.pilgrim_label,
            &env.config.skuld_label,
            stack_max,
        ),
    ) {
        Ok((stack, depth)) => {
            let v = serde_json::json!({"claimable": true, "stack": stack, "stack_depth": depth, "stack_max_depth": stack_max});
            Outcome::ok(format!("{}\n", v))
        }
        Err(rank::Verdict::TooDeep { depth, max }) => {
            let v = serde_json::json!({"claimable": false, "reason": "TooDeep", "stack": {}, "stack_depth": depth, "stack_max_depth": max});
            Outcome {
                code: 3,
                out: format!("{v}\n"),
                err: String::new(),
            }
        }
        Err(v) => Outcome {
            code: 3,
            out: format!(
                "{}\n",
                serde_json::json!({"claimable": false, "reason": format!("{v:?}")})
            ),
            err: String::new(),
        },
    }
}

// =========================================================================================
// ready / claim (wave 4.25, sp-obhv6, row F): READY_ARGS, ready_count,
// rune_exclude, rune_ready, bulk_ready_by_rune. See ready.rs for the pure predicate
// logic and store.rs for the reads; this is env/flag wiring only, same split as the
// rest of this file.
// =========================================================================================

/// The harness home the runes live under: `SPIRA_HOME`, else `$SPIRA_RELEASE/spira` — the
/// sentinel's units carry only `SPIRA_RELEASE`. Neither set is an error, which every caller
/// keeps distinct from "no rune" (see `cmd_rune_ready`).
fn rune_home() -> Result<std::path::PathBuf, String> {
    spira_config::resolve::locate_home_for_process()
}

/// `flag` (a CLI override, kept only for tests that want to pin a label without a toml
/// fixture) if given and non-empty, else `env.config`'s own already-resolved value — the
/// ONE source of config (per Ryan 2026-10-05): `Config` (see store.rs) is the only reader
/// of `SPIRA_QUEUE_WAIT_LABEL`/`SPIRA_OPEN_CHILDREN_LABEL`/`SPIRA_SCOPE_LABEL`/
/// `SPIRA_NO_LOOP_LABEL`/`SPIRA_SUBMITTED_LABEL`, and it already refused at construction if any could not
/// resolve — no caller-side default survives here.
fn resolved_label(flag: Option<&str>, configured: &str) -> String {
    match flag {
        Some(v) if !v.is_empty() => v.to_string(),
        _ => configured.to_string(),
    }
}

fn no_loop_label(a: &Args, env: &Env) -> String {
    resolved_label(a.get("--noloop-label"), &env.config.no_loop_label)
}

fn scope_label(a: &Args, env: &Env) -> String {
    resolved_label(a.get("--scope-label"), &env.config.scope_label)
}

fn queue_wait_label(env: &Env) -> String {
    env.config.queue_wait_label.clone()
}

fn open_children_label(env: &Env) -> String {
    env.config.open_children_label.clone()
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

/// A count or ready set that could not be answered: never a number on stdout.
fn unanswered(a: &Args, verb: &str, code: i32, cause: &str) -> Outcome {
    Outcome {
        code,
        out: unanswered_out(a, cause),
        err: format!("spira-claim: {verb}: {cause}"),
    }
}

fn unanswered_out(a: &Args, cause: &str) -> String {
    if a.has("--json") {
        format!("{}\n", serde_json::json!({ "error": cause }))
    } else {
        String::new()
    }
}

/// `ready-count <labels> [<exclude-labels>]`: `ready_count` (lib.sh:459). A caller reads the
/// exit code first: a failed query is rc 1, with no number on stdout.
///
/// `--json` prints the counted rows instead: the one ready set for a reader that shows beads
/// rather than counts them, so nothing outside spira-claim asks bd for "ready" itself.
fn cmd_ready_count(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&["--scope-label", "--noloop-label", "--json", "--express"]) {
        return Outcome::usage(e);
    }
    if !(1..=2).contains(&a.pos.len()) {
        return Outcome::usage("ready-count needs <labels> [<exclude-labels>]");
    }
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return unanswered(a, "ready_count", 1, first_line(&e)),
    };
    ready_count_over(a, env, &st)
}

fn ready_count_over(a: &Args, env: &Env, st: &Store) -> Outcome {
    let labels = a.pos.first().map_or("", String::as_str);
    let exclude = a.pos.get(1).map_or("", String::as_str);
    if a.has("--json") {
        return ready_rows_json(a, env, st, labels, exclude);
    }
    match machine_claimable_shared(a, env, st) {
        Ok(rows) => Outcome::ok(
            ready::count_matching(&rows, &ready::split_csv(labels), &ready::split_csv(exclude))
                .to_string(),
        ),
        Err(e) => unanswered(a, "ready_count", 1, first_line(&e)),
    }
}

/// The partitions named by `urgent`'s positional runes and the home they were read from; empty
/// when none are named. A rune that is not in runes/ or whose predicate would widen is a
/// refusal, never skipped.
fn urgent_scope(a: &Args, env: &Env) -> Result<(std::path::PathBuf, Vec<ready::RunePart>), String> {
    if a.pos.is_empty() {
        return Ok(Default::default());
    }
    let home = rune_home()?;
    let mut parts = Vec::new();
    for f in &a.pos {
        if !spira_config::runes::runes_dir(&home)
            .join(format!("{f}.rune"))
            .is_file()
        {
            return Err(format!("no rune in runes: {f}"));
        }
        let p = spira_config::runes::rune_predicate(&home, f).map_err(|e| e.to_string())?;
        if p.labels.is_empty() {
            continue;
        }
        let exclude = partition_exclude(env, &home, f, &p.exclude_labels);
        parts.push(ready::RunePart {
            name: f.clone(),
            inc: ready::split_csv(&p.labels),
            exc: ready::split_csv(&exclude),
        });
    }
    if parts.is_empty() {
        return Err("none of the named runes has a claim partition".into());
    }
    Ok((home, parts))
}

/// `urgent [<rune>...]`: the claimable beads that outrank the lanes — P0, or in REWORK —
/// restricted to those claimable under one of the named runes' partitions when any are
/// named, less those only building runes of a full repository would take. A machine or a build
/// folder count that cannot answer is a refusal, never an empty list.
fn cmd_urgent(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&["--scope-label", "--noloop-label"]) {
        return Outcome::usage(e);
    }
    let fail = |e: String| Outcome {
        code: 1,
        out: String::new(),
        err: format!("spira-claim: urgent: {}", first_line(&e)),
    };
    match store(a).and_then(|st| urgent_over(a, env, &st)) {
        Ok(out) => Outcome::ok(out),
        Err(e) => fail(e),
    }
}

fn urgent_over(a: &Args, env: &Env, st: &Store) -> Result<String, String> {
    let (home, parts) = urgent_scope(a, env)?;
    let mut v = viewed(a, env, st)?;
    for p in &parts {
        let full = full_repo_labels(env, &home, &p.name)?;
        withhold_full(&mut v, &p.name, &full, &env.config.home_repo);
        withhold_short(&mut v, &p.name, &home, env)?;
    }
    let mut out = String::new();
    for r in v.rows.iter().filter(|r| !rank::is_container(r)) {
        if !parts.is_empty()
            && !parts.iter().any(|p| {
                v.runes
                    .get(&r.id)
                    .is_some_and(|taking| taking.contains(&p.name))
            })
        {
            continue;
        }
        let rw = v
            .lifecycle
            .get(&r.id)
            .is_some_and(|l| l.state == lifecycle::bead::BeadState::Rework);
        if r.prio() == 0 || rw {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\n",
                r.id,
                r.prio(),
                u8::from(rw),
                u8::from(v.express.contains(&r.id))
            ));
        }
    }
    Ok(out)
}

/// `ready-count --json`: [`machine_claimable_shared`]'s rows matching the labels. A machine that
/// cannot answer is a refusal, never an empty queue.
fn ready_rows_json(a: &Args, env: &Env, st: &Store, labels: &str, exclude: &str) -> Outcome {
    let rows = match machine_claimable_shared(a, env, st) {
        Ok(rows) => rows,
        Err(e) => return unanswered(a, "ready_count", 1, first_line(&e)),
    };
    let mine = ready::matching(&rows, &ready::split_csv(labels), &ready::split_csv(exclude));
    Outcome::ok(format!("{}\n", serde_json::to_string(&mine).unwrap()))
}

/// `spira_runes`'s roster, as a `Vec<String>` — `rune-exclude`/`rune-ready`/
/// `bulk-ready-by-rune` all need it. `SPIRA_RUNES` (`spira.runes`, a list) is the one
/// source of config now (per Ryan 2026-10-05): `env.config.runes`, read once at
/// construction — never the environment directly.
fn roster(home: &std::path::Path, runes: &str) -> Vec<String> {
    let ov = (!runes.is_empty()).then_some(runes);
    spira_config::runes::spira_runes(home, ov)
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// What `me` may not take right now: [`partition_exclude`], and the repositories it cannot start in.
fn rune_exclude_str(
    env: &Env,
    home: &std::path::Path,
    me: &str,
    own: &str,
) -> Result<String, String> {
    let mut out = partition_exclude(env, home, me, own);
    for label in full_repo_labels(env, home, me)? {
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&label);
    }
    Ok(out)
}

/// The `repo:<name>` of each repository a rune may not start in: one a dwarf refused to start in
/// because the registry resolves it to no checkout, and for a rune that leases a build folder
/// under the ceiling, each with none left. `Err` is never "none is full".
fn full_repo_labels(env: &Env, home: &std::path::Path, me: &str) -> Result<Vec<String>, String> {
    let mut labels: Vec<String> =
        spira_config::start_refusal::refused_repos(std::path::Path::new(&env.config.run))
            .into_iter()
            .map(|repo| format!("repo:{repo}"))
            .collect();
    labels.extend(full_build_labels(env, home, me)?);
    Ok(labels)
}

fn full_build_labels(env: &Env, home: &std::path::Path, me: &str) -> Result<Vec<String>, String> {
    let flag = |var| spira_config::runes::rune_get(home, me, var, "0") == "1";
    if !flag("RUNE_BUILDS") || flag("RUNE_REACTIVE") {
        return Ok(Vec::new());
    }
    let uncounted = |why: String| format!("{me}: build folders cannot be counted: {why}");
    let bases = spira_config::build_dir::parse_bases(&env.config.build_base);
    if bases.is_empty() {
        return Err(uncounted(format!(
            "{} names no directory",
            spira_config::build_dir::BASE_ENV
        )));
    }
    let full = spira_config::build_dir::full_repositories(&bases, env.config.build_ceiling)
        .map_err(|e| uncounted(e.to_string()))?;
    Ok(full
        .into_iter()
        .map(|repo| format!("repo:{repo}"))
        .collect())
}

/// Takes `rune` off every row of a repository in `full` (as [`full_repo_labels`] names them).
/// A row naming no repository builds in `home`.
fn withhold_full(view: &mut Viewed, rune: &str, full: &[String], home: &str) {
    let in_full = |r: &&rank::ReadyRow| {
        let repo = r
            .label_value("repo:")
            .filter(|repo| !repo.is_empty())
            .unwrap_or(home);
        full.iter().any(|l| l.strip_prefix("repo:") == Some(repo))
    };
    for r in view.rows.iter().filter(in_full) {
        let Some(taking) = view.runes.get_mut(&r.id) else {
            continue;
        };
        if taking.iter().any(|t| t == rune) {
            taking.retain(|t| t != rune);
            view.no_folder.insert(r.id.clone(), "build-folders-leased");
        }
    }
}

/// Takes `rune`, if it builds, off every row whose dwarf the lease would refuse for want of room.
fn withhold_short(
    view: &mut Viewed,
    rune: &str,
    home: &std::path::Path,
    env: &Env,
) -> Result<(), String> {
    if spira_config::runes::rune_get(home, rune, "RUNE_BUILDS", "0") != "1" {
        return Ok(());
    }
    let bases = spira_config::build_dir::parse_bases(&env.config.build_base);
    let mut asked = BTreeMap::new();
    for r in &view.rows {
        let Some(taking) = view.runes.get_mut(&r.id) else {
            continue;
        };
        if !taking.iter().any(|t| t == rune) {
            continue;
        }
        let repo = r
            .label_value("repo:")
            .filter(|repo| !repo.is_empty())
            .unwrap_or(&env.config.home_repo);
        let short = match asked.get(repo) {
            Some(short) => *short,
            None => {
                let short = spira_config::build_dir::refused_for_room(&bases, repo)
                    .map_err(|e| format!("{rune}: build folders cannot be counted: {e}"))?;
                asked.insert(repo.to_string(), short);
                short
            }
        };
        if short {
            taking.retain(|t| t != rune);
            view.no_folder.insert(r.id.clone(), "build-disk-short");
        }
    }
    Ok(())
}

/// The shared and per-rune exclusions that decide which rune a bead belongs to.
fn partition_exclude(env: &Env, home: &std::path::Path, me: &str, own: &str) -> String {
    let shared = ready::shared_exclude(&queue_wait_label(env), &open_children_label(env));
    ready::rune_exclude(me, own, &roster(home, &env.config.runes), &shared)
}

/// `rune-exclude <rune> [own-exclusions]`: `rune_exclude` (lib.sh:666).
fn cmd_rune_exclude(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let me = match a.pos.first() {
        Some(m) if !m.is_empty() => m.clone(),
        _ => return Outcome::usage("rune-exclude needs <rune> [own-exclusions]"),
    };
    let own = a.pos.get(1).map(String::as_str).unwrap_or("");
    let home = match rune_home() {
        Ok(h) => h,
        Err(e) => return Outcome::cannot_tell(format!("rune-exclude: {e}")),
    };
    match rune_exclude_str(env, &home, &me, own) {
        Ok(x) => Outcome::ok(x),
        Err(e) => Outcome::cannot_tell(format!("rune-exclude: {e}")),
    }
}

/// `shared-exclude`: `ready_shared_exclude` (lib.sh:652) — the four labels every "is this
/// claimable" predicate excludes regardless of caller. `rune_exclude`/`rune-exclude`
/// folds this in already; this verb exists only because `test-dispatch-open-children.sh`
/// calls `ready_shared_exclude` directly, not through `rune_exclude`.
fn cmd_shared_exclude(a: &Args, env: &Env) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    Outcome::ok(ready::shared_exclude(
        &queue_wait_label(env),
        &open_children_label(env),
    ))
}

/// `SPIRA_READY_CACHE`'s own lookup (`awk -v f="$f" '$1==f{print $2} END{...}'`): the
/// first matching line's second field, or 0 when the rune has no line at all — never an
/// error, because sentinel's `export_ready_cache` never writes an empty-but-existing file
/// for a nonempty roster.
fn ready_cache_lookup(text: &str, me: &str) -> u64 {
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next() == Some(me) {
            return it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    0
}

/// One claim-view read, taken whole: the claimable rows with their content, the runes that
/// would take each, the lifecycle rows they were judged from and the express ids among them.
struct Viewed {
    /// Each row the view calls claimable or out of scope, with whether any rune takes it;
    /// `None` when a row's content could not be read.
    labelled: Option<Vec<(rank::ReadyRow, bool)>>,
    rows: Vec<rank::ReadyRow>,
    runes: HashMap<String, Vec<String>>,
    lifecycle: HashMap<String, LifecycleRow>,
    express: BTreeSet<String>,
    ready_since: HashMap<String, i64>,
    /// The REWORK beads the claim path left out, with the rule that did it.
    dropped: Vec<Dropped>,
    /// The rows a rune was taken off for want of a build folder, and the rule that did.
    no_folder: BTreeMap<String, &'static str>,
    /// The operator's order of groups, with the parents' content its rules read; with no bias, none.
    groups: Option<Groups>,
}

/// What the groups of a bias are decided from.
#[derive(Debug, Clone)]
struct Groups {
    rules: Vec<String>,
    parents: BTreeMap<String, rank::ReadyRow>,
    repair_labels: Vec<String>,
}

impl Groups {
    fn grouping(&self) -> rank::Grouping<'_> {
        rank::Grouping {
            rules: &self.rules,
            parents: &self.parents,
            repair_labels: &self.repair_labels,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct Dropped {
    id: String,
    rule: String,
}

fn dropped_by(ids: impl IntoIterator<Item = String>, rule: &str) -> Vec<Dropped> {
    ids.into_iter()
        .map(|id| Dropped {
            id,
            rule: rule.to_string(),
        })
        .collect()
}

/// Each row nothing but its labels could keep from a claim, with whether a rune takes it;
/// `None` when one's content could not be read.
fn labelled_rows(
    view: &[crate::store::ViewRow],
    run: &std::path::Path,
) -> Option<Vec<(rank::ReadyRow, bool)>> {
    let mut rows = Vec::new();
    let mut taken = BTreeSet::new();
    for v in view.iter().filter(|v| {
        v.verdict == verdicts::Kind::Claimable
            || (v.verdict == verdicts::Kind::OutOfScope && v.ready_but_for_scope)
    }) {
        if let Some(row) = v.content.as_ref().ok()? {
            if !v.runes.is_empty() {
                taken.insert(row.id.clone());
            }
            rows.push(row.clone());
        }
    }
    retain_unstopped(&mut rows, run);
    retain_unoccupied(&mut rows, run);
    Some(
        rows.into_iter()
            .map(|r| {
                let has_rune = taken.contains(&r.id);
                (r, has_rune)
            })
            .collect(),
    )
}

/// What the claim view says is claimable now, asked of the control store when it is read; the
/// content rows are fetched only for those, for ranking. An unreadable view is the read's error:
/// nothing here judges in its place.
fn viewed(a: &Args, env: &Env, st: &Store) -> Result<Viewed, String> {
    let crate::store::ClaimView {
        rows: view,
        bias,
        parents,
    } = st.claim_view()?;
    let (scope, no_loop) = (scope_label(a, env), no_loop_label(a, env));
    let labelled = labelled_rows(&view, std::path::Path::new(&env.config.run));
    let mut rows: Vec<rank::ReadyRow> = Vec::new();
    for v in view
        .iter()
        .filter(|v| v.verdict == verdicts::Kind::Claimable)
    {
        if let Some(content) = v
            .content
            .clone()
            .map_err(|why| format!("spira-lc claimable: {} carried no content: {why}", v.id))?
        {
            rows.push(content);
        }
    }
    let mut dropped: Vec<Dropped> = view
        .iter()
        .filter(|v| {
            v.verdict != verdicts::Kind::Claimable
                && v.lifecycle.state == lifecycle::bead::BeadState::Rework
        })
        .map(|v| Dropped {
            id: v.id.clone(),
            rule: kind_word(v.verdict),
        })
        .collect();
    let (mut out_of_scope, mut unscoped) = (Vec::new(), Vec::new());
    for r in std::mem::take(&mut rows) {
        if ready::in_scope(&r, &scope, &no_loop) {
            unscoped.push(r)
        } else {
            out_of_scope.push(r.id)
        }
    }
    rows = unscoped;
    let is_rework = |id: &String| {
        view.iter()
            .any(|v| &v.id == id && v.lifecycle.state == lifecycle::bead::BeadState::Rework)
    };
    dropped.extend(dropped_by(
        out_of_scope.into_iter().filter(is_rework),
        "out-of-scope",
    ));
    let stopped = retain_unstopped(&mut rows, std::path::Path::new(&env.config.run));
    dropped.extend(dropped_by(stopped.into_iter().filter(is_rework), "stopped"));
    let occupied = retain_unoccupied(&mut rows, std::path::Path::new(&env.config.run));
    dropped.extend(dropped_by(
        occupied.into_iter().filter(is_rework),
        "occupied",
    ));
    rows.sort_by(|x, y| x.id.cmp(&y.id));
    let express = view
        .iter()
        .filter(|v| v.express)
        .map(|v| v.id.clone())
        .collect();
    let runes = view
        .iter()
        .map(|v| (v.id.clone(), v.runes.clone()))
        .collect();
    let ready_since = view
        .iter()
        .filter_map(|v| Some((v.id.clone(), v.ready_since?)))
        .collect();
    let lifecycle = view.into_iter().map(|v| (v.id, v.lifecycle)).collect();
    let groups = match bias {
        Some(b) => Some(Groups {
            rules: b.rules,
            parents,
            repair_labels: env.config.repair_labels.get().map_err(|why| {
                format!("a bias is set and its repair labels cannot be read: {why}")
            })?,
        }),
        None => None,
    };
    Ok(Viewed {
        labelled,
        rows,
        runes,
        lifecycle,
        express,
        ready_since,
        dropped,
        no_folder: BTreeMap::new(),
        groups,
    })
}

/// The claimable rows by the claim view, only the express ones when `--express` is given.
fn claimable_over(a: &Args, env: &Env, st: &Store) -> Result<Viewed, String> {
    let mut v = viewed(a, env, st)?;
    if a.has("--express") {
        let express = &v.express;
        v.rows.retain(|r| express.contains(&r.id));
    }
    Ok(v)
}

/// [`machine_claimable`] with the verdict of every READY/REWORK row it judged. `publish`
/// is the dispatcher's alone: a reader that publishes pays a live-set read and a group commit.
fn machine_judged(
    a: &Args,
    env: &Env,
    st: &Store,
    publish: bool,
) -> Result<(Vec<rank::ReadyRow>, Vec<verdicts::Entry>), String> {
    let (rows, entries) = judge_rows(a, env, st, None, publish)?;
    let express = if a.has("--express") {
        Some(st.express_ids()?)
    } else {
        None
    };
    Ok((
        rows.into_iter()
            .filter(|r| express.as_ref().is_none_or(|e| e.contains(&r.id)))
            .collect(),
        entries,
    ))
}

/// The counting readers' rows (`ready-count`): what the claim view lists as claimable.
fn machine_claimable_shared(
    a: &Args,
    env: &Env,
    st: &Store,
) -> Result<Vec<rank::ReadyRow>, String> {
    claimable_over(a, env, st).map(|v| v.rows)
}

/// The dispatcher's one computation: the claimable rows, and a verdict for every READY/REWORK
/// row the content store could describe. The rows are derived from the verdicts, so what is
/// published and what is claimed cannot diverge. Only a `publish` pass writes readiness.
/// `only` narrows the pass to those records: the claimable rows, the verdicts and what is published.
fn judge_rows(
    a: &Args,
    env: &Env,
    st: &Store,
    only: Option<&BTreeSet<String>>,
    publish: bool,
) -> Result<(Vec<rank::ReadyRow>, Vec<verdicts::Entry>), String> {
    use verdicts::Kind;
    let mut lc = st.lifecycle_in_states(&["READY", "REWORK"])?;
    if let Some(only) = only {
        lc.retain(|id, _| only.contains(id));
    }
    let ids = ready::lifecycle_ready_ids(&lc);
    let want: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    let mut entries: Vec<verdicts::Entry> = lc
        .values()
        .filter(|r| !want.contains(r.bead_id.as_str()))
        .map(|r| {
            entry(
                &r.bead_id,
                if r.holds
                    .iter()
                    .any(|h| *h != lifecycle::bead::HoldKind::Wait)
                {
                    Kind::Held
                } else {
                    Kind::Snoozed
                },
                None,
            )
        })
        .collect();
    let mut rows = if ids.is_empty() {
        Vec::new()
    } else {
        st.items_by_ids(&ids)?
    };
    let mut bd = rank::index_rows(rows.clone());
    let (scope, no_loop) = (scope_label(a, env), no_loop_label(a, env));
    rows.retain(|r| want.contains(r.id.as_str()));
    let (rows, out_of_scope): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|r| ready::in_scope(r, &scope, &no_loop));
    entries.extend(
        out_of_scope
            .iter()
            .map(|r| entry(&r.id, Kind::OutOfScope, None)),
    );
    let wanted = rank::all_blockers(&rows);
    let blocker_rows: Vec<String> = wanted
        .iter()
        .filter(|b| !lc.contains_key(*b))
        .cloned()
        .collect();
    lc.extend(st.lifecycle_of(&blocker_rows)?);
    // rank::claimable reads a blocker's bd row only when it has no lifecycle row or is
    // CERTIFIED/IN_DELIVERY (stacking); every other state is decided by the lifecycle alone.
    let missing: Vec<String> = wanted
        .iter()
        .filter(|b| !bd.contains_key(*b))
        .filter(|b| {
            lc.get(*b).is_none_or(|r| {
                matches!(
                    r.state,
                    lifecycle::bead::BeadState::Certified | lifecycle::bead::BeadState::InDelivery
                )
            })
        })
        .cloned()
        .collect();
    if !missing.is_empty() {
        bd.extend(rank::index_rows(st.items_by_ids(&missing)?));
    }
    rank::mark_stack_conflicts(&mut lc, std::path::Path::new(&env.config.run));
    let stack_max = env.config.stack_max_depth.min(rank::STACK_CEILING);
    let mut claimable = Vec::new();
    for r in rows {
        let (kind, blocker) = match rank::claimable(
            &r,
            &lc,
            &bd,
            rank::stack_cap(
                &r,
                &env.config.incident_label,
                &env.config.pilgrim_label,
                &env.config.skuld_label,
                stack_max,
            ),
        ) {
            Verdict::Claimable { .. } => {
                claimable.push(r);
                continue;
            }
            Verdict::Held(_) => (Kind::Held, None),
            Verdict::Snoozed(_) => (Kind::Snoozed, None),
            Verdict::Blocked(b) => (Kind::Blocked, Some(b)),
            Verdict::TooDeep { .. } => (Kind::TooDeep, None),
            Verdict::StackUnchanged => (Kind::StackUnchanged, None),
            Verdict::TakenOver => (Kind::TakenOver, None),
            Verdict::NoOwnRow | Verdict::OwnState(_) => continue,
        };
        entries.push(entry(&r.id, kind, blocker));
    }
    entries.extend(
        retain_unstopped(&mut claimable, std::path::Path::new(&env.config.run))
            .iter()
            .map(|id| entry(id, Kind::Stopped, None)),
    );
    entries.extend(
        retain_unoccupied(&mut claimable, std::path::Path::new(&env.config.run))
            .iter()
            .map(|id| entry(id, Kind::Occupied, None)),
    );
    let carried = retain_uncarried(&mut claimable, &mut lc, Some(st), &env.config.queue_dir)?;
    entries.extend(
        carried
            .into_iter()
            .map(|(id, carrier)| entry(&id, Kind::Carried, Some(carrier))),
    );
    entries.extend(
        claimable
            .iter()
            .map(|r| entry(&r.id, Kind::Claimable, None)),
    );
    if publish && env.config.control_store {
        match publish_readiness(st, &entries, only) {
            Ok(()) => {
                if let Err(e) = st.settle_readiness_alert() {
                    eprintln!("spira-claim: readiness alert not cleared: {e}");
                }
            }
            Err(e) => {
                eprintln!("spira-claim: readiness not published: {e}");
                spira_otel::metrics::process::event("readiness_publish_refused", &[]);
                if let Err(page) = st.alert_readiness_refused(&e) {
                    eprintln!("spira-claim: readiness refusal not paged: {page}");
                }
            }
        }
    }
    Ok((claimable, entries))
}

/// Judges every live record, whatever its state, and publishes the pass to the control store.
/// The watermark is read before the rows it stamps.
fn publish_readiness(
    st: &Store,
    entries: &[verdicts::Entry],
    only: Option<&BTreeSet<String>>,
) -> Result<(), String> {
    let watermark = st.planning_watermark()?.to_string();
    let mut lc = st.lifecycle_in_states(&readiness::LIVE_STATES)?;
    if let Some(only) = only {
        lc.retain(|id, _| only.contains(id));
    }
    let mut live: Vec<String> = lc.keys().cloned().collect();
    // The held view keys an answer by its argv: ids in map order would never ask it twice alike.
    live.sort();
    let bd = rank::index_rows(st.items_by_ids(&live)?);
    let blockers: Vec<String> = rank::all_blockers(&bd.values().cloned().collect::<Vec<_>>())
        .into_iter()
        .filter(|b| !lc.contains_key(b))
        .collect();
    lc.extend(st.lifecycle_of(&blockers)?);
    let records: Vec<&rank::LifecycleRow> = live.iter().filter_map(|id| lc.get(id)).collect();
    let body = readiness::payload(
        &records,
        &lc,
        &bd,
        entries,
        &verdicts::stamp(ready::now_epoch()),
        Some(&watermark),
    );
    st.lc_publish_readiness(&body)
}

fn entry(id: &str, verdict: verdicts::Kind, blocker: Option<String>) -> verdicts::Entry {
    verdicts::Entry {
        id: id.to_string(),
        verdict,
        blocker,
    }
}

/// Drops the members of an open integration: the integration is claimed and merges them, so
/// a separate rebase of one is work the merge redoes. `st` fetches the integrations' own rows
/// when `lc` lacks them; without it a missing row reads as open.
fn retain_uncarried(
    rows: &mut Vec<rank::ReadyRow>,
    lc: &mut std::collections::HashMap<String, rank::LifecycleRow>,
    st: Option<&Store>,
    queue_dir: &str,
) -> Result<Vec<(String, String)>, String> {
    let ints = rank::load_integrations(std::path::Path::new(queue_dir), rows);
    if let Some(st) = st {
        let missing: Vec<String> = rank::integration_ids(&ints)
            .into_iter()
            .filter(|i| !lc.contains_key(i))
            .collect();
        lc.extend(st.lifecycle_of(&missing)?);
    }
    let mut dropped = Vec::new();
    rows.retain(|r| match rank::carrier(&r.id, &ints, lc) {
        Some(c) => {
            dropped.push((r.id.clone(), c.to_string()));
            false
        }
        None => true,
    });
    Ok(dropped)
}

/// Drops the beads a scoped stop keeps unclaimed: a reserved bead, and any bead of a repo
/// whose claims lane is stopped. Returns the ids dropped.
fn retain_unstopped(rows: &mut Vec<rank::ReadyRow>, run: &std::path::Path) -> Vec<String> {
    let reserved = spira_config::scoped_stop::reserved_ids(run);
    let mut dropped = Vec::new();
    rows.retain(|r| {
        let stopped = reserved.contains(&r.id)
            || r.label_value("repo:").is_some_and(|repo| {
                spira_config::scoped_stop::stop_for(run, repo, "claims").is_some()
            });
        if stopped {
            dropped.push(r.id.clone());
        }
        !stopped
    });
    dropped
}

fn occupied(run: &std::path::Path, id: &str) -> bool {
    let tree = run.join("worktree").join(id);
    tree.is_dir()
        && (hel::reap::holder_alive(run, id)
            || std::fs::symlink_metadata(tree.join(hel::terminal::KEEP_MARKER)).is_ok())
}

/// Which of `ids` have an occupied worktree under `run` (see [`retain_unoccupied`]), for a
/// caller that must notice it changing. It looks at no other worktree.
pub fn occupied_worktrees(run: &std::path::Path, ids: &[String]) -> BTreeSet<String> {
    ids.iter().filter(|id| occupied(run, id)).cloned().collect()
}

/// Drops the beads whose worktree is occupied: a live holder record or a keep marker. A claim
/// would put two sessions in one checkout. Returns the ids dropped.
fn retain_unoccupied(rows: &mut Vec<rank::ReadyRow>, run: &std::path::Path) -> Vec<String> {
    let mut dropped = Vec::new();
    rows.retain(|r| {
        let occ = occupied(run, &r.id);
        if occ {
            dropped.push(r.id.clone());
        }
        !occ
    });
    dropped
}

fn dropped_json(mine: &[&rank::ReadyRow], dropped: &[Dropped]) -> serde_json::Value {
    serde_json::json!({ "rows": mine, "dropped": dropped })
}

fn kind_word(k: verdicts::Kind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// The claimable rows the claim view says `rune` would take, bd's deferral aside, and for each
/// REWORK row the claim path leaves out, the rule that did.
fn taken_split<'a>(view: &'a Viewed, rune: &str) -> (Vec<&'a rank::ReadyRow>, Vec<Dropped>) {
    let now = ready::now_epoch();
    let mut dropped = view.dropped.clone();
    let mut mine = Vec::new();
    for r in &view.rows {
        let rule = if ready::is_deferred(r, now) {
            "deferred"
        } else if let Some(rule) = view.no_folder.get(&r.id) {
            rule
        } else if !view
            .runes
            .get(&r.id)
            .is_some_and(|taking| taking.iter().any(|t| t == rune))
        {
            "not-taken"
        } else {
            mine.push(r);
            continue;
        };
        if view
            .lifecycle
            .get(&r.id)
            .is_some_and(|l| l.state == lifecycle::bead::BeadState::Rework)
        {
            dropped.push(Dropped {
                id: r.id.clone(),
                rule: rule.to_string(),
            });
        }
    }
    (mine, dropped)
}

/// `rune-ready <rune>`: `rune_ready` (lib.sh:693). Exit code names which of FOUR things
/// happened (sp-3ntca; widened by sp-hh599, then sp-xsnid): 2 = no such rune file — the
/// ONE outcome a resolved runes was actually consulted and came back empty, the only rc
/// `sentinel::call::rune_ready` may map to `ReadyAnswer::NoRune`; 1 = "could not
/// evaluate" — the runes was never reached at all (SPIRA_HOME itself would not resolve)
/// OR the file exists but the query failed; 3 = the rune's OWN predicate would WIDEN
/// rather than narrow (a bare config reference `RUNE_LABELS`/`RUNE_EXCLUDE_LABELS` uses
/// resolved empty — sp-xsnid's own bug: `ops`/`spike`/`builder` all read `234`, the WHOLE
/// ready queue, because `$SPIRA_INCIDENT_LABEL`/`$SPIRA_SPIKE_LABEL`/`$SPIRA_PLAN_LABEL`
/// resolved empty under the sentinel unit's own bare environment); 0 = a real count, zero
/// included. law-a-control-that-cannot-check-must-refuse: an rc that means "could not
/// evaluate" (1) or "would widen" (3) must never collapse into "no rune" (2) — both
/// bugs this bead's own two parts fixed were exactly that collapse. A caller reads the exit
/// code first: only rc 0 puts a number on stdout.
///
/// DROPPED DELIBERATELY: nothing. `SPIRA_READY_CACHE` (sentinel's `export_ready_cache`,
/// still live — it sets this for the bash child it shells into for unported dispatch
/// logic) is kept; it is read straight from the environment because it is a per-pass
/// signal file path, not a config key, and sentinel genuinely exports it. ITS OWN COUNTS
/// come from `ctx.runes` (sentinel's probe script, a REAL `bash -c '. conf.sh; ...'`
/// subshell where every label IS exported — sp-xsnid's "the sentinel's own lane count
/// already said ops has 25" is this fast path, already correct, untouched here), so a
/// cache hit skips [`spira_config::runes::rune_predicate`] entirely, on purpose.
///
/// `--json` prints the counted rows instead of their number: a dwarf's ready set, so what it
/// claims from is what the sentinel called it for. With `--freshness` it prints
/// `{freshness, rows}` instead, `freshness` naming the planning watermark and judgement time
/// which is `null`: the claim view is answered when it is read and has no age.
fn cmd_rune_ready(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(RUNE_READY_FLAGS) {
        return Outcome::usage(e);
    }
    let me = match a.pos.first() {
        Some(m) if !m.is_empty() => m.clone(),
        _ => return Outcome::usage("rune-ready needs <rune>"),
    };
    let home = match rune_home() {
        // rc 1, NEVER 2: the runes was never reached, so this is "could not evaluate",
        // not "no rune in the runes" — see this function's own doc above.
        Ok(h) => h,
        Err(e) => return unanswered(a, "rune_ready", 1, &e),
    };
    let file = spira_config::runes::runes_dir(&home).join(format!("{me}.rune"));
    if !file.is_file() {
        return unanswered(
            a,
            "rune_ready",
            2,
            &format!("no rune in the runes: {}", file.display()),
        );
    }
    rune_ready_over(a, env, &home, &me, &|| store(a))
}

/// [`cmd_rune_ready`] past the rune's own file, over the store `open` gives.
fn rune_ready_over(
    a: &Args,
    env: &Env,
    home: &std::path::Path,
    me: &str,
    open: &dyn Fn() -> Result<Store, String>,
) -> Outcome {
    let json = a.has("--json");
    if let Some(cache) = (env.lookup)("SPIRA_READY_CACHE") {
        if !cache.is_empty() && !json && !a.has("--express") {
            if let Ok(text) = std::fs::read_to_string(&cache) {
                return Outcome::ok(ready_cache_lookup(&text, me).to_string());
            }
        }
    }
    // rc 3, NEVER 2 or an empty-string widen: see this function's own doc above.
    if let Err(e) = spira_config::runes::rune_predicate(home, me) {
        return unanswered(a, "rune_ready", 3, &e.to_string());
    }
    let full = match full_repo_labels(env, home, me) {
        Ok(f) => f,
        Err(e) => return unanswered(a, "rune_ready", 1, &e),
    };
    let view = match open()
        .and_then(|st| claimable_over(a, env, &st))
        .and_then(|mut v| {
            withhold_full(&mut v, me, &full, &env.config.home_repo);
            withhold_short(&mut v, me, home, env)?;
            Ok(v)
        }) {
        Ok(v) => v,
        Err(e) => return unanswered(a, "rune_ready", 1, first_line(&e)),
    };
    let (mine, dropped) = taken_split(&view, me);
    if json && a.has("--freshness") {
        return Outcome::ok(format!(
            "{}\n",
            serde_json::json!({ "freshness": serde_json::Value::Null, "rows": mine, "dropped": a.has("--dropped").then_some(&dropped) })
        ));
    }
    if json && a.has("--dropped") {
        return Outcome::ok(format!("{}\n", dropped_json(&mine, &dropped)));
    }
    if json {
        return Outcome::ok(format!("{}\n", serde_json::to_string(&mine).unwrap()));
    }
    Outcome::ok(mine.len().to_string())
}

/// `bulk-ready-by-rune`'s answer.
#[derive(Debug, Default)]
pub struct ReadyByRune {
    /// `<rune> <n>` lines, a rune with ready work followed by since when its oldest has waited
    /// (`-`: unread) and each ready bead's rank, best first, as `<express><rework><repair>:<priority>`
    /// (none when the ranks are unread); empty when no rune has a claim partition.
    pub lines: String,
    pub warnings: Vec<String>,
}

/// `bulk-ready-by-rune` over this process's own config, for a caller that links this crate.
pub fn bulk_ready_by_rune() -> Result<ReadyByRune, String> {
    let config = store::load_config().map_err(|e| format!("config: {e}"))?;
    let env = Env {
        stdin: &mut std::io::empty(),
        config,
        lookup: &|k| std::env::var(k).ok(),
    };
    let a = Args::parse(&[])?;
    ready_by_rune(&a, &env)
}

fn ready_by_rune(a: &Args, env: &Env) -> Result<ReadyByRune, String> {
    let sink = spira_config::process::metrics_sink("spira-claim");
    ready_by_rune_over(a, env, &sink, &|| store(a))
}

/// The former ready-bucket script's bucketing ([`ready::bucket_ranked`]) over the claim view.
fn ready_by_rune_over(
    a: &Args,
    env: &Env,
    sink: &spira_otel::metrics::MetricsSink,
    open: &dyn Fn() -> Result<Store, String>,
) -> Result<ReadyByRune, String> {
    let home = rune_home()?;
    let mut parts = Vec::new();
    let mut warnings = Vec::new();
    let mut full = Vec::new();
    for f in roster(&home, &env.config.runes) {
        // sp-xsnid: a rune whose predicate would WIDEN (a bare config reference resolved
        // empty) is skipped exactly like a declared-empty one — `bulk_ready_by_rune`'s
        // own `[ -n "$inc" ] || continue` already never widened on an empty label, only
        // undercounted it, which is the safe direction — but it is LOUD here, never
        // silent, because undercounting a real incident/spike partition is a real defect
        // worth seeing even though it is not the dangerous one.
        let predicate = match spira_config::runes::rune_predicate(&home, &f) {
            Ok(p) => p,
            Err(e) => {
                warnings.push(e.to_string());
                continue;
            }
        };
        if predicate.labels.is_empty() {
            continue; // bulk_ready_by_rune's own `[ -n "$inc" ] || continue`
        }
        // sp-85p8t: the SAME exclusion `rune-ready` and a dwarf's `select` apply (own,
        // shared incl. open-children, and every other rune's `rune:<name>`) — counting with
        // the bare own list let the sentinel call builders for epics with open children
        // that no builder could claim (56 calls in 10 minutes, each "nothing ready").
        // A rune with no line reads as "cannot tell", never as a count of nothing full.
        match full_repo_labels(env, &home, &f) {
            Ok(labels) => full.push((f.clone(), labels)),
            Err(e) => {
                warnings.push(e);
                continue;
            }
        }
        let exc = partition_exclude(env, &home, &f, &predicate.exclude_labels);
        parts.push(ready::RunePart {
            name: f,
            inc: ready::split_csv(&predicate.labels),
            exc: ready::split_csv(&exc),
        });
    }
    if parts.is_empty() {
        return Ok(ReadyByRune {
            lines: String::new(),
            warnings,
        });
    }
    let st = open().map_err(|e| first_line(&e).to_string())?;
    let mut view = viewed(a, env, &st).map_err(|e| first_line(&e).to_string())?;
    if let Some(labelled) = &view.labelled {
        push_unclaimable(
            sink,
            ready::unclaimable(
                labelled,
                &roster(&home, &env.config.runes),
                &scope_label(a, env),
                &no_loop_label(a, env),
            ),
        );
    }
    for (rune, labels) in &full {
        withhold_full(&mut view, rune, labels, &env.config.home_repo);
        // A count that cannot be had takes the rune off nothing and is said.
        if let Err(e) = withhold_short(&mut view, rune, &home, env) {
            warnings.push(e);
            parts.retain(|p| p.name != *rune);
        }
    }
    if !a.has("--no-publish") {
        if let Err(e) = machine_judged(a, env, &st, true) {
            warnings.push(format!("readiness not published: {}", first_line(&e)));
        }
    }
    let repair_labels = env.config.repair_labels.get();
    if let Err(why) = &repair_labels {
        warnings.push(format!(
            "no rune's rank is read: the repair labels cannot be read: {why}"
        ));
    }
    let labels = repair_labels.as_deref().unwrap_or_default();
    let lineage = bias_pure::Bias::new(&[], labels, |id| view.rows.iter().find(|x| x.id == id));
    let rank_of = |r: &rank::ReadyRow| {
        let rework = view
            .lifecycle
            .get(&r.id)
            .is_some_and(|l| l.state == lifecycle::bead::BeadState::Rework);
        let repair = lineage.place(r).repair;
        (view.express.contains(&r.id), rework, repair, r.prio())
    };
    let since_of = |r: &rank::ReadyRow| view.ready_since.get(&r.id).copied();
    let counts = ready::bucket_ranked(&view.rows, &view.runes, &parts, &rank_of, &since_of);
    let lines = counts
        .into_iter()
        .fold(String::new(), |mut s, (name, n, ranks, since)| {
            s.push_str(&format!("{name} {n}"));
            if n > 0 {
                let since = since.map_or_else(|| "-".to_string(), |t| t.to_string());
                s.push_str(&format!(" {since}"));
                for (x, rw, repair, prio) in ranks.into_iter().filter(|_| repair_labels.is_ok()) {
                    let (x, rw, repair) = (u8::from(x), u8::from(rw), u8::from(repair));
                    s.push_str(&format!(" {x}{rw}{repair}:{prio}"));
                }
            }
            s.push('\n');
            s
        });
    Ok(ReadyByRune { lines, warnings })
}

fn push_unclaimable(
    sink: &spira_otel::metrics::MetricsSink,
    counts: BTreeMap<(&'static str, String), u64>,
) {
    let at = std::time::SystemTime::now();
    let series: Vec<_> = counts
        .into_iter()
        .map(|((reason, rune), n)| spira_otel::metrics::Series {
            name: "spira_claim_unclaimable".into(),
            value: n as f64,
            labels: vec![("reason".into(), reason.into()), ("rune".into(), rune)],
            at,
        })
        .collect();
    // Fire and forget: a lost count never costs the claim its answer.
    let _ = sink.try_push_series(&series);
}

/// `bulk-ready-by-rune`: [`bulk_ready_by_rune`] (lib.sh:734) under the CLI's own flags.
fn cmd_bulk_ready_by_rune(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&["--scope-label", "--noloop-label", "--no-publish"]) {
        return Outcome::usage(e);
    }
    match ready_by_rune(a, env) {
        Ok(r) => Outcome {
            code: 0,
            out: r.lines,
            err: r.warnings.join("\n"),
        },
        Err(e) => Outcome::cannot_tell(format!("bulk-ready-by-rune: {e}")),
    }
}

/// `republish-dependents --changed a,b`: judges again, and publishes, the records that wait on
/// or descend from the changed ones. Prints how many it judged.
fn cmd_republish_dependents(a: &Args, env: &Env) -> Outcome {
    if let Err(e) = a.check_known(&["--changed"]) {
        return Outcome::usage(e);
    }
    if !env.config.control_store {
        return Outcome::cannot_tell("republish-dependents: SPIRA_LC_STORE_PATH is unset, so there is no control store to publish to");
    }
    match store(a).and_then(|st| republish_dependents(a, env, &st)) {
        Ok(n) => Outcome::ok(format!("{n}\n")),
        Err(e) => Outcome::cannot_tell(format!("republish-dependents: {}", first_line(&e))),
    }
}

/// [`republish_dependents`] on a store its caller made: the control store's own verb, which
/// reaches the lifecycle service in-process.
pub fn republish_changed(st: &Store, changed: &[String]) -> Result<usize, String> {
    let mut stdin = std::io::empty();
    let none = |_: &str| None;
    let env = Env {
        stdin: &mut stdin,
        config: store::load_config()?,
        lookup: &none,
    };
    let a = Args::parse(&["--changed".to_string(), changed.join(",")])?;
    republish_dependents(&a, &env, st)
}

fn republish_dependents(a: &Args, env: &Env, st: &Store) -> Result<usize, String> {
    let changed = ready::split_csv(a.get("--changed").unwrap_or(""));
    let mut judged = st.dependents_of(&changed)?;
    judged.extend(changed);
    if !judged.is_empty() {
        judge_rows(a, env, st, Some(&judged), true)?;
    }
    Ok(judged.len())
}

/// `unpoison`'s arguments, validated, before anything is read (DESIGN.md §8.2).
fn unpoison_opts(a: &Args, env: &Env) -> Result<unpoison::Opts, String> {
    let known = [
        "--bead",
        "--cause",
        "--dry-run",
        "--credit",
        "--actor",
        "--poison-at",
    ];
    a.check_known(&known)?;
    if let Some(p) = a.pos.first() {
        return Err(format!(
            "unexpected argument {p:?} — named arguments only (--bead, --cause)"
        ));
    }
    let beads = a.every("--bead");
    if beads.is_empty() {
        return Err("--bead is required".into());
    }
    if let Some(b) = beads.iter().find(|b| !unpoison::valid_id(b)) {
        return Err(format!("--bead {b:?} is not a bead id"));
    }
    let cause = a.get("--cause").unwrap_or("").trim().to_string();
    if cause.is_empty() {
        return Err("--cause is required — say why the poison was wrong".into());
    }
    let credit = a.get("--credit").map(str::to_string);
    if let Some(c) = credit.as_deref().filter(|c| !unpoison::valid_slug(c)) {
        return Err(format!("--credit {c:?} must match [a-z0-9-]{{1,64}}"));
    }
    let actor = a.get("--actor").unwrap_or("unpoison").to_string();
    if !unpoison::valid_id(&actor) {
        return Err(format!("--actor {actor:?} must match [A-Za-z0-9._-]+"));
    }
    let env_p = (env.lookup)("SPIRA_POISON_AT").and_then(|v| v.trim().parse().ok());
    Ok(unpoison::Opts {
        beads,
        cause,
        dry_run: a.has("--dry-run"),
        credit,
        actor,
        poison_at: a.num(
            "--poison-at",
            env_p.unwrap_or(Thresholds::default().poison_at),
        )?,
    })
}

/// `SPIRA_DWARF` set: this call runs inside a dwarf, whose own unit it must not stop.
fn own_dwarf(env: &Env) -> bool {
    (env.lookup)("SPIRA_DWARF").is_some_and(|v| !v.is_empty())
}

fn env_nonempty(env: &Env, k: &str) -> Option<String> {
    (env.lookup)(k).filter(|s| !s.trim().is_empty())
}

fn cmd_unpoison(a: &Args, env: &Env) -> Outcome {
    let o = match unpoison_opts(a, env) {
        Ok(o) => o,
        Err(e) => return Outcome::usage(e),
    };
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    if env.config.db.is_none() {
        return Outcome::cannot_tell("no bead store: spira.db is unset — nothing was written");
    }
    // SPIRA_RUN is a registered key: `env.config` already refused at construction if it could
    // not resolve, so it is not re-read from the environment here.
    let run_dir = std::path::PathBuf::from(&env.config.run);
    let asked_dir = env_nonempty(env, "SPIRA_POISON_ASKED")
        .map(Into::into)
        .unwrap_or_else(|| run_dir.join("poison-asked"));
    let mut live = unpoison::Live {
        store: st,
        run_dir,
        asked_dir,
        beads_actor: env_nonempty(env, "BEADS_ACTOR").unwrap_or_else(|| "harness".into()),

        own_dwarf: own_dwarf(env),
        units: unpoison::UnitsPort::host(),
    };
    let (code, out) = unpoison::run(&o, &mut live);
    Outcome {
        code,
        out,
        err: String::new(),
    }
}

/// `deadlocked`'s merge-status input comes from the caller, which does the git
/// legwork this binary deliberately does not (DESIGN.md §7, §9). The write is unpoison's
/// `Live`, reused rather than duplicated, so a lift is provably the same call.
fn cmd_deadlocked(a: &Args, env: &mut Env) -> Outcome {
    if let Err(e) = a.check_known(&["--apply", "--merge-status", "--actor"]) {
        return Outcome::usage(e);
    }
    if !a.pos.is_empty() {
        return Outcome::usage("deadlocked takes no positional arguments");
    }
    let text = match read_source(a.get("--merge-status").unwrap_or("-"), env.stdin) {
        Ok(t) => t,
        Err(e) => return Outcome::cannot_tell(e),
    };
    let candidates = match deadlock::parse_candidates(&text) {
        Ok(c) => c,
        Err(e) => return Outcome::cannot_tell(e),
    };
    let actor = a.get("--actor").unwrap_or("operator").to_string();
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    if env.config.db.is_none() {
        return Outcome::cannot_tell("no bead store: spira.db is unset — nothing was written");
    }
    // Only `mark_poison_lifted` (sp-wiyr2) touches run_dir; every other World method this
    // verb calls is store-only, but that one write is load-bearing (DESIGN.md §9). SPIRA_RUN
    // is a registered key — `env.config` already refused at construction if it could not
    // resolve, exactly as `unpoison` relies on the same guarantee.
    let mut live = unpoison::Live {
        store: st,
        run_dir: std::path::PathBuf::from(&env.config.run),
        asked_dir: std::path::PathBuf::new(),
        beads_actor: actor.clone(),

        own_dwarf: own_dwarf(env),
        units: unpoison::UnitsPort::host(),
    };
    let o = deadlock::Opts {
        apply: a.has("--apply"),
        actor,
    };
    let (code, out) = deadlock::run(&o, &candidates, &mut live);
    Outcome {
        code,
        out,
        err: String::new(),
    }
}

// =========================================================================================
// wave 4.18 (sp-sn1re) — lib.sh family L's attempt-counter writes and small bd
// accessors, now one-line shims in lib.sh onto the verbs below. See counters.rs.
// =========================================================================================

/// `$SPIRA_RUN` — `env.config.run`, the one source of config; always present (`Config`
/// refused at construction otherwise).
fn resolved_run_dir(env: &Env) -> std::path::PathBuf {
    std::path::PathBuf::from(&env.config.run)
}

fn cmd_write_event(a: &Args, env: &Env) -> Outcome {
    cmd_write_event_over(a, env, &|| store(a))
}

fn cmd_write_event_over(a: &Args, env: &Env, open: &dyn Fn() -> Result<Store, String>) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let (id, etype, cause) = match a.pos.as_slice() {
        [id, etype] => (id.clone(), etype.clone(), "unrecorded".to_string()),
        [id, etype, cause] => (id.clone(), etype.clone(), cause.clone()),
        _ => return Outcome::usage("write-event: expected <bead> <event-type> [cause]"),
    };
    // `_bump_write_event_try`'s own no-op: an empty bead or event-type writes nothing
    // and is not a failure (dwarf.sh calls bump_requeue bare under `set -e`).
    if id.is_empty() || etype.is_empty() {
        return Outcome::ok(String::new());
    }
    let Some(kind) = FactKind::parse(&etype) else {
        return Outcome::usage(format!(
            "write-event: unknown event type {etype:?} (want one of {})",
            spira_config::fact_kind::accepted()
        ));
    };
    let st = match open() {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    let actor = env_nonempty(env, "BEADS_ACTOR").unwrap_or_else(|| "harness".into());
    match counters::write_event(&st, &actor, &id, kind, &cause) {
        Ok(()) => Outcome::ok(String::new()),
        Err(e) => Outcome {
            code: 1,
            out: String::new(),
            err: format!("spira-claim: write-event: {e}"),
        },
    }
}

fn cmd_count_events(a: &Args) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let (id, etype) = match a.pos.as_slice() {
        [id, etype] if !id.is_empty() && !etype.is_empty() => (id.clone(), etype.clone()),
        _ => return Outcome::usage("count-events: expected <bead> <event-type>"),
    };
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    match counters::count_events(&st, &id, &etype) {
        Ok(n) => Outcome::ok(format!("{n}\n")),
        Err(e) => Outcome::cannot_tell(e),
    }
}

fn cmd_rejections(a: &Args) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let id = match one_bead(a) {
        Ok(b) => b,
        Err(o) => return o,
    };
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    match st.facts(std::slice::from_ref(&id)) {
        Ok(rows) => Outcome::ok(format!(
            "{}\n",
            serde_json::to_string(&escalation::standing(&rows)).unwrap_or_default()
        )),
        Err(e) => Outcome::cannot_tell(e),
    }
}

fn cmd_lapse_record(a: &Args, env: &Env) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let (bead, quiet, last, tip) = match a.pos.as_slice() {
        [b, q, l, t] => (b.clone(), q.clone(), l.clone(), t.clone()),
        _ => return Outcome::usage("lapse-record: expected <bead> <quiet-s> <last-action> <tip>"),
    };
    let to = spira_pub::report::Reporter::new("spira-claim");
    counters::write_lapse_record(&to, &resolved_run_dir(env), &bead, &quiet, &last, &tip);
    Outcome::ok(String::new())
}

fn cmd_bead_metadata(a: &Args) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let (id, key) = match a.pos.as_slice() {
        [id, key] => (id.clone(), key.clone()),
        _ => return Outcome::usage("bead-metadata: expected <bead> <key>"),
    };
    if id.is_empty() || key.is_empty() {
        return Outcome::ok(String::new());
    }
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    Outcome::ok(format!("{}\n", counters::bead_metadata(&st, &id, &key)))
}

fn cmd_thrash_streak_bump(a: &Args) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let (id, tip, note, base) = match a.pos.as_slice() {
        [id] => (id.clone(), "?".to_string(), String::new(), String::new()),
        [id, tip] => (id.clone(), tip.clone(), String::new(), String::new()),
        [id, tip, note] => (id.clone(), tip.clone(), note.clone(), String::new()),
        [id, tip, note, base] => (id.clone(), tip.clone(), note.clone(), base.clone()),
        _ => return Outcome::usage("thrash-streak-bump: expected <bead> [tip] [note] [base]"),
    };
    if id.is_empty() {
        return Outcome::ok("0".to_string());
    }
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    Outcome::ok(format!(
        "{}",
        counters::thrash_streak_bump(&st, &id, &tip, &base, &note)
    ))
}

fn cmd_counter_label(a: &Args) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let (id, prefix, n) = match a.pos.as_slice() {
        [id, prefix, n] => (id.clone(), prefix.clone(), n.clone()),
        _ => return Outcome::usage("counter-label: expected <bead> <prefix> <n>"),
    };
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    let labels = match counters::bead_labels(&st, &id) {
        Ok(l) => l,
        Err(e) => return Outcome::cannot_tell(e),
    };
    match counters::counter_label(&labels, &prefix, &n) {
        Some(l) => Outcome::ok(l),
        None => Outcome {
            code: 1,
            out: String::new(),
            err: String::new(),
        },
    }
}

fn cmd_ask_clear(a: &Args, env: &Env) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let id = match a.pos.as_slice() {
        [id] if !id.is_empty() => id.clone(),
        _ => return Outcome::usage("ask-clear: expected <bead>"),
    };
    // Best-effort, same as the retired poison_asked_clear's `rm -f ... || true`: a remove
    // that fails is silent.
    let run_dir = resolved_run_dir(env);
    let asked_dir = env_nonempty(env, "SPIRA_POISON_ASKED")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| run_dir.join("poison-asked"));
    let _ = std::fs::remove_file(asked_dir.join(&id));
    Outcome::ok(String::new())
}

// =========================================================================================
// wave 4.19 (sp-3wfcb) — lib.sh family I's `bead_reopen`/`release_claim`, plus the census
// admission-exemption list both it and row M's SQL producers read. See reopen.rs.
// =========================================================================================

/// One line per reopen in `$SPIRA_RUN/reopen.log`, written here so no caller can skip it. The
/// caller is the parent's argv[0] read from /proc, never matched from a command-line pattern.
fn trace_reopen(run_dir: &std::path::Path, id: &str, cause: &str, actor: &str) {
    use std::io::Write;
    if run_dir.as_os_str().is_empty() {
        return;
    }
    let caller = spira_config::proc_table::cmdline(std::os::unix::process::parent_id())
        .ok()
        .and_then(|b| {
            b.split(|&c| c == 0)
                .next()
                .map(|a| String::from_utf8_lossy(a).into_owned())
        })
        .and_then(|a| a.rsplit('/').next().map(str::to_string))
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let ts = spira_config::bounded::bounded("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run_dir.join("reopen.log"))
    {
        let _ = writeln!(
            f,
            "{ts} reopen {id} cause={cause} actor={actor} caller={caller}"
        );
    }
}

fn cmd_reopen(a: &Args, env: &Env) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let (id, cause, note, suites) = match a.pos.as_slice() {
        [id] => (id.clone(), String::new(), String::new(), String::new()),
        [id, cause] => (id.clone(), cause.clone(), String::new(), String::new()),
        [id, cause, note] => (id.clone(), cause.clone(), note.clone(), String::new()),
        [id, cause, note, suites] => (id.clone(), cause.clone(), note.clone(), suites.clone()),
        _ => return Outcome::usage("reopen: expected <bead> [<cause>] [<note>] [<suites>]"),
    };
    if id.is_empty() {
        return Outcome::usage("reopen: <bead> must not be empty");
    }
    // `bead_reopen`'s own default: `local ... cause="${2:-unrecorded}"` — an omitted OR
    // empty-string cause both land here (bash's `${2:-unrecorded}` only skips the default
    // for an UNSET positional, but every caller either omits it or passes a real cause; no
    // caller in the tree passes a deliberately empty one, so treating "" as "omitted" here
    // matches every observed call and is the safer reading either way).
    let cause = if cause.is_empty() {
        "unrecorded".to_string()
    } else {
        cause
    };
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    let actor = env_nonempty(env, "BEADS_ACTOR").unwrap_or_else(|| "harness".into());
    let run_dir = resolved_run_dir(env);
    trace_reopen(&run_dir, &id, &cause, &actor);
    let mut live = unpoison::Live {
        store: st,
        run_dir,
        asked_dir: std::path::PathBuf::new(),
        beads_actor: actor,

        own_dwarf: own_dwarf(env),
        units: unpoison::UnitsPort::host(),
    };
    let o = reopen::Opts {
        id: id.clone(),
        cause,
        note,
        suites,
    };
    let (rc, failures) = reopen::run(&o, &mut live);
    if rc == 0 {
        Outcome::ok(String::new())
    } else {
        Outcome {
            code: rc,
            out: String::new(),
            err: format!(
                "bead_reopen: {id} did not complete: {}\n",
                failures.join("; ")
            ),
        }
    }
}

fn cmd_release(a: &Args, env: &Env) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let id = match a.pos.as_slice() {
        [id] if !id.is_empty() => id.clone(),
        _ => return Outcome::usage("release: expected <bead>"),
    };
    let st = match store(a) {
        Ok(s) => s,
        Err(e) => return Outcome::usage(e),
    };
    if let Err(e) = unpoison::live_stop_holder(
        &resolved_run_dir(env),
        &id,
        "release",
        own_dwarf(env),
        &unpoison::UnitsPort::host(),
    ) {
        return Outcome {
            code: 1,
            out: String::new(),
            err: format!("spira-claim: release: {e}"),
        };
    }
    match st.release_claim(
        &id,
        &env_nonempty(env, "BEADS_ACTOR").unwrap_or_else(|| "harness".into()),
    ) {
        Ok(()) => Outcome::ok(String::new()),
        Err(e) => Outcome {
            code: 1,
            out: String::new(),
            err: format!("spira-claim: release: {e}"),
        },
    }
}

/// lib.sh `_census_deliberate_reopen_causes` alone — row M's census SQL producers (still
/// bash; a later bead) read this through the lib.sh shim, same list `reopen` decides
/// admission from.
fn cmd_deliberate_causes(a: &Args) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    if !a.pos.is_empty() {
        return Outcome::usage("deliberate-causes: takes no arguments");
    }
    Outcome::ok(reopen::deliberate_causes_text())
}

/// lib.sh `_census_reopen_admission_exempt <cause>` alone — exit 0 exempt, 1 not (no
/// stdout: the bash function's own contract is a bare return code).
fn cmd_deliberate_exempt(a: &Args) -> Outcome {
    if let Err(e) = a.check_known(&[]) {
        return Outcome::usage(e);
    }
    let cause = match a.pos.as_slice() {
        [c] => c.clone(),
        _ => return Outcome::usage("deliberate-exempt: expected <cause>"),
    };
    if reopen::admission_exempt(&cause) {
        Outcome::ok(String::new())
    } else {
        Outcome {
            code: 1,
            out: String::new(),
            err: String::new(),
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

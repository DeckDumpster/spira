//! `unsent_keys` — the slow-tier git-graph block the watchtower sweep reads: the unsent-branch
//! backlog across every registered repository and the 24h landing funnel.

use super::windowed::{self, Windowed};
use super::{inputs, push, Cfg, Kv};
use crate::io;
use crate::quoting::parse_iso8601;
use serde_json::Value;
use spira_otel::metrics::{MetricsSink, Point};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

pub fn unsent_keys(cfg: &Cfg) -> Kv {
    let mut out = Kv::new();
    let backlog = branch_backlog_section(&mut out, cfg);
    let funnel = landing_funnel_section(&mut out, &io::run_dir(), cfg);
    if let Some(at) = backlog.into_iter().chain(funnel).min() {
        push(&mut out, inputs::DUE, at.to_string());
    }
    out
}

// ---------------------------------------------------------------------------------------
// The unsent backlog: how many `spira/*` branches exist right now, across every repository,
// classified into done/unadopted/orphan-work/round-branches/protected/batched-stranded/
// batched-too-long/closed-stranded — and the oldest unsent branch's age.
// ---------------------------------------------------------------------------------------

/// Answers when a delivering bead next turns stranded or delivering too long.
fn branch_backlog_section(out: &mut Kv, cfg: &Cfg) -> Option<i64> {
    let now = io::now();

    let reg = io::repo_registry();
    let forge_repos: Vec<String> = reg
        .all()
        .into_iter()
        .filter(|r| reg.land(r) == "queue")
        .collect();
    let forge = forge_batches(&forge_repos, &super::round::batch_show);
    let listed = super::lc::list(Some("IN_DELIVERY"));
    let delivery_unread = listed.is_none();
    let in_delivery: std::collections::HashMap<String, super::lc::LcRow> = listed
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    // A branch's bead state is its lifecycle row's (design §3.4, sp-mve9i): one read for
    // every branch instead of a bd show per branch.
    let mut backlog = Backlog::new(super::lc::state_index_of(&branch_ids(&reg)));
    backlog.tally.delivery_unread = delivery_unread;
    let batch_wait: i64 = cfg.queue_batch_wait;
    let grace: i64 = cfg.batched_stranded_grace;

    for rname in reg.all() {
        let Some(rp) = reg.root(&rname) else { continue };
        let rp_path = Path::new(&rp);
        if !rp_path.join(".git").exists() {
            continue;
        }
        // spira_config::repos (sp-o88bx, "wave 4.12") in-process, instead of the
        // spira_landref/spira_landrefs/ref_remote lib.sh seam.
        let base = spira_config::repos::landref(&reg, &rname);
        let land = reg.land(&rname);
        let round_members = if in_delivery.is_empty() {
            Some(HashSet::new())
        } else {
            round_status_members(&rname)
        };
        let forge_batch = forge.get(&rname);

        let brs = io::git_held(
            rp_path,
            &[
                "for-each-ref",
                "--format=%(refname:short) %(committerdate:unix)",
                "refs/heads/spira/*",
            ],
        );
        let on_base = |b: &str| {
            base.as_deref().is_some_and(|base| {
                io::git_held(rp_path, &["merge-base", "--is-ancestor", b, base]).is_some()
            })
        };
        let ctx = Ctx {
            now,
            repo: &rname,
            batch_wait,
            grace,
            land: &land,
            in_delivery: &in_delivery,
            round_members: &round_members,
            forge_batch,
        };
        backlog.repo(&ctx, brs.as_deref(), &on_base);
    }

    let t = &backlog.tally;
    push(out, "SP_BRANCH_DONE", t.done.to_string());
    push(out, "SP_UNADOPTED", t.unadopted.to_string());
    super::push(out, "SP_UNADOPTED_NAMES", t.unadopted_names.join(" "));
    push(out, "SP_ORPHAN_WORK", t.orphan_work.to_string());
    push(out, "SP_BATCHED_STRANDED", t.batched_stranded.to_string());
    super::push(
        out,
        "SP_BATCHED_STRANDED_NAMES",
        t.batched_stranded_names.join(" "),
    );
    super::push(
        out,
        "SP_BATCHED_STRANDED_AGES",
        t.batched_stranded_ages.join(" "),
    );
    push(out, "SP_BATCHED_TOO_LONG", t.batched_too_long.to_string());
    super::push(
        out,
        "SP_BATCHED_TOO_LONG_NAMES",
        t.batched_too_long_names.join(" "),
    );
    push(out, "SP_AWAITING_ROUND", t.awaiting_round.to_string());
    push_closed_stranded(out, t);
    backlog.publish(out);
    backlog.push_metrics(&spira_config::process::metrics_sink("cockpit-collect"), now);
    backlog.tally.due
}

/// The repositories' branches, classified by one read of their lifecycle rows.
struct Backlog {
    /// `None` when the machine did not answer.
    rows: Option<HashMap<String, super::lc::Row>>,
    tally: Tally,
    fail: bool,
}

impl Backlog {
    fn new(rows: Option<HashMap<String, super::lc::Row>>) -> Backlog {
        Backlog {
            // Unanswered rows skip every branch, so the totals would read a false zero.
            fail: rows.is_none(),
            rows,
            tally: Tally::default(),
        }
    }

    /// Adds one repository's `for-each-ref` answer; `None` when git did not give one.
    fn repo(&mut self, ctx: &Ctx, brs: Option<&str>, on_base: &dyn Fn(&str) -> bool) {
        let Some(brs) = brs else {
            self.fail = true;
            return;
        };
        let rows = self.rows.as_ref();
        self.tally
            .tally(brs, ctx, &|id| bead_status(id, rows), rows, on_base);
    }

    fn publish(&self, out: &mut Kv) {
        push_backlog(out, &self.tally, self.fail);
    }

    /// The rules judge the latest reading, so one that found nothing is pushed only when all
    /// it rests on was read: an unread zero would clear a firing alarm.
    fn push_metrics(&self, sink: &MetricsSink, now: i64) {
        if self.fail {
            return;
        }
        let t = &self.tally;
        // A time, not an age; "nothing to age" reads as the time the probe looked.
        let at = |oldest: Option<i64>| oldest.unwrap_or(now) as f64;
        let oldest = t.oldest.filter(|_| t.n > 0);
        if oldest.is_some() || !t.bead_unread {
            let repo = oldest
                .and(t.oldest_branch.as_ref())
                .map_or("-", |(_, repo)| repo.as_str());
            sink.push(
                &[Point::Gauge {
                    name: "spira_unsent_oldest_at",
                    value: at(oldest),
                }],
                &[("repo", repo)],
            );
        }
        // Without the IN_DELIVERY list a delivering bead reads as closed and stranded.
        if !t.delivery_unread && (t.closed_stranded_oldest.is_some() || !t.bead_unread) {
            // "none" is marked apart from a time, which would otherwise age past the bound.
            let state = match t.closed_stranded_oldest {
                Some(_) => "stranded",
                None => "none",
            };
            sink.push(
                &[Point::Gauge {
                    name: "spira_closed_stranded_oldest_at",
                    value: at(t.closed_stranded_oldest),
                }],
                &[("state", state)],
            );
        }
        let counts: Vec<Point> = [
            (
                "spira_batched_stranded",
                t.batched_stranded,
                t.delivery_unread || t.batch_unread,
            ),
            ("spira_unadopted_refs", t.unadopted, t.bead_unread),
            ("spira_orphan_work", t.orphan_work, t.bead_unread),
        ]
        .into_iter()
        .filter(|(_, count, unread)| *count > 0 || !unread)
        .map(|(name, count, _)| Point::Gauge {
            name,
            value: count as f64,
        })
        .collect();
        if !counts.is_empty() {
            sink.push(&counts, &[]);
        }
    }
}

fn push_backlog(out: &mut Kv, t: &Tally, unreadable: bool) {
    if unreadable {
        push(out, "SP_UNSENT", "?");
        push(out, "SP_UNSENT_HELD", "?");
        push(out, "SP_UNSENT_HELD_NAMES", "?");
        push(out, "SP_UNSENT_OLDEST_H", "?");
        push(out, "SP_UNSENT_OLDEST_AT", "?");
        push_oldest_name(out, None);
    } else {
        push(out, "SP_UNSENT", t.n.to_string());
        push(out, "SP_UNSENT_HELD", t.held_names.len().to_string());
        push(out, "SP_UNSENT_HELD_NAMES", t.held_names.join(" "));
        push_oldest(out, t);
    }
}

fn push_oldest(out: &mut Kv, t: &Tally) {
    let oldest = t.oldest.filter(|_| t.n > 0);
    push(out, "SP_UNSENT_OLDEST_H", oldest.unwrap_or(0).to_string());
    push(out, "SP_UNSENT_OLDEST_AT", oldest.unwrap_or(0).to_string());
    push_oldest_name(out, oldest.and(t.oldest_branch.as_ref()));
}

fn push_oldest_name(out: &mut Kv, named: Option<&(String, String)>) {
    let (branch, repo) = named.map_or(("?", "?"), |(b, r)| (b.as_str(), r.as_str()));
    push(out, "SP_UNSENT_OLDEST_BRANCH", branch);
    push(out, "SP_UNSENT_OLDEST_REPO", repo);
}

fn push_closed_stranded(out: &mut Kv, t: &Tally) {
    push(out, "SP_CLOSED_STRANDED", t.closed_stranded.to_string());
    push(
        out,
        "SP_CLOSED_STRANDED_NAMES",
        t.closed_stranded_names.join(" "),
    );
    push(
        out,
        "SP_CLOSED_STRANDED_OLDEST_H",
        t.closed_stranded_oldest.unwrap_or(0).to_string(),
    );
}

struct Ctx<'a> {
    now: i64,
    repo: &'a str,
    batch_wait: i64,
    grace: i64,
    land: &'a str,
    in_delivery: &'a HashMap<String, super::lc::LcRow>,
    round_members: &'a Option<HashSet<String>>,
    forge_batch: Option<&'a Option<ForgeBatch>>,
}

/// The branch backlog's counters across every repository.
#[derive(Default)]
struct Tally {
    n: usize,
    oldest: Option<i64>,
    oldest_branch: Option<(String, String)>,
    held_names: Vec<String>,
    done: usize,
    unadopted: usize,
    unadopted_names: Vec<String>,
    orphan_work: usize,
    batched_stranded: usize,
    batched_stranded_names: Vec<String>,
    batched_stranded_ages: Vec<String>,
    batched_too_long: usize,
    batched_too_long_names: Vec<String>,
    closed_stranded: usize,
    closed_stranded_names: Vec<String>,
    closed_stranded_oldest: Option<i64>,
    awaiting_round: usize,
    due: Option<i64>,
    /// Some branch's bead could not be looked up.
    bead_unread: bool,
    /// The IN_DELIVERY list did not answer.
    delivery_unread: bool,
    /// A delivering bead's batch or round could not be read.
    batch_unread: bool,
}

impl Tally {
    fn turns_at(&mut self, at: i64, now: i64) {
        if at > now {
            self.due = Some(self.due.map_or(at, |d| d.min(at)));
        }
    }

    /// Classifies one repo's `<branch> <committer-epoch>` lines. `status_of` is the bead's
    /// state by id; `on_base` is whether a branch's tip is already on the land ref.
    fn tally(
        &mut self,
        brs: &str,
        ctx: &Ctx,
        status_of: &dyn Fn(&str) -> BeadStatus,
        rows: Option<&HashMap<String, super::lc::Row>>,
        on_base: &dyn Fn(&str) -> bool,
    ) {
        let Ctx {
            now,
            repo,
            batch_wait,
            grace,
            land,
            in_delivery,
            round_members,
            forge_batch,
        } = ctx;
        let (now, batch_wait, grace) = (*now, *batch_wait, *grace);
        for line in brs.lines() {
            let Some((b, ts_s)) = line.rsplit_once(' ') else {
                continue;
            };
            if b.is_empty() {
                continue;
            }
            if b.starts_with("spira/queue/") {
                continue;
            }
            let ts: Option<i64> = ts_s.parse().ok();
            let id = b.trim_start_matches("spira/");

            let status = status_of(id);
            match status {
                BeadStatus::ProbeFailed => {
                    self.bead_unread = true;
                    continue;
                }
                BeadStatus::NoBead => {
                    if b.starts_with("spira/round-") {
                        continue;
                    }
                    let is_ancestor = on_base(b);
                    if is_ancestor {
                        self.unadopted += 1;
                        self.unadopted_names.push(id.to_string());
                    } else {
                        self.orphan_work += 1;
                    }
                    continue;
                }
                BeadStatus::Closed { submitted, since } => {
                    self.done += 1;
                    match closed_branch_class(
                        land,
                        submitted,
                        b.starts_with("spira/queue/"),
                        in_delivery.contains_key(id),
                    ) {
                        ClosedClass::AwaitingRound => self.awaiting_round += 1,
                        ClosedClass::Delivering | ClosedClass::BatchBranch => {}
                        ClosedClass::Stranded => {
                            self.closed_stranded += 1;
                            self.closed_stranded_names.push(id.to_string());
                            self.closed_stranded_oldest =
                                self.closed_stranded_oldest.into_iter().chain(since).min();
                        }
                    }
                }
                BeadStatus::Open => {}
            }
            self.n += 1;
            let held = rows
                .and_then(|r| r.get(id))
                .is_some_and(|r| r.manually_held());
            if held {
                self.held_names.push(id.to_string());
            }
            if !held && !matches!(status, BeadStatus::Closed { .. }) {
                // A tip already on the land ref dates the base commit, not work waiting to be sent.
                if let Some(ts) = ts {
                    if self.oldest.map(|o| ts < o).unwrap_or(true) && !on_base(b) {
                        self.oldest = Some(ts);
                        self.oldest_branch = Some((b.to_string(), repo.to_string()));
                    }
                }
            }
            if batched_check_applies(&status, in_delivery.contains_key(id)) {
                if let Some(row) = in_delivery.get(id) {
                    let stranded_since = stranded_since(row.updated_at, now, grace);
                    // A repo the queue or the round view could not answer for cannot be told stranded.
                    self.batch_unread |=
                        round_members.is_none() || matches!(forge_batch, Some(None));
                    if let (Some(round_members), false) =
                        (round_members, matches!(forge_batch, Some(None)))
                    {
                        let in_batch = forge_batch
                            .is_some_and(|b| b.as_ref().is_some_and(|b| b.members.contains(id)))
                            || round_members.contains(id);
                        if let (false, Some(ep)) = (in_batch, row.updated_at) {
                            self.turns_at(ep + grace, now);
                        }
                        if let (false, Some(since)) = (in_batch, stranded_since) {
                            self.batched_stranded += 1;
                            self.batched_stranded_names.push(id.to_string());
                            self.batched_stranded_ages.push(format!("{id}={since}"));
                        }
                    }
                    if let Some(ep) = row.updated_at {
                        if ep > 0 {
                            self.turns_at(ep + batch_wait + 1, now);
                        }
                        if ep > 0 && (now - ep) > batch_wait {
                            self.batched_too_long += 1;
                            self.batched_too_long_names.push(id.to_string());
                        }
                    }
                }
            }
        }
    }
}

/// Since when an IN_DELIVERY bead outside every open batch has been so, once past `grace`; a
/// bead with no state time cannot be told stranded.
fn stranded_since(state_at: Option<i64>, now: i64, grace: i64) -> Option<i64> {
    state_at.filter(|ep| now - ep >= grace)
}

/// A forge repo's open batch, as `queue batch show` gives it: its members.
#[derive(Debug, Default, PartialEq, Eq)]
struct ForgeBatch {
    members: std::collections::BTreeSet<String>,
}

/// Each forge repo's open batch (`show`); `None` for a repo the queue could not answer for,
/// whose beads' batch membership cannot be told.
fn forge_batches(
    repos: &[String],
    show: &dyn Fn(&str) -> Option<String>,
) -> std::collections::BTreeMap<String, Option<ForgeBatch>> {
    repos
        .iter()
        .map(|repo| {
            let batch = show(repo).map(|text| {
                let mut b = ForgeBatch::default();
                for (_, v) in text
                    .lines()
                    .filter_map(|l| l.split_once('='))
                    .filter(|(k, _)| *k == "members")
                {
                    b.members.extend(
                        v.split_whitespace()
                            .map(|m| m.split(':').next().unwrap_or(m).to_string()),
                    );
                }
                b
            });
            (repo.clone(), batch)
        })
        .collect()
}

/// Every member in flight for a repo: its open rounds and the staged one, from the store's
/// round view. A store that cannot answer is `None`: a delivering bead is then a probe fault, never stranded.
fn round_status_members(repo: &str) -> Option<HashSet<String>> {
    crate::store::round_members(repo)
}

/// A submitted bead's branch under queue.local waits for a round by design; only elsewhere
/// is a closed bead's surviving branch a stranding.
fn awaits_round(land: &str, submitted: bool) -> bool {
    submitted && land == "queue.local"
}

/// How a done branch (its bead past the builder) is counted.
#[derive(Debug, PartialEq, Eq)]
enum ClosedClass {
    /// Submitted under queue.local: waits for a round by design.
    AwaitingRound,
    /// The machine has it IN_DELIVERY: the batch check judges it.
    Delivering,
    /// A batch PR branch: never a stranding.
    BatchBranch,
    /// Done and nobody is moving it.
    Stranded,
}

fn closed_branch_class(
    land: &str,
    submitted: bool,
    batch_branch: bool,
    delivering: bool,
) -> ClosedClass {
    if delivering {
        ClosedClass::Delivering
    } else if awaits_round(land, submitted) {
        ClosedClass::AwaitingRound
    } else if batch_branch {
        ClosedClass::BatchBranch
    } else {
        ClosedClass::Stranded
    }
}

/// The BATCHED checks (in an open batch? delivering too long?) apply to every branch whose
/// bead the machine has IN_DELIVERY, whatever else it reads as.
fn batched_check_applies(_status: &BeadStatus, delivering: bool) -> bool {
    delivering
}

#[derive(Debug, PartialEq, Eq)]
enum BeadStatus {
    ProbeFailed,
    NoBead,
    Closed { submitted: bool, since: Option<i64> },
    Open,
}

/// A branch's bead, by its lifecycle row: past the builder is "done" (submitted while the
/// machine still delivers it, over once terminal), anything earlier is open. No machine
/// answer is a probe fault. A bead with no lifecycle row falls back to bd for existence
/// only (content, not state): present in bd it counts as open — its state cannot be told,
/// so it is never read as done — and absent it is no bead.
fn branch_ids(reg: &spira_config::repos::Registry) -> Vec<String> {
    let mut ids = Vec::new();
    for rname in reg.all() {
        let Some(rp) = reg.root(&rname) else { continue };
        let Some(brs) = io::git_held(
            Path::new(&rp),
            &[
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/heads/spira/*",
            ],
        ) else {
            continue;
        };
        ids.extend(
            brs.lines()
                .filter(|b| !b.starts_with("spira/queue/"))
                .map(|b| b.trim_start_matches("spira/").to_string()),
        );
    }
    ids
}

fn bead_status(id: &str, lc: Option<&HashMap<String, super::lc::Row>>) -> BeadStatus {
    let Some(lc) = lc else {
        return BeadStatus::ProbeFailed;
    };
    if let Some(s) = status_of_row(lc.get(id)) {
        return s;
    }
    match bead_exists(id) {
        BeadStatus::Closed { .. } => BeadStatus::Open,
        other => other,
    }
}

/// The lifecycle half of [`bead_status`]; `None` when the machine has no row.
fn status_of_row(row: Option<&super::lc::Row>) -> Option<BeadStatus> {
    let row = row?;
    Some(if row.past_builder() {
        BeadStatus::Closed {
            submitted: !row.terminal(),
            since: row.since,
        }
    } else {
        BeadStatus::Open
    })
}

/// `BD_TIMEOUT=2 contentjson show <id>` — deliberately short: this runs once per rowless branch
/// across every repository on the 600s tier, and a hung `bd` must not stall the whole probe.
fn bead_exists(id: &str) -> BeadStatus {
    match bead_exists_at(id, "2") {
        // An empty/error-shaped answer under the short timeout is ambiguous (sp-cyc1t: an extant
        // closed bead read as NoBead). Re-confirm once with a longer timeout; only a second
        // not-found counts as NoBead, anything else is a probe fault.
        BeadStatus::NoBead => bead_exists_at(id, "10"),
        other => other,
    }
}

/// `Closed` here only means "bd has it" — [`bead_status`] reads no state from bd.
fn bead_exists_at(id: &str, timeout: &str) -> BeadStatus {
    let prev = std::env::var("BD_TIMEOUT").ok();
    std::env::set_var("BD_TIMEOUT", timeout);
    let raw = io::contentjson(&["show", id]);
    match prev {
        Some(p) => std::env::set_var("BD_TIMEOUT", p),
        None => std::env::remove_var("BD_TIMEOUT"),
    }
    match io::json_rows(raw) {
        None => BeadStatus::ProbeFailed,
        Some(rows) => match rows
            .first()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
        {
            Some(_) => BeadStatus::Closed {
                submitted: false,
                since: None,
            },
            None => BeadStatus::NoBead,
        },
    }
}

// ---------------------------------------------------------------------------------------
// The 24h landing funnel: SP_CLOSED/SP_LANDED/SP_UNLANDED_N/SP_CERT_N. A closed bead is LANDED only when a commit subject on the base names
// it (a body mention does not count) — `law-dwarf-commits-name-their-bead`.
// ---------------------------------------------------------------------------------------

fn push_funnel_unknown(out: &mut Kv) {
    for k in ["SP_CLOSED", "SP_LANDED", "SP_UNLANDED_N", "SP_CERT_N"] {
        push(out, k, "?");
    }
}

/// Answers when a bead awaiting certification next turns stranded.
fn landing_funnel_section(out: &mut Kv, run: &Path, cfg: &Cfg) -> Option<i64> {
    let scope = &cfg.scope_label;
    let label = if scope.is_empty() {
        "plan".to_string()
    } else {
        format!("{scope},plan")
    };
    let home_repo = io::repo_registry().home_repo().to_string();
    // Every plan bead's content; which of them the builder finished is the lifecycle row's
    // to say (design §3.4, sp-mve9i), not bd's `closed`.
    let raw = io::history_beads(&label, io::DAY_WINDOW_SECS);
    let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else {
        push_funnel_unknown(out);
        return None;
    };
    let Some(rows) = io::json_rows(Some(raw)) else {
        push_funnel_unknown(out);
        return None;
    };
    let logged: Vec<String> = rows
        .iter()
        .filter_map(|i| i.get("id").and_then(Value::as_str))
        .filter(|id| run.join(format!("{id}.log")).exists())
        .map(str::to_string)
        .collect();
    let Some(lc_index) = super::lc::state_index_of(&logged) else {
        push_funnel_unknown(out);
        return None;
    };
    let now = io::now();
    let cut = now - 24 * 3600;

    struct Row {
        id: String,
        repo: String,
        closed_at: String,
        finished: i64,
    }
    let mut closed_pairs: Vec<Row> = Vec::new();
    for i in &rows {
        let id = i.get("id").and_then(Value::as_str).unwrap_or("");
        if !run.join(format!("{id}.log")).exists() {
            continue;
        }
        let Some(ts) = finished_at(i, lc_index.get(id)) else {
            continue;
        };
        let closed_at = i
            .get("closed_at")
            .or_else(|| i.get("updated_at"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if ts < cut {
            continue;
        }
        let repo = i
            .get("labels")
            .and_then(Value::as_array)
            .and_then(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .find_map(|l| l.strip_prefix("repo:"))
            })
            .unwrap_or(&home_repo)
            .to_string();
        closed_pairs.push(Row {
            id: id.to_string(),
            repo,
            closed_at: closed_at.to_string(),
            finished: ts,
        });
    }
    if closed_pairs.is_empty() {
        out.extend(held_funnel(run, Vec::new(), cut, now, &Landing::default()));
        return None;
    }

    let repos: HashSet<&str> = closed_pairs.iter().map(|r| r.repo.as_str()).collect();
    let mut subjects: Vec<String> = Vec::new();
    let mut branches: Vec<String> = Vec::new();
    let mut cherry_refs: std::collections::HashMap<String, (std::path::PathBuf, String)> =
        std::collections::HashMap::new();
    let reg = io::repo_registry();
    for r in repos {
        let Some(rp) = reg.root(r) else { continue };
        let Some((base, local)) = spira_config::repos::landrefs(&reg, &rp) else {
            continue;
        };
        let Some(view) = repo_view(Path::new(&rp), &base, local) else {
            continue;
        };
        cherry_refs.insert(r.to_string(), view.cherry);
        subjects.extend(view.subjects);
        branches.extend(view.branches);
    }
    if subjects.is_empty() && branches.is_empty() {
        push_funnel_unknown(out);
        return None;
    }
    let subject_lines: Vec<&str> = subjects.iter().flat_map(|s| s.lines()).collect();
    let branch_lines: Vec<&str> = branches.iter().flat_map(|s| s.lines()).collect();

    let ids: Vec<(&str, &str, &str)> = closed_pairs
        .iter()
        .map(|r| (r.id.as_str(), r.repo.as_str(), r.closed_at.as_str()))
        .collect();
    let f = classify_landing(
        &ids,
        &subject_lines,
        &branch_lines,
        &|id| lc_index.get(id),
        now,
        cfg.cert_window_mins,
        &|repo, br| {
            cherry_refs
                .get(repo)
                .is_some_and(|(rp, land_ref)| branch_has_no_own_commit(rp, land_ref, br))
        },
        &|id| gate_queued(run, id),
    );
    let due = closed_pairs
        .iter()
        .zip(&f.classes)
        .filter(|(r, class)| **class == Class::Awaiting && !gate_queued(run, &r.id))
        .filter_map(|(r, _)| stranded_at(&r.closed_at, cfg.cert_window_mins))
        .filter(|at| *at > now)
        .min();
    let members = closed_pairs
        .iter()
        .zip(&f.classes)
        .map(|(r, class)| {
            (
                r.id.clone(),
                Member {
                    finished: r.finished,
                    repo: r.repo.clone(),
                    class: *class,
                },
            )
        })
        .collect();
    out.extend(held_funnel(run, members, cut, now, &f));
    due
}

/// The first second [`classify_landing`] reads a bead finished at `closed_at` as past the window.
fn stranded_at(closed_at: &str, cert_win_mins: i64) -> Option<i64> {
    parse_iso8601(closed_at).map(|t| t + (cert_win_mins + 1) * 60)
}

/// One finished bead in the funnel's window, as the pass classified it.
#[derive(Debug, PartialEq, Eq)]
struct Member {
    finished: i64,
    repo: String,
    class: Class,
}

/// What the landing funnel reads of one registered checkout.
struct RepoView {
    /// The checkout and the ref its cherry comparison runs against.
    cherry: (std::path::PathBuf, String),
    subjects: Option<String>,
    branches: Option<String>,
}

fn repo_view(rp_path: &Path, base: &str, local: Option<String>) -> Option<RepoView> {
    if !rp_path.join(".git").exists() {
        return None;
    }
    let cherry = (
        rp_path.to_path_buf(),
        local.clone().unwrap_or_else(|| base.to_string()),
    );
    let refs = match local {
        Some(l) => format!("{base} {l}"),
        None => base.to_string(),
    };
    let mut log_args = vec!["log", "--format=%s", "-n", "2000"];
    log_args.extend(refs.split_whitespace());
    let subjects = io::git_held(rp_path, &log_args);
    let branches = io::git_held(
        rp_path,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/spira/",
            "refs/remotes/*/spira/*",
        ],
    );
    Some(RepoView {
        cherry,
        subjects,
        branches,
    })
}

/// A bead that is new or classified anew, or one gone while still inside the window. One that
/// is gone from before `cut` only aged out.
fn funnel_moved(was: &BTreeMap<String, Member>, is: &BTreeMap<String, Member>, cut: i64) -> bool {
    is.iter().any(|(id, m)| was.get(id) != Some(m))
        || was
            .iter()
            .any(|(id, m)| m.finished >= cut && !is.contains_key(id))
}

fn held_funnel(run: &Path, members: Vec<(String, Member)>, cut: i64, now: i64, f: &Landing) -> Kv {
    type Input = (std::path::PathBuf, BTreeMap<String, Member>);
    static HELD: Mutex<Windowed<Input>> = Mutex::new(Windowed::new());
    let n = members.len();
    let input = (run.to_path_buf(), members.into_iter().collect());
    windowed::lock(&HELD).answer(
        input,
        |was: &Input, is| was.0 != is.0 || funnel_moved(&was.1, &is.1, cut),
        None,
        now,
        || {
            let mut kv = Kv::new();
            push(&mut kv, "SP_CLOSED", n.to_string());
            push(&mut kv, "SP_LANDED", f.landed.to_string());
            push(&mut kv, "SP_UNLANDED_N", f.anomaly.to_string());
            push(&mut kv, "SP_CERT_N", f.awaiting.to_string());
            kv
        },
    )
}

/// The funnel's counts over the closed beads `(id, repo, closed_at)` of the last 24 h.
#[derive(Debug, Default, PartialEq, Eq)]
struct Landing {
    landed: usize,
    anomaly: usize,
    awaiting: usize,
    /// Each bead's class, in the order given.
    classes: Vec<Class>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Landed,
    NotWaiting,
    Stranded,
    Awaiting,
}

/// A commit subject names a bead only in the forms the landing pass writes; a body or a
/// longer id that merely starts with it does not.
fn subject_names(subject: &str, id: &str) -> bool {
    let s = subject.trim();
    s == format!("spira: land {id}")
        || s.starts_with(&format!("spira: land {id} "))
        || s.starts_with(&format!("{id}: "))
}

/// LANDED: a subject on the base names the bead. Unlanded: not landed, a `spira/` branch
/// for it exists, and the machine holds it SUBMITTED with a commit of its own; stranded when
/// no gate job is queued for it and it is older than the certification window.
#[allow(clippy::too_many_arguments)]
fn classify_landing<'a>(
    closed: &[(&str, &str, &str)],
    subjects: &[&str],
    branches: &[&str],
    row_of: &dyn Fn(&str) -> Option<&'a super::lc::Row>,
    now: i64,
    cert_win_mins: i64,
    no_own_commit: &dyn Fn(&str, &str) -> bool,
    queued: &dyn Fn(&str) -> bool,
) -> Landing {
    let mut f = Landing::default();
    for (id, repo, closed_at) in closed {
        if subjects.iter().any(|s| subject_names(s, id)) {
            f.landed += 1;
            f.classes.push(Class::Landed);
            continue;
        }
        let waiting = branches
            .iter()
            .find(|b| b.trim_end().ends_with(&format!("/{id}")))
            .filter(|br| awaits_certification(row_of(id)) && !no_own_commit(repo, br.trim()));
        if waiting.is_none() {
            f.classes.push(Class::NotWaiting);
            continue;
        }
        f.anomaly += 1;
        let age_mins = parse_iso8601(closed_at)
            .map(|t| (now - t) / 60)
            .unwrap_or(9_999_999);
        if !queued(id) && age_mins > cert_win_mins {
            f.classes.push(Class::Stranded);
        } else {
            f.awaiting += 1;
            f.classes.push(Class::Awaiting);
        }
    }
    f
}

/// `git cherry` prints `+` for each commit not on the land ref; none means the branch never
/// made a commit of its own. A failed cherry is not evidence of anything.
fn branch_has_no_own_commit(repo: &Path, land_ref: &str, branch: &str) -> bool {
    io::git_held(repo, &["cherry", land_ref, branch])
        .map(|o| !o.lines().any(|l| l.starts_with('+')))
        .unwrap_or(false)
}

/// Whether the gate-worker holds a job for this bead's branch, in the inbox or claimed by any slot.
fn gate_queued(run: &Path, id: &str) -> bool {
    let root = run.join("gate-worker");
    let want = format!("spira/{id}");
    let mut dirs = vec![root.join("inbox"), root.join("claimed")];
    if let Ok(rd) = std::fs::read_dir(root.join("claimed")) {
        dirs.extend(rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.path()));
    }
    dirs.iter().any(|d| {
        std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                std::fs::read_to_string(e.path())
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .map(|j| {
                        j.get("branch").and_then(Value::as_str) == Some(want.as_str())
                            || j.get("bead").and_then(Value::as_str) == Some(id)
                    })
                    .unwrap_or(false)
            })
    })
}

/// An unlanded, branch-carrying finished bead the funnel counts (split by age into stranded
/// and awaiting): one the machine holds handed on and not yet certified. Before sp-mve9i the
/// test was "no lifecycle row at all" — a bd-closed bead the machine never took — which can
/// no longer happen once "finished" is the row's own answer, so it left the counters at zero.
fn awaits_certification(row: Option<&super::lc::Row>) -> bool {
    row.is_some_and(|r| r.state == "SUBMITTED")
}

/// When a plan bead's builder finished it, for the 24h funnel: only a bead the machine has
/// past the builder counts; the time is bd's `closed_at`/`updated_at` (content), else the
/// lifecycle row's lease/state time is unknown and the bead is skipped.
fn finished_at(bead: &Value, row: Option<&super::lc::Row>) -> Option<i64> {
    if !row.is_some_and(|r| r.past_builder()) {
        return None;
    }
    let at = bead
        .get("closed_at")
        .or_else(|| bead.get("updated_at"))
        .and_then(Value::as_str)
        .unwrap_or("");
    parse_iso8601(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tyn94cq)]
    #[test]
    fn the_funnel_moves_on_a_new_or_reclassified_bead_and_not_on_one_ageing_out() {
        let bead = |id: &str, finished: i64, class: Class| {
            (
                id.to_string(),
                Member {
                    finished,
                    repo: "r".into(),
                    class,
                },
            )
        };
        let of = |m: Vec<(String, Member)>| m.into_iter().collect::<BTreeMap<_, _>>();
        let was = of(vec![
            bead("a", 100, Class::Landed),
            bead("b", 900, Class::Awaiting),
        ]);
        let cut = 500;
        assert!(
            !funnel_moved(&was, &of(vec![bead("b", 900, Class::Awaiting)]), cut),
            "a left the window"
        );
        assert!(
            funnel_moved(&was, &of(vec![bead("a", 100, Class::Landed)]), cut),
            "b was taken back while inside it"
        );
        assert!(
            funnel_moved(
                &was,
                &of(vec![
                    bead("a", 100, Class::Landed),
                    bead("b", 900, Class::Stranded)
                ]),
                cut
            ),
            "b became overdue"
        );
        let mut grown = of(vec![
            bead("a", 100, Class::Landed),
            bead("b", 900, Class::Awaiting),
        ]);
        grown.extend([bead("c", 950, Class::Landed)]);
        assert!(funnel_moved(&was, &grown, cut), "a new one");
    }

    fn row(state: &str) -> super::super::lc::Row {
        super::super::lc::Row {
            bead_id: "sp-a".into(),
            state: state.into(),
            ..Default::default()
        }
    }

    /// sp-mve9i: a branch's bead is done by its lifecycle row, never bd's status.
    #[test_id(tk03ad1)]
    #[test]
    fn a_branch_bead_is_done_by_its_lifecycle_row() {
        assert_eq!(
            status_of_row(Some(&row("SUBMITTED"))),
            Some(BeadStatus::Closed {
                submitted: true,
                since: None
            })
        );
        assert_eq!(
            status_of_row(Some(&row("IN_DELIVERY"))),
            Some(BeadStatus::Closed {
                submitted: true,
                since: None
            })
        );
        assert_eq!(
            status_of_row(Some(&row("LANDED"))),
            Some(BeadStatus::Closed {
                submitted: false,
                since: None
            })
        );
        let timed = crate::probes::lc::Row {
            since: Some(42),
            ..row("LANDED")
        };
        assert_eq!(
            status_of_row(Some(&timed)),
            Some(BeadStatus::Closed {
                submitted: false,
                since: Some(42)
            })
        );
        assert_eq!(status_of_row(Some(&row("REWORK"))), Some(BeadStatus::Open));
        assert_eq!(status_of_row(None), None);
        assert_eq!(bead_status("sp-a", None), BeadStatus::ProbeFailed);
    }

    /// sp-mve9i: the funnel counts what the machine has past the builder, whatever bd says.
    #[test_id(tuyuv35)]
    #[test]
    fn the_funnel_counts_lifecycle_finished_beads() {
        let b: Value = serde_json::json!({"id": "sp-a", "status": "open", "closed_at": "2026-10-01T00:00:00Z"});
        assert!(finished_at(&b, Some(&row("CERTIFIED"))).is_some());
        let closed: Value = serde_json::json!({"id": "sp-a", "status": "closed", "closed_at": "2026-10-01T00:00:00Z"});
        assert!(finished_at(&closed, Some(&row("REWORK"))).is_none());
        assert!(finished_at(&closed, None).is_none());
    }

    /// sp-mve9i: the unlanded/stranded funnel counts finished beads still waiting on their
    /// certification — a SUBMITTED row — never "no row", which a finished bead cannot have.
    #[test_id(tjq72mf)]
    #[test]
    fn the_unlanded_funnel_counts_beads_awaiting_certification() {
        assert!(awaits_certification(Some(&row("SUBMITTED"))));
        assert!(
            !awaits_certification(Some(&row("CERTIFIED"))),
            "certified: the round's to deliver"
        );
        assert!(
            !awaits_certification(Some(&row("IN_DELIVERY"))),
            "judged by its batch"
        );
        assert!(!awaits_certification(Some(&row("LANDED"))));
        assert!(!awaits_certification(None), "not finished");
    }

    /// sp-mve9i: a branch whose bead the machine has IN_DELIVERY is past the builder, so it
    /// reads "done" — but the delivery pipeline holds it: its stranding is the BATCHED check
    /// (no open batch names it), never the closed-bead stranding. With bd status it was never
    /// "closed" here, so both checks ran as they should; with the lifecycle row they must be
    /// told apart explicitly.
    #[test_id(t4wm4py)]
    #[test]
    fn a_delivering_branch_is_judged_by_its_batch_not_as_a_stranded_closed_bead() {
        assert_eq!(
            closed_branch_class("push", true, false, true),
            ClosedClass::Delivering
        );
        assert_eq!(
            closed_branch_class("push", true, false, false),
            ClosedClass::Stranded
        );
        assert_eq!(
            closed_branch_class("queue.local", true, false, false),
            ClosedClass::AwaitingRound
        );
        assert_eq!(
            closed_branch_class("push", false, true, false),
            ClosedClass::BatchBranch
        );
        assert!(batched_check_applies(
            &BeadStatus::Closed {
                submitted: true,
                since: None
            },
            true
        ));
        assert!(batched_check_applies(&BeadStatus::Open, true));
        assert!(!batched_check_applies(&BeadStatus::Open, false));
    }

    #[test_id(ttud413)]
    #[test]
    fn a_bead_between_two_rounds_is_not_stranded_until_the_grace_has_passed() {
        let now = 1_000_000;
        assert_eq!(
            stranded_since(Some(now - 40), now, 300),
            None,
            "left a batch 40s ago"
        );
        assert_eq!(
            stranded_since(Some(now - 360), now, 300),
            Some(now - 360),
            "six minutes outside every batch"
        );
        assert_eq!(
            stranded_since(None, now, 300),
            None,
            "no state time: cannot tell"
        );
    }

    #[test_id(t3xj7kx)]
    #[test]
    fn a_stranded_bead_is_reported_with_the_time_it_is_aged_from() {
        let no_batch: Option<ForgeBatch> = Some(ForgeBatch::default());
        let t = tally_of(
            "spira/sp-bat 90000\n",
            &[("sp-bat", 100_000 - 360)],
            Some(&no_batch),
            1800,
        );
        assert_eq!(t.batched_stranded_ages, ["sp-bat=99640"]);
        let t = tally_of(
            "spira/sp-bat 90000\n",
            &[("sp-bat", 100_000 - 40)],
            Some(&no_batch),
            1800,
        );
        assert_eq!(t.batched_stranded, 0, "between two rounds for 40s");
    }

    #[test_id(tf8vkzs)]
    #[test]
    fn a_stranded_closed_branch_is_aged_from_when_its_row_went_terminal_and_is_named() {
        let four_days_old = 100_000 - 4 * 86_400;
        let t = tally_of(&format!("spira/sp-done {four_days_old}\n"), &[], None, 1800);
        assert_eq!(
            (t.closed_stranded, t.closed_stranded_oldest),
            (1, Some(100_000 - 60))
        );
        assert_eq!(t.closed_stranded_names, ["sp-done"]);
        let mut out = Kv::new();
        push_closed_stranded(&mut out, &t);
        let get = |k: &str| out.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(
            get("SP_CLOSED_STRANDED_OLDEST_H"),
            Some("99940"),
            "the time it is aged from"
        );
        assert_eq!(get("SP_CLOSED_STRANDED_NAMES"), Some("sp-done"));
        let t = tally_of(
            &format!("spira/sp-undated {four_days_old}\n"),
            &[],
            None,
            1800,
        );
        assert_eq!(
            (t.closed_stranded, t.closed_stranded_oldest),
            (1, None),
            "no state time: counted, not aged"
        );
    }

    #[test_id(ti5c4v7)]
    #[test]
    fn a_forge_batch_on_the_store_names_its_members() {
        let show = |repo: &str| match repo {
            "r" => Some(
                "batch_id=r-1\nforge.phase=armed\npr=1\nbranch=spira/queue/r-1\nmembers=sp-in:t\n"
                    .to_string(),
            ),
            "s" => Some(String::new()),
            _ => None,
        };
        let f = forge_batches(&["r".into(), "s".into(), "lost".into()], &show);
        let r = f["r"].as_ref().expect("r answered");
        assert!(r.members.contains("sp-in") && !r.members.contains("sp-out"));
        assert_eq!(f["s"], Some(ForgeBatch::default()), "no record: no batch");
        assert_eq!(f["lost"], None, "cannot tell is not no batch");
    }

    #[test_id(t6yari0)]
    #[test]
    fn a_submitted_bead_awaits_a_round_only_under_queue_local() {
        assert!(awaits_round("queue.local", true));
        assert!(!awaits_round("queue", true));
        assert!(!awaits_round("push", true));
        assert!(!awaits_round("queue.local", false));
    }

    const TEST_GRACE: i64 = 137;

    fn tally_of(
        lines: &str,
        delivering: &[(&str, i64)],
        batch: Option<&Option<ForgeBatch>>,
        wait: i64,
    ) -> Tally {
        tally_with_rounds(lines, delivering, batch, wait, &Some(HashSet::new()))
    }

    fn tally_with_rounds(
        lines: &str,
        delivering: &[(&str, i64)],
        batch: Option<&Option<ForgeBatch>>,
        wait: i64,
        rounds: &Option<HashSet<String>>,
    ) -> Tally {
        let in_delivery: HashMap<String, super::super::lc::LcRow> = delivering
            .iter()
            .map(|(id, at)| {
                (
                    id.to_string(),
                    super::super::lc::LcRow {
                        id: id.to_string(),
                        state: "IN_DELIVERY".into(),
                        reason: String::new(),
                        updated_at: Some(*at),
                    },
                )
            })
            .collect();
        let ctx = Ctx {
            now: 100_000,
            repo: "r",
            batch_wait: wait,
            grace: TEST_GRACE,
            land: "push",
            in_delivery: &in_delivery,
            round_members: rounds,
            forge_batch: batch,
        };
        let status = |id: &str| match id {
            "sp-open" | "sp-bat" => BeadStatus::Open,
            "sp-done" => BeadStatus::Closed {
                submitted: false,
                since: Some(100_000 - 60),
            },
            "sp-undated" => BeadStatus::Closed {
                submitted: false,
                since: None,
            },
            "sp-lookup" => BeadStatus::ProbeFailed,
            _ => BeadStatus::NoBead,
        };
        let mut t = Tally::default();
        t.tally(lines, &ctx, &status, None, &|b| b.ends_with("true-stray"));
        t
    }

    #[test_id(tqx1k72)]
    #[test]
    fn the_oldest_unsent_time_comes_with_the_branch_and_repository_it_belongs_to() {
        let mut out = Kv::new();
        let in_delivery = HashMap::new();
        let rounds = Some(HashSet::new());
        let mut t = Tally::default();
        for (repo, line) in [
            ("alpha", "spira/sp-new 196400\n"),
            ("beta", "spira/sp-old 92000\n"),
        ] {
            let ctx = Ctx {
                now: 200_000,
                repo,
                batch_wait: 1,
                grace: TEST_GRACE,
                land: "push",
                in_delivery: &in_delivery,
                round_members: &rounds,
                forge_batch: None,
            };
            t.tally(line, &ctx, &|_| BeadStatus::Open, None, &|_| false);
        }
        push_oldest(&mut out, &t);
        let get = |k: &str| out.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(
            (get("SP_UNSENT_OLDEST_H"), get("SP_UNSENT_OLDEST_AT")),
            (Some("92000"), Some("92000"))
        );
        assert_eq!(
            (get("SP_UNSENT_OLDEST_BRANCH"), get("SP_UNSENT_OLDEST_REPO")),
            (Some("spira/sp-old"), Some("beta"))
        );
        let mut none = Kv::new();
        push_oldest(&mut none, &Tally::default());
        assert_eq!(
            &none[2..],
            [
                ("SP_UNSENT_OLDEST_BRANCH".to_string(), "?".to_string()),
                ("SP_UNSENT_OLDEST_REPO".to_string(), "?".to_string())
            ]
        );
    }

    /// Runs `(repo, id, epoch, state, holds)` branches through the backlog the probe publishes
    /// from; `answered` is whether the lifecycle machine gave their rows.
    fn backlog_of(branches: &[(&str, &str, i64, &str, &[&str])], answered: bool) -> (Tally, Kv) {
        let (backlog, out) = backlog_on(branches, answered, &[]);
        (backlog.tally, out)
    }

    /// [`backlog_of`], with the branches of `on_land` having no commit outside the landing ref.
    fn backlog_on(
        branches: &[(&str, &str, i64, &str, &[&str])],
        answered: bool,
        on_land: &[&str],
    ) -> (Backlog, Kv) {
        let rows: HashMap<String, super::super::lc::Row> = branches
            .iter()
            .map(|(_, id, _, state, holds)| {
                let row = super::super::lc::Row {
                    bead_id: id.to_string(),
                    holds: holds.iter().map(|h| h.to_string()).collect(),
                    ..row(state)
                };
                (id.to_string(), row)
            })
            .collect();
        let in_delivery = HashMap::new();
        let rounds = Some(HashSet::new());
        let mut backlog = Backlog::new(answered.then_some(rows));
        for (repo, id, ts, _, _) in branches {
            let ctx = Ctx {
                now: 200_000,
                repo,
                batch_wait: 1,
                grace: TEST_GRACE,
                land: "push",
                in_delivery: &in_delivery,
                round_members: &rounds,
                forge_batch: None,
            };
            backlog.repo(&ctx, Some(&format!("spira/{id} {ts}\n")), &|b| {
                on_land.iter().any(|id| b == format!("spira/{id}"))
            });
        }
        let mut out = Kv::new();
        backlog.publish(&mut out);
        (backlog, out)
    }

    fn value<'a>(out: &'a Kv, key: &str) -> Option<&'a str> {
        out.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test_id(tzd22r6)]
    #[test]
    fn a_manually_held_branch_is_counted_and_named_but_is_never_the_oldest_unsent() {
        let (_, out) = backlog_of(
            &[
                ("alpha", "sp-held", 92000, "READY", &["manual"]),
                ("beta", "sp-free", 196400, "READY", &[]),
            ],
            true,
        );
        assert_eq!(
            (
                value(&out, "SP_UNSENT_OLDEST_BRANCH"),
                value(&out, "SP_UNSENT_OLDEST_REPO"),
                value(&out, "SP_UNSENT_OLDEST_H"),
            ),
            (Some("spira/sp-free"), Some("beta"), Some("196400"))
        );
        assert_eq!(
            (
                value(&out, "SP_UNSENT"),
                value(&out, "SP_UNSENT_HELD"),
                value(&out, "SP_UNSENT_HELD_NAMES"),
            ),
            (Some("2"), Some("1"), Some("sp-held"))
        );
    }

    #[test_id(txcjqxz)]
    #[test]
    fn when_every_unsent_branch_is_manually_held_there_is_no_oldest() {
        let (_, out) = backlog_of(&[("alpha", "sp-held", 92000, "READY", &["manual"])], true);
        assert_eq!(
            (
                value(&out, "SP_UNSENT_OLDEST_H"),
                value(&out, "SP_UNSENT_OLDEST_AT"),
                value(&out, "SP_UNSENT_OLDEST_BRANCH"),
                value(&out, "SP_UNSENT_OLDEST_REPO"),
            ),
            (Some("0"), Some("0"), Some("?"), Some("?"))
        );
    }

    #[test_id(tze4j5s)]
    #[test]
    fn a_branch_with_no_commit_of_its_own_is_never_the_oldest_unsent() {
        let (backlog, out) = backlog_on(
            &[
                ("alpha", "sp-bare", 92000, "READY", &[]),
                ("alpha", "sp-own", 196400, "READY", &[]),
            ],
            true,
            &["sp-bare"],
        );
        assert_eq!(
            (
                value(&out, "SP_UNSENT"),
                value(&out, "SP_UNSENT_OLDEST_BRANCH"),
                value(&out, "SP_UNSENT_OLDEST_H"),
                value(&out, "SP_UNSENT_OLDEST_AT"),
            ),
            (
                Some("2"),
                Some("spira/sp-own"),
                Some("196400"),
                Some("196400")
            )
        );
        let aged: Vec<f64> = pushed(&backlog)
            .into_iter()
            .filter(|(name, ..)| name == "spira_unsent_oldest_at")
            .map(|(_, at, _)| at)
            .collect();
        assert_eq!(aged, [196400.0]);
    }

    #[test_id(tqvehhy)]
    #[test]
    fn when_no_unsent_branch_has_a_commit_of_its_own_there_is_no_oldest() {
        let (_, out) = backlog_on(
            &[("alpha", "sp-bare", 92000, "READY", &[])],
            true,
            &["sp-bare"],
        );
        assert_eq!(
            (
                value(&out, "SP_UNSENT_OLDEST_H"),
                value(&out, "SP_UNSENT_OLDEST_AT"),
                value(&out, "SP_UNSENT_OLDEST_BRANCH"),
                value(&out, "SP_UNSENT_OLDEST_REPO"),
            ),
            (Some("0"), Some("0"), Some("?"), Some("?"))
        );
    }

    #[test_id(t5cvkzx)]
    #[test]
    fn a_manual_hold_on_a_terminal_row_leaves_its_branch_classified_as_before() {
        let (t, out) = backlog_of(&[("alpha", "sp-gone", 92000, "LANDED", &["manual"])], true);
        assert_eq!(value(&out, "SP_UNSENT_HELD"), Some("0"));
        assert_eq!(
            (t.done, t.closed_stranded_names),
            (1, vec!["sp-gone".to_string()])
        );
    }

    #[test_id(tosn7og)]
    #[test]
    fn an_unreadable_backlog_reads_unknown_held_branches_never_zero() {
        let (_, out) = backlog_of(&[("alpha", "sp-a", 92000, "READY", &[])], false);
        assert_eq!(value(&out, "SP_UNSENT"), Some("?"));
        assert_eq!(value(&out, "SP_UNSENT_OLDEST_H"), Some("?"));
        assert_eq!(value(&out, "SP_UNSENT_HELD"), Some("?"));
        assert_eq!(value(&out, "SP_UNSENT_HELD_NAMES"), Some("?"));
    }

    // covers: UC-cockpit-observability-12
    #[test_id(tdgh5as)]
    #[test]
    fn only_bead_backed_branches_count_and_a_no_bead_branch_is_orphan_work_or_unadopted() {
        let t = tally_of(
            "spira/sp-open 90000\nspira/sp-done 90000\nspira/tmp-stray 90000\nspira/sp-true-stray 90000\nspira/round-81 90000\nspira/queue/20260101 90000\nspira/sp-lookup 90000\n",
            &[],
            None,
            1,
        );
        assert_eq!(
            (t.n, t.done),
            (2, 1),
            "bead-backed branches only; no-bead, round, queue and failed lookups are not unsent"
        );
        assert_eq!((t.orphan_work, t.unadopted), (1, 1));
        assert_eq!(t.unadopted_names, ["sp-true-stray"]);
    }

    // covers: UC-cockpit-observability-12
    #[test_id(tp9hjy4)]
    #[test]
    fn a_batched_bead_outside_every_batch_is_stranded_and_one_waiting_past_the_wait_is_too_long() {
        let line = "spira/sp-bat 90000\n";
        let no_batch: Option<ForgeBatch> = Some(ForgeBatch::default());
        let stale = 100_000 - TEST_GRACE - 1;
        let t = tally_of(line, &[("sp-bat", stale)], Some(&no_batch), 60);
        assert_eq!(
            (t.batched_stranded, t.batched_stranded_names.as_slice()),
            (1, ["sp-bat".to_string()].as_slice())
        );
        assert_eq!(t.batched_too_long, 1);
        let t = tally_of(line, &[("sp-bat", 100_000 - 5)], Some(&no_batch), 60);
        assert_eq!(
            (t.batched_stranded, t.batched_too_long),
            (0, 0),
            "inside the grace and the wait"
        );
        let member = Some(ForgeBatch {
            members: ["sp-bat".to_string()].into(),
        });
        assert_eq!(
            tally_of(line, &[("sp-bat", stale)], Some(&member), 60).batched_stranded,
            0,
            "a batch member is not stranded"
        );
        assert_eq!(
            tally_of(line, &[("sp-bat", stale)], Some(&None), 60).batched_stranded,
            0,
            "an unreadable batch cannot be told stranded"
        );
    }

    // covers: UC-cockpit-observability-12
    #[test_id(tpjvc39)]
    #[test]
    fn a_delivering_bead_whose_round_view_is_unreadable_is_not_stranded() {
        let line = "spira/sp-bat 90000\n";
        let stale = 100_000 - TEST_GRACE - 1;
        let t = tally_with_rounds(line, &[("sp-bat", stale)], None, 60, &None);
        assert_eq!(t.batched_stranded, 0);
        let named = Some(HashSet::from(["sp-bat".to_string()]));
        let t = tally_with_rounds(line, &[("sp-bat", stale)], None, 60, &named);
        assert_eq!(
            t.batched_stranded, 0,
            "a round naming the bead keeps it from stranding"
        );
        let t = tally_with_rounds(line, &[("sp-bat", stale)], None, 60, &Some(HashSet::new()));
        assert_eq!(
            t.batched_stranded, 1,
            "a readable view that does not name it is a stranding"
        );
    }

    fn pushed(backlog: &Backlog) -> Vec<(String, f64, Option<String>)> {
        let cap = spira_otel::metrics::fixture::Capture::start();
        let sink = MetricsSink::new(
            Some(&cap.addr),
            "fixture",
            std::time::Duration::from_secs(5),
        );
        // A push returns only once the capture has recorded it.
        backlog.push_metrics(&sink, 100_000);
        let samples = cap.samples(0);
        let mut got: Vec<_> = samples
            .into_iter()
            .map(|s| (s.name, s.value, s.labels.into_values().next()))
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        got
    }

    fn series(name: &str, value: f64) -> (String, f64, Option<String>) {
        (name.to_string(), value, None)
    }

    fn answered(tally: Tally) -> Backlog {
        Backlog {
            rows: Some(HashMap::new()),
            tally,
            fail: false,
        }
    }

    #[test_id(tbdu2fx)]
    #[test]
    fn the_probe_pushes_each_backlog_reading_as_a_gauge_of_what_it_counted_or_saw() {
        let no_batch: Option<ForgeBatch> = Some(ForgeBatch::default());
        let lines = "spira/sp-open 80000\nspira/sp-done 70000\nspira/sp-bat 90000\nspira/tmp-stray 90000\nspira/sp-true-stray 90000\n";
        let t = tally_of(
            lines,
            &[("sp-bat", 100_000 - TEST_GRACE - 1)],
            Some(&no_batch),
            1800,
        );
        let mut out = Kv::new();
        push_oldest(&mut out, &t);
        let oldest: f64 = value(&out, "SP_UNSENT_OLDEST_H").unwrap().parse().unwrap();
        assert_eq!(oldest, 80000.0);
        assert_eq!(
            pushed(&answered(t)),
            [
                series("spira_batched_stranded", 1.0),
                (
                    "spira_closed_stranded_oldest_at".to_string(),
                    99940.0,
                    Some("stranded".to_string())
                ),
                series("spira_orphan_work", 1.0),
                series("spira_unadopted_refs", 1.0),
                (
                    "spira_unsent_oldest_at".to_string(),
                    oldest,
                    Some("r".to_string())
                ),
            ]
        );
    }

    #[test_id(t8ae9ex)]
    #[test]
    fn a_backlog_with_nothing_unsent_or_stranded_pushes_the_time_it_looked() {
        assert_eq!(
            pushed(&answered(Tally::default())),
            [
                series("spira_batched_stranded", 0.0),
                (
                    "spira_closed_stranded_oldest_at".to_string(),
                    100_000.0,
                    Some("none".to_string())
                ),
                series("spira_orphan_work", 0.0),
                series("spira_unadopted_refs", 0.0),
                (
                    "spira_unsent_oldest_at".to_string(),
                    100_000.0,
                    Some("-".to_string())
                ),
            ]
        );
    }

    #[test_id(tl759gc)]
    #[test]
    fn an_unreadable_backlog_pushes_no_reading() {
        let mut unreadable = answered(Tally::default());
        unreadable.fail = true;
        assert_eq!(pushed(&unreadable), []);
    }

    #[test_id(tc6uwox)]
    #[test]
    fn a_pass_that_could_not_read_something_pushes_no_reading_that_found_nothing_there() {
        let stale = 100_000 - TEST_GRACE - 1;
        let lines = "spira/sp-lookup 90000\nspira/sp-bat 90000\n";
        let mut t = tally_with_rounds(lines, &[("sp-bat", stale)], None, 1800, &None);
        t.delivery_unread = true;
        assert_eq!(
            pushed(&answered(t)),
            [(
                "spira_unsent_oldest_at".to_string(),
                90000.0,
                Some("r".to_string())
            )]
        );
        let t = tally_of("spira/sp-lookup 90000\n", &[], None, 1800);
        assert_eq!(
            pushed(&answered(t)),
            [series("spira_batched_stranded", 0.0)]
        );
        let t = tally_of(
            "spira/sp-lookup 90000\nspira/tmp-stray 90000\n",
            &[],
            None,
            1800,
        );
        assert_eq!(
            pushed(&answered(t)),
            [
                series("spira_batched_stranded", 0.0),
                series("spira_orphan_work", 1.0),
            ],
            "what was found is still reported"
        );
    }

    // covers: UC-cockpit-observability-10
    #[test_id(t5oyoqd)]
    #[test]
    fn a_closed_bead_is_landed_only_when_a_commit_subject_names_it() {
        let submitted = row("SUBMITTED");
        let now = 100_000;
        let recent = "1970-01-02T03:00:00Z"; // inside the certification window of `now`
        let closed = [
            ("sp-a", "r", recent),
            ("sp-b", "r", recent),
            ("sp-c", "r", recent),
            ("sp-d", "r", recent),
        ];
        let subjects = [
            "spira: land sp-a",
            "tidy up, see also sp-b and sp-c",
            "spira: land sp-dd",
        ];
        let branches = ["origin/spira/sp-b", "origin/spira/sp-d"];
        let f = classify_landing(
            &closed,
            &subjects,
            &branches,
            &|_| Some(&submitted),
            now,
            90,
            &|_, _| false,
            &|_| false,
        );
        assert_eq!(
            f.landed, 1,
            "sp-a only: a body mention and a longer id are not landings"
        );
        assert_eq!(
            f.anomaly, 2,
            "sp-b and sp-d: closed, branch, no landing; sp-c has neither and is not an anomaly"
        );
    }

    // covers: UC-cockpit-observability-10
    #[test_id(tpg4kt2)]
    #[test]
    fn a_waiting_bead_names_the_second_it_is_first_read_as_stranded() {
        let closed = "2026-01-01T00:00:00Z";
        let at = stranded_at(closed, 90).unwrap();
        let row = row("SUBMITTED");
        let read = |now: i64| {
            classify_landing(
                &[("sp-w", "spira", closed)],
                &[],
                &["spira/sp-w"],
                &|_| Some(&row),
                now,
                90,
                &|_, _| false,
                &|_| false,
            )
            .classes[0]
        };
        assert_eq!((read(at - 1), read(at)), (Class::Awaiting, Class::Stranded));
    }

    #[test_id(tdjod75)]
    #[test]
    fn a_delivering_bead_names_the_next_second_it_turns_stranded_or_delivering_too_long() {
        let line = "spira/sp-bat 1";
        let entered = 100_000 - 10;
        let t = tally_of(line, &[("sp-bat", entered)], None, 600);
        assert_eq!(t.due, Some(entered + TEST_GRACE));
        let t = tally_of(line, &[("sp-bat", 100_000 - TEST_GRACE - 1)], None, 600);
        assert_eq!(t.due, Some(100_000 - TEST_GRACE - 1 + 600 + 1));
        let t = tally_of(line, &[("sp-bat", 1)], None, 600);
        assert_eq!(t.due, None, "both have already turned");
    }

    #[test_id(tvvp9ca)]
    #[test]
    fn an_unlanded_branch_is_stranded_only_past_the_certification_window_and_with_no_gate_job() {
        let submitted = row("SUBMITTED");
        let now = parse_iso8601("2026-01-01T12:00:00Z").unwrap();
        let closed = [
            ("sp-old", "r", "2026-01-01T08:00:00Z"),
            ("sp-queued", "r", "2026-01-01T08:00:00Z"),
            ("sp-new", "r", "2026-01-01T11:50:00Z"),
            ("sp-empty", "r", "2026-01-01T08:00:00Z"),
        ];
        let branches = [
            "origin/spira/sp-old",
            "origin/spira/sp-queued",
            "origin/spira/sp-new",
            "origin/spira/sp-empty",
        ];
        let f = classify_landing(
            &closed,
            &[],
            &branches,
            &|_| Some(&submitted),
            now,
            90,
            &|_, br| br.ends_with("sp-empty"),
            &|id| id == "sp-queued",
        );
        assert_eq!(
            (f.anomaly, f.awaiting),
            (3, 2),
            "a branch with no commit of its own is no anomaly"
        );
        assert_eq!(
            f.classes,
            [
                Class::Stranded,
                Class::Awaiting,
                Class::Awaiting,
                Class::NotWaiting
            ]
        );
        let certified = row("CERTIFIED");
        let f = classify_landing(
            &closed,
            &[],
            &branches,
            &|_| Some(&certified),
            now,
            90,
            &|_, _| false,
            &|_| false,
        );
        assert_eq!(f.anomaly, 0, "only a SUBMITTED bead awaits certification");
    }

    #[test_id(t53solv)]
    #[test]
    fn gate_queue_matches_inbox_and_claimed_slots_by_branch() {
        let d = testkit::TempDir::new("cc-unsent-queue");
        let gw = d.path().join("gate-worker");
        std::fs::create_dir_all(gw.join("inbox")).unwrap();
        std::fs::create_dir_all(gw.join("claimed/2")).unwrap();
        std::fs::write(
            gw.join("inbox/a.json"),
            r#"{"branch":"spira/sp-in","bead":"sp-in"}"#,
        )
        .unwrap();
        std::fs::write(
            gw.join("claimed/2/b.json"),
            r#"{"branch":"spira/sp-cl","bead":"sp-cl"}"#,
        )
        .unwrap();
        assert!(gate_queued(d.path(), "sp-in"));
        assert!(gate_queued(d.path(), "sp-cl"));
        assert!(!gate_queued(d.path(), "sp-old"));
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test_id(tzr1v8k)]
    #[test]
    fn the_funnel_reads_the_remote_tracking_refs_as_they_are_and_asks_the_remote_for_nothing() {
        let d = testkit::TempDir::new("unsent-no-fetch");
        let (remote, local) = (d.join("remote.git"), d.join("local"));
        std::fs::create_dir_all(&local).unwrap();
        sh(
            d.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                remote.to_str().unwrap(),
            ],
        );
        sh(&local, &["init", "-q", "-b", "main"]);
        sh(&local, &["commit", "-q", "--allow-empty", "-m", "first"]);
        sh(
            &local,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        sh(
            &local,
            &[
                "push",
                "-q",
                "origin",
                "main",
                "main:refs/heads/spira/sp-theirs",
            ],
        );
        sh(&local, &["fetch", "-q", "origin"]);
        sh(&local, &["branch", "-q", "--set-upstream-to=origin/main"]);
        let asked = d.join("asked-the-remote");
        let upload = d.join("upload-pack");
        testkit::write_exe(
            &upload,
            &format!(
                "#!/bin/sh\ntouch '{}'\nexec git-upload-pack \"$@\"\n",
                asked.display()
            ),
        );
        sh(
            &local,
            &[
                "config",
                "remote.origin.uploadpack",
                upload.to_str().unwrap(),
            ],
        );
        sh(&local, &["fetch", "-q", "origin"]);
        assert!(
            asked.exists(),
            "a fetch reaches the remote's upload-pack, so the marker can tell"
        );
        std::fs::remove_file(&asked).unwrap();
        let views = |local: &Path| {
            let mut v = repo_view(local, "origin/main", None).unwrap();
            v.branches = v.branches.map(|b| b.trim().to_string());
            v
        };
        let before = views(&local);
        assert_eq!(before.branches.as_deref(), Some("origin/spira/sp-theirs"));

        sh(&remote, &["branch", "spira/sp-new", "main"]);
        let after = views(&local);
        assert_eq!(
            after.branches, before.branches,
            "a branch only the remote has is not read until a push or fetch moves the tracking ref"
        );
        assert_eq!(
            sh(
                &local,
                &["for-each-ref", "refs/remotes/origin/spira/sp-new"]
            ),
            ""
        );

        let tip = sh(&local, &["rev-parse", "HEAD"]);
        sh(
            &local,
            &["update-ref", "refs/remotes/origin/spira/sp-moved", &tip],
        );
        assert_eq!(
            views(&local).branches.as_deref(),
            Some("origin/spira/sp-moved\norigin/spira/sp-theirs")
        );
        assert!(!asked.exists(), "reading the views never asked the remote");
    }
}

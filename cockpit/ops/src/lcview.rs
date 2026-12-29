//! lc-view — the operator's view of the world through the lifecycle state machine (sp-lpw5ol).
//!
//! The ops pane used to read bead state from `bd`, whose status lags the lifecycle both ways
//! (2026-10-06: 73 beads lifecycle-READY with their own commits already on main; landed work
//! shown as ready P0s). This view reads state ONLY from `spira-lc`; `work list` supplies the
//! title and priority it cannot, and the landing ref's own commits reveal drift (a bead the
//! lifecycle still calls READY/REWORK whose own commit is on the base). It never runs `bd`.
//!
//! One `Snapshot` (what was gathered) → one `View` (everything derived: counts, groups,
//! orderings) → two renderers: the terminal pane (`render`) and the phone page (`render_html`,
//! served by loom from the document the scheduler writes). Both draw the same `View`, so the
//! pane and the page cannot disagree about a number. Everything below the gather is pure.

use saga::{Body, Entry, Sort, Speaker};
use serde::{Deserialize, Serialize};
use spira_config::scoped_stop::{RepoStop, Reservation};
use spira_store::asks::Lookup;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Every running unit of work as the collector's `inflight` probe composed it: the headline
/// segment and one `kind|subject|detail|started|done|total` row per unit. An empty `seg` is a
/// snapshot that never carried it, which reads as unknown, never as idle.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Inflight {
    pub seg: String,
    pub rows: Vec<String>,
}

impl Inflight {
    pub fn from_cockpit_env(snap: &crate::health::model::Snapshot) -> Inflight {
        let seg = snap.get("SP_INFLIGHT_SEG").unwrap_or("").to_string();
        let rows = (0..)
            .map_while(|i| {
                snap.get(&format!("SP_INFLIGHT_ROW{i}"))
                    .filter(|s| !s.is_empty())
            })
            .map(String::from)
            .collect();
        Inflight { seg, rows }
    }
}

/// When the 7-day window fills at the current burn rate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FullAt {
    At(i64),
    Full,
    NotBeforeReset,
    #[default]
    Unknown,
}

/// One rate-limit window; `None` where the account's reading has no live value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub pct: Option<i64>,
    pub resets_at: Option<i64>,
}

/// One builder sign-in as the collector's rate-limit probe published it; every unread field is
/// unknown, never zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsage {
    pub name: String,
    pub five_hour: UsageWindow,
    pub seven_day: UsageWindow,
    /// When the seven-day window fills.
    pub full: FullAt,
    pub observed_at: Option<i64>,
    /// The newest attempt to read the account failed; the figures are the last good reading's.
    #[serde(default)]
    pub failed: bool,
    /// The kind of account in the operator's words.
    #[serde(default)]
    pub kind: String,
    /// Out of the rotation: its sign-in failed and nobody cleared it.
    #[serde(default)]
    pub out: bool,
    /// Its kind reports no usage window at all.
    #[serde(default)]
    pub no_usage: bool,
    /// What a session on it has been seen to use of each window, as words; empty until seen.
    #[serde(default)]
    pub costs: String,
}

impl AccountUsage {
    /// Every account of `env`, in roster order; none when the roster is unknown. `_AGE` is when
    /// the reading was observed and `_MIN` when its window resets. The ETA's seconds count from
    /// the observation.
    pub fn roster_from_cockpit_env(env: &crate::health::model::Snapshot) -> Vec<AccountUsage> {
        let count = env
            .get("SP_RATELIM_N")
            .and_then(|v| v.parse::<usize>().ok());
        (0..count.unwrap_or(0))
            .map(|i| {
                let get = |suffix: &str| env.get(&format!("SP_RATELIM{i}_{suffix}"));
                let n = |suffix: &str| get(suffix).and_then(|v| v.parse::<i64>().ok());
                let window = |w: &str| UsageWindow {
                    pct: n(&format!("{w}_PCT")),
                    resets_at: n(&format!("{w}_MIN")),
                };
                let observed_at = n("AGE");
                AccountUsage {
                    name: get("NAME").unwrap_or("?").to_string(),
                    five_hour: window("5H"),
                    seven_day: window("7D"),
                    full: match (get("7D_ETA"), n("7D_ETA")) {
                        (Some("-"), _) => FullAt::NotBeforeReset,
                        (_, Some(0)) => FullAt::Full,
                        (_, Some(secs)) => {
                            observed_at.map_or(FullAt::Unknown, |at| FullAt::At(at + secs))
                        }
                        _ => FullAt::Unknown,
                    },
                    observed_at,
                    failed: get("FAILED").is_some(),
                    kind: get("KIND").unwrap_or("?").to_string(),
                    out: get("OUT").is_some(),
                    no_usage: get("NOUSAGE").is_some(),
                    costs: get("COSTS").filter(|c| *c != "-").unwrap_or("").to_string(),
                }
            })
            .collect()
    }
}

/// One lifecycle row, as `spira-lc list` prints it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub id: String,
    pub state: String,
    pub holder: Option<String>,
    pub holds: Vec<String>,
    pub reason: Option<String>,
    pub updated_at: i64,
    pub since: i64,
    pub lease_until: Option<i64>,
    #[serde(default)]
    pub persona: Option<String>,
    #[serde(default)]
    pub rework: bool,
    #[serde(default)]
    pub claimable: Option<bool>,
    #[serde(default)]
    pub blocker: Option<String>,
    /// The claim view's answer for this READY or REWORK row (`claim_view`).
    #[serde(default)]
    pub claim: Option<ClaimView>,
    pub repo: String,
    #[serde(default)]
    pub tip: Option<String>,
    #[serde(default)]
    pub sifted_tip: Option<String>,
    #[serde(default)]
    pub ejected_red_tip: Option<String>,
    /// Seconds of completed WORKING sessions, and builder claims (the lifecycle row's own figures).
    #[serde(default)]
    pub worked_s: i64,
    #[serde(default)]
    pub builder_claims: u32,
}

pub use spira_claim::verdicts::Kind;

/// The claim view's answer for one READY or REWORK row, as `spira-lc list` prints it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaimView {
    pub verdict: Kind,
    pub blocker: Option<String>,
    pub runes: Vec<String>,
}

/// The `claim_view` of a `list` row: `None` for a state the view does not cover. A READY or
/// REWORK row without it, or with a verdict this build does not know, is an error naming the bead.
pub fn claim_view(row: &serde_json::Value) -> Result<Option<ClaimView>, String> {
    let id = row["bead_id"].as_str().unwrap_or("?");
    if !matches!(row["state"].as_str(), Some("READY" | "REWORK")) {
        return Ok(None);
    }
    let v = match row.get("claim_view") {
        Some(v) if v.is_object() => v,
        _ => return Err(format!("bead row {id} has no claim_view column")),
    };
    let word = v["verdict"].as_str().unwrap_or("");
    let verdict = spira_claim::verdicts::Kind::from_word(word).ok_or_else(|| {
        format!("bead row {id} has a claim_view verdict this build does not know: {word:?}")
    })?;
    Ok(Some(ClaimView {
        verdict,
        blocker: v["blocker"].as_str().map(String::from),
        runes: v["runes"]
            .as_array()
            .map(|r| {
                r.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
    }))
}

/// Whether a rune's dispatcher would start this bead: the one count the pane and Loom share.
pub fn claimable(v: &ClaimView) -> bool {
    v.verdict == spira_claim::verdicts::Kind::Claimable && !v.runes.is_empty()
}

/// Derives `claimable` and `cannot_tell` from the rows of the `list --live` read that made them.
pub fn apply_claim_views(s: &mut Snapshot) {
    let of = |keep: fn(&ClaimView) -> bool| {
        s.rows
            .iter()
            .filter(|r| r.claim.as_ref().is_some_and(keep))
            .map(|r| r.id.clone())
            .collect::<Vec<_>>()
    };
    let (claimable_ids, cannot_tell) = (
        of(claimable),
        of(|v| v.verdict == spira_claim::verdicts::Kind::CannotTell),
    );
    s.claimable = Some(claimable_ids);
    s.cannot_tell = cannot_tell;
}

/// A claim view older than this is unknown, not current.
pub const CLAIM_STALE_S: i64 = 60;

/// The keys the collector used to cache from the claimable queue; they are answered from the
/// claim view now, so a copy found in the snapshot is stale by construction.
pub fn is_claim_key(k: &str) -> bool {
    let row = k
        .strip_prefix("SP_NEXT")
        .map(|r| r.strip_suffix("_REPO").unwrap_or(r));
    matches!(k, "SP_READY" | "SP_SLOTS_READY")
        || row
            .is_some_and(|r| r == "_N" || (!r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())))
}

/// The claimable count and the NEXT rows as the claim view answers them: the one `View` the
/// pane draws and the Now page counts, so N, READY and the rows cannot disagree.
pub fn claim_keys(snap: &Snapshot) -> Vec<(String, String)> {
    const MAX_NEXT_ROWS: usize = 5;
    let v = view(snap);
    let n = if v.next_unknown {
        "?".to_string()
    } else {
        v.next_count.to_string()
    };
    let mut out = vec![
        ("SP_NEXT_N".to_string(), n.clone()),
        ("SP_READY".to_string(), n.clone()),
        ("SP_SLOTS_READY".to_string(), n),
    ];
    for (i, it) in v.next.iter().take(MAX_NEXT_ROWS).enumerate() {
        out.push((
            format!("SP_NEXT{i}"),
            format!("{} {} {} {}", it.prio, it.persona, it.id, it.title),
        ));
        out.push((format!("SP_NEXT{i}_REPO"), it.repo.clone()));
    }
    out
}

/// The document the scheduler keeps in `view_dir` (`spira_config::cockpit_view_dir`).
pub fn document_path(view_dir: &std::path::Path) -> std::path::PathBuf {
    view_dir.join("snapshot.json")
}

/// The log tails the document's writer keeps beside it: a working dwarf's log moves continuously,
/// and the rest of the document does not move with it.
pub fn tails_path(view_dir: &std::path::Path) -> std::path::PathBuf {
    view_dir.join("tails.json")
}

/// The document's seconds since its last write or quiet touch at `now`; `None` when it cannot be stat'd.
pub fn document_age(path: &std::path::Path, now: i64) -> Option<i64> {
    let m = std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(now - m.as_secs() as i64)
}

/// The document in `view_dir`, with the tails kept beside it, and its age at `now`: that of the
/// writer's latest write or touch of either file.
pub fn read_document(view_dir: &std::path::Path, now: i64) -> Result<(Snapshot, i64), String> {
    let path = document_path(view_dir);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut snap: Snapshot =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut age = document_age(&path, now).unwrap_or(i64::MAX);
    let tails = tails_path(view_dir);
    match std::fs::read_to_string(&tails) {
        Ok(text) => {
            snap.tails =
                serde_json::from_str(&text).map_err(|e| format!("{}: {e}", tails.display()))?;
            age = age.min(document_age(&tails, now).unwrap_or(i64::MAX));
        }
        // No writer has made one: the tails are those the document carries.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {}: {e}", tails.display())),
    }
    Ok((snap, age))
}

/// [`read_document`] for a reader that judges whether the document is current. The scheduler
/// rewrites it only when what it shows changes, so one older than [`CLAIM_STALE_S`] is as old as
/// the last fire of its writer (`writer_age`, asked only then), when that is newer. A document
/// whose last read was good when written was still good at that fire.
pub fn read_document_of(
    view_dir: &std::path::Path,
    now: i64,
    writer_age: impl FnOnce(i64) -> Option<i64>,
) -> Result<(Snapshot, i64), String> {
    let (mut snap, age) = read_document(view_dir, now)?;
    if age <= CLAIM_STALE_S {
        return Ok((snap, age));
    }
    let Some(writer) = writer_age(now).filter(|w| *w < age) else {
        return Ok((snap, age));
    };
    if snap.good_at > 0 && snap.good_at >= snap.now {
        (snap.now, snap.good_at) = (now - writer, now - writer);
    }
    Ok((snap, writer))
}

/// Seconds at `now` that the document's writer is overdue for a wake it is owed, by the configured scheduler.
pub fn scheduler_writer_age(now: i64) -> Option<i64> {
    spira_config::scheduler_link::cockpit_writer_overdue(
        spira_config::scheduler_link::cockpit_writer_status()
            .ok()
            .as_deref(),
        now,
    )
}

/// The claim view the scheduler last published in `view_dir`, when [`read_document_of`] says it
/// is no older than `CLAIM_STALE_S` at `now`; anything else reads as unknown.
pub fn read_fresh_claim(
    view_dir: &std::path::Path,
    now: i64,
    writer_age: impl FnOnce(i64) -> Option<i64>,
) -> Option<Snapshot> {
    let (snap, age) = read_document_of(view_dir, now, writer_age).ok()?;
    (age <= CLAIM_STALE_S).then_some(snap)
}

/// `content` (a cockpit snapshot body) with its claimable keys replaced by the claim view's;
/// with no claim view they are absent, so a reader shows `?` rather than a cached copy.
pub fn with_claim_keys(content: &str, claim: Option<&Snapshot>) -> String {
    let mut out: String = content
        .lines()
        .filter(|l| !is_claim_key(l.split('=').next().unwrap_or("")))
        .map(|l| format!("{l}\n"))
        .collect();
    for (k, v) in claim.map(claim_keys).unwrap_or_default() {
        out.push_str(&format!("{k}='{}'\n", v.replace('\'', "'\\''")));
    }
    out
}

/// The `repo` of a server bead row: the key must be present, and null means the bead has none.
pub fn repo_column(row: &serde_json::Value) -> Result<String, String> {
    match row.get("repo") {
        Some(serde_json::Value::String(r)) => Ok(r.clone()),
        Some(serde_json::Value::Null) => Ok(String::new()),
        _ => Err(format!(
            "bead row {} has no repo column",
            row["bead_id"].as_str().unwrap_or("?")
        )),
    }
}

pub fn text(v: &serde_json::Value) -> String {
    v.as_str().unwrap_or("").into()
}

pub fn num(v: &serde_json::Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// One row of `spira-lc list --live` as the pane keeps it.
pub fn live_row(r: &serde_json::Value) -> Result<(Row, Meta), String> {
    let repo = repo_column(r)?;
    let id = text(&r["bead_id"]);
    let holds: Vec<String> = r["holds"]
        .as_str()
        .and_then(|h| serde_json::from_str(h).ok())
        .unwrap_or_default();
    let claim = claim_view(r)?;
    let blocker = claim.as_ref().and_then(|c| c.blocker.clone());
    let state = text(&r["state"]);
    let meta = Meta {
        title: text(&r["title"]),
        priority: num(&r["priority"]),
        ..Default::default()
    };
    let row = Row {
        id,
        rework: state == "REWORK",
        state,
        holder: r["holder"].as_str().map(String::from),
        holds,
        reason: r["reason"].as_str().map(String::from),
        updated_at: num(&r["updated_at"]).unwrap_or(0),
        since: num(&r["since"])
            .or_else(|| num(&r["updated_at"]))
            .unwrap_or(0),
        lease_until: num(&r["lease_until"]),
        persona: r["persona"].as_str().map(String::from),
        claimable: None,
        blocker,
        claim,
        repo,
        tip: r["tip"].as_str().map(String::from),
        sifted_tip: r["sifted_tip"].as_str().map(String::from),
        ejected_red_tip: r["ejected_red_tip"].as_str().map(String::from),
        worked_s: num(&r["worked_s"]).unwrap_or(0),
        builder_claims: num(&r["builder_claims"]).unwrap_or(0).max(0) as u32,
    };
    Ok((row, meta))
}

/// One open ask, as `spira-lc list-asks` prints it; `title` is the bead table's mirror of it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskRow {
    pub id: String,
    pub opened_at: Option<i64>,
    pub title: String,
    pub class: String,
    #[serde(default)]
    pub work_bead: String,
    /// The operator's question back is the last word on it.
    #[serde(default)]
    pub asked_back: bool,
}

/// Oldest first; an ask with no open time goes ahead of every dated one, by id.
fn ask_order(a: &AskRow, b: &AskRow) -> std::cmp::Ordering {
    (a.opened_at, &a.id).cmp(&(b.opened_at, &b.id))
}

/// The open asks as `AskRow`s; a list that cannot be parsed is an error, never no asks.
pub fn ask_rows(list_asks_out: &str) -> Result<Vec<AskRow>, String> {
    let mut rows: Vec<AskRow> = spira_store::asks::parse(list_asks_out)?
        .into_iter()
        .map(|a| AskRow {
            id: a.ask_id,
            opened_at: a.opened_at,
            title: a.title,
            class: a.class,
            work_bead: a.work_bead,
            asked_back: false,
        })
        .collect();
    rows.sort_by(ask_order);
    Ok(rows)
}

/// One open duty, as `spira-lc list-duties` prints it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DutyRow {
    pub id: String,
    pub owner: String,
    pub text: String,
    pub opened_at: i64,
    pub overdue: bool,
}

/// One page of `list-duties`: its duties and the `--after` of the next page; a list that cannot be
/// parsed is an error, never no duties.
pub fn duty_page(out: &str) -> Result<(Vec<DutyRow>, Option<String>), String> {
    let v: serde_json::Value =
        serde_json::from_str(out).map_err(|e| format!("list-duties: {e}"))?;
    let rows = v["duties"]
        .as_array()
        .ok_or("list-duties: no duties array")?;
    let duties = rows
        .iter()
        .map(|r| {
            let id = r["duty_id"]
                .as_str()
                .filter(|i| !i.is_empty())
                .ok_or_else(|| format!("list-duties: row without duty_id: {r}"))?;
            let opened_at = r["opened_at"]
                .as_i64()
                .ok_or_else(|| format!("list-duties: {id} has no opened_at"))?;
            Ok(DutyRow {
                id: id.into(),
                owner: text(&r["owner"]),
                text: text(&r["text"]),
                opened_at,
                overdue: r["overdue"].as_bool().unwrap_or(false),
            })
        })
        .collect::<Result<_, String>>()?;
    Ok((duties, v["next"].as_str().map(String::from)))
}

/// Adds what each ask's decision bead holds in its `plan items` row: the labels, and the title
/// of an ask listed without one.
pub fn fill_asks(
    asks: &mut [AskRow],
    meta: &mut HashMap<String, Meta>,
    content: &[serde_json::Value],
) {
    for a in asks.iter_mut() {
        let Some(c) = content.iter().find(|c| c["id"] == a.id.as_str()) else {
            continue;
        };
        if let (true, Some(t)) = (a.title.is_empty(), c["title"].as_str()) {
            a.title = t.to_string();
        }
        let labels = c["labels"].as_array().into_iter().flatten();
        meta.entry(a.id.clone())
            .or_default()
            .labels
            .extend(labels.filter_map(|l| l.as_str().map(String::from)));
    }
}

/// What `work list` knows that the lifecycle does not.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Meta {
    pub title: String,
    pub priority: Option<i64>,
    /// The bead's labels; `needs-ryan` marks a question waiting on the operator, never work.
    #[serde(default)]
    pub labels: Vec<String>,
    /// The tail of the bead's notes, where Sift, ejects and the gate leave their evidence.
    #[serde(default)]
    pub notes_tail: String,
}

/// The tail of one dwarf's saga: its last meaningful lines and the saga's mtime.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tail {
    /// The tool and model of the attempt, as `saga::ran` says it; `None` before its saga opens.
    #[serde(default)]
    pub ran: Option<String>,
    pub lines: Vec<String>,
    pub mtime: i64,
}

pub const TAIL_BYTES: u64 = 64 * 1024;
pub const STALE_WARN_S: i64 = 300;
pub const STALE_BAD_S: i64 = 900;

/// The last `n` lines the agent said or called in `saga`, oldest first.
pub fn tail_lines(saga: &[Entry], n: usize) -> Vec<String> {
    let words = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut found: Vec<String> = saga
        .iter()
        .rev()
        .filter_map(|e| match &e.body {
            Body::Message {
                speaker: Speaker::Agent | Speaker::SubAgent,
                sort: Sort::Said,
                text,
            } => Some(words(text)),
            Body::CallStarted { name, input, .. } => {
                let arg = [
                    "command",
                    "CommandLine",
                    "file_path",
                    "Path",
                    "pattern",
                    "path",
                    "description",
                    "prompt",
                ]
                .iter()
                .find_map(|k| input[*k].as_str())
                .unwrap_or("");
                Some(format!("▸ {name} {}", words(arg)).trim_end().to_string())
            }
            _ => None,
        })
        .filter(|line| !line.is_empty())
        .take(n)
        .collect();
    found.reverse();
    found
}

/// One legal move of the bead machine, as `spira-lc ops-graph` prints it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub event: String,
    pub to: String,
}

/// One `ops_edges` row: an applied move (`to_state`) or a refused event (`event`, `refusal`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EdgeRow {
    pub kind: String,
    pub from_state: String,
    pub to_state: Option<String>,
    pub event: Option<String>,
    pub refusal: Option<String>,
    pub n_1h: i64,
}

/// One `ops_dwell` row: when a live bead entered its state, against that state's measured p95.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DwellRow {
    pub bead_id: String,
    pub state: String,
    pub entered_at: i64,
    pub p95_s: Option<i64>,
}

/// One batch of `spira-lc list --batches`, with the beads it carries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchRow {
    pub id: String,
    pub state: String,
    pub last_at: i64,
    pub members: Vec<String>,
    /// When the round was opened, and the members it has ejected so far (each eject costs the
    /// round another certification pass).
    #[serde(default)]
    pub opened_at: i64,
    #[serde(default)]
    pub parent: String,
    #[serde(default)]
    pub ejected: Vec<String>,
    /// When each eject was recorded (open rounds only); ejects minutes apart are one attribution.
    #[serde(default)]
    pub eject_at: Vec<i64>,
    #[serde(default)]
    pub repo: String,
    /// The forge PR number; 0 for a round run on the VM.
    #[serde(default)]
    pub pr: i64,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub progress: Option<PassProgress>,
    /// The failing forge check run's URL, when the batch is red.
    #[serde(default)]
    pub run_url: String,
    /// A VM round's certification log, as the pass reports it.
    #[serde(default)]
    pub log: String,
}

/// One live dwarf: its unit, main pid, when it started, and its phase from its process tree
/// (session while its agent runs, else closeout and the step: build-fence, ...).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveDwarf {
    pub unit: String,
    pub pid: i64,
    pub started: i64,
    pub phase: String,
}

/// The world plane from the halt stamp's text (`None`: no stamp): what `world status`'s
/// first halt line said, as the view shows it — `HALTED since <first line>`, else running.
pub fn world_line(stamp: Option<&str>) -> String {
    match stamp {
        Some(text) => format!("HALTED since {}", text.lines().next().unwrap_or("")),
        None => "plane work: RUNNING".into(),
    }
}

/// The pid a lifecycle holder names: `dwarf-<name>@<pid>.<start>`.
pub fn holder_pid(holder: &str) -> Option<i64> {
    holder.split_once('@')?.1.split('.').next()?.parse().ok()
}

/// One live row of `spira-lc mending list --live`; only a MENDING row has a deadline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MenderRow {
    pub batch_id: String,
    pub pass: i64,
    pub suite: String,
    pub state: String,
    pub deadline: Option<i64>,
}

/// One open epic (a title series) as `spira-lc ops-view ... --epics` rolls it up server-side:
/// counts by state, and why its held members are held (per Ryan 2026-10-13).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EpicRow {
    pub repo: String,
    pub epic: String,
    pub landed: i64,
    pub certified: i64,
    pub rework: i64,
    pub building: i64,
    pub waiting: i64,
    pub held_since: Option<i64>,
    #[serde(default)]
    pub holds: Vec<EpicHold>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EpicHold {
    pub label: String,
    pub n: i64,
}

impl EpicRow {
    pub fn total(&self) -> i64 {
        self.landed + self.certified + self.rework + self.building + self.waiting
    }
}

/// One gate run as its row records it: `phases` is `name:secs,…`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GateRun {
    pub phases: String,
    pub compiled: u64,
    pub fresh: u64,
    pub build_dir: String,
}

/// The gate run's phase times for a bead's expanded detail.
pub fn gate_why(g: &GateRun) -> String {
    let phases: Vec<String> = g
        .phases
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .map(|(n, t)| format!("{n} {t}s"))
        .collect();
    let mut parts = phases;
    parts.push(format!("compiled {} · fresh {}", g.compiled, g.fresh));
    if !g.build_dir.is_empty() {
        parts.push(format!("build dir {}", g.build_dir));
    }
    format!("gate: {}", parts.join(" · "))
}

/// The latest run per bead among the gate's `gate-run` rows, by their `ts`; a run with no
/// phases (it ended before the build) says nothing and is skipped.
pub fn latest_gate_runs(rows: &[serde_json::Value]) -> BTreeMap<String, GateRun> {
    let n = |r: &serde_json::Value, k: &str| r[k].as_u64().unwrap_or(0);
    let mut sorted: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|r| r["phases"].as_str().is_some_and(|p| !p.is_empty()))
        .collect();
    sorted.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    sorted
        .into_iter()
        .filter_map(|r| {
            let bead = r["bead"].as_str().filter(|b| !b.is_empty())?;
            Some((
                bead.to_string(),
                GateRun {
                    phases: r["phases"].as_str().unwrap_or("").to_string(),
                    compiled: n(r, "compiled"),
                    fresh: n(r, "fresh"),
                    build_dir: r["build_dir"].as_str().unwrap_or("").to_string(),
                },
            ))
        })
        .collect()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub now: i64,
    /// When the data shown was last read whole; 0 means `now`.
    #[serde(default)]
    pub good_at: i64,
    pub release: String,
    pub world: String,
    pub base: String,
    pub rows: Vec<Row>,
    pub meta: HashMap<String, Meta>,
    /// Bead ids whose own commit (`<id>:` subject, or a round's `merge <id> (`) is on the base.
    pub on_base: HashMap<String, String>,
    pub ceiling: usize,
    /// What the config file says the ceiling will become, when the scheduler has not yet taken it;
    /// empty when it holds the file's value or did not answer.
    #[serde(default)]
    pub ceiling_pending: String,
    /// What the pending ceiling waits for.
    #[serde(default)]
    pub ceiling_waits: String,
    /// The dwarves actually live (their systemd units), with what each is doing; `None` when it
    /// could not be read, and NOW falls back to WORKING beads.
    #[serde(default)]
    pub live: Option<Vec<LiveDwarf>>,
    /// Log tails of WORKING beads, by bead id; a bead with no log is absent.
    pub tails: HashMap<String, Tail>,
    /// The label that marks a question for the operator (SPIRA_ASK_LABEL); such a bead is in
    /// DECIDE, never counted as work.
    #[serde(default)]
    pub ask_label: String,
    /// The open asks in the ask table; `asks_error` names why they could not be read.
    #[serde(default)]
    pub asks: Vec<AskRow>,
    #[serde(default)]
    pub asks_error: Option<String>,
    /// Worktrees a reaper refused and nobody is on record for.
    #[serde(default)]
    pub unrecorded_trees: Vec<hel::refused::Unrecorded>,
    /// What the units that ended lately used; `costs_error` names why it could not be read.
    #[serde(default)]
    pub costs: Option<spira_pub::costs::Costs>,
    #[serde(default)]
    pub costs_error: Option<String>,
    /// The open duties; `duties_error` names why they could not be read.
    #[serde(default)]
    pub duties: Vec<DutyRow>,
    #[serde(default)]
    pub duties_error: Option<String>,
    /// The repositories whose forge batcher cannot open a batch; `None` when it could not be read.
    #[serde(default)]
    pub batcher_stuck: Option<Vec<StuckBatcher>>,
    /// The source and worker programs the scheduler last saw stopped, and the broker when its unit is.
    #[serde(default)]
    pub programs_stopped: Vec<StoppedProgram>,
    /// Why the scheduler's programs could not be read; they are then unknown, never all running.
    #[serde(default)]
    pub programs_error: Option<String>,
    /// The gate's latest run per bead, from the run row the gate writes; absent when unread.
    #[serde(default)]
    pub gate_runs: BTreeMap<String, GateRun>,
    /// Why a round last ejected each bead, newest eject per bead (the batch's own reason).
    #[serde(default)]
    pub eject_why: BTreeMap<String, String>,
    /// The ids the claim view lists as claimable by some rune (`apply_claim_views`).
    /// `None` when the `list --live` read failed: NEXT then says it does not know rather than guess.
    #[serde(default)]
    pub claimable: Option<Vec<String>>,
    /// The ids whose claim view says it cannot tell.
    #[serde(default)]
    pub cannot_tell: Vec<String>,
    /// The scoped stops and reservations on record.
    #[serde(default)]
    pub stops: Vec<RepoStop>,
    #[serde(default)]
    pub reservations: Vec<Reservation>,
    /// The READY and REWORK ids whose worktree is in use.
    #[serde(default)]
    pub occupied: BTreeSet<String>,
    /// The stop owner that means the operator reading this (SPIRA_OPERATOR_ACTOR).
    #[serde(default)]
    pub operator: String,
    /// The operator's bias and the content its groups are read from; `None` with no bias set.
    #[serde(default)]
    pub bias: Option<crate::biasview::BiasRead>,
    #[serde(default)]
    pub progress: Option<PassProgress>,
    /// Every VM round-vm holds, from its own pool record: leased to a live run or held for its results.
    #[serde(default)]
    pub vm_runs: Vec<VmRun>,
    /// The 24 h closed counts; `None` when VictoriaLogs could not be read (its error is in `errors`).
    #[serde(default)]
    pub closed: Option<Closed24h>,
    /// Sources that failed this pass, named in the frame — never a silent empty section.
    pub errors: Vec<String>,
    /// Failed reads of the lifecycle store, kept apart from `errors`: a carried read covers them.
    #[serde(default)]
    pub store_errors: Vec<String>,
    /// A store read failed because no store answered at its socket, not because it faulted.
    #[serde(default)]
    pub not_running: bool,
    #[serde(default)]
    pub gather_ms: u64,
    /// The cockpit collectors' CPU over the last minute, ms per second; `None` when unknown.
    #[serde(default)]
    pub collect_cpu_ms_s: Option<u64>,
    /// The sources that failed in this gather, by their error line.
    #[serde(default)]
    pub failed: Vec<String>,
    #[serde(default)]
    pub graph: Vec<GraphEdge>,
    #[serde(default)]
    pub edges: Vec<EdgeRow>,
    #[serde(default)]
    pub dwell: Vec<DwellRow>,
    #[serde(default)]
    pub batches: Vec<BatchRow>,
    /// The forge's owner URL (`https://github.com/<owner>`); empty leaves PR numbers as text.
    #[serde(default)]
    pub forge_base: String,
    /// Where Loom is served, for a VM round's log link; `Some("")` is Loom's own origin
    /// (relative links), `None` leaves the host-local log path.
    #[serde(default)]
    pub loom_base: Option<String>,
    #[serde(default)]
    pub menders: Vec<MenderRow>,
    #[serde(default)]
    pub epics: Vec<EpicRow>,
    #[serde(default)]
    pub inflight: Inflight,
    #[serde(default)]
    pub accounts: Vec<AccountUsage>,
    /// The registered repositories, the home one first.
    #[serde(default)]
    pub repos: Vec<String>,
    /// The last week's landings; `None` when they could not be read.
    #[serde(default)]
    pub landings: Option<Vec<crate::narrow::Landing>>,
    /// The live rows could not be read, so the open counts are unknown.
    #[serde(default)]
    pub rows_unread: bool,
    /// How far the landed list has to go, while it is still filling; not a failure.
    #[serde(default)]
    pub landed_filling: Option<String>,
}

/// A source that failed this pass keeps its last good read instead of drawing an empty
/// section: one timed-out `spira-lc list` made ROUND read "none open" and NOW "?" for a
/// refresh (per Ryan 2026-10-09: "i just collapsed it ... and then it just disappeared").
/// The failure is still named in the frame, with how old the data shown is.
pub fn carry_forward(new: &mut Snapshot, last: &Snapshot) {
    if new.errors.is_empty() && new.store_errors.is_empty() {
        return;
    }
    let mut kept = false;
    macro_rules! keep {
        ($f:ident) => {
            if new.$f.is_empty() && !last.$f.is_empty() {
                new.$f = last.$f.clone();
                kept = true;
            }
        };
    }
    if new.rows.is_empty() {
        new.rows_unread &= last.rows_unread || last.rows.is_empty();
    }
    keep!(rows);
    keep!(meta);
    if new.landings.is_none() && last.landings.is_some() {
        new.landings = last.landings.clone();
        kept = true;
    }
    keep!(graph);
    keep!(edges);
    keep!(dwell);
    keep!(batches);
    keep!(epics);
    if new.asks_error.is_some() {
        keep!(asks);
    }
    if new.duties_error.is_some() {
        keep!(duties);
    }
    if new.batcher_stuck.is_none() && last.batcher_stuck.is_some() {
        new.batcher_stuck = last.batcher_stuck.clone();
        kept = true;
    }
    if new.live.is_none() && last.live.is_some() {
        new.live = last.live.clone();
        kept = true;
    }
    if !kept {
        return;
    }
    let from = if last.good_at > 0 {
        last.good_at
    } else {
        last.now
    };
    new.good_at = from;
    if new.not_running || new.now - from <= STALE_WARN_S {
        new.store_errors.clear();
        new.asks_error = None;
        new.duties_error = None;
    } else if !new.store_errors.is_empty() {
        new.errors.push(format!(
            "showing the last good read from {} ago",
            age(new.now - from)
        ));
    }
}

fn last_good_notice(secs: i64) -> String {
    format!("showing the last good read from {} ago", age(secs))
}

/// The document as a repaint at `now` draws it: its clock is `now`, and one untouched for more than
/// `STALE_WARN_S` (`untouched_s`) carries the notice that says so.
pub fn aged(mut doc: Snapshot, untouched_s: i64, now: i64) -> Snapshot {
    doc.now = now;
    if untouched_s > STALE_WARN_S {
        doc.errors.push(last_good_notice(untouched_s));
    }
    doc
}

/// The line under the banner that says the data drawn is not this pass's: no store is
/// running, or a source did not answer and the previous read stands in.
pub fn read_age_notice(v: &View) -> Option<String> {
    match (&v.not_running, &v.read_age) {
        (Some(a), _) if a.is_empty() => Some(format!(
            "{YEL}  store not running; no earlier data to show{R}"
        )),
        (Some(a), _) => Some(format!("{YEL}  store not running; data from {a} ago{R}")),
        (None, Some(a)) => Some(read_age_line(a)),
        _ => None,
    }
}

pub fn read_age_line(age: &str) -> String {
    format!("{YEL}  showing the read from {age} ago; a source did not answer{R}")
}

/// The ids a commit subject names as its own work: `sp-x: …` or `… merge sp-x (…`.
pub fn own_ids(subject: &str) -> Vec<String> {
    let mut out = Vec::new();
    let id_at = |s: &str| -> Option<String> {
        let s = s.strip_prefix("sp-")?;
        let n: String = s
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.')
            .collect();
        let n = n.trim_end_matches('.');
        (!n.is_empty()).then(|| format!("sp-{n}"))
    };
    if let Some((head, _)) = subject.split_once(':') {
        if !head.contains(' ') {
            if let Some(id) = id_at(head) {
                if id.len() == head.len() {
                    out.push(id);
                }
            }
        }
    }
    let mut rest = subject;
    while let Some(i) = rest.find("merge sp-") {
        let tail = &rest[i + "merge ".len()..];
        if let Some(id) = id_at(tail) {
            if tail[id.len()..].starts_with(" (") {
                out.push(id);
            }
        }
        rest = &rest[i + 1..];
    }
    out
}

// ───────────────────────────── the derived view (shared by both renderers)

#[derive(Debug, Clone, Default, Serialize)]
pub struct DutiesView {
    pub open: usize,
    pub overdue: usize,
    /// The oldest open duty that is overdue.
    pub oldest_overdue: Option<DutyRow>,
    pub error: Option<String>,
}

/// Processor and disk use of the units that ended lately, per bead now being worked.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CostView {
    pub head: String,
    pub lines: Vec<String>,
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1}G", b as f64 / f64::from(1u32 << 30)),
        b if b >= 1 << 20 => format!("{:.1}M", b as f64 / f64::from(1u32 << 20)),
        b => format!("{}K", b.div_ceil(1024)),
    }
}

fn seconds(usec: u64) -> String {
    match usec / 1_000_000 {
        s if s >= 60 => hm(s as i64),
        _ => format!("{:.1}s", usec as f64 / 1e6),
    }
}

/// A group none of whose units is missing a counter; `?` otherwise, never a short sum.
fn cost_line(group: &str, u: spira_pub::costs::Used, beads: usize) -> String {
    let each = |n: u64| n / beads.max(1) as u64;
    let shown = |n: u64, text: &dyn Fn(u64) -> String| match beads {
        0 => text(n),
        _ => format!("{}/{}", text(n), text(each(n))),
    };
    let cpu = match u.cpu_unread {
        0 => shown(u.cpu_usec, &seconds),
        _ => "?".into(),
    };
    let disk = match u.disk_unread {
        0 => format!(
            "read {} · write {}",
            shown(u.read_bytes, &size),
            shown(u.write_bytes, &size)
        ),
        _ => "disk ?".into(),
    };
    format!("{group:<8} cpu {cpu} · {disk} · file ops ?")
}

fn cost_view(s: &Snapshot, beads: usize) -> CostView {
    let Some(costs) = &s.costs else {
        let why = s.costs_error.as_deref().unwrap_or("not read");
        return CostView {
            head: format!("? {why}"),
            lines: Vec::new(),
        };
    };
    let (stretch, sums) = costs.over(s.now);
    let beside = if beads == 0 {
        "idle".to_string()
    } else {
        format!("total/per bead ({beads})")
    };
    let mut lines: Vec<String> = sums
        .iter()
        .map(|(g, u)| cost_line(g.name(), *u, beads))
        .collect();
    lines.extend(
        [
            "file ops ?: nothing counts file or folder operations",
            "a running service is not counted until it stops",
            "a session's and a round's tests and builds are in its own",
        ]
        .map(String::from),
    );
    CostView {
        head: format!("{beside} · units ended in the last {}", hm(stretch)),
        lines,
    }
}

fn duties_view(s: &Snapshot) -> DutiesView {
    if let Some(e) = s.duties_error.clone().filter(|_| !s.not_running) {
        return DutiesView {
            error: Some(e),
            ..Default::default()
        };
    }
    let late = s.duties.iter().filter(|d| d.overdue);
    DutiesView {
        open: s.duties.len(),
        overdue: late.clone().count(),
        oldest_overdue: late
            .min_by(|a, b| (a.opened_at, &a.id).cmp(&(b.opened_at, &b.id)))
            .cloned(),
        error: None,
    }
}

/// A repository whose forge batcher cannot open a batch, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StuckBatcher {
    pub repo: String,
    pub why: String,
}

/// The raised conditions of a `condition list` answer.
pub fn stuck_batchers(reply: &str) -> Result<Vec<StuckBatcher>, String> {
    let v: serde_json::Value =
        serde_json::from_str(reply).map_err(|e| format!("condition list: {e}"))?;
    let rows = v["conditions"]
        .as_array()
        .ok_or("condition list: no conditions array")?;
    let text = |c: &serde_json::Value, k: &str| c[k].as_str().unwrap_or_default().to_string();
    Ok(rows
        .iter()
        .map(|c| StuckBatcher {
            repo: text(c, "key"),
            why: text(c, "message"),
        })
        .collect())
}

/// `s` on lines of at most `n` characters, broken at spaces; a longer word is split, never cut.
pub fn wrap(s: &str, n: usize) -> Vec<String> {
    let n = n.max(1);
    let mut lines: Vec<String> = vec![];
    for word in s.split_whitespace() {
        let chars: Vec<char> = word.chars().collect();
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + chars.len() <= n => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.extend(chars.chunks(n).map(|c| c.iter().collect())),
        }
    }
    lines
}

/// A hosted program the scheduler last saw stopped, and when.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedProgram {
    pub name: String,
    pub kind: String,
    pub how: String,
    pub since_ms: u64,
}

/// The stopped programs in the scheduler's `scheduler programs` reply, or why it says nothing.
pub fn stopped_programs(reply: Result<String, String>) -> Result<Vec<StoppedProgram>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&reply?).map_err(|e| format!("scheduler programs: {e}"))?;
    let mut stopped = vec![];
    for r in rows {
        let field = |k: &str| r[k].as_str().map(str::to_string);
        let state = field("state").ok_or("scheduler programs: a row without a state")?;
        if state != "stopped" {
            continue;
        }
        stopped.push(StoppedProgram {
            name: field("name").ok_or("scheduler programs: a row without a name")?,
            kind: field("kind").unwrap_or_default(),
            how: field("how").unwrap_or_default(),
            since_ms: r["since"].as_u64().unwrap_or(0),
        });
    }
    Ok(stopped)
}

/// What both operator surfaces say of the programs: a line for each stopped one, none when
/// nothing is stopped, and one saying so when the scheduler could not be read.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProgramsView {
    pub lines: Vec<String>,
}

fn programs_view(s: &Snapshot) -> ProgramsView {
    let unread = s
        .programs_error
        .as_ref()
        .filter(|_| !s.not_running)
        .map(|e| format!("programs unknown: {e}"));
    let stopped = s.programs_stopped.iter().map(|p| {
        let since = match p.since_ms {
            0 => String::new(),
            ms => format!(" {} ago", age((s.now - (ms / 1000) as i64).max(0))),
        };
        format!("{} {} stopped{since}: {}", p.kind, p.name, p.how)
    });
    ProgramsView {
        lines: unread.into_iter().chain(stopped).collect(),
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Item {
    pub id: String,
    /// Why the bead is where it is, at length, for the expandable detail under it.
    #[serde(default)]
    pub why: String,
    pub prio: String,
    pub title: String,
    pub who: String,
    pub age: String,
    pub note: String,
    /// READY only: `#n` in the claimer's order, or why the claim tool will not take it.
    #[serde(default)]
    pub claim: String,
    pub state: String,
    pub persona: String,
    /// A live session only: the tool and model running it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ran: String,
    pub rework: bool,
    #[serde(default)]
    pub repo: String,
    /// A decide item only: the bead the ask is about; none, and it has no repo tag.
    #[serde(default)]
    pub work_bead: String,
    #[serde(default)]
    pub holds: Vec<String>,
    #[serde(default)]
    pub class: String,
    /// A decide item that is a question only; none when it records no ruling lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub law: Option<Lookup>,
    /// Under a bias, the rule the item falls under, or `rest`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// The dwarf's last output lines, how old, and ok|warn|bad|none.
    pub out: Vec<String>,
    pub out_age: String,
    pub out_level: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct HoldGroup {
    pub kind: String,
    pub count: usize,
    pub top: Vec<(usize, String)>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PipeLine {
    pub state: String,
    pub count: usize,
    pub oldest: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SmEdge {
    pub event: String,
    /// Each event behind this move, with its refusals from this state in the last hour and the
    /// newest refusal's reason (the store counts applied moves per edge, not per event).
    #[serde(default)]
    pub events: Vec<(String, i64, String)>,
    pub to: String,
    pub rate_1h: i64,
    pub main: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SmState {
    pub name: String,
    pub count: usize,
    /// The count could not be read (VictoriaLogs): shown as `?`, never as `count`.
    #[serde(default)]
    pub unknown: bool,
    /// The beads in this state, oldest first (LANDED: the last 24 h, newest first).
    #[serde(default)]
    pub beads: Vec<Item>,
    pub detail: String,
    pub red: bool,
    pub edges: Vec<SmEdge>,
    /// The graph has no move from this state to REWORK, though work here can come back.
    pub no_rework_exit: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SmRefusal {
    pub what: String,
    pub n: i64,
    pub why: String,
    pub red: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SmMender {
    pub batch: String,
    pub pass: i64,
    pub suite: String,
    pub detail: String,
    pub red: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SmBatch {
    pub name: String,
    pub count: usize,
    #[serde(default)]
    pub unknown: bool,
    pub detail: String,
    pub red: bool,
}

/// The open landing round, the first thing the operator looks for (Ryan, 2026-10-09: "what's in
/// the round? ... i can't see what it's called ... how many attempts ... how long it's been running").
#[derive(Debug, Clone, Default, Serialize)]
pub struct RoundView {
    pub name: String,
    pub state: String,
    pub age: String,
    /// Not terminal: only a live round shows pass data or a progress bar.
    #[serde(default)]
    pub live: bool,
    /// Certification passes so far: one, plus one per eject.
    pub passes: usize,
    pub ejected: Vec<String>,
    pub members: Vec<RoundMember>,
    /// Rounds assembled behind this one (`STAGED`, parent = this round), drawn as its children.
    #[serde(default)]
    pub staged: Vec<RoundView>,
}

/// One VM in round-vm's pool: a lease with the argv of the process holding it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VmRun {
    pub vm: String,
    /// When the VM took its state, epoch seconds; the age is read at render.
    pub since: i64,
    pub owner: String,
    #[serde(default)]
    pub cmd: Vec<String>,
    /// The round or run a lease serves, and whether it is held for its results.
    #[serde(default)]
    pub run: String,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub held_since: i64,
}

/// A VM row of ROUNDS: who holds it and for what.
#[derive(Debug, Clone, Default, Serialize)]
pub struct VmRunView {
    pub vm: String,
    pub kind: String,
    pub id: String,
    pub phase: String,
    pub age: String,
}

impl VmRunView {
    pub fn line(&self) -> String {
        if self.phase == "held" {
            let who = if self.id.is_empty() {
                "an unnamed run"
            } else {
                &self.id
            };
            return format!(
                "VM {} · held for results of {} · {}",
                self.vm, who, self.age
            );
        }
        format!(
            "VM {} · {} · {} · {} · {}",
            self.vm, self.kind, self.id, self.phase, self.age
        )
    }
}

fn vm_run_view(now: i64, r: &VmRun) -> VmRunView {
    if r.held {
        return VmRunView {
            vm: r.vm.clone(),
            kind: "held".into(),
            id: r.run.clone(),
            phase: "held".into(),
            age: age(now - r.held_since),
        };
    }
    let age = age(now - r.since);
    let tree = r
        .cmd
        .iter()
        .position(|a| a == "run")
        .and_then(|i| r.cmd.get(i + 1))
        .map(std::path::Path::new);
    let leaf = |p: &std::path::Path| {
        p.file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let (kind, id) = match tree {
        Some(t) if leaf(t) == "tree" => {
            let parent = t.parent().map(leaf).unwrap_or_default();
            (parent.clone(), parent)
        }
        Some(t) => ("run".to_string(), leaf(t)),
        None => ("run".to_string(), r.owner.clone()),
    };
    VmRunView {
        vm: r.vm.clone(),
        kind,
        id,
        phase: "leased".into(),
        age,
    }
}

/// One repo's live round, with the rounds staged behind it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RepoRound {
    pub repo: String,
    pub batch: String,
    /// `VM round` or `forge batch PR #n`.
    pub kind: String,
    pub phase: String,
    pub done: u32,
    pub total: u32,
    pub red: usize,
    /// `done`/`total`/`red` count tests (unit tests, integration binaries, suites), not suites alone.
    pub tests: bool,
    pub age: String,
    /// An OPEN row with no live run and no PR for over an hour: drawn as STALE, not as a round.
    pub stale: bool,
    pub round: RoundView,
    pub pr_url: String,
    pub run_url: String,
    pub log: String,
    pub round_url: String,
    pub members: Vec<String>,
}

/// An OSC 8 terminal hyperlink whose visible text is the URL itself, so a terminal without
/// OSC 8 still shows something to copy.
pub fn osc8(url: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\{url}\x1b]8;;\x1b\\")
}

impl RepoRound {
    pub fn link_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut links = Vec::new();
        if !self.pr_url.is_empty() {
            links.push(format!("PR {}", osc8(&self.pr_url)));
        }
        if !self.run_url.is_empty() && self.red > 0 {
            links.push(format!("failing run {}", osc8(&self.run_url)));
        }
        if !self.round_url.is_empty() {
            links.push(format!("log {}", osc8(&self.round_url)));
        } else if !self.log.is_empty() {
            links.push(format!("log {}", osc8(&format!("file://{}", self.log))));
        }
        if !links.is_empty() {
            out.push(links.join(" · "));
        }
        if !self.stale && !self.members.is_empty() {
            out.push(format!(
                "{} · members {}",
                self.phase,
                self.members.join(" ")
            ));
        }
        out
    }
}

/// A 20-cell bar `▕██░░▏` of `done` in `total`.
pub fn bar20(done: u32, total: u32) -> String {
    let total = total.max(1);
    let fill = (20 * done.min(total) / total) as usize;
    format!("▕{}{}▏", "█".repeat(fill), "░".repeat(20 - fill))
}

impl RepoRound {
    pub fn line(&self) -> String {
        let pass = match (self.total > 0, self.tests) {
            (true, true) => format!(
                "{} {}/{} tests · {} red",
                bar20(self.done, self.total),
                self.done,
                self.total,
                self.red
            ),
            (true, false) => format!("{}/{} · {} red", self.done, self.total, self.red),
            _ => "—".to_string(),
        };
        if self.stale {
            return format!(
                "{} · {} · STALE · OPEN {} with no live run and no PR",
                self.repo, self.batch, self.age
            );
        }
        format!(
            "{} · {} · {} · {} · {} · {}",
            self.repo, self.batch, self.kind, self.phase, pass, self.age
        )
    }
}

/// A certification pass's live progress.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PassProgress {
    pub round: String,
    pub pass: u32,
    /// fences | build | suites | done
    pub phase: String,
    #[serde(default)]
    pub verdict: String,
    pub done: u32,
    pub total: u32,
    #[serde(default)]
    pub red: Vec<String>,
    /// `done`/`total`/`red` came from the pass's `tests` count, not its suites alone.
    #[serde(default)]
    pub tests: bool,
    pub build_started: i64,
    pub suites_started: i64,
    pub cap: i64,
    pub updated_at: i64,
}

impl PassProgress {
    /// Lenient: round-vm's `pass` is a sha and its `verdict` may be null, and a strict parse drops
    /// the pass row.
    pub fn from_json(v: &serde_json::Value) -> Option<PassProgress> {
        let n = |k: &str| v[k].as_i64();
        let counted = |k: &str| v["tests"][k].as_i64();
        let tests = counted("done").zip(counted("total"));
        let names = |a: &serde_json::Value| {
            a.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(PassProgress {
            round: v["round"].as_str()?.to_string(),
            pass: v["pass"].as_u64().map(|p| p as u32).unwrap_or(0),
            phase: v["phase"].as_str()?.to_string(),
            verdict: v["verdict"].as_str().unwrap_or("").to_string(),
            done: tests.map_or_else(|| n("done").unwrap_or(0), |t| t.0) as u32,
            total: tests.map_or_else(|| n("total").unwrap_or(0), |t| t.1) as u32,
            red: names(if tests.is_some() {
                &v["tests"]["red"]
            } else {
                &v["red"]
            }),
            tests: tests.is_some(),
            build_started: n("build_started").unwrap_or(0),
            suites_started: n("suites_started").unwrap_or(0),
            cap: n("cap").unwrap_or(900),
            updated_at: n("updated_at")?,
        })
    }

    /// A pass is running while it is building or testing and its writer is still fresh.
    pub fn running(&self, now: i64) -> bool {
        // fences and build write no progress between their start and their end, so a quiet
        // writer is only stale after 15 minutes there; suites update every 5 s.
        match self.phase.as_str() {
            "fences" | "build" => now - self.updated_at <= 900,
            "suites" => now - self.updated_at <= 90,
            "unit-tests" => now - self.updated_at <= 900,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RoundMember {
    pub id: String,
    #[serde(default)]
    pub repo: String,
    pub prio: String,
    pub title: String,
    /// How many recent rounds have ejected this bead.
    pub ejects: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct View {
    pub clock: String,
    pub release: String,
    pub world: String,
    pub world_running: bool,
    pub working: usize,
    pub directed: usize,
    pub ceiling: usize,
    pub ceiling_pending: String,
    pub ceiling_waits: String,
    pub errors: Vec<String>,
    /// Set while a failed source is covered by an earlier read still inside the staleness bound.
    pub read_age: Option<String>,
    /// Set while no store is running: the age of the data drawn in its place.
    pub not_running: Option<String>,
    pub gather_ms: u64,
    pub collect_cpu_ms_s: Option<u64>,
    pub failures: Vec<String>,
    pub landed_filling: Option<String>,
    /// FLOW: (state, count) in pipeline order, LANDED as its 24 h count.
    pub flow: Vec<(String, Option<usize>)>,
    pub ready: usize,
    pub ready_held: usize,
    pub held_pct: usize,
    pub rework: usize,
    pub dropped_24h: Option<usize>,
    pub superseded_24h: Option<usize>,
    pub landed_total: Option<usize>,
    pub holds: Vec<HoldGroup>,
    pub base: String,
    pub drift: Vec<String>,
    pub now_items: Vec<Item>,
    pub pipe: Vec<PipeLine>,
    pub rework_items: Vec<Item>,
    pub next_count: usize,
    /// The dispatcher's verdicts were unreadable, so NEXT is unknown, not empty.
    pub next_unknown: bool,
    /// How many READY or REWORK beads the claim view cannot tell about.
    #[serde(default)]
    pub cannot_tell: usize,
    pub next: Vec<Item>,
    /// Under a bias, the line naming it and the NEXT caption that names its order.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bias_line: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub next_caption: String,
    pub blocked: Vec<Item>,
    pub recent: Vec<Item>,
    pub machine: Vec<SmState>,
    pub terminal: String,
    pub refused: Vec<SmRefusal>,
    pub batch: Vec<SmBatch>,
    pub round: Option<RoundView>,
    /// One live round per repo, then the STALE rows, each with its staged rounds.
    pub rounds: Vec<RepoRound>,
    #[serde(default)]
    pub vm_runs: Vec<VmRunView>,
    pub progress: Option<PassProgress>,
    pub now: i64,
    /// Questions waiting on the operator (needs-ryan), oldest first. Never counted as work.
    pub decide: Vec<Item>,
    /// Why the asks could not be read; the section then says `?`, never 0.
    #[serde(default)]
    pub decide_error: Option<String>,
    #[serde(default)]
    pub cost: CostView,
    /// The open duties the operator is owed; never absent, `?` with `error` when unread.
    #[serde(default)]
    pub duties: DutiesView,
    #[serde(default)]
    pub programs: ProgramsView,
    pub batcher_stuck: Vec<StuckBatcher>,
    pub menders: Vec<SmMender>,
    /// Open epics, as the server rolled them up, ordered by repo then name.
    pub epics: Vec<EpicRow>,
    pub inflight: Inflight,
    pub accounts: Vec<AccountUsage>,
    /// One row per registered repository, whole however the view is narrowed.
    pub repos: Vec<crate::narrow::RepoLine>,
    /// The repository this view is narrowed to; `None` is the whole.
    pub narrowed: Option<String>,
}

const CHAIN: [&str; 7] = [
    "OPEN",
    "READY",
    "WORKING",
    "SUBMITTED",
    "CERTIFIED",
    "IN_DELIVERY",
    "LANDED",
];
const TERMINAL: [&str; 2] = ["SUPERSEDED", "DROPPED"];

/// What the shipped transitions say happened in the last 24 h, counted by VictoriaLogs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed24h {
    pub landed: usize,
    pub dropped: usize,
    pub superseded: usize,
    pub batches_landed: usize,
    /// When the counts were read, in epoch seconds; 0 when not known. They change only on a pass that reads them.
    #[serde(default)]
    pub at: i64,
    /// When the oldest applied move counted in the last hour's edge rates was made.
    #[serde(skip)]
    pub applied_oldest: Option<i64>,
    #[serde(skip)]
    pub closed_oldest: Option<i64>,
}

pub const DAY_SECS: u64 = 86_400;
/// The window of the applied edge rates.
pub const EDGE_WINDOW_SECS: i64 = 3_600;

/// The label of the closed counts' window: the 24 h before the pass that read them, and how long ago that pass was.
fn closed_window(s: &Snapshot) -> String {
    match s.closed.as_ref().map(|c| c.at).filter(|at| *at > 0) {
        Some(at) => format!("last 24h as of {} ago", age((s.now - at).max(0))),
        None => "last 24h".into(),
    }
}

/// A count as the pane prints it: `?` when it could not be read.
pub fn shown(count: usize, unknown: bool) -> String {
    if unknown {
        "?".into()
    } else {
        count.to_string()
    }
}

/// An optional count as the pane prints it.
pub fn shown_opt(count: Option<usize>) -> String {
    count.map_or("?".into(), |n| n.to_string())
}

/// The closed-in-24h counts: bead transitions into LANDED, DROPPED and SUPERSEDED, and batch
/// transitions into LANDED. `Err` names why they could not be read; the caller shows them unknown.
pub fn closed_24h(logs: &spira_otel::vlogs::Logs) -> Result<Closed24h, String> {
    use spira_otel::vlogs::transitions_filter;
    let into = |machine: &str, to: &str| {
        logs.count(&transitions_filter(machine, Some(to), DAY_SECS))
            .map(|n| n as usize)
            .map_err(|e| e.to_string())
    };
    Ok(Closed24h {
        landed: into("bead", "LANDED")?,
        dropped: into("bead", "DROPPED")?,
        superseded: into("bead", "SUPERSEDED")?,
        batches_landed: into("batch", "LANDED")?,
        at: 0,
        applied_oldest: None,
        closed_oldest: None,
    })
}

/// When the oldest move `c` counts was made; `None` when it counts none.
pub fn oldest_closed_24h(
    logs: &spira_otel::vlogs::Logs,
    c: &Closed24h,
) -> Result<Option<i64>, String> {
    let counted = [
        ("bead", "LANDED", c.landed),
        ("bead", "DROPPED", c.dropped),
        ("bead", "SUPERSEDED", c.superseded),
        ("batch", "LANDED", c.batches_landed),
    ];
    let mut oldest: Option<i64> = None;
    for (machine, to, _) in counted.into_iter().filter(|(.., n)| *n > 0) {
        let filter = spira_otel::vlogs::transitions_filter(machine, Some(to), DAY_SECS);
        let first = logs.first_time(&filter).map_err(|e| e.to_string())?;
        let at = first.and_then(|t| bead::claimdesc::parse_iso(&t));
        oldest = oldest.into_iter().chain(at).min();
    }
    Ok(oldest)
}
fn applied_filter() -> String {
    spira_otel::vlogs::transitions_filter("bead", None, EDGE_WINDOW_SECS as u64)
}

/// When the oldest move [`applied_edges_1h`] counts was made; `None` when it counts none.
pub fn oldest_applied_1h(logs: &spira_otel::vlogs::Logs) -> Result<Option<i64>, String> {
    let first = logs
        .first_time(&applied_filter())
        .map_err(|e| e.to_string())?;
    Ok(first.and_then(|t| bead::claimdesc::parse_iso(&t)))
}

/// The applied bead moves of the last hour, per (from, to), counted by VictoriaLogs, as `ops_edges` rows.
pub fn applied_edges_1h(logs: &spira_otel::vlogs::Logs) -> Result<Vec<EdgeRow>, String> {
    let groups = logs
        .count_groups(&applied_filter(), &["from", "to"])
        .map_err(|e| e.to_string())?;
    Ok(groups
        .into_iter()
        .map(|(k, n)| EdgeRow {
            kind: "applied".into(),
            from_state: k["from"].clone(),
            to_state: Some(k["to"].clone()),
            n_1h: n as i64,
            ..Default::default()
        })
        .collect())
}
const NEEDS_REWORK_EXIT: [&str; 3] = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];
const OPEN_BATCH: [&str; 5] = ["OPEN", "CI_RUNNING", "GREEN", "ATTRIBUTING", "REBUILDING"];
const REFUSED_SHOWN: usize = 4;
const REPEATED_REFUSALS: i64 = 2;

fn kebab(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn bead_ids_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
                .to_string()
        })
        .filter(|w| w.starts_with("sp-") && w.len() > 3)
        .collect()
}

fn join_parts(parts: Vec<String>) -> String {
    parts.join(" · ")
}

const PLACED: [&str; 3] = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

fn batch_index(s: &Snapshot) -> HashMap<&str, &BatchRow> {
    let mut batch_by_id = HashMap::new();
    for b in s
        .batches
        .iter()
        .filter(|b| OPEN_BATCH.contains(&b.state.as_str()))
    {
        for m in &b.members {
            batch_by_id.insert(m.as_str(), b);
        }
    }
    batch_by_id
}

fn kind_of(holds: &[String]) -> String {
    holds.join("+")
}

/// Where a SUBMITTED, CERTIFIED or IN_DELIVERY bead is and why: (group for the header, line for
/// the bead). A bead nothing places lands in "unplaced", never out of the count.
fn place(s: &Snapshot, r: &Row, in_batch: &HashMap<&str, &BatchRow>) -> (String, String) {
    let unplaced = || ("unplaced".to_string(), "unplaced".to_string());
    let repo = if r.repo.is_empty() {
        "?"
    } else {
        r.repo.as_str()
    };
    let held = || {
        let why = r
            .reason
            .as_deref()
            .filter(|x| !x.is_empty())
            .map(|x| format!(": {}", cut(x, 60)))
            .unwrap_or_default();
        (
            "held".to_string(),
            format!("held ({}){why}", kind_of(&r.holds)),
        )
    };
    match r.state.as_str() {
        "IN_DELIVERY" => match in_batch.get(r.id.as_str()) {
            Some(b) => {
                let phase = if b.phase.is_empty() {
                    b.state.as_str()
                } else {
                    b.phase.as_str()
                };
                let key = if b.pr > 0 {
                    format!("{} PR {}", b.repo, b.pr)
                } else {
                    b.id.clone()
                };
                (key.clone(), format!("{key} · {phase}"))
            }
            None => unplaced(),
        },
        "CERTIFIED" => {
            if let Some(b) = in_batch.get(r.id.as_str()) {
                return ("in a round".into(), format!("in {} (should not be)", b.id));
            }
            if let Some(p) = crate::blockers::paused(s, r) {
                return ("paused".into(), p);
            }
            if r.holds.iter().any(|h| h == "wait") {
                let ids = bead_ids_in(r.reason.as_deref().unwrap_or(""));
                let by = if ids.is_empty() {
                    r.blocker.clone().unwrap_or_default()
                } else {
                    ids.iter()
                        .map(|b| format!("{b} ({})", crate::blockers::state_words(s, b)))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                return ("blocked".into(), format!("blocked by {by}"));
            }
            if !r.holds.is_empty() {
                return held();
            }
            if r.tip.is_some() && r.ejected_red_tip == r.tip {
                return ("excluded".into(), "excluded from cuts (ejected tip)".into());
            }
            if r.blocker.is_some() {
                return (
                    "blocked".into(),
                    format!(
                        "blocked by {} ({})",
                        r.blocker.clone().unwrap_or_default(),
                        crate::blockers::state_words(s, r.blocker.as_deref().unwrap_or_default())
                    ),
                );
            }
            (
                format!("waiting {repo}"),
                format!("waiting for the next {repo} batch"),
            )
        }
        "SUBMITTED" => {
            if !r.holds.is_empty() {
                return held();
            }
            if r.tip.is_some() && r.ejected_red_tip == r.tip {
                return (
                    "gate red, awaiting rework".into(),
                    "gate red, waiting rework".into(),
                );
            }
            if r.tip.is_some() && r.sifted_tip == r.tip {
                (
                    "sifted, awaiting gate".into(),
                    "sifted, awaiting gate".into(),
                )
            } else {
                ("awaiting gate/Sift".into(), "awaiting gate/Sift".into())
            }
        }
        _ => unplaced(),
    }
}

fn placement_parts(s: &Snapshot, rows: &[&Row]) -> Vec<String> {
    let idx = batch_index(s);
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for r in rows {
        *by.entry(place(s, r, &idx).0).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = by.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.into_iter().map(|(k, n)| format!("{k} {n}")).collect()
}

fn state_machine(s: &Snapshot, on_base: &dyn Fn(&str) -> bool) -> Vec<SmState> {
    let in_batch: std::collections::HashSet<&str> = s
        .batches
        .iter()
        .filter(|b| OPEN_BATCH.contains(&b.state.as_str()))
        .flat_map(|b| b.members.iter().map(String::as_str))
        .collect();
    let mut out = Vec::new();
    for name in CHAIN.iter().copied().chain(["REWORK"]) {
        let rows: Vec<&Row> = s.rows.iter().filter(|r| r.state == name).collect();
        let (count, unknown) = match (name, &s.closed) {
            ("LANDED", Some(c)) => (c.landed, false),
            ("LANDED", None) => (0, true),
            _ => (rows.len(), false),
        };
        let mut parts: Vec<String> = Vec::new();
        let mut red = false;
        if matches!(name, "READY" | "REWORK") {
            // Every bead in exactly one bucket, so the parts sum to the count, and "claimable"
            // is the dispatcher's own verdict set, the same NEXT reads.
            let is_ask = |id: &str| {
                !s.ask_label.is_empty()
                    && s.meta
                        .get(id)
                        .is_some_and(|m| m.labels.contains(&s.ask_label))
            };
            let (
                mut claimable,
                mut ask,
                mut blocked,
                mut held,
                mut poison,
                mut landed,
                mut unclaimable,
            ) = (0, 0, 0, 0, 0, 0, 0);
            let mut blockers: BTreeMap<String, usize> = BTreeMap::new();
            for r in &rows {
                if is_ask(&r.id) {
                    ask += 1;
                } else if r.holds.iter().any(|h| h == "poison") {
                    poison += 1;
                } else if r.holds.iter().any(|h| h == "wait")
                    && crate::blockers::paused(s, r).is_none()
                {
                    blocked += 1;
                    for b in bead_ids_in(r.reason.as_deref().unwrap_or("")) {
                        *blockers.entry(b).or_default() += 1;
                    }
                } else if !r.holds.is_empty() {
                    held += 1;
                } else if let Some(b) = r.blocker.as_deref().filter(|b| !b.is_empty()) {
                    blocked += 1;
                    *blockers.entry(b.to_string()).or_default() += 1;
                } else if on_base(&r.id) {
                    landed += 1;
                } else if s.claimable.as_ref().is_some_and(|ids| ids.contains(&r.id)) {
                    claimable += 1;
                } else {
                    unclaimable += 1;
                }
            }
            if s.claimable.is_some() {
                parts.push(format!("claimable {claimable}"));
            } else {
                parts.push("claimable unknown".into());
            }
            if blocked > 0 {
                let mut top: Vec<(usize, String)> =
                    blockers.into_iter().map(|(b, n)| (n, b)).collect();
                top.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                let names = top
                    .iter()
                    .take(2)
                    .map(|(_, b)| b.clone())
                    .collect::<Vec<_>>()
                    .join(" ");
                parts.push(if names.is_empty() {
                    format!("blocked {blocked}")
                } else {
                    format!("blocked {blocked} ← {names}")
                });
            }
            let not_taken = if s.claimable.is_some() {
                "unclaimable"
            } else {
                "unheld"
            };
            for (label, n) in [
                ("held", held),
                ("poison", poison),
                ("ask", ask),
                ("drift", landed),
                (not_taken, unclaimable),
            ] {
                if n > 0 {
                    parts.push(format!("{label} {n}"));
                }
            }
        }
        if name == "WORKING" {
            let dead = rows
                .iter()
                .filter(|r| r.holder.is_none() || r.lease_until.is_some_and(|l| l <= s.now))
                .count();
            if dead > 0 {
                parts.push(format!("dead holder {dead}"));
                red = true;
            }
        }
        if name == "SUBMITTED" {
            let skipped = rows
                .iter()
                .filter(|r| {
                    r.reason
                        .as_deref()
                        .is_some_and(|x| x.to_lowercase().contains("conflict"))
                })
                .count();
            if skipped > 0 {
                parts.push(format!("skipped: conflict {skipped}"));
            }
        }
        if PLACED.contains(&name) {
            parts.extend(placement_parts(s, &rows.to_vec()));
        }
        if name == "IN_DELIVERY" {
            red |= rows.iter().any(|r| !in_batch.contains(r.id.as_str()));
        }
        if name == "LANDED" {
            parts.push(closed_window(s));
        }
        let stuck = s
            .dwell
            .iter()
            .filter(|d| d.state == name && d.p95_s.is_some_and(|p| s.now - d.entered_at > p))
            .count();
        if stuck > 0 {
            parts.push(format!("stuck >p95 {stuck}"));
            red = true;
        }
        let mut edges: Vec<SmEdge> = Vec::new();
        let next = CHAIN
            .iter()
            .position(|c| *c == name)
            .and_then(|i| CHAIN.get(i + 1))
            .copied();
        let mut tos: Vec<&str> = s
            .graph
            .iter()
            .filter(|g| g.from == name && !TERMINAL.contains(&g.to.as_str()))
            .map(|g| g.to.as_str())
            .collect();
        tos.sort_by_key(|t| (Some(*t) != next, *t));
        tos.dedup();
        for to in tos {
            let events: Vec<String> = s
                .graph
                .iter()
                .filter(|g| g.from == name && g.to == to)
                .map(|g| kebab(&g.event))
                .collect();
            let rate = s
                .edges
                .iter()
                .filter(|e| {
                    e.kind == "applied" && e.from_state == name && e.to_state.as_deref() == Some(to)
                })
                .map(|e| e.n_1h)
                .sum();
            let detail = s
                .graph
                .iter()
                .filter(|g| g.from == name && g.to == to)
                .map(|g| {
                    let refused: Vec<&EdgeRow> = s
                        .edges
                        .iter()
                        .filter(|e| {
                            e.kind == "refused"
                                && e.from_state == name
                                && e.event
                                    .as_deref()
                                    .is_some_and(|x| kebab(x) == kebab(&g.event))
                        })
                        .collect();
                    let why = refused
                        .iter()
                        .find_map(|e| e.refusal.clone())
                        .unwrap_or_default();
                    (kebab(&g.event), refused.iter().map(|e| e.n_1h).sum(), why)
                })
                .collect();
            edges.push(SmEdge {
                event: events.join("/"),
                events: detail,
                to: to.into(),
                rate_1h: rate,
                main: Some(to) == next,
            });
        }
        let no_rework_exit = NEEDS_REWORK_EXIT.contains(&name)
            && !s.graph.is_empty()
            && !s.graph.iter().any(|g| g.from == name && g.to == "REWORK");
        out.push(SmState {
            name: name.into(),
            count,
            unknown,
            detail: join_parts(parts),
            red,
            edges,
            no_rework_exit,
            beads: Vec::new(),
        });
    }
    out
}

fn refusals(s: &Snapshot) -> Vec<SmRefusal> {
    let mut by: BTreeMap<(String, String), (i64, String)> = BTreeMap::new();
    for e in s.edges.iter().filter(|e| e.kind == "refused" && e.n_1h > 0) {
        let slot = by
            .entry((e.from_state.clone(), e.event.clone().unwrap_or_default()))
            .or_insert((0, e.refusal.clone().unwrap_or_default()));
        slot.0 += e.n_1h;
    }
    let mut v: Vec<SmRefusal> = by
        .into_iter()
        .map(|((state, event), (n, why))| SmRefusal {
            what: format!("{event}@{state}"),
            n,
            why,
            red: n >= REPEATED_REFUSALS,
        })
        .collect();
    v.sort_by(|a, b| b.n.cmp(&a.n).then(a.what.cmp(&b.what)));
    v.truncate(REFUSED_SHOWN);
    v
}

fn batch_block(s: &Snapshot) -> Vec<SmBatch> {
    let green_limit = s
        .dwell
        .iter()
        .find(|d| d.state == "IN_DELIVERY")
        .and_then(|d| d.p95_s);
    let of = |st: &str| -> Vec<&BatchRow> { s.batches.iter().filter(|b| b.state == st).collect() };
    let mut out = Vec::new();
    for (name, st) in [
        ("OPEN", "OPEN"),
        ("CI", "CI_RUNNING"),
        ("GREEN", "GREEN"),
        ("ATTRIBUTING", "ATTRIBUTING"),
        ("REBUILDING", "REBUILDING"),
    ] {
        let bs = of(st);
        if bs.is_empty() && matches!(name, "ATTRIBUTING" | "REBUILDING") {
            continue;
        }
        let oldest = bs.iter().map(|b| b.last_at).min();
        let red = st == "GREEN"
            && oldest
                .zip(green_limit)
                .is_some_and(|(at, p)| s.now - at > p);
        let detail = if red {
            format!("stuck {}", age(s.now - oldest.unwrap_or(s.now)))
        } else {
            String::new()
        };
        out.push(SmBatch {
            name: name.into(),
            count: bs.len(),
            unknown: false,
            detail,
            red,
        });
    }
    out.push(SmBatch {
        name: "LANDED".into(),
        count: s.closed.as_ref().map_or(0, |c| c.batches_landed),
        unknown: s.closed.is_none(),
        detail: closed_window(s),
        red: false,
    });
    out
}

const STALE_OPEN_S: i64 = 3600;

fn repo_rounds(s: &Snapshot, round_view: &dyn Fn(&BatchRow) -> RoundView) -> Vec<RepoRound> {
    let mut live: BTreeMap<String, &BatchRow> = BTreeMap::new();
    let mut stale: Vec<&BatchRow> = Vec::new();
    for b in s
        .batches
        .iter()
        .filter(|b| OPEN_BATCH.contains(&b.state.as_str()))
    {
        let running = b.progress.as_ref().is_some_and(|p| p.running(s.now))
            || s.vm_runs
                .iter()
                .any(|r| r.cmd.iter().any(|a| a.contains(&b.id)));
        if b.state == "OPEN"
            && b.pr == 0
            && !running
            && s.now - b.opened_at.max(b.last_at) > STALE_OPEN_S
        {
            stale.push(b);
            continue;
        }
        let slot = live.entry(b.repo.clone()).or_insert(b);
        if b.opened_at > slot.opened_at {
            *slot = b;
        }
    }
    let mk = |b: &BatchRow, is_stale: bool| {
        let mut round = round_view(b);
        round.staged = s
            .batches
            .iter()
            .filter(|c| c.state == "STAGED" && c.parent == b.id)
            .map(round_view)
            .collect();
        let p = b.progress.as_ref();
        RepoRound {
            repo: b.repo.clone(),
            batch: b.id.clone(),
            kind: if b.pr > 0 {
                format!("forge batch PR #{}", b.pr)
            } else {
                "VM round".into()
            },
            phase: if let Some(p) = p.filter(|p| p.tests && p.running(s.now)) {
                p.phase.clone()
            } else if !b.phase.is_empty() {
                b.phase.clone()
            } else {
                p.map(|p| p.phase.clone())
                    .unwrap_or_else(|| b.state.clone())
            },
            done: p.map_or(0, |p| p.done),
            total: p.map_or(0, |p| p.total),
            red: p.map_or(0, |p| p.red.len()),
            tests: p.is_some_and(|p| p.tests),
            age: age(s.now
                - if b.opened_at > 0 {
                    b.opened_at
                } else {
                    b.last_at
                }),
            stale: is_stale,
            pr_url: if b.pr > 0 && !s.forge_base.is_empty() && !b.repo.is_empty() {
                format!("{}/{}/pull/{}", s.forge_base, b.repo, b.pr)
            } else {
                String::new()
            },
            run_url: b.run_url.clone(),
            log: b.log.clone(),
            round_url: match &s.loom_base {
                Some(base) if !b.log.is_empty() => format!("{base}/rounds/{}", b.id),
                _ => String::new(),
            },
            members: b
                .members
                .iter()
                .filter(|m| !b.ejected.contains(m))
                .cloned()
                .collect(),
            round,
        }
    };
    let mut out: Vec<RepoRound> = live.values().map(|b| mk(b, false)).collect();
    out.extend(stale.into_iter().map(|b| mk(b, true)));
    out
}

/// Each running mender with the time left to its deadline, soonest first. A MENDING row past
/// its deadline is red: the machine should have returned it already.
fn mender_block(s: &Snapshot) -> Vec<SmMender> {
    let mut live: Vec<&MenderRow> = s.menders.iter().filter(|m| m.state == "MENDING").collect();
    live.sort_by_key(|m| {
        (
            m.deadline.unwrap_or(i64::MAX),
            m.batch_id.clone(),
            m.pass,
            m.suite.clone(),
        )
    });
    let mut out: Vec<SmMender> = live
        .iter()
        .map(|m| {
            let (detail, red) = match m.deadline {
                Some(d) if d <= s.now => (format!("OVERDUE {}", age(s.now - d)), true),
                Some(d) => (format!("deadline in {}", age(d - s.now)), false),
                None => ("no deadline recorded".to_string(), true),
            };
            SmMender {
                batch: m.batch_id.clone(),
                pass: m.pass,
                suite: m.suite.clone(),
                detail,
                red,
            }
        })
        .collect();
    let waiting = s.menders.iter().filter(|m| m.state == "WAITING").count();
    if waiting > 0 {
        out.push(SmMender {
            batch: String::new(),
            pass: 0,
            suite: format!("{waiting} failure(s) waiting for a mender"),
            detail: String::new(),
            red: false,
        });
    }
    out
}

/// Certification passes a round has taken, as the store knows them: the first, plus one per
/// attribution (ejects within ten minutes of each other were decided from one red pass).
pub fn passes(eject_at: &[i64]) -> usize {
    let mut at = eject_at.to_vec();
    at.sort();
    1 + at.windows(2).filter(|w| w[1] - w[0] > 600).count() + usize::from(!at.is_empty())
}

/// The evidence for why a bead came back: the round's eject reason when it was ejected, else the
/// newest note line that says why (Sift's send-back, a red, a conflict), else the newest line.
pub fn rework_why(s: &Snapshot, id: &str) -> String {
    if let Some(w) = s.eject_why.get(id) {
        return w.clone();
    }
    let notes = s.meta.get(id).map(|m| m.notes_tail.as_str()).unwrap_or("");
    let lines: Vec<&str> = notes
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let says_why = |l: &&&str| {
        let l = l.to_lowercase();
        [
            "sent this back",
            "sift",
            "red",
            "fail",
            "conflict",
            "rebase",
            "eject",
            "reject",
            "rework",
        ]
        .iter()
        .any(|k| l.contains(k))
            && !l.starts_with("resumed by")
            && !l.starts_with("deferred by")
    };
    lines
        .iter()
        .rev()
        .find(says_why)
        .or(lines.last())
        .map(|l| l.to_string())
        .unwrap_or_default()
}

pub fn age(secs: i64) -> String {
    let s = secs.max(0);
    if s < 90 {
        format!("{s}s")
    } else if s < 5400 {
        format!("{}m", s / 60)
    } else if s < 172_800 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86400)
    }
}

/// A duration as `42m` under an hour, otherwise `3h27`.
pub fn hm(secs: i64) -> String {
    let s = secs.max(0);
    if s < 3600 {
        format!("{}m", s / 60)
    } else {
        format!("{}h{:02}", s / 3600, s % 3600 / 60)
    }
}

/// A NOW row's time: this session's, and on a later session the total builders have held the bead.
pub fn session_line(session_s: i64, row: &Row, now: i64) -> String {
    if row.builder_claims <= 1 {
        return hm(session_s);
    }
    let total = row.worked_s
        + if row.state == "WORKING" {
            (now - row.since).max(0)
        } else {
            0
        };
    format!(
        "{} · total {} ×{}",
        hm(session_s),
        hm(total),
        row.builder_claims
    )
}

pub const TEAL: &str = "\x1b[38;5;30m";

/// The bead's repo as the coloured tag between priority and title; an unknown repo is `?`, never nothing.
pub fn repo_tag(repo: &str) -> String {
    format!("{TEAL}{}{R} ", if repo.is_empty() { "?" } else { repo })
}

/// A decide item's tag: its work bead's repo, and nothing for an ask about no bead.
pub fn ask_tag(i: &Item) -> String {
    if i.work_bead.is_empty() {
        String::new()
    } else {
        repo_tag(&i.repo)
    }
}

pub fn cut(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!(
            "{}…",
            s.chars().take(n.saturating_sub(1)).collect::<String>()
        )
    } else {
        s.to_string()
    }
}

fn clock(epoch: i64) -> String {
    let s = epoch.rem_euclid(86_400);
    format!("{:02}:{:02}Z", s / 3600, (s % 3600) / 60)
}

pub fn view(s: &Snapshot) -> View {
    let count = |st: &str| s.rows.iter().filter(|r| r.state == st).count();
    let day = |r: &Row| s.now - r.updated_at < 86_400;
    let prio = |id: &str| {
        s.meta
            .get(id)
            .and_then(|m| m.priority)
            .map(|p| format!("P{p}"))
            .unwrap_or_else(|| "P?".into())
    };
    let title = |id: &str| {
        s.meta
            .get(id)
            .map(|m| m.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "(no title: not an open bead)".into())
    };
    let repo_of = |id: &str| {
        s.rows
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.repo.clone())
            .filter(|r| !r.is_empty())
            .or_else(|| {
                s.meta.get(id).and_then(|m| {
                    m.labels
                        .iter()
                        .find_map(|l| l.strip_prefix("repo:").map(String::from))
                })
            })
            .unwrap_or_default()
    };
    let item = |r: &Row, age_of: i64, note: String| Item {
        id: r.id.clone(),
        prio: prio(&r.id),
        title: title(&r.id),
        who: r
            .holder
            .as_deref()
            .unwrap_or("")
            .trim_start_matches("dwarf-")
            .to_string(),
        age: age(s.now - age_of),
        note,
        state: r.state.clone(),
        persona: r
            .persona
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "—".into()),
        rework: r.rework,
        repo: r.repo.clone(),
        holds: r.holds.clone(),
        ..Default::default()
    };

    let ready: Vec<&Row> = s.rows.iter().filter(|r| r.state == "READY").collect();
    let pool: Vec<&Row> = s
        .rows
        .iter()
        .filter(|r| matches!(r.state.as_str(), "READY" | "REWORK"))
        .collect();
    let ready_held = ready.iter().filter(|r| !r.holds.is_empty()).count();
    let mut v = View {
        clock: clock(s.now),
        release: cut(&s.release, 9),
        world: s.world.clone(),
        world_running: s.world.contains("RUNNING"),
        working: match &s.live {
            Some(live) => live.len(),
            None => count("WORKING"),
        },
        directed: s
            .live
            .iter()
            .flatten()
            .filter(|d| runtime::units::is_directed(&d.unit))
            .count(),
        ceiling: s.ceiling,
        ceiling_pending: s.ceiling_pending.clone(),
        ceiling_waits: s.ceiling_waits.clone(),
        errors: s
            .errors
            .iter()
            .chain(s.store_errors.iter().filter(|_| !s.not_running))
            .cloned()
            .collect(),
        read_age: (s.good_at > 0 && s.now - s.good_at <= STALE_WARN_S)
            .then(|| age(s.now - s.good_at)),
        not_running: s.not_running.then(|| {
            if s.good_at > 0 {
                age(s.now - s.good_at)
            } else {
                String::new()
            }
        }),
        gather_ms: s.gather_ms,
        collect_cpu_ms_s: s.collect_cpu_ms_s,
        failures: s.failed.clone(),
        landed_filling: s.landed_filling.clone(),
        ready: ready.len(),
        ready_held,
        held_pct: ready_held * 100 / ready.len().max(1),
        rework: count("REWORK"),
        dropped_24h: s.closed.as_ref().map(|c| c.dropped),
        superseded_24h: s.closed.as_ref().map(|c| c.superseded),
        landed_total: s.closed.as_ref().map(|c| c.landed),
        base: s.base.clone(),
        epics: s.epics.clone(),
        inflight: s.inflight.clone(),
        accounts: s.accounts.clone(),
        repos: crate::narrow::repo_lines(s),
        ..Default::default()
    };
    v.flow = vec![
        ("READY".into(), Some(v.ready)),
        ("WORKING".into(), Some(count("WORKING"))),
        ("SUBMITTED".into(), Some(count("SUBMITTED"))),
        ("CERTIFIED".into(), Some(count("CERTIFIED"))),
        ("IN_DELIVERY".into(), Some(count("IN_DELIVERY"))),
        ("LANDED/24h".into(), s.closed.as_ref().map(|c| c.landed)),
    ];

    v.machine = state_machine(s, &|id| s.on_base.contains_key(id));
    let idx = batch_index(s);
    for st in v.machine.iter_mut() {
        let mut rows: Vec<&Row> = s.rows.iter().filter(|r| r.state == st.name).collect();
        if st.name == "LANDED" {
            rows.retain(|r| day(r));
            rows.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
        } else {
            rows.sort_by_key(|r| r.since);
        }
        let cap = if matches!(st.name.as_str(), "READY" | "REWORK") {
            usize::MAX
        } else {
            40
        };
        st.beads = rows
            .iter()
            .take(cap)
            .map(|r| {
                let note = if PLACED.contains(&st.name.as_str()) {
                    place(s, r, &idx).1
                } else if st.name == "LANDED" {
                    s.batches
                        .iter()
                        .find(|b| b.members.contains(&r.id))
                        .map(|b| format!("{} · {}", b.repo, b.id))
                        .unwrap_or_default()
                } else {
                    r.reason.clone().unwrap_or_default()
                };
                let mut it = item(
                    r,
                    if st.name == "LANDED" {
                        r.updated_at
                    } else {
                        r.since
                    },
                    note,
                );
                if st.name == "REWORK" {
                    it.why = rework_why(s, &r.id);
                } else if NEEDS_REWORK_EXIT.contains(&st.name.as_str()) {
                    it.why = s.gate_runs.get(&r.id).map(gate_why).unwrap_or_default();
                }
                it
            })
            .collect();
    }
    v.terminal = TERMINAL
        .iter()
        .map(|t| {
            format!(
                "{t} {}",
                s.closed
                    .as_ref()
                    .map_or("?".to_string(), |c| if *t == "DROPPED" {
                        c.dropped
                    } else {
                        c.superseded
                    }
                    .to_string())
            )
        })
        .collect::<Vec<_>>()
        .join(" · ");
    v.refused = refusals(s);
    v.progress = s.progress.clone();
    v.now = s.now;
    v.batch = batch_block(s);
    // The newest round, open or not: when none is running the pane says how the last one ended.
    let round_view = |b: &BatchRow| {
        let opened = if b.opened_at > 0 {
            b.opened_at
        } else {
            b.last_at
        };
        let ejects_of = |id: &str| {
            s.batches
                .iter()
                .filter(|o| o.ejected.iter().any(|e| e == id))
                .count()
        };
        RoundView {
            name: b.id.clone(),
            state: if OPEN_BATCH.contains(&b.state.as_str()) {
                b.state.clone()
            } else {
                format!("{} {} ago", b.state, age(s.now - b.last_at))
            },
            age: age(s.now - opened),
            live: OPEN_BATCH.contains(&b.state.as_str()),
            passes: passes(&b.eject_at),
            ejected: b.ejected.clone(),
            members: b
                .members
                .iter()
                .filter(|m| !b.ejected.contains(m))
                .map(|m| RoundMember {
                    id: m.clone(),
                    repo: repo_of(m),
                    prio: prio(m),
                    title: title(m),
                    ejects: ejects_of(m),
                })
                .collect(),
            staged: Vec::new(),
        }
    };
    v.round = s
        .batches
        .iter()
        .filter(|b| b.state != "STAGED")
        .max_by_key(|b| b.opened_at.max(b.last_at))
        .map(|b| {
            let mut r = round_view(b);
            r.staged = s
                .batches
                .iter()
                .filter(|c| c.state == "STAGED" && c.parent == b.id)
                .map(round_view)
                .collect();
            r
        });
    v.rounds = repo_rounds(s, &round_view);
    v.vm_runs = s
        .vm_runs
        .iter()
        .filter(|r| {
            !s.batches.iter().any(|b| {
                OPEN_BATCH.contains(&b.state.as_str()) && r.cmd.iter().any(|a| a.contains(&b.id))
            })
        })
        .map(|r| vm_run_view(s.now, r))
        .collect();
    // round-vm's writer names the round by its head sha and the pass by a sha: one VM round
    // runs at a time, so a sha-named pass is the open round's current pass.
    if let (Some(p), Some(r)) = (v.progress.as_mut(), v.round.as_ref().filter(|r| r.live)) {
        if p.round.len() == 40 && p.round.chars().all(|c| c.is_ascii_hexdigit()) {
            p.round = r.name.clone();
            if p.pass == 0 {
                p.pass = r.passes as u32;
            }
        }
    }
    v.menders = mender_block(s);

    let mut by_kind: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for r in s.rows.iter().filter(|r| {
        !r.holds.is_empty() && !matches!(r.state.as_str(), "LANDED" | "DROPPED" | "SUPERSEDED")
    }) {
        for k in &r.holds {
            *by_kind
                .entry(k.clone())
                .or_default()
                .entry(cut(r.reason.as_deref().unwrap_or("(no reason)"), 70))
                .or_default() += 1;
        }
    }
    v.holds = by_kind
        .into_iter()
        .map(|(kind, reasons)| {
            let count = reasons.values().sum();
            let mut top: Vec<(usize, String)> = reasons.into_iter().map(|(r, n)| (n, r)).collect();
            top.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            top.truncate(3);
            HoldGroup { kind, count, top }
        })
        .collect();

    let mut drift: Vec<String> = s
        .rows
        .iter()
        .filter(|r| matches!(r.state.as_str(), "READY" | "REWORK") && s.on_base.contains_key(&r.id))
        .map(|r| r.id.clone())
        .collect();
    drift.sort();
    v.drift = drift;

    let with_tail = |mut it: Item, r: &Row| {
        if r.holder.is_some() {
            it.ran = s
                .tails
                .get(&r.id)
                .and_then(|t| t.ran.clone())
                .unwrap_or_default();
            match s.tails.get(&r.id) {
                Some(t) if !t.lines.is_empty() => {
                    let a = s.now - t.mtime;
                    it.out = t.lines.clone();
                    it.out_age = age(a);
                    it.out_level = if a >= STALE_BAD_S {
                        "bad"
                    } else if a >= STALE_WARN_S {
                        "warn"
                    } else {
                        "ok"
                    }
                    .into();
                }
                _ => {
                    it.out = vec!["no output yet".into()];
                    it.out_level = "none".into();
                }
            }
        }
        it
    };
    match &s.live {
        // NOW is the dwarves actually live (per Ryan 2026-10-09), each with its bead and phase: an
        // dwarf in closeout holds a slot after its bead has left WORKING.
        Some(live) => {
            let mut live = live.clone();
            live.sort_by_key(|a| a.started);
            v.now_items = live
                .iter()
                .map(|a| {
                    let mark = if runtime::units::is_directed(&a.unit) {
                        "directed · "
                    } else {
                        ""
                    };
                    let phase = format!("{mark}{} {}", a.phase, age(s.now - a.started));
                    match s
                        .rows
                        .iter()
                        .find(|r| r.holder.as_deref().and_then(holder_pid) == Some(a.pid))
                    {
                        Some(r) => {
                            let mut it = with_tail(item(r, a.started, phase), r);
                            it.age = session_line(s.now - a.started, r, s.now);
                            it
                        }
                        None => {
                            let who = runtime::units::dwarf_rune(&a.unit).unwrap_or_else(|| {
                                a.unit
                                    .trim_start_matches(runtime::units::DWARF_PREFIX)
                                    .trim_end_matches(".service")
                                    .into()
                            });
                            Item {
                                id: "?".into(),
                                who,
                                note: phase,
                                age: age(s.now - a.started),
                                ..Default::default()
                            }
                        }
                    }
                })
                .collect();
        }
        None => {
            let mut wk: Vec<&Row> = s.rows.iter().filter(|r| r.state == "WORKING").collect();
            wk.sort_by_key(|r| r.since);
            v.now_items = wk
                .iter()
                .map(|r| {
                    let lease = r
                        .lease_until
                        .map(|l| {
                            if l > s.now {
                                format!("lease {}", age(l - s.now))
                            } else {
                                "lease EXPIRED".into()
                            }
                        })
                        .unwrap_or_default();
                    let mut it = with_tail(item(r, r.since, lease), r);
                    it.age = session_line(s.now - r.since, r, s.now);
                    it
                })
                .collect();
        }
    }

    for st in ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"] {
        let mut rows: Vec<&Row> = s.rows.iter().filter(|r| r.state == st).collect();
        rows.sort_by_key(|r| r.since);
        if rows.is_empty() {
            continue;
        }
        v.pipe.push(PipeLine {
            state: st.into(),
            count: rows.len(),
            oldest: age(s.now - rows[0].since),
            items: rows
                .iter()
                .take(8)
                .map(|r| item(r, r.since, String::new()))
                .collect(),
        });
    }

    let mut rw: Vec<&Row> = s.rows.iter().filter(|r| r.state == "REWORK").collect();
    rw.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    v.rework_items = rw
        .iter()
        .map(|r| item(r, r.updated_at, r.reason.clone().unwrap_or_default()))
        .collect();

    let blocked_row = |r: &Row| r.blocker.as_deref().is_some_and(|b| !b.is_empty());
    let is_ask = |id: &str| {
        !s.ask_label.is_empty()
            && s.meta
                .get(id)
                .is_some_and(|m| m.labels.contains(&s.ask_label))
    };
    let mut asks: Vec<&AskRow> = s.asks.iter().collect();
    asks.sort_by(|a, b| ask_order(a, b));
    let trees = s.unrecorded_trees.iter().map(|t| Item {
        id: t.name.clone(),
        age: t.since.map_or_else(|| "?".into(), |at| age(s.now - at)),
        class: "tree".into(),
        title: format!(
            "not removed, {} — hel hand-tree hold|drop {}",
            hel::reap::UNRECORDED,
            t.name
        ),
        ..Default::default()
    });
    // Ahead of the asks: few, and the overflow line would otherwise hide them.
    v.decide = trees
        .chain(asks.iter().map(|a| {
            let titled = Some(a.title.clone())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| title(&a.id));
            let labels = s.meta.get(&a.id).map_or(&[][..], |m| &m.labels);
            Item {
                id: a.id.clone(),
                age: a.opened_at.map_or_else(|| "?".into(), |at| age(s.now - at)),
                class: a.class.clone(),
                repo: repo_of(&a.work_bead),
                work_bead: a.work_bead.clone(),
                note: {
                    let held = crate::blockers::held_by(s, &a.id);
                    let back = a.asked_back.then(|| "you asked something back".to_string());
                    let holds = (!held.is_empty()).then(|| format!("holds {}", held.join(" ")));
                    back.into_iter()
                        .chain(holds)
                        .collect::<Vec<_>>()
                        .join(" · ")
                },
                law: Lookup::read(labels, &titled),
                title: titled,
                ..Default::default()
            }
        }))
        .collect();
    v.decide_error = s.asks_error.clone().filter(|_| !s.not_running);
    v.duties = duties_view(s);
    v.cost = cost_view(s, v.working);
    v.programs = programs_view(s);
    v.batcher_stuck = s.batcher_stuck.clone().unwrap_or_default();
    let mut nx: Vec<&Row> = pool
        .iter()
        .copied()
        .filter(|r| match &s.claimable {
            // Drift (its commit already on the base) is never NEXT, even if the claim tool,
            // which cannot see the base, would take it; it shows under DRIFT instead.
            Some(ids) => ids.contains(&r.id) && !is_ask(&r.id) && !s.on_base.contains_key(&r.id),
            None => false,
        })
        .collect();
    nx.sort_by_key(|r| {
        (
            !r.rework,
            s.bias.as_ref().map_or(0, |b| b.order(&r.id)),
            s.meta.get(&r.id).and_then(|m| m.priority).unwrap_or(9),
            r.since,
        )
    });
    v.blocked = pool
        .iter()
        .filter(|r| blocked_row(r))
        .map(|r| {
            item(
                r,
                r.since,
                format!("{} <- {}", r.id, crate::blockers::note(s, r)),
            )
        })
        .collect();
    v.next_count = nx.len();
    v.next_unknown = s.claimable.is_none();
    v.cannot_tell = s.cannot_tell.len();
    v.next = nx
        .iter()
        .take(12)
        .map(|r| {
            let mut it = item(r, r.since, String::new());
            if let Some(b) = &s.bias {
                it.group = b.group(&r.id);
            }
            it
        })
        .collect();
    if let Some(b) = &s.bias {
        v.bias_line = b.line(s.now);
        v.next_caption = b.caption();
    }

    let claim_of = |r: &Row| -> String {
        if is_ask(&r.id) {
            return "ask: see WAITING ON YOU".into();
        }
        if let Some(p) = crate::blockers::paused(s, r) {
            return p;
        }
        let carried = r.claim.as_ref().is_some_and(|c| c.verdict == Kind::Carried);
        if let Some(b) = r.blocker.as_deref().filter(|b| !b.is_empty() && !carried) {
            return format!("blocked: {b} ({})", crate::blockers::state_words(s, b));
        }
        if r.holds.iter().any(|h| h == "wait") {
            let ids = bead_ids_in(r.reason.as_deref().unwrap_or(""));
            return if ids.is_empty() {
                "blocked".into()
            } else {
                let named: Vec<String> = ids
                    .iter()
                    .map(|b| format!("{b} ({})", crate::blockers::state_words(s, b)))
                    .collect();
                format!("blocked: {}", named.join(" "))
            };
        }
        if let Some(h) = r.holds.first() {
            return format!("held: {h}");
        }
        if s.on_base.contains_key(&r.id) {
            return "drift: already on the base".into();
        }
        if s.claimable.is_none() {
            return "?".into();
        }
        if let Some(why) = crate::blockers::kept_out(s, r) {
            return why;
        }
        nx.iter()
            .filter(|n| !s.occupied.contains(&n.id))
            .position(|n| n.id == r.id)
            .map_or_else(|| "?".into(), |k| format!("#{}", k + 1))
    };
    for st in v
        .machine
        .iter_mut()
        .filter(|st| matches!(st.name.as_str(), "READY" | "REWORK"))
    {
        let by_id: HashMap<&str, &Row> = pool.iter().map(|r| (r.id.as_str(), *r)).collect();
        for it in st.beads.iter_mut() {
            if let Some(r) = by_id.get(it.id.as_str()) {
                it.claim = claim_of(r);
            }
        }
        let rank = |it: &Item| -> (u8, usize) {
            match it.claim.as_str() {
                c if c.starts_with('#') => (
                    0,
                    nx.iter().position(|n| n.id == it.id).unwrap_or(usize::MAX),
                ),
                c if c.starts_with("held") => (1, 0),
                c if c.starts_with("blocked") => (2, 0),
                c if c.starts_with("ask") => (3, 0),
                _ => (4, 0),
            }
        };
        st.beads.sort_by_key(rank);
        let ranked = st.beads.iter().filter(|it| rank(it).0 == 0).count();
        st.beads.truncate(ranked.max(40));
    }

    let mut rc: Vec<&Row> = s.rows.iter().collect();
    rc.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    v.recent = rc
        .iter()
        .take(10)
        .map(|r| item(r, r.updated_at, String::new()))
        .collect();
    v
}

// ───────────────────────────── terminal renderer

const B: &str = "\x1b[1m";
const D: &str = "\x1b[2m";
const R: &str = "\x1b[0m";
const RED: &str = "\x1b[31m";
const YEL: &str = "\x1b[33m";
const GRN: &str = "\x1b[32m";
const CYN: &str = "\x1b[36m";

const REWORK_SHOWN: usize = 3;
const NEXT_SHOWN: usize = 5;
const RECENT_SHOWN: usize = 5;

/// The collectors' cost as the banner and loom's header draw it.
pub fn collect_label(v: &View) -> String {
    v.collect_cpu_ms_s
        .map_or_else(|| "collect ?".to_string(), |n| format!("collect {n}ms/s"))
}

/// The one sentence every surface draws for the sources failing in the latest gather.
pub fn failing_label(v: &View, width: usize) -> Option<String> {
    let first = v.failures.first()?;
    let n = v.failures.len();
    let more = if n > 1 {
        format!(" (+{} more)", n - 1)
    } else {
        String::new()
    };
    let head = format!("{n} source{} failing: ", if n == 1 { "" } else { "s" });
    let room = width.saturating_sub(head.chars().count() + more.chars().count());
    Some(format!("{head}{}{more}", cut(first, room.max(8))))
}

pub fn render(v: &View, width: usize) -> Vec<String> {
    let w = width.max(60);
    let mut out = Vec::new();
    out.push(format!(
        "{B}LIFECYCLE{R} {D}{}{R}  release {B}{}{R}  {}  dwarves {B}{}/{}{R}{}{}  {D}refresh {}ms{R}{}",
        v.clock,
        v.release,
        if v.world_running { format!("{GRN}world RUNNING{R}") } else { format!("{RED}world {}{R}", cut(&v.world, 30)) },
        v.working,
        v.ceiling,
        if v.ceiling_pending.is_empty() { String::new() } else { format!(" {YEL}(config {} after {}){R}", v.ceiling_pending, cut(&v.ceiling_waits, 40)) },
        if v.directed == 0 { String::new() } else { format!(" {D}({} directed){R}", v.directed) },
        v.gather_ms,
        failing_label(v, w.saturating_sub(40)).map(|l| format!("  {RED}{l}{R}")).unwrap_or_default()
    ));
    if let Some(l) = read_age_notice(v) {
        out.push(l);
    }
    for e in &v.errors {
        out.push(format!("{RED}  source failed: {}{R}", cut(e, w - 18)));
    }
    for b in &v.batcher_stuck {
        out.push(format!("{RED}{B}BATCHER STUCK{R} {B}{}{R}", b.repo));
        out.extend(wrap(&b.why, w - 2).iter().map(|l| format!("  {RED}{l}{R}")));
    }
    out.push(match (&v.decide_error, v.decide.len()) {
        (Some(e), _) => format!(
            "{YEL}{B}WAITING ON YOU{R} {B}?{R} {RED}{}{R}",
            cut(e, w.saturating_sub(20))
        ),
        (None, 0) => format!("{YEL}{B}WAITING ON YOU{R} {B}0{R}"),
        (None, n) => format!("{YEL}{B}WAITING ON YOU{R} {B}{n}{R}"),
    });
    for i in v.decide.iter().take(5) {
        let class = if i.class.is_empty() {
            String::new()
        } else {
            format!("{} ", i.class)
        };
        out.push(format!(
            "  {YEL}{:<12}{R} {D}{:>4}{R} {class}{}{}{}",
            i.id,
            i.age,
            ask_tag(i),
            cut(
                &i.title,
                w.saturating_sub(
                    24 + class.len()
                        + if i.work_bead.is_empty() {
                            0
                        } else {
                            i.repo.len().max(1) + 1
                        }
                )
            ),
            if i.note.is_empty() {
                String::new()
            } else {
                format!(" {D}· {}{R}", i.note)
            }
        ));
    }
    if v.decide.len() > 5 {
        out.push(format!("  {D}+{} more{R}", v.decide.len() - 5));
    }
    out.push(format!(
        "{B}STATE MACHINE{R}   {D}(counts now · edge rates per hour){R}"
    ));
    let dw = w.saturating_sub(24);
    let dot = |red: bool| {
        if red {
            format!(" {RED}●{R}")
        } else {
            String::new()
        }
    };
    for st in &v.machine {
        let c = if st.name == "REWORK" { YEL } else { "" };
        out.push(format!(
            "{c}{B}{:<14}{R}{B}{:>4}{R}{}{}",
            st.name,
            shown(st.count, st.unknown),
            if st.detail.is_empty() {
                String::new()
            } else {
                format!("  {}", cut(&st.detail, dw))
            },
            dot(st.red)
        ));
        for e in &st.edges {
            let glyph = if e.main { "│" } else { "└▶" };
            let label = if e.main {
                e.event.clone()
            } else {
                format!("{} ▶ {}", e.event, e.to)
            };
            let lw = if e.main { 27 } else { 26 };
            out.push(format!(
                "  {D}{glyph}{R} {:<lw$}{:>4}/h",
                cut(&label, lw),
                e.rate_1h
            ));
        }
        if st.no_rework_exit {
            out.push(format!("  {RED}└▶ (no exit to REWORK){R}  {RED}●{R}"));
        }
        if st.name == "LANDED" {
            out.push(String::new());
        }
    }
    out.push(String::new());
    out.push(format!("{D}terminal 24h{R}    {}", v.terminal));
    out.push(String::new());
    out.push(format!("{B}REFUSED (1h){R}"));
    if v.refused.is_empty() {
        out.push(format!("  {D}none{R}"));
    }
    for r in &v.refused {
        out.push(format!(
            "  {:<24}{B}{:>4}{R}  {}{}",
            cut(&r.what, 24),
            r.n,
            cut(&r.why, dw),
            dot(r.red)
        ));
    }
    out.push(String::new());
    out.push(format!("{B}ROUNDS{R}"));
    if v.rounds.is_empty() && v.vm_runs.is_empty() {
        out.push(format!("  {D}none live{R}"));
    }
    for r in &v.rounds {
        out.push(if r.stale {
            format!("  {YEL}{}{R}", cut(&r.line(), w - 4))
        } else {
            format!("  {}", cut(&r.line(), w - 4))
        });
        for l in r.link_lines() {
            out.push(format!("      {D}{l}{R}"));
        }
        for c in &r.round.staged {
            out.push(format!(
                "      {D}{} · {} · {} member(s) · head {}{R}",
                c.name,
                c.state,
                c.members.len(),
                c.members
                    .iter()
                    .map(|m| m.id.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
    }
    for r in &v.vm_runs {
        out.push(format!("  {}", cut(&r.line(), w - 4)));
    }
    out.push(String::new());
    out.push(format!("{B}BATCH{R}"));
    for b in &v.batch {
        out.push(format!(
            "  {:<12}{B}{:>3}{R}{}{}",
            b.name,
            shown(b.count, b.unknown),
            if b.detail.is_empty() {
                String::new()
            } else {
                format!("  {}", b.detail)
            },
            dot(b.red)
        ));
    }
    if !v.menders.is_empty() {
        out.push(format!("{B}MENDERS{R}  {D}(running, under the pass){R}"));
        for m in &v.menders {
            if m.batch.is_empty() {
                out.push(format!("  {D}{}{R}", m.suite));
            } else {
                out.push(format!(
                    "  {:<10} #{:<2} {:<28} {}{}",
                    cut(&m.batch, 10),
                    m.pass,
                    cut(&m.suite, 28),
                    m.detail,
                    dot(m.red)
                ));
            }
        }
    }
    if !v.holds.is_empty() {
        out.push(format!("{B}HOLDS{R}"));
        for g in &v.holds {
            let c = if g.kind == "poison" { RED } else { YEL };
            out.push(format!(
                "  {c}{:<9}{R}{B}{:>4}{R}  {}",
                g.kind,
                g.count,
                g.top
                    .iter()
                    .take(2)
                    .map(|(n, r)| format!("{n}× {r}"))
                    .collect::<Vec<_>>()
                    .join(" · ")
            ));
        }
    }
    if !v.drift.is_empty() {
        out.push(format!(
            "{RED}{B}DRIFT{R} {RED}{} bead(s) READY/REWORK whose own commit is on {}:{R} {}",
            v.drift.len(),
            v.base,
            v.drift
                .iter()
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    out.push(format!(
        "{B}NOW{R}    {D}WORKING — holder · bead · lease{R}"
    ));
    if !v.bias_line.is_empty() {
        out.push(format!(
            "       {D}{}{R}",
            cut(&v.bias_line, w.saturating_sub(7))
        ));
    }
    if v.now_items.is_empty() {
        out.push(format!("       {D}nothing is being worked{R}"));
    }
    let tw = w.saturating_sub(48).min(70);
    for i in &v.now_items {
        let tag = if i.rework {
            format!("{YEL}{B}REWORK{R} ")
        } else {
            String::new()
        };
        out.push(format!(
            "  {CYN}{:<9}{R} {:<12} {tag}{} {}{:<tw$} {D}{} · {}{R}",
            cut(&i.who, 9),
            i.id,
            i.prio,
            repo_tag(&i.repo),
            cut(&i.title, tw),
            i.age,
            i.note
        ));
        out.push(format!("  {D}{:<9} {}{R}", cut(&i.persona, 9), i.ran));
        let c = match i.out_level.as_str() {
            "bad" => RED,
            "warn" => YEL,
            _ => D,
        };
        let age = if i.out_age.is_empty() {
            String::new()
        } else {
            format!(" {} ago", i.out_age)
        };
        for (k, l) in i.out.iter().enumerate() {
            let tail = if k + 1 == i.out.len() {
                age.as_str()
            } else {
                ""
            };
            out.push(format!(
                "      {c}{}{tail}{R}",
                cut(l, w.saturating_sub(8 + tail.chars().count()))
            ));
        }
    }
    out.push(format!(
        "{B}PIPE{R}   {D}SUBMITTED waits on a gate · CERTIFIED on a round · IN_DELIVERY in one{R}"
    ));
    for p in &v.pipe {
        out.push(format!(
            "  {:<11} {B}{:>3}{R} {D}oldest {}{R}  {}",
            p.state,
            p.count,
            p.oldest,
            p.items
                .iter()
                .take(6)
                .map(|i| format!("{} {D}{}{R}", i.id, i.age))
                .collect::<Vec<_>>()
                .join("  ")
        ));
    }
    if !v.rework_items.is_empty() {
        out.push(format!("{B}REWORK{R} {D}sent back — bead · why{R}"));
        for i in v.rework_items.iter().take(REWORK_SHOWN) {
            out.push(format!(
                "  {YEL}{:<12}{R} {} {D}{}{R} {}",
                i.id,
                i.prio,
                i.age,
                cut(&i.note, w.saturating_sub(30))
            ));
        }
        if v.rework_items.len() > REWORK_SHOWN {
            out.push(format!(
                "  {D}… {} more{R}",
                v.rework_items.len() - REWORK_SHOWN
            ));
        }
    }
    let cannot_tell = if v.cannot_tell > 0 {
        format!(" {YEL}cannot tell {}{R}", v.cannot_tell)
    } else {
        String::new()
    };
    let next_n = if v.next_unknown {
        "?".to_string()
    } else {
        v.next_count.to_string()
    };
    let caption = if v.next_caption.is_empty() {
        "claim order: express, REWORK, then priority"
    } else {
        &v.next_caption
    };
    out.push(format!(
        "{B}NEXT{R}   {B}{next_n}{R} claimable{cannot_tell} {D}({caption}){R}"
    ));
    for i in v.next.iter().take(NEXT_SHOWN) {
        let group = if i.group.is_empty() {
            String::new()
        } else {
            format!("{D}{}{R} ", i.group)
        };
        out.push(format!(
            "  {} {:<12} {group}{}{}",
            i.prio,
            i.id,
            repo_tag(&i.repo),
            cut(
                &i.title,
                w.saturating_sub(
                    21 + i.repo.len().max(1)
                        + i.group.chars().count()
                        + usize::from(!i.group.is_empty())
                )
            )
        ));
    }
    if !v.blocked.is_empty() {
        out.push(format!(
            "{B}BLOCKED{R} {B}{}{R} {D}(READY, waiting on an unmet dependency){R}",
            v.blocked.len()
        ));
        for i in v.blocked.iter().take(6) {
            out.push(format!(
                "  {} {}{:<26} {}",
                i.prio,
                repo_tag(&i.repo),
                i.note,
                cut(&i.title, w.saturating_sub(37 + i.repo.len().max(1)))
            ));
        }
    }
    out.push(format!(
        "{B}RECENT{R} {D}last transitions — when · bead · now{R}"
    ));
    for i in v.recent.iter().take(RECENT_SHOWN) {
        let c = match i.state.as_str() {
            "LANDED" => GRN,
            "REWORK" | "DROPPED" => YEL,
            _ => "",
        };
        out.push(format!(
            "  {D}{:>4}{R} {:<12} {c}{:<11}{R} {}{}",
            i.age,
            i.id,
            i.state,
            repo_tag(&i.repo),
            cut(&i.title, w.saturating_sub(35 + i.repo.len().max(1)))
        ));
    }
    out.push(format!(
        "{D}source: spira-lc (state) · work list (titles) · {} commits (drift) — no bd{R}",
        v.base
    ));
    out
}

// ───────────────────────────── phone renderer (served by loom)

/// The phone page (`/lifecycle`): the pane's own tree, rendered by `lctui::render_page`, so the
/// two cannot drift. Kept under this name because loom calls it.
pub fn render_html(v: &View, stale: Option<i64>, poll_s: u64) -> String {
    crate::lctui::render_page(v, stale, poll_s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_claim::verdicts::Kind;

    #[test_id(tae9pwk)]
    #[test]
    fn a_gate_run_row_reaches_the_beads_detail_with_its_build_directory() {
        let rows = vec![
            serde_json::json!({"bead": "sp-b", "ts": "t", "phases": "build:5", "build_dir": "cold: mtimes: denied"}),
        ];
        let g = &latest_gate_runs(&rows)["sp-b"];
        assert!(
            gate_why(g).ends_with("build dir cold: mtimes: denied"),
            "{}",
            gate_why(g)
        );
    }

    #[test_id(t659ml0)]
    #[test]
    fn the_world_line_reads_the_halt_stamp_as_world_status_printed_it() {
        assert_eq!(world_line(None), "plane work: RUNNING");
        assert_eq!(
            world_line(Some("2026-11-03T10:00:00Z\nwhy: drill\n")),
            "HALTED since 2026-11-03T10:00:00Z"
        );
    }

    /// The page's visible text: tags dropped, entities decoded.
    fn page_text(v: &View) -> String {
        let h = render_html(v, None, 10);
        let body = &h[h.find("<body>").unwrap_or(0)..h.find("<script>").unwrap_or(h.len())];
        let mut out = String::new();
        let mut tag = false;
        for c in body.chars() {
            match c {
                '<' => tag = true,
                '>' => tag = false,
                _ if !tag => out.push(c),
                _ => {}
            }
        }
        out.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    }

    /// The page draws every line of the pane's tree (the sync guarantee, per Ryan 2026-10-09).
    fn assert_page_draws_the_tree(v: &View) {
        let text = page_text(v);
        fn walk(n: &[crate::lctui::Node], text: &str) {
            for x in n {
                let line = crate::lctui::strip_for_test(&x.line);
                assert!(
                    text.contains(line.trim_end()),
                    "the page lacks the pane line {line:?}"
                );
                walk(&x.kids, text);
            }
        }
        walk(&crate::lctui::tree(v), &text);
    }

    fn row(id: &str, st: &str, since: i64) -> Row {
        Row {
            id: id.into(),
            state: st.into(),
            since,
            updated_at: since,
            ..Default::default()
        }
    }

    fn snap(rows: Vec<Row>) -> Snapshot {
        // The claim tool's answer a fixture assumes unless it says otherwise: every unheld
        // READY/REWORK bead is claimable.
        let claimable = rows
            .iter()
            .filter(|r| matches!(r.state.as_str(), "READY" | "REWORK") && r.holds.is_empty())
            .map(|r| r.id.clone())
            .collect();
        Snapshot {
            now: 100_000,
            release: "abc".into(),
            world: "plane work: RUNNING".into(),
            base: "local/main".into(),
            rows,
            ceiling: 6,
            claimable: Some(claimable),
            closed: Some(Closed24h::default()),
            ..Default::default()
        }
    }

    fn frame_of(s: &Snapshot) -> String {
        plain(&render(&view(s), 120))
    }

    /// A parent in delivery and its READY child, as `spira-lc list --live` emits them.
    fn child_of_a_parent_in_delivery() -> Snapshot {
        let raw = [
            r#"{"bead_id":"sp-p","state":"IN_DELIVERY","holds":"[]","repo":"spira"}"#,
            r#"{"bead_id":"sp-p.1","state":"READY","holds":"[]","repo":"spira","claim_view":{"verdict":"blocked","blocker":"sp-p","runes":[]},"title":"the child"}"#,
        ];
        let mut s = Snapshot {
            now: 100_000,
            release: "abc".into(),
            base: "local/main".into(),
            ceiling: 6,
            ..Default::default()
        };
        for r in raw {
            let (row, meta) = live_row(&serde_json::from_str(r).unwrap()).unwrap();
            s.meta.insert(row.id.clone(), meta);
            s.rows.push(row);
        }
        s.claimable = Some(vec!["sp-p.1".into()]);
        s
    }

    /// What the claim view says of each named row, applied as `list --live` rows carry it.
    fn claim_views_say(s: &mut Snapshot, entries: &[(&str, Kind, Option<&str>, &[&str])]) {
        for (id, verdict, blocker, runes) in entries {
            let r = s.rows.iter_mut().find(|r| r.id == *id).unwrap();
            r.blocker = blocker.map(String::from);
            r.claim = Some(ClaimView {
                verdict: *verdict,
                blocker: blocker.map(String::from),
                runes: runes.iter().map(|x| x.to_string()).collect(),
            });
        }
        apply_claim_views(s);
    }

    #[test_id(tdaqfbo)]
    #[test]
    fn a_child_of_an_in_delivery_parent_is_blocked_not_claimable() {
        let mut s = child_of_a_parent_in_delivery();
        claim_views_say(&mut s, &[("sp-p.1", Kind::Blocked, Some("sp-p"), &[])]);
        let f = frame_of(&s);
        for want in ["0 claimable", "blocked 1 ← sp-p", "sp-p.1 <- sp-p"] {
            assert!(f.contains(want), "{want}:\n{f}");
        }
        let v = view(&s);
        assert!(v.next.is_empty(), "{f}");
        let claim = v
            .machine
            .iter()
            .find(|m| m.name == "READY")
            .unwrap()
            .beads
            .iter()
            .find(|b| b.id == "sp-p.1")
            .unwrap()
            .claim
            .clone();
        assert!(claim.starts_with("blocked: sp-p (in a round"), "{claim}");
    }

    const LIVE_CLAIM_VIEW: &str = include_str!("../tests/fixtures/live-claim-view.json");

    fn snapshot_of_live(json: &str) -> Snapshot {
        let rows: Vec<serde_json::Value> = serde_json::from_str(json).unwrap();
        let raw: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        let mut s = snapshot_of_raw(&raw.iter().map(String::as_str).collect::<Vec<_>>());
        apply_claim_views(&mut s);
        s
    }

    #[test_id(tzxp1ve)]
    #[test]
    fn the_pane_counts_claimable_blocked_and_cannot_tell_from_the_claim_view_rows() {
        let s = snapshot_of_live(LIVE_CLAIM_VIEW);
        let v = view(&s);
        assert_eq!((v.next_count, v.blocked.len(), v.cannot_tell), (2, 1, 1));
        assert!(!v.next_unknown);
        let f = frame_of(&s);
        assert!(
            f.contains("2 claimable") && f.contains("cannot tell 1"),
            "{f}"
        );
        assert!(f.contains("sp-blocked <- sp-x"), "{f}");
        assert!(!f.contains(" as of "), "{f}");
    }

    #[test_id(th7tm9c)]
    #[test]
    fn a_ready_row_without_a_claim_view_names_the_bead() {
        let err = live_row(
            &serde_json::json!({"bead_id":"sp-a","state":"READY","holds":"[]","repo":"spira"}),
        )
        .unwrap_err();
        assert!(err.contains("sp-a") && err.contains("claim_view"), "{err}");
        let err = live_row(&serde_json::json!({"bead_id":"sp-a","state":"REWORK","repo":"spira","claim_view":{"verdict":"nonsense"}})).unwrap_err();
        assert!(err.contains("sp-a") && err.contains("nonsense"), "{err}");
    }

    fn snapshot_of_raw(raw: &[&str]) -> Snapshot {
        let mut s = Snapshot {
            now: 100_000,
            release: "abc".into(),
            base: "local/main".into(),
            ceiling: 6,
            ..Default::default()
        };
        for r in raw {
            let (row, meta) = live_row(&serde_json::from_str(r).unwrap()).unwrap();
            s.meta.insert(row.id.clone(), meta);
            s.rows.push(row);
        }
        s
    }

    #[test_id(t47iqp0)]
    #[test]
    fn a_rework_bead_the_dispatcher_would_claim_counts_as_claimable() {
        let mut s = snap(vec![row("sp-rw", "REWORK", 10)]);
        s.rows[0].rework = true;
        s.claimable = None;
        claim_views_say(&mut s, &[("sp-rw", Kind::Claimable, None, &["builder"])]);
        assert_eq!(view(&s).next_count, 1);
        assert!(frame_of(&s).contains("1 claimable"), "{}", frame_of(&s));
    }

    #[test_id(tv04941)]
    #[test]
    fn a_claimable_verdict_no_rune_takes_is_no_persona_lane_not_next() {
        let mut s = snap(vec![row("sp-orphan", "READY", 10)]);
        claim_views_say(&mut s, &[("sp-orphan", Kind::Claimable, None, &[])]);
        let v = view(&s);
        assert_eq!(v.next_count, 0);
        assert_eq!(
            v.machine.iter().find(|m| m.name == "READY").unwrap().beads[0].claim,
            "no persona lane"
        );
    }

    #[test_id(tspu6my)]
    #[test]
    fn beads_blocked_by_declared_edges_count_as_blocked_with_the_blocker_named() {
        let mut s = snap(vec![
            row("sp-a", "READY", 10),
            row("sp-b", "READY", 11),
            row("sp-free", "READY", 12),
        ]);
        claim_views_say(
            &mut s,
            &[
                ("sp-a", Kind::Blocked, Some("sp-dep"), &[]),
                ("sp-b", Kind::Blocked, Some("sp-dep"), &[]),
                ("sp-free", Kind::Claimable, None, &["builder"]),
            ],
        );
        let f = frame_of(&s);
        assert!(
            f.contains("READY") && f.contains("claimable 1 · blocked 2 ← sp-dep"),
            "{f}"
        );
        assert!(!f.contains("unclaimable"), "{f}");
    }

    fn ready_fixture() -> Snapshot {
        let a = row("sp-first", "READY", 10);
        let b = row("sp-second", "READY", 20);
        let mut blk = row("sp-blk", "READY", 30);
        blk.blocker = Some("sp-dep".into());
        let mut held = row("sp-held", "READY", 40);
        held.holds = vec!["deferred".into()];
        let lane = row("sp-nolane", "READY", 50);
        let mut s = snap(vec![a, b, blk, held, lane]);
        s.meta.insert(
            "sp-first".into(),
            Meta {
                title: "first".into(),
                priority: Some(1),
                ..Default::default()
            },
        );
        s.meta.insert(
            "sp-second".into(),
            Meta {
                title: "second".into(),
                priority: Some(2),
                ..Default::default()
            },
        );
        s.claimable = Some(vec!["sp-second".into(), "sp-first".into()]);
        s.rows[4].claim = Some(ClaimView {
            verdict: spira_claim::verdicts::Kind::Claimable,
            blocker: None,
            runes: Vec::new(),
        });
        s
    }

    fn claims_of(s: &Snapshot) -> BTreeMap<String, String> {
        view(s)
            .machine
            .iter()
            .filter(|m| matches!(m.name.as_str(), "READY" | "REWORK"))
            .flat_map(|m| &m.beads)
            .map(|b| (b.id.clone(), b.claim.clone()))
            .collect()
    }

    fn stop(lanes: &[&str], owner: &str) -> RepoStop {
        RepoStop {
            repo: "spira".into(),
            lanes: lanes.iter().map(|l| l.to_string()).collect(),
            owner: owner.into(),
            reason: "moved from the Mac".into(),
            until: "the operator says so".into(),
            since: 1,
        }
    }

    /// One row per way the claim view leaves a row out, and the words the pane has for it.
    type KeptOut = (
        &'static str,
        spira_claim::verdicts::Kind,
        Option<&'static str>,
        &'static [&'static str],
        &'static str,
    );

    fn kept_out_fixture() -> (Snapshot, Vec<(&'static str, &'static str)>) {
        use spira_claim::verdicts::Kind;
        let cases: [KeptOut; 11] = [
            (
                "sp-free",
                Kind::Stopped,
                None,
                &["builder"],
                "stopped by you: moved from the Mac",
            ),
            ("sp-nolane", Kind::Stopped, None, &[], "no persona lane"),
            (
                "sp-resv",
                Kind::Stopped,
                None,
                &["builder"],
                "reserved by pat: by hand",
            ),
            (
                "sp-busy",
                Kind::Stopped,
                None,
                &["builder"],
                "in use: its worktree is open",
            ),
            (
                "sp-carried",
                Kind::Carried,
                Some("sp-int"),
                &[],
                "carried by sp-int",
            ),
            ("sp-taken", Kind::TakenOver, None, &[], "taken over"),
            ("sp-deep", Kind::TooDeep, None, &[], "stacked too deep"),
            (
                "sp-same",
                Kind::StackUnchanged,
                None,
                &[],
                "waiting for its stack to change",
            ),
            ("sp-scope", Kind::OutOfScope, None, &[], "not in the loop"),
            ("sp-unsure", Kind::CannotTell, None, &[], "cannot tell"),
            (
                "sp-blk",
                Kind::Blocked,
                Some("sp-dep"),
                &[],
                "blocked: sp-dep (not in the lifecycle)",
            ),
        ];
        let mut s = snap(cases.iter().map(|c| row(c.0, "READY", 10)).collect());
        for r in &mut s.rows {
            r.repo = "spira".into();
        }
        claim_views_say(&mut s, &cases.map(|c| (c.0, c.1, c.2, c.3)));
        s.operator = "Sam".into();
        s.stops = vec![stop(&["claims"], "sam")];
        s.reservations = vec![Reservation {
            bead: "sp-resv".into(),
            owner: "pat".into(),
            reason: "by hand".into(),
            until: String::new(),
            since: 1,
        }];
        s.occupied = BTreeSet::from(["sp-busy".to_string()]);
        (s, cases.iter().map(|c| (c.0, c.4)).collect())
    }

    #[test_id(tatop4p)]
    #[test]
    fn a_row_kept_out_of_the_queue_says_why_also_in_a_stopped_repository() {
        let (s, want) = kept_out_fixture();
        let got = claims_of(&s);
        for (id, words) in want {
            assert_eq!(got[id], words, "{id}");
        }
    }

    #[test_id(t1squyn)]
    #[test]
    fn the_stop_names_its_owner_and_yields_to_holds_and_a_lifted_stop_gives_the_place_back() {
        use spira_claim::verdicts::Kind;
        let mut s = snap(vec![row("sp-a", "REWORK", 10), row("sp-held", "READY", 11)]);
        for r in &mut s.rows {
            r.repo = "spira".into();
        }
        s.rows[1].holds = vec!["deferred".into()];
        let views = |s: &mut Snapshot, v: Kind| {
            claim_views_say(
                s,
                &[
                    ("sp-a", v, None, &["builder"]),
                    ("sp-held", v, None, &["builder"]),
                ],
            )
        };
        views(&mut s, Kind::Stopped);
        s.stops = vec![stop(&["claims"], "concierge")];
        let got = claims_of(&s);
        assert_eq!(got["sp-a"], "stopped by concierge: moved from the Mac");
        assert_eq!(got["sp-held"], "held: deferred");

        views(&mut s, Kind::Claimable);
        s.stops = vec![stop(&["rounds", "publish"], "concierge")];
        assert_eq!(claims_of(&s)["sp-a"], "#1");
    }

    fn ready_pane(v: &View) -> Vec<String> {
        let f = crate::lctui::layout(v, &crate::lctui::Ui::default(), 120, 80);
        f.lines
            .iter()
            .map(|l| crate::lctui::strip_for_test(l))
            .collect()
    }

    #[test_id(tpmtttj)]
    #[test]
    fn ready_rows_carry_claim_position_or_reason_and_the_header_counts() {
        let v = view(&ready_fixture());
        let claim = |id: &str| {
            v.machine
                .iter()
                .find(|s| s.name == "READY")
                .unwrap()
                .beads
                .iter()
                .find(|b| b.id == id)
                .unwrap()
                .claim
                .clone()
        };
        assert_eq!(claim("sp-first"), "#1");
        assert_eq!(claim("sp-second"), "#2");
        assert_eq!(claim("sp-blk"), "blocked: sp-dep (not in the lifecycle)");
        assert_eq!(claim("sp-held"), "held: deferred");
        assert_eq!(claim("sp-nolane"), "no persona lane");
        let t = ready_pane(&v);
        assert!(
            t.iter().any(|l| l.contains("5 ready · 2 claimable")),
            "{t:#?}"
        );
        assert!(
            t.iter().any(|l| l.contains("#1") && l.contains("sp-first")),
            "{t:#?}"
        );
        assert!(
            !t.iter().any(|l| l.trim_start().starts_with("NEXT")),
            "NEXT is folded into READY: {t:#?}"
        );
    }

    #[test_id(ts8n36n)]
    #[test]
    fn a_claim_tool_failure_renders_unknown_claimable_never_zero() {
        let mut s = ready_fixture();
        s.claimable = None;
        let v = view(&s);
        let t = ready_pane(&v);
        assert!(
            t.iter().any(|l| l.contains("5 ready · ? claimable")),
            "{t:#?}"
        );
        assert!(!t.iter().any(|l| l.contains("0 claimable")), "{t:#?}");
    }

    #[test_id(tini5xy)]
    #[test]
    fn the_progress_reads_in_round_vms_shape() {
        let rvm = serde_json::json!({"round":"dfd19c066c083a9d27e5c96a5eb2d287ab3ec5fc","pass":"a8fed047ab22f7b53f78603e3a54657c6c921c8e","phase":"suites","verdict":null,"done":299,"total":451,"red":["test-x.sh"],"build_started":1,"suites_started":2,"cap":900,"updated_at":3});
        let p = PassProgress::from_json(&rvm).expect("round-vm's shape parses");
        assert_eq!(
            (p.done, p.total, p.pass, p.verdict.as_str()),
            (299, 451, 0, "")
        );
    }

    #[test_id(tq3m8vz)]
    #[test]
    fn a_tests_count_replaces_the_suite_counts_and_the_row_draws_it_as_tests() {
        let body = serde_json::json!({"round":"r-1","pass":1,"phase":"unit-tests","done":null,"total":null,"red":[],"tests":{"done":3120,"total":11240,"red":["t::bad"]},"build_started":1,"suites_started":null,"cap":900,"updated_at":3});
        let p = PassProgress::from_json(&body).unwrap();
        assert_eq!(
            (p.tests, p.done, p.total, p.red.clone()),
            (true, 3120, 11240, vec!["t::bad".to_string()])
        );
        assert!(p.running(100), "unit-tests is a running phase");
        let row = RepoRound {
            repo: "spira".into(),
            batch: "b".into(),
            kind: "VM round".into(),
            phase: "unit-tests".into(),
            done: 3120,
            total: 11240,
            red: 0,
            tests: true,
            age: "10m".into(),
            ..Default::default()
        };
        assert_eq!(row.line(), "spira · b · VM round · unit-tests · ▕█████░░░░░░░░░░░░░░░▏ 3120/11240 tests · 0 red · 10m");
        let old = RepoRound {
            tests: false,
            phase: "suites".into(),
            done: 10,
            total: 53,
            ..row
        };
        assert_eq!(
            old.line(),
            "spira · b · VM round · suites · 10/53 · 0 red · 10m"
        );
        let bare = serde_json::json!({"round":"r-1","pass":1,"phase":"suites","done":4,"total":9,"red":[],"tests":null,"updated_at":3});
        let p = PassProgress::from_json(&bare).unwrap();
        assert_eq!(
            (p.tests, p.done, p.total),
            (false, 4, 9),
            "a null tests count leaves the suite counts"
        );
    }

    #[test_id(ta5qwnl)]
    #[test]
    fn a_failed_source_keeps_its_last_good_read_and_says_so() {
        let mut last = Snapshot {
            now: 100,
            ..Default::default()
        };
        last.rows.push(Row {
            id: "sp-a".into(),
            state: "WORKING".into(),
            ..Default::default()
        });
        last.batches.push(BatchRow {
            id: "r-1".into(),
            state: "OPEN".into(),
            ..Default::default()
        });
        let mut new = Snapshot {
            now: 100 + STALE_WARN_S + 60,
            store_errors: vec!["spira-lc list: exit 124".into()],
            ..Default::default()
        };
        carry_forward(&mut new, &last);
        assert_eq!(new.rows.len(), 1);
        assert_eq!(new.batches.len(), 1);
        assert!(
            new.errors.iter().any(|e| e.contains("last good read")),
            "{:?}",
            new.errors
        );
        let mut clean = Snapshot {
            now: 160,
            ..Default::default()
        };
        carry_forward(&mut clean, &last);
        assert!(
            clean.rows.is_empty(),
            "with no failure an empty read is the truth"
        );
    }

    fn failed_after(last: &Snapshot, secs: i64) -> Snapshot {
        let mut new = Snapshot {
            now: last.now + secs,
            store_errors: vec!["spira-lc list: exit 1".into()],
            ..Default::default()
        };
        carry_forward(&mut new, last);
        new
    }

    #[test_id(tp4d9y7)]
    #[test]
    fn a_failed_source_with_a_fresh_previous_read_shows_the_read_and_its_age_not_source_failed() {
        let mut last = snap(vec![]);
        last.rows.push(Row {
            id: "sp-a".into(),
            state: "WORKING".into(),
            ..Default::default()
        });
        let new = failed_after(&last, 40);
        let v = view(&new);
        for page in [plain(&render(&v, 100)), render_html(&v, None, 10)] {
            assert!(!page.contains("source failed"), "{page}");
            assert!(page.contains("read from 40s ago"), "{page}");
        }
    }

    #[test_id(tnsp79y)]
    #[test]
    fn the_age_of_a_read_counts_from_the_good_read_across_consecutive_failures() {
        let mut last = snap(vec![]);
        last.rows.push(Row {
            id: "sp-a".into(),
            state: "WORKING".into(),
            ..Default::default()
        });
        let once = failed_after(&last, 100);
        let twice = failed_after(&once, 100);
        assert!(
            plain(&render(&view(&twice), 100)).contains("read from 3m ago"),
            "{:?}",
            twice.errors
        );
        let late = failed_after(&twice, STALE_WARN_S);
        let page = plain(&render(&view(&late), 100));
        assert!(page.contains("source failed"), "{page}");
    }

    fn framed(s: &Snapshot) -> String {
        plain(&crate::lctui::layout(&view(s), &crate::lctui::Ui::default(), 120, 80).lines)
    }

    #[test_id(trxzfjv)]
    #[test]
    fn a_pane_with_no_store_running_keeps_its_rows_and_asks_and_says_how_old_they_are() {
        let mut last = snap(vec![row("sp-keep", "WORKING", 99_000)]);
        last.asks.push(AskRow {
            id: "sp-ask".into(),
            opened_at: Some(99_000),
            title: "carried question".into(),
            class: "design".into(),
            work_bead: String::new(),
            asked_back: false,
        });
        let mut new = Snapshot {
            now: last.now + 14,
            not_running: true,
            store_errors: vec![
                "spira-lc list --live: cannot tell: no store".into(),
                "spira-lc list-asks: cannot tell: no store".into(),
            ],
            asks_error: Some("spira-lc list-asks: cannot tell: no store".into()),
            ..Default::default()
        };
        carry_forward(&mut new, &last);
        let frame = framed(&new);
        assert!(
            frame.contains("sp-keep") && frame.contains("carried question"),
            "{frame}"
        );
        assert!(
            frame.contains("store not running; data from 14s ago"),
            "{frame}"
        );
        assert!(
            !frame
                .lines()
                .any(|l| l.trim_start().starts_with("spira-lc"))
                && !frame.contains("source failed"),
            "{frame}"
        );
    }

    #[test_id(tbbswk8)]
    #[test]
    fn data_older_than_the_stale_bound_is_still_drawn_with_its_age_while_no_store_runs() {
        let last = snap(vec![row("sp-keep", "WORKING", 99_000)]);
        let mut new = Snapshot {
            now: last.now + 3 * STALE_WARN_S,
            not_running: true,
            store_errors: vec!["spira-lc list --live: x".into()],
            ..Default::default()
        };
        carry_forward(&mut new, &last);
        let frame = framed(&new);
        assert!(
            frame.contains("sp-keep") && frame.contains("store not running; data from 15m ago"),
            "{frame}"
        );
        assert!(!frame.contains("spira-lc"), "{frame}");
    }

    #[test_id(thstguy)]
    #[test]
    fn no_store_running_and_nothing_to_carry_says_so_without_raw_errors() {
        let new = Snapshot {
            now: 100_000,
            not_running: true,
            store_errors: vec!["spira-lc list --live: x".into()],
            ..snap(vec![])
        };
        let frame = framed(&new);
        assert!(
            frame.contains("store not running; no earlier data to show")
                && !frame.contains("spira-lc"),
            "{frame}"
        );
    }

    #[test_id(t6smn3k)]
    #[test]
    fn asks_a_failed_read_could_not_answer_are_carried_and_a_read_empty_answer_is_not() {
        let mut last = snap(vec![]);
        last.asks.push(AskRow {
            id: "sp-ask".into(),
            ..Default::default()
        });
        let mut failed = Snapshot {
            now: 100_010,
            store_errors: vec!["spira-lc list-asks: x".into()],
            asks_error: Some("x".into()),
            ..Default::default()
        };
        failed.rows.push(row("sp-r", "READY", 1));
        carry_forward(&mut failed, &last);
        assert_eq!(failed.asks.len(), 1);
        let mut answered = Snapshot {
            now: 100_010,
            errors: vec!["victorialogs: refused".into()],
            ..Default::default()
        };
        carry_forward(&mut answered, &last);
        assert!(
            answered.asks.is_empty(),
            "an answered empty list is the truth"
        );
    }

    // covers: UC-cockpit-observability-56
    #[test_id(tqdxo1a)]
    #[test]
    fn the_cost_section_divides_by_the_beads_worked_and_never_shows_a_short_sum() {
        use spira_pub::costs::{Costs, Used};
        let mut s = snap(vec![row("sp-1", "WORKING", 0), row("sp-2", "WORKING", 0)]);
        s.now = 10_000;
        let mut costs = Costs::listening_since(0);
        costs.add(
            "spira-a.service",
            9_900,
            Used::of(Some(4_000_000), Some(2 << 20), Some(0)),
        );
        costs.add(
            "spira-round-1.scope",
            9_900,
            Used::of(Some(1_000_000), None, None),
        );
        s.costs = Some(costs);
        let cost = view(&s).cost;
        assert!(cost.head.contains("total/per bead (2)"), "{}", cost.head);
        let line = |g: &str| cost.lines.iter().find(|l| l.starts_with(g)).unwrap();
        assert!(line("spira").contains("cpu 4.0s/2.0s"), "{}", line("spira"));
        assert!(
            line("spira").contains("read 2.0M/1.0M"),
            "{}",
            line("spira")
        );
        assert!(line("builds").contains("disk ?"), "{}", line("builds"));
        s.rows.clear();
        let idle = view(&s).cost;
        assert!(
            idle.head.starts_with("idle") && idle.head.contains("1h"),
            "{}",
            idle.head
        );
        assert!(
            idle.lines.iter().any(|l| l.contains("cpu 4.0s · ")),
            "{:?}",
            idle.lines
        );
        assert!(
            cost.lines.iter().all(|l| l.chars().count() <= 76),
            "the pane is 80 columns: {:?}",
            cost.lines
        );
        s.costs = None;
        assert!(view(&s).cost.head.starts_with('?'));
    }

    #[test_id(tbc9bhd)]
    #[test]
    fn duties_a_failed_read_could_not_answer_are_carried_and_a_read_empty_answer_is_not() {
        let mut last = snap(vec![]);
        last.duties.push(DutyRow {
            id: "d1".into(),
            overdue: true,
            ..Default::default()
        });
        let mut failed = Snapshot {
            now: 100_010,
            store_errors: vec!["spira-lc list-duties: x".into()],
            duties_error: Some("x".into()),
            ..Default::default()
        };
        failed.rows.push(row("sp-r", "READY", 1));
        carry_forward(&mut failed, &last);
        assert_eq!(
            view(&failed).duties.open,
            1,
            "the last good duties stand while the error is young"
        );
        let mut answered = Snapshot {
            now: 100_010,
            errors: vec!["victorialogs: refused".into()],
            ..Default::default()
        };
        carry_forward(&mut answered, &last);
        assert!(
            answered.duties.is_empty(),
            "an answered empty list is the truth"
        );
        let mut stale = Snapshot {
            now: 100_010 + 3 * STALE_WARN_S,
            store_errors: vec!["spira-lc list-duties: x".into()],
            duties_error: Some("x".into()),
            ..Default::default()
        };
        stale.rows.push(row("sp-r", "READY", 1));
        carry_forward(&mut stale, &last);
        let v = view(&stale).duties;
        assert!(
            v.error.as_deref() == Some("x") && v.open == 0,
            "past the bound it is `?` with the error, not the old count"
        );
    }

    #[test_id(tnnvh6l)]
    #[test]
    fn a_pane_with_only_the_published_document_draws_its_rows_and_a_torn_or_absent_one_is_an_error()
    {
        let dir = testkit::TempDir::new("lcview-seed");
        let mut published = snap(vec![row("sp-pub", "WORKING", 99_000)]);
        published.now = 99_990;
        std::fs::write(document_path(&dir), serde_json::to_vec(&published).unwrap()).unwrap();
        let (doc, untouched) = read_document(&dir, 100_000).expect("the published file parses");
        let first = aged(doc, untouched.min(5), 100_000);
        assert!(framed(&first).contains("sp-pub"), "{}", framed(&first));
        assert!(
            read_document(&dir.join("nowhere"), 100_000)
                .unwrap_err()
                .contains("nowhere/snapshot.json"),
            "nothing published, nothing to draw"
        );
        std::fs::write(document_path(&dir), "{ torn").unwrap();
        assert!(read_document(&dir, 100_000)
            .unwrap_err()
            .contains("snapshot.json"));
    }

    #[test_id(tiyidtd)]
    #[test]
    fn an_untouched_document_names_its_age_and_a_touched_one_does_not() {
        let mut published = snap(vec![row("sp-pub", "WORKING", 1)]);
        published.now = 1_000;
        let first = aged(
            published.clone(),
            2 * STALE_WARN_S,
            1_000 + 2 * STALE_WARN_S,
        );
        assert!(
            framed(&first).contains("showing the last good read from 10m ago"),
            "{}",
            framed(&first)
        );
        assert!(
            !framed(&aged(published, STALE_WARN_S, 1_000 + 2 * STALE_WARN_S))
                .contains("last good read")
        );
    }

    #[test_id(tf5l3uu)]
    #[test]
    fn a_fresh_read_covers_only_the_store_failure_and_a_failure_with_nothing_to_carry_stays_named()
    {
        let mut last = snap(vec![]);
        last.rows.push(Row {
            id: "sp-a".into(),
            state: "WORKING".into(),
            ..Default::default()
        });
        let mut new = Snapshot {
            now: last.now + STALE_WARN_S,
            store_errors: vec![
                "spira-lc list: exit 1".into(),
                "spira-lc list --live: exit 1".into(),
            ],
            errors: vec!["victorialogs: refused".into()],
            ..Default::default()
        };
        carry_forward(&mut new, &last);
        let page = plain(&render(&view(&new), 100));
        assert!(
            page.contains("source failed: victorialogs: refused"),
            "{page}"
        );
        assert!(!page.contains("spira-lc list"), "{page}");
        assert!(page.contains("read from 5m ago"), "{page}");
    }

    #[test_id(tvb8sb3)]
    #[test]
    fn ready_buckets_sum_to_its_count_and_claimable_is_the_claim_tools_set() {
        let mut held = row("sp-held", "READY", 3);
        held.holds = vec!["manual".into()];
        let mut waiting = row("sp-wait", "READY", 4);
        waiting.holds = vec!["wait".into()];
        let mut s = snap(vec![
            row("sp-free", "READY", 1),
            row("sp-dep", "READY", 2),
            held,
            waiting,
            row("sp-ask", "READY", 5),
        ]);
        s.ask_label = "fixture-ask-label".into();
        s.meta.insert(
            "sp-ask".into(),
            Meta {
                labels: vec![s.ask_label.clone()],
                ..Default::default()
            },
        );
        s.claimable = Some(vec!["sp-free".into()]);
        let st = state_machine(&s, &|_| false)
            .into_iter()
            .find(|x| x.name == "READY")
            .unwrap();
        assert_eq!(st.count, 5);
        for part in [
            "claimable 1",
            "blocked 1",
            "held 1",
            "ask 1",
            "unclaimable 1",
        ] {
            assert!(st.detail.contains(part), "{part} in {}", st.detail);
        }
        s.claimable = None;
        let st = state_machine(&s, &|_| false)
            .into_iter()
            .find(|x| x.name == "READY")
            .unwrap();
        assert!(st.detail.contains("claimable unknown"), "{}", st.detail);
    }

    #[test_id(tz6qflo)]
    #[test]
    fn now_is_the_live_dwarves_with_their_phase_even_after_their_bead_left_working() {
        let mut w = row("sp-w", "WORKING", 99_000);
        w.holder = Some("dwarf-dvalin@111.5".into());
        let mut c = row("sp-c", "SUBMITTED", 99_500);
        c.holder = Some("dwarf-nordri@222.7".into());
        let mut mine = row("sp-mine", "WORKING", 1);
        mine.holder = Some("concierge".into());
        let mut s = snap(vec![w, c, mine]);
        s.live = Some(vec![
            LiveDwarf {
                unit: "spira-dwarf-builder-1.service".into(),
                pid: 111,
                started: 99_000,
                phase: "session".into(),
            },
            LiveDwarf {
                unit: "spira-dwarf-builder-2.service".into(),
                pid: 222,
                started: 98_000,
                phase: "closeout · build-fence".into(),
            },
        ]);
        let v = view(&s);
        assert_eq!(
            v.now_items
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            ["sp-c", "sp-w"],
            "live dwarves only, oldest first; the Concierge's claim is not a dwarf"
        );
        assert!(
            v.now_items[0].note.starts_with("closeout · build-fence"),
            "{:?}",
            v.now_items[0].note
        );
        assert_eq!(holder_pid("dwarf-dvalin@111.5"), Some(111));
        assert_eq!(holder_pid("concierge"), None);
    }

    #[test_id(tezftnx)]
    #[test]
    fn the_header_counts_directed_dwarves_in_the_total_and_shows_a_pending_ceiling() {
        let mut s = snap(vec![]);
        s.ceiling = 7;
        s.ceiling_pending = "9".into();
        s.ceiling_waits = "the batcher".into();
        s.live = Some(vec![
            LiveDwarf {
                unit: "spira-dwarf-builder-1.service".into(),
                pid: 1,
                started: 99_000,
                phase: "session".into(),
            },
            LiveDwarf {
                unit: "spira-dwarf-builder-directed-1794009721.service".into(),
                pid: 2,
                started: 99_000,
                phase: "session".into(),
            },
            LiveDwarf {
                unit: "spira-dwarf-builder-directed-1794009722.service".into(),
                pid: 3,
                started: 99_000,
                phase: "session".into(),
            },
        ]);
        let head = plain(&render(&view(&s), 120))
            .lines()
            .next()
            .unwrap()
            .to_string();
        assert!(
            head.contains("dwarves 3/7 (config 9 after the batcher) (2 directed)"),
            "{head}"
        );
        s.ceiling_pending.clear();
        s.live = Some(vec![]);
        let head = plain(&render(&view(&s), 120))
            .lines()
            .next()
            .unwrap()
            .to_string();
        assert!(
            head.contains("dwarves 0/7") && !head.contains("directed") && !head.contains("config"),
            "{head}"
        );
    }

    #[test_id(tk6nryt)]
    #[test]
    fn sp_8mbnup_a_directed_dwarf_shows_as_directed_with_its_bead() {
        let mut w = row("sp-w", "WORKING", 99_000);
        w.holder = Some("dwarf-dvalin@111.5".into());
        let mut s = snap(vec![w]);
        s.live = Some(vec![LiveDwarf {
            unit: "spira-dwarf-builder-directed-1794009721.service".into(),
            pid: 111,
            started: 99_000,
            phase: "session".into(),
        }]);
        let v = view(&s);
        assert!(
            v.now_items[0].note.starts_with("directed · session"),
            "{:?}",
            v.now_items[0].note
        );
        s.live = Some(vec![LiveDwarf {
            unit: "spira-dwarf-builder-1.service".into(),
            pid: 111,
            started: 99_000,
            phase: "session".into(),
        }]);
        assert!(
            view(&s).now_items[0].note.starts_with("session"),
            "an ordinary dwarf is not marked"
        );
    }

    fn live_session(secs: i64, row: Row) -> Snapshot {
        let mut s = snap(vec![row]);
        s.live = Some(vec![LiveDwarf {
            unit: "spira-dwarf-builder-1.service".into(),
            pid: 111,
            started: s.now - secs,
            phase: "session".into(),
        }]);
        s
    }

    fn builder_row(builder_claims: u32, worked_s: i64, since: i64) -> Row {
        let mut w = row("sp-w", "WORKING", since);
        w.holder = Some("dwarf-dvalin@111.5".into());
        w.builder_claims = builder_claims;
        w.worked_s = worked_s;
        w
    }

    #[test_id(t8jfbzb)]
    #[test]
    fn a_first_session_shows_only_its_own_time() {
        let v = view(&live_session(12420, builder_row(1, 0, 100_000 - 12420)));
        assert_eq!(v.now_items[0].age, "3h27");
    }

    #[test_id(ts9kzma)]
    #[test]
    fn a_later_session_shows_the_total_builders_have_held_the_bead_and_the_session_count() {
        let v = view(&live_session(12420, builder_row(2, 17580, 100_000 - 12420)));
        assert_eq!(v.now_items[0].age, "3h27 · total 8h20 ×2");
        let mut s = snap(vec![builder_row(2, 17580, 100_000 - 12420)]);
        s.live = None;
        assert_eq!(
            view(&s).now_items[0].age,
            "3h27 · total 8h20 ×2",
            "without live units the row's own since is the session"
        );
    }

    #[test_id(tpr839c)]
    #[test]
    fn skuld_claims_are_not_counted_as_sessions_on_the_pane() {
        let age_of = |claims: u32, builder_claims: u32| {
            let listed = serde_json::json!({
                "bead_id": "sp-w", "state": "WORKING", "since": 100_000 - 600,
                "holder": "dwarf-dvalin@111.5", "repo": "spira",
                "worked_s": 120, "sessions": claims.to_string(),
                "builder_claims": builder_claims.to_string(),
            });
            let (row, _) = live_row(&listed).expect("row");
            view(&live_session(600, row)).now_items[0].age.clone()
        };
        assert_eq!(
            age_of(3, 1),
            "10m",
            "two Skuld claims and one builder claim"
        );
        assert_eq!(age_of(3, 3), "10m · total 12m ×3");
    }

    #[test_id(tjecjsb)]
    #[test]
    fn a_dwarf_in_closeout_has_its_last_session_already_in_the_total() {
        let mut r = builder_row(2, 30000, 100_000 - 100);
        r.state = "SUBMITTED".into();
        assert_eq!(
            view(&live_session(12420, r)).now_items[0].age,
            "3h27 · total 8h20 ×2"
        );
    }

    fn claim_fixture(now: i64) -> Snapshot {
        let mut s = snap(vec![Row {
            id: "sp-a".into(),
            state: "READY".into(),
            ..Default::default()
        }]);
        s.now = now;
        s
    }

    // covers: UC-cockpit-observability-08
    #[test_id(t67okf4)]
    #[test]
    fn a_cached_claimable_key_in_cockpit_env_is_replaced_by_the_claim_view() {
        let stale = "SP_OPEN='5'\nSP_READY='9'\nSP_NEXT_N='9'\nSP_SLOTS_READY='9'\nSP_NEXT0='P0 old sp-o x'\nSP_NEXT0_REPO='r'\nSP_NEXTRA='keep'\n";
        let kept = with_claim_keys(stale, Some(&claim_fixture(100_000)));
        assert!(
            kept.contains("SP_READY='1'\n")
                && kept.contains("SP_NEXT_N='1'\n")
                && kept.contains("SP_SLOTS_READY='1'\n"),
            "{kept}"
        );
        assert!(
            !kept.contains("'9'") && !kept.contains("sp-o"),
            "the cached copy is gone: {kept}"
        );
        assert!(
            kept.contains("SP_OPEN='5'") && kept.contains("SP_NEXTRA='keep'"),
            "other keys pass through: {kept}"
        );
        let blind = with_claim_keys(stale, None);
        assert!(
            !blind.contains("SP_READY")
                && !blind.contains("SP_NEXT_N")
                && blind.contains("SP_OPEN='5'"),
            "no claim view is absent, not cached: {blind}"
        );
    }

    #[test_id(t3q219o)]
    #[test]
    fn a_claim_view_older_than_the_staleness_bound_reads_as_unknown() {
        let d = testkit::TempDir::new("claim-fresh");
        let path = document_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string(&claim_fixture(5)).unwrap()).unwrap();
        let touched = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(touched)
            .unwrap();
        assert!(
            read_fresh_claim(d.path(), 1_000 + CLAIM_STALE_S, |_| None).is_some(),
            "the document's own clock does not age it; its last touch does"
        );
        assert!(read_fresh_claim(d.path(), 1_000 + CLAIM_STALE_S + 1, |_| None).is_none());
        assert!(
            read_fresh_claim(d.path(), 1_000 + 5_000, |_| Some(3)).is_some(),
            "an untouched document whose writer just fired is current"
        );
        for (good_at, then) in [(1_000, 5_997), (400, 400)] {
            let written = Snapshot {
                now: 1_000,
                good_at,
                ..Default::default()
            };
            std::fs::write(
                document_path(d.path()),
                serde_json::to_string(&written).unwrap(),
            )
            .unwrap();
            std::fs::File::open(document_path(d.path()))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
                .unwrap();
            let (doc, age) = read_document_of(d.path(), 6_000, |_| Some(3)).unwrap();
            assert_eq!((age, doc.good_at), (3, then), "a read that was good when written stays good to the writer's last fire; a failed one does not");
        }
        assert!(
            read_fresh_claim(d.path(), 1_000 + 5_000, |_| Some(CLAIM_STALE_S + 1)).is_none(),
            "and one whose writer stopped is not"
        );
        assert!(read_fresh_claim(&d.path().join("absent"), 1_000, |_| Some(0)).is_none());
    }

    #[test_id(tg0vjx9)]
    #[test]
    fn hm_is_minutes_under_an_hour_and_hours_with_padded_minutes_after() {
        assert_eq!(
            [hm(0), hm(2820), hm(3600), hm(12420), hm(30000)],
            ["0m", "47m", "1h00", "3h27", "8h20"]
        );
    }

    #[test_id(t5yxuo6)]
    #[test]
    fn sp_li4zys_a_scheduler_started_dwarf_with_no_bead_yet_shows_its_rune() {
        let mut s = snap(vec![]);
        s.live = Some(vec![LiveDwarf {
            unit: "spira-run-sentinel_2dcall-builder_2d1794009721297_2d1.service".into(),
            pid: 333,
            started: 99_000,
            phase: "claim".into(),
        }]);
        let v = view(&s);
        assert_eq!(
            v.now_items
                .iter()
                .map(|i| i.who.as_str())
                .collect::<Vec<_>>(),
            ["builder"]
        );
    }

    #[test_id(tov8nfj)]
    #[test]
    fn next_is_exactly_what_the_claim_tool_would_claim_when_it_answered() {
        let mut s = snap(vec![
            row("sp-free", "READY", 1),
            row("sp-blocked", "READY", 2),
        ]);
        s.claimable = Some(vec!["sp-free".into()]);
        let v = view(&s);
        assert_eq!(
            v.next.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["sp-free"],
            "a bead the claim tool would not take is not NEXT"
        );
        s.claimable = None;
        let v = view(&s);
        assert!(
            v.next_unknown && v.next.is_empty(),
            "without the claim tool's answer NEXT says it does not know, never guesses"
        );
    }

    #[test_id(tgoa8a3)]
    #[test]
    fn the_latest_gate_run_per_bead_wins_whatever_the_file_order() {
        let row = |ts: &str, bead: &str, phases: &str, compiled: u64| serde_json::json!({"ts": ts, "bead": bead, "phases": phases, "compiled": compiled, "fresh": 1});
        let rows = vec![
            row("2026-11-14T10:00:00Z", "sp-a", "build:9", 7),
            row("2026-11-14T09:00:00Z", "sp-a", "build:99", 3),
            row("2026-11-14T11:00:00Z", "sp-a", "", 0),
            row("2026-11-14T10:00:00Z", "", "build:1", 1),
        ];
        let m = latest_gate_runs(&rows);
        assert_eq!(m.len(), 1, "a row with no bead is skipped");
        assert_eq!(
            (m["sp-a"].phases.as_str(), m["sp-a"].compiled),
            ("build:9", 7),
            "the newest run with phases, not the last line"
        );
    }

    #[test_id(tlb24z1)]
    #[test]
    fn rework_why_prefers_the_eject_reason_then_the_note_that_says_why() {
        let mut s = snap(vec![row("sp-a", "REWORK", 1), row("sp-b", "REWORK", 1)]);
        s.meta.insert(
            "sp-a".into(),
            Meta {
                notes_tail:
                    "Sift sent this back: fence red\nResumed by detect_file_overlaps: cleared"
                        .into(),
                ..Default::default()
            },
        );
        s.meta.insert(
            "sp-b".into(),
            Meta {
                notes_tail: "Sift sent this back: fence red".into(),
                ..Default::default()
            },
        );
        s.eject_why
            .insert("sp-b".into(), "r-auto-9: test-x #3 red".into());
        assert_eq!(
            rework_why(&s, "sp-a"),
            "Sift sent this back: fence red",
            "an overlap notice is not the why"
        );
        assert_eq!(
            rework_why(&s, "sp-b"),
            "r-auto-9: test-x #3 red",
            "a round's eject reason wins"
        );
    }

    #[test_id(te7x9vj)]
    #[test]
    fn the_ask_rows_are_the_shared_fixtures_three_and_a_non_array_is_an_error() {
        let ids: Vec<_> = ask_rows(&spira_store::lc_call::fake::open_asks_json())
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect();
        assert_eq!(ids, spira_store::lc_call::fake::OPEN_ASK_IDS);
        assert!(ask_rows("{}").is_err());
        assert!(ask_rows("[]").unwrap().is_empty());
    }

    #[test_id(tp7iy6y)]
    #[test]
    fn asks_come_back_oldest_open_first_and_an_undated_one_ahead_of_them() {
        let out = r#"[{"ask_id":"sp-a","opened_at":"200"},{"ask_id":"sp-b","opened_at":"100"}]"#;
        let ids = |out: &str| {
            ask_rows(out)
                .unwrap()
                .into_iter()
                .map(|a| a.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(out), ["sp-b", "sp-a"]);
        let mut s = snap(vec![]);
        s.asks = ask_rows(r#"[{"ask_id":"sp-a","opened_at":"200"},{"ask_id":"sp-c"}]"#).unwrap();
        let v = view(&s);
        assert_eq!(
            v.decide
                .iter()
                .map(|i| (i.id.as_str(), i.age == "?"))
                .collect::<Vec<_>>(),
            [("sp-c", true), ("sp-a", false)]
        );
    }

    #[test_id(tga435i)]
    #[test]
    fn a_question_for_the_operator_is_in_decide_and_never_counted_as_claimable_work() {
        let mut s = snap(vec![
            row("sp-ask1", "READY", 90_000),
            row("sp-work1", "READY", 91_000),
            row("sp-done-ask", "DROPPED", 80_000),
        ]);
        s.ask_label = "fixture-ask-label".into();
        s.claimable = Some(vec!["sp-ask1".into(), "sp-work1".into()]); // even listed, an ask is never NEXT
        s.asks = vec![
            AskRow {
                id: "sp-newer".into(),
                opened_at: Some(90_000),
                title: "newer ask".into(),
                class: "policy".into(),
                ..Default::default()
            },
            AskRow {
                id: "sp-older".into(),
                opened_at: Some(80_000),
                title: String::new(),
                class: String::new(),
                ..Default::default()
            },
        ];
        s.meta.insert(
            "sp-older".into(),
            Meta {
                title: "older ask".into(),
                ..Default::default()
            },
        );
        for id in ["sp-ask1", "sp-done-ask"] {
            s.meta.insert(
                id.into(),
                Meta {
                    title: "Statute: something".into(),
                    priority: Some(2),
                    labels: vec![s.ask_label.clone()],
                    ..Default::default()
                },
            );
        }
        s.meta.insert(
            "sp-work1".into(),
            Meta {
                title: "real work".into(),
                priority: Some(1),
                ..Default::default()
            },
        );
        let v = view(&s);
        assert_eq!(
            v.decide.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["sp-older", "sp-newer"],
            "the ask table, oldest first"
        );
        assert_eq!(
            (v.decide[0].title.as_str(), v.decide[1].class.as_str()),
            ("older ask", "policy")
        );
        assert_eq!(v.next_count, 1, "only the work bead is claimable");
        assert_eq!(v.next[0].id, "sp-work1");

        s.unrecorded_trees = vec![hel::refused::Unrecorded {
            name: "hand-cut".into(),
            since: None,
        }];
        let v = view(&s);
        assert_eq!(v.decide[0].id, "hand-cut", "a refused tree is a decide row");
        assert!(v.decide[0].title.contains(hel::reap::UNRECORDED));
        assert_eq!(v.decide.len(), 3);
    }

    #[test_id(tem1ezk)]
    #[test]
    fn an_ask_shows_its_work_beads_repo_and_an_ask_about_no_bead_shows_no_tag() {
        let mut s = snap(vec![Row {
            repo: "cubby".into(),
            ..row("sp-work", "READY", 90_000)
        }]);
        s.asks = vec![
            AskRow {
                id: "sp-a1".into(),
                opened_at: Some(1),
                title: "about work".into(),
                work_bead: "sp-work".into(),
                ..Default::default()
            },
            AskRow {
                id: "sp-a2".into(),
                opened_at: Some(2),
                title: "about nothing".into(),
                ..Default::default()
            },
        ];
        let v = view(&s);
        let line = |t: &str| {
            plain(&render(&v, 120))
                .lines()
                .find(|l| l.contains(t))
                .unwrap()
                .to_string()
        };
        assert!(
            line("about work").contains("cubby"),
            "{}",
            line("about work")
        );
        assert!(
            !line("about nothing").contains('?'),
            "{}",
            line("about nothing")
        );
        assert_eq!(ask_tag(&v.decide[1]), "");
    }

    #[test_id(tylb6w0)]
    #[test]
    fn an_ask_with_no_bead_row_takes_its_title_from_the_content_store() {
        let mut s = snap(vec![]);
        s.asks = vec![AskRow {
            id: "sp-dec".into(),
            opened_at: Some(1),
            title: String::new(),
            class: String::new(),
            ..Default::default()
        }];
        let content: Vec<serde_json::Value> =
            serde_json::from_str(r#"[{"id":"sp-dec","title":"Fill credentials?"}]"#).unwrap();
        fill_asks(&mut s.asks, &mut s.meta, &content);
        let v = view(&s);
        assert_eq!(v.decide[0].title, "Fill credentials?");
    }

    fn plain(lines: &[String]) -> String {
        let re = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
        lines
            .iter()
            .map(|l| re.replace_all(l, "").into_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test_id(t0hp2xe)]
    #[test]
    fn own_ids_reads_a_bead_commit_and_a_round_merge() {
        assert_eq!(own_ids("sp-ab12: fix the thing"), vec!["sp-ab12"]);
        assert_eq!(
            own_ids("spira: round r-35: merge sp-v70e42 (38569ce9)"),
            vec!["sp-v70e42"]
        );
        assert_eq!(own_ids("sp-aflyc.2: sim run stores"), vec!["sp-aflyc.2"]);
        assert!(
            own_ids("repoint sp-x to the new path").is_empty(),
            "a mention is not the bead's own work"
        );
        assert!(own_ids("gate: cache fences").is_empty());
    }

    #[test_id(txlc37p)]
    #[test]
    fn next_is_lifecycle_ready_unheld_and_by_priority() {
        let mut held = row("sp-held", "READY", 10);
        held.holds = vec!["ask".into()];
        let mut s = snap(vec![
            row("sp-low", "READY", 1),
            row("sp-high", "READY", 5),
            held,
            row("sp-landed", "LANDED", 3),
        ]);
        s.claimable = Some(vec!["sp-low".into(), "sp-high".into()]);
        s.meta.insert(
            "sp-low".into(),
            Meta {
                title: "low".into(),
                priority: Some(2),
                ..Default::default()
            },
        );
        s.meta.insert(
            "sp-high".into(),
            Meta {
                title: "high".into(),
                priority: Some(0),
                ..Default::default()
            },
        );
        let v = view(&s);
        assert_eq!(v.next_count, 2);
        assert_eq!(
            v.next.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["sp-high", "sp-low"]
        );
        let f = plain(&render(&v, 120));
        assert!(
            f.contains("2 claimable") && f.contains("claimable 2"),
            "{f}"
        );
    }

    #[test_id(thjixps)]
    #[test]
    fn the_ready_list_is_in_claim_order_with_every_ranked_row_before_the_rest() {
        let mut rows = vec![];
        let mut held = row("sp-held", "READY", 1);
        held.holds = vec!["ask".into()];
        rows.push(held);
        rows.push(row("sp-unlaned", "READY", 2));
        let mut ids = vec![];
        for i in 0..45 {
            let id = format!("sp-p2-{i:02}");
            rows.push(row(&id, "READY", 10 + i));
            ids.push(id);
        }
        rows.push(row("sp-p0", "READY", 500));
        rows.push(row("sp-p1", "READY", 400));
        let mut s = snap(rows);
        s.claimable = Some(
            ids.iter()
                .cloned()
                .chain(["sp-p0".into(), "sp-p1".into()])
                .collect(),
        );
        for id in &ids {
            s.meta.insert(
                id.clone(),
                Meta {
                    priority: Some(2),
                    ..Default::default()
                },
            );
        }
        s.meta.insert(
            "sp-p0".into(),
            Meta {
                priority: Some(0),
                ..Default::default()
            },
        );
        s.meta.insert(
            "sp-p1".into(),
            Meta {
                priority: Some(1),
                ..Default::default()
            },
        );
        let v = view(&s);
        let ready = v.machine.iter().find(|m| m.name == "READY").unwrap();
        let got: Vec<&str> = ready.beads.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(&got[..3], ["sp-p0", "sp-p1", "sp-p2-00"]);
        assert_eq!(
            got.iter().filter(|i| i.starts_with("sp-p")).count(),
            47,
            "no ranked row is cut off"
        );
        assert_eq!(got.len(), 47, "the unranked tail yields to the ranked rows");
        assert_eq!(ready.beads[0].claim, "#1");
    }

    // covers: UC-cockpit-observability-17 UC-dispatch-17
    #[test_id(tmgk6sx)]
    #[test]
    fn ready_rows_after_the_ranked_ones_run_held_then_blocked_then_unclaimable() {
        let mut held = row("sp-held", "READY", 1);
        held.holds = vec!["ask".into()];
        let mut blocked = row("sp-blocked", "READY", 2);
        blocked.blocker = Some("sp-x".into());
        let mut held_old = row("sp-held-old", "READY", 0);
        held_old.holds = vec!["ask".into()];
        let mut s = snap(vec![
            row("sp-unlaned", "READY", 0),
            blocked,
            held,
            held_old,
            row("sp-asked", "READY", 3),
            row("sp-ranked", "READY", 9),
        ]);
        s.claimable = Some(vec!["sp-ranked".into()]);
        s.ask_label = "asks-the-operator".into();
        s.meta.insert(
            "sp-asked".into(),
            Meta {
                labels: vec!["asks-the-operator".into()],
                ..Default::default()
            },
        );
        let v = view(&s);
        let ready = v.machine.iter().find(|m| m.name == "READY").unwrap();
        assert_eq!(
            ready
                .beads
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>(),
            [
                "sp-ranked",
                "sp-held-old",
                "sp-held",
                "sp-blocked",
                "sp-asked",
                "sp-unlaned"
            ]
        );
    }

    #[test_id(t2q9ynx)]
    #[test]
    fn rework_rows_are_listed_in_claim_order_too() {
        let mut a = row("sp-new", "REWORK", 50);
        a.rework = true;
        let mut b = row("sp-old", "REWORK", 5);
        b.rework = true;
        let mut s = snap(vec![b, a]);
        s.meta.insert(
            "sp-old".into(),
            Meta {
                priority: Some(3),
                ..Default::default()
            },
        );
        s.meta.insert(
            "sp-new".into(),
            Meta {
                priority: Some(1),
                ..Default::default()
            },
        );
        let v = view(&s);
        let rw = v.machine.iter().find(|m| m.name == "REWORK").unwrap();
        assert_eq!(
            rw.beads.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
            ["sp-new", "sp-old"]
        );
    }

    #[test_id(tr5ahl9)]
    #[test]
    fn a_ready_bead_whose_commit_is_on_the_base_is_drift_not_next() {
        let mut s = snap(vec![row("sp-done", "READY", 1)]);
        s.on_base.insert("sp-done".into(), "abc123".into());
        let v = view(&s);
        assert_eq!(v.drift, vec!["sp-done"]);
        assert_eq!(v.next_count, 0);
        assert!(plain(&render(&v, 120)).contains("DRIFT 1 bead(s)"));
    }

    #[test_id(tghu688)]
    #[test]
    fn a_starved_queue_shows_its_held_share_and_reasons() {
        let mut rows = vec![row("sp-a", "READY", 1)];
        for i in 0..3 {
            let mut r = row(&format!("sp-h{i}"), "READY", 1);
            r.holds = vec!["ask".into()];
            r.reason = Some("repo:spira is not in the map".into());
            rows.push(r);
        }
        let f = plain(&render(&view(&snap(rows)), 120));
        assert!(
            f.contains("READY") && f.contains("claimable 1 · held 3"),
            "{f}"
        );
        assert!(f.contains("3× repo:spira is not in the map"), "{f}");
    }

    #[test_id(tnlcr6l)]
    #[test]
    fn a_failed_source_is_named_never_an_empty_frame() {
        let mut s = snap(vec![]);
        s.errors.push("spira-lc list: exit 1".into());
        let v = view(&s);
        assert!(plain(&render(&v, 100)).contains("source failed: spira-lc list: exit 1"));
        assert!(render_html(&v, None, 10).contains("source failed: spira-lc list: exit 1"));
        assert!(
            render_html(&v, None, 10).contains("<a href=/stuck>"),
            "the lifecycle page links to where work is stuck"
        );
    }

    #[test_id(tjfj1u8)]
    #[test]
    fn the_pane_and_the_page_show_the_same_numbers_from_one_snapshot() {
        let mut held = row("sp-h", "READY", 2);
        held.holds = vec!["poison".into()];
        let mut s = snap(vec![
            row("sp-r", "READY", 1),
            held,
            row("sp-w", "WORKING", 1),
            row("sp-c", "CERTIFIED", 1),
            row("sp-x", "REWORK", 1),
        ]);
        s.on_base.insert("sp-x".into(), "c".into());
        let v = view(&s);
        let pane = plain(&render(&v, 120));
        for (st, n) in &v.flow {
            let line = v
                .machine
                .iter()
                .find(|m| m.name == st.trim_end_matches("/24h"))
                .map(|m| format!("{:<14}{:>4}", m.name, m.count)); // not a path: a flow-name suffix
            assert!(
                line.is_some_and(|l| pane.contains(&l)),
                "pane lacks {st} {n:?}"
            );
        }
        assert_page_draws_the_tree(&v);
    }

    fn now_row(id: &str, persona: Option<&str>, rework: bool) -> Row {
        let mut r = row(id, "WORKING", 1);
        r.holder = Some("dwarf-austri".into());
        r.persona = persona.map(String::from);
        r.rework = rework;
        r
    }

    #[test_id(t0jtg7z)]
    #[test]
    fn now_rows_carry_a_rework_tag_and_the_persona_under_the_name() {
        let s = snap(vec![
            now_row("sp-rw", Some("ops"), true),
            now_row("sp-fresh", Some("mender"), false),
            now_row("sp-nul", None, false),
        ]);
        let v = view(&s);
        let pane = plain(&render(&v, 120));
        let l: Vec<&str> = pane.lines().collect();
        let at = |id: &str| l.iter().position(|x| x.contains(id)).unwrap();
        assert!(
            l[at("sp-rw")].contains("REWORK") && l[at("sp-rw") + 1].trim() == "ops",
            "{pane}"
        );
        assert!(
            !l[at("sp-fresh")].contains("REWORK") && l[at("sp-fresh") + 1].trim() == "mender",
            "{pane}"
        );
        assert_eq!(
            l[at("sp-nul") + 1].trim(),
            "—",
            "a NULL persona is a dash, not omitted"
        );
        assert_page_draws_the_tree(&v);
        assert!(
            render(&v, 120)
                .iter()
                .any(|x| x.contains(&format!("{YEL}{B}REWORK{R}"))),
            "colour on the tag"
        );
    }

    #[test_id(tu6u3jq)]
    #[test]
    fn next_lists_only_claimable_rework_first_and_blocked_apart() {
        let mut fresh = row("sp-fresh", "READY", 1);
        fresh.claimable = Some(true);
        let mut rw = row("sp-rw", "READY", 2);
        rw.claimable = Some(true);
        rw.rework = true;
        let mut no = row("sp-no", "READY", 3);
        no.claimable = Some(false);
        let mut bl = row("sp-hq1v76", "READY", 4);
        bl.blocker = Some("sp-o4s4t4".into());
        bl.claimable = Some(false);
        let mut s = snap(vec![fresh, rw, no, bl]);
        s.claimable = Some(vec!["sp-fresh".into(), "sp-rw".into()]);
        s.meta.insert(
            "sp-fresh".into(),
            Meta {
                title: "f".into(),
                priority: Some(0),
                ..Default::default()
            },
        );
        s.meta.insert(
            "sp-rw".into(),
            Meta {
                title: "r".into(),
                priority: Some(2),
                ..Default::default()
            },
        );
        let v = view(&s);
        assert_eq!(
            v.next.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["sp-rw", "sp-fresh"]
        );
        assert_eq!(v.next_count, 2);
        let pane = plain(&render(&v, 120));
        assert!(
            pane.contains("BLOCKED 1") && pane.contains("sp-hq1v76 <- sp-o4s4t4"),
            "{pane}"
        );
        assert_page_draws_the_tree(&v);
    }

    fn working(tail: Option<Tail>) -> Snapshot {
        let mut r = row("sp-w", "WORKING", 1);
        r.holder = Some("dwarf-mender".into());
        let mut s = snap(vec![r]);
        if let Some(t) = tail {
            s.tails.insert("sp-w".into(), t);
        }
        s
    }

    #[test_id(twdnb37)]
    #[test]
    fn tail_lines_takes_the_last_two_meaningful_lines_and_skips_noise() {
        let saga: Vec<Entry> = [
            saga::make::opened(),
            saga::make::said("first"),
            saga::make::said("reading   the   file"),
            saga::make::ended("c", "output"),
            saga::make::call("c", "Bash", serde_json::json!({"command": "cargo test"})),
            saga::make::busy(),
        ]
        .iter()
        .map(|l| Entry::parse(l).unwrap())
        .collect();
        assert_eq!(
            tail_lines(&saga, 2),
            vec!["reading the file", "▸ Bash cargo test"]
        );
    }

    #[test_id(tcvs4zz)]
    #[test]
    fn a_recorded_sessions_saga_shows_the_lines_its_stream_showed() {
        macro_rules! recorded {
            ($($name:literal),*) => {[$((
                $name,
                include_str!(concat!("../../../saga-claude/tests/fixtures/claude/", $name, ".stream")),
                include_str!(concat!("../../../saga-claude/tests/fixtures/claude/", $name, ".cockpit.json")),
            )),*]};
        }
        for (name, stream, shown) in recorded!(
            "done",
            "fence-refused",
            "stopped",
            "silent",
            "unfinished",
            "account-refused"
        ) {
            let mut claude = saga_claude::Translator::default();
            let saga: Vec<Entry> = stream.lines().flat_map(|l| claude.line(l, 0)).collect();
            let shown: Vec<String> = serde_json::from_str(shown).unwrap();
            assert_eq!(tail_lines(&saga, 2), shown, "{name}");
        }
    }

    #[test_id(t437fl7)]
    #[test]
    fn another_tools_saga_shows_its_last_lines() {
        macro_rules! acp {
            ($($name:literal),*) => {[$((
                $name,
                include_str!(concat!("../../../saga/tests/fixtures/acp/", $name, ".saga")),
            )),*]};
        }
        for (name, text) in acp!(
            "agy-never-answered",
            "agy-refused-then-told-why",
            "codex-refused-then-told-why"
        ) {
            let saga = saga::entries(text.as_bytes(), "").unwrap();
            let shown = tail_lines(&saga, 2);
            assert!(!shown.is_empty(), "{name}");
            if name == "agy-never-answered" {
                assert_eq!(shown.last().unwrap(), "▸ run_command ls -la /work");
            }
        }
    }

    #[test_id(tnmmagv)]
    #[test]
    fn a_fresh_tail_shows_its_lines_and_age_in_pane_and_page() {
        let s = working(Some(Tail {
            ran: None,
            lines: vec!["one".into(), "two".into()],
            mtime: 100_000 - 120,
        }));
        let v = view(&s);
        let pane = plain(&render(&v, 120));
        assert!(pane.contains("one\n      two 2m ago"), "{pane}");
        assert_eq!(v.now_items[0].out_level, "ok");
        assert_page_draws_the_tree(&v);
        assert!(
            page_text(&v).contains("two 2m ago"),
            "the tail and its age reach the page"
        );
    }

    #[test_id(tjrfte9)]
    #[test]
    fn a_silent_dwarf_goes_amber_at_five_minutes_and_red_at_fifteen() {
        for (age_s, level, color) in [
            (299, "ok", D),
            (300, "warn", YEL),
            (899, "warn", YEL),
            (900, "bad", RED),
            (20 * 60, "bad", RED),
        ] {
            let v = view(&working(Some(Tail {
                ran: None,
                lines: vec!["x".into()],
                mtime: 100_000 - age_s,
            })));
            assert_eq!(v.now_items[0].out_level, level, "{age_s}s");
            assert!(
                render(&v, 120)
                    .iter()
                    .any(|l| l.starts_with(&format!("      {color}x"))),
                "{age_s}s"
            );
            assert_page_draws_the_tree(&v);
        }
    }

    #[test_id(tx0875e)]
    #[test]
    fn a_missing_log_says_no_output_yet_not_an_error() {
        let v = view(&working(None));
        assert!(v.errors.is_empty());
        assert!(plain(&render(&v, 120)).contains("no output yet"));
        assert!(render_html(&v, None, 10).contains("no output yet"));
    }

    #[test_id(t67619c)]
    #[test]
    fn a_working_row_without_a_holder_shows_no_output_line() {
        let mut s = snap(vec![row("sp-w", "WORKING", 1)]);
        s.tails.insert(
            "sp-w".into(),
            Tail {
                ran: None,
                lines: vec!["x".into()],
                mtime: 1,
            },
        );
        assert!(view(&s).now_items[0].out.is_empty());
    }

    #[test_id(t4v2sun)]
    #[test]
    fn a_stale_snapshot_says_so_on_the_page() {
        assert!(render_html(&view(&snap(vec![])), Some(600), 10).contains("Snapshot is 10m old"));
    }

    fn rounds_snap() -> Snapshot {
        let now = 100_000;
        let b = |id: &str, repo: &str, state: &str, opened: i64, pr: i64| BatchRow {
            id: id.into(),
            repo: repo.into(),
            state: state.into(),
            pr,
            opened_at: now - opened,
            last_at: now - opened,
            members: vec![format!("sp-{id}")],
            ..Default::default()
        };
        let mut vm = b("r-auto-143", "spira", "OPEN", 600, 0);
        vm.phase = "suites".into();
        vm.progress = Some(PassProgress {
            phase: "suites".into(),
            done: 10,
            total: 40,
            red: vec!["test-x.sh".into()],
            updated_at: now - 3,
            ..Default::default()
        });
        let mut staged = b("r-stage-8", "spira", "STAGED", 300, 0);
        staged.parent = "r-auto-143".into();
        let mut s = snap(vec![]);
        s.batches = vec![
            vm,
            staged,
            b("deckdumpster-1", "deckdumpster", "OPEN", 1200, 41),
            b("pokedumpster-1", "pokedumpster", "CI_RUNNING", 2400, 7),
            b("r-auto-62", "spira", "OPEN", 3 * 86_400, 0),
        ];
        s
    }

    #[test_id(tag0w91)]
    #[test]
    fn rounds_are_one_per_repo_with_staged_children_and_a_stale_open_row_marked() {
        let v = view(&rounds_snap());
        let live: Vec<_> = v.rounds.iter().filter(|r| !r.stale).collect();
        assert_eq!(
            live.len(),
            3,
            "{:?}",
            v.rounds.iter().map(|r| r.line()).collect::<Vec<_>>()
        );
        let spira = live.iter().find(|r| r.repo == "spira").unwrap();
        assert_eq!(
            (
                spira.batch.as_str(),
                spira.kind.as_str(),
                spira.done,
                spira.total,
                spira.red
            ),
            ("r-auto-143", "VM round", 10, 40, 1)
        );
        assert_eq!(
            spira
                .round
                .staged
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["r-stage-8"]
        );
        assert!(live
            .iter()
            .any(|r| r.repo == "deckdumpster" && r.kind == "forge batch PR #41"));
        assert!(live
            .iter()
            .any(|r| r.repo == "pokedumpster" && r.kind == "forge batch PR #7"));
        let stale: Vec<_> = v.rounds.iter().filter(|r| r.stale).collect();
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].batch, "r-auto-62");
        let json = serde_json::to_value(&v).unwrap();
        assert_eq!(json["rounds"].as_array().unwrap().len(), 4);
        assert_eq!(
            json["rounds"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["batch"] == "r-auto-143")
                .unwrap()["round"]["staged"][0]["name"],
            "r-stage-8"
        );
        let once = render(&v, 120).join("\n");
        assert!(
            once.contains("ROUNDS")
                && once.contains("deckdumpster · deckdumpster-1 · forge batch PR #41")
                && once.contains("r-auto-62 · STALE"),
            "{once}"
        );
        let at = |n: &str| once.find(n).unwrap();
        assert!(
            at("r-auto-143") < at("r-stage-8") && at("r-stage-8") < at("r-auto-62"),
            "{once}"
        );
    }

    #[test_id(t15oisc)]
    #[test]
    fn rounds_show_every_vm_run_and_an_open_pr_is_not_stale() {
        let mut s = rounds_snap();
        s.vm_runs = vec![
            VmRun {
                vm: "109".into(),
                since: s.now - 700,
                owner: "5@1".into(),
                cmd: vec![
                    "round-vm".into(),
                    "run".into(),
                    "r/run/round/tree".into(),
                    "--maxpar".into(),
                    "16".into(),
                ],
                ..Default::default()
            },
            VmRun {
                vm: "111".into(),
                since: s.now - 90,
                owner: "6@1".into(),
                cmd: vec!["round-vm".into(), "run".into(), "r/run/r-auto-143".into()],
                ..Default::default()
            },
            VmRun {
                vm: "113".into(),
                since: s.now - 33000,
                owner: String::new(),
                cmd: vec![],
                run: "r-auto-141".into(),
                held: true,
                held_since: s.now - 720,
            },
        ];
        let v = view(&s);
        let lines: Vec<String> = v.vm_runs.iter().map(|r| r.line()).collect();
        assert_eq!(
            lines.len(),
            2,
            "the batch pass is its batch's row: {lines:?}"
        );
        assert_eq!(
            lines[1], "VM 113 · held for results of r-auto-141 · 12m",
            "{lines:?}"
        );
        assert!(
            lines[0].contains("VM 109")
                && lines[0].contains("round · round")
                && lines[0].contains("leased"),
            "{lines:?}"
        );
        let text = render(&v, 120).join("\n");
        assert!(
            text.contains("VM 109") && text.contains("r-auto-143"),
            "{text}"
        );
        let mut quiet = rounds_snap();
        quiet.batches.retain(|b| b.id == "deckdumpster-1");
        quiet.batches[0].opened_at = quiet.now - 7200;
        quiet.batches[0].last_at = quiet.now - 7200;
        assert!(!view(&quiet).rounds[0].stale, "an open PR is not stale");
        quiet.batches[0].pr = 0;
        assert!(view(&quiet).rounds[0].stale);
    }

    #[test_id(ta3jlsj)]
    #[test]
    fn the_snapshot_survives_a_round_trip_through_the_file_loom_reads() {
        let mut s = snap(vec![row("sp-a", "READY", 1)]);
        s.meta.insert(
            "sp-a".into(),
            Meta {
                title: "t".into(),
                priority: Some(1),
                ..Default::default()
            },
        );
        let back: Snapshot = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_string(&view(&back)).unwrap(),
            serde_json::to_string(&view(&s)).unwrap()
        );
    }

    fn ge(from: &str, event: &str, to: &str) -> GraphEdge {
        GraphEdge {
            from: from.into(),
            event: event.into(),
            to: to.into(),
        }
    }

    fn graph(with_certified_exit: bool) -> Vec<GraphEdge> {
        let mut g = vec![
            ge("OPEN", "Ready", "READY"),
            ge("READY", "Claim", "WORKING"),
            ge("WORKING", "Submit", "SUBMITTED"),
            ge("WORKING", "Release", "READY"),
            ge("SUBMITTED", "GatePass", "CERTIFIED"),
            ge("SUBMITTED", "GateRed", "REWORK"),
            ge("CERTIFIED", "Deliver", "IN_DELIVERY"),
            ge("IN_DELIVERY", "Delivered", "LANDED"),
            ge("IN_DELIVERY", "Returned", "REWORK"),
            ge("REWORK", "Claim", "WORKING"),
            ge("READY", "Drop", "DROPPED"),
        ];
        if with_certified_exit {
            g.push(ge("CERTIFIED", "GateRed", "REWORK"));
        }
        g
    }

    fn dwell(id: &str, st: &str, entered: i64, p95: i64) -> DwellRow {
        DwellRow {
            bead_id: id.into(),
            state: st.into(),
            entered_at: entered,
            p95_s: Some(p95),
        }
    }

    fn applied(from: &str, to: &str, n: i64) -> EdgeRow {
        EdgeRow {
            kind: "applied".into(),
            from_state: from.into(),
            to_state: Some(to.into()),
            n_1h: n,
            ..Default::default()
        }
    }

    fn refused(from: &str, event: &str, why: &str, n: i64) -> EdgeRow {
        EdgeRow {
            kind: "refused".into(),
            from_state: from.into(),
            event: Some(event.into()),
            refusal: Some(why.into()),
            n_1h: n,
            ..Default::default()
        }
    }

    fn healthy() -> Snapshot {
        let mut s = snap(vec![
            row("sp-r", "READY", 90_000),
            row("sp-w", "WORKING", 99_000),
            row("sp-c", "CERTIFIED", 99_000),
        ]);
        s.rows[1].holder = Some("dwarf-mender".into());
        s.rows[1].lease_until = Some(100_500);
        s.rows[2].repo = "spira".into();
        s.graph = graph(true);
        s.edges = vec![
            applied("READY", "WORKING", 12),
            applied("WORKING", "SUBMITTED", 9),
        ];
        s.dwell = vec![
            dwell("sp-w", "WORKING", 99_000, 7_200),
            dwell("sp-c", "CERTIFIED", 99_000, 7_200),
        ];
        s
    }

    fn squash(s: &str) -> String {
        s.split('\n')
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn machine_lines(s: &Snapshot) -> Vec<String> {
        let f = plain(&render(&view(s), 120));
        f.lines()
            .skip_while(|l| !l.starts_with("STATE MACHINE"))
            .take_while(|l| !l.starts_with("HOLDS") && !l.starts_with("NOW"))
            .map(String::from)
            .collect()
    }

    #[test_id(t7kccp7)]
    #[test]
    fn a_clean_fixture_renders_no_red_dot_and_no_missing_exit() {
        let f = machine_lines(&healthy()).join("\n");
        assert!(!f.contains('●') && !f.contains("no exit"), "{f}");
        assert!(f.contains("REFUSED (1h)\n  none"), "{f}");
    }

    #[test_id(tfur14o)]
    #[test]
    fn the_state_machine_is_vertical_with_fixed_columns_and_every_edge_on_its_own_line() {
        let f = machine_lines(&healthy()).join("\n");
        let want = "\
STATE MACHINE   (counts now · edge rates per hour)
OPEN             0
  │ ready                         0/h
READY            1  claimable 1
  │ claim                        12/h
WORKING          1
  │ submit                        9/h
  └▶ release ▶ READY              0/h
SUBMITTED        0
  │ gate-pass                     0/h
  └▶ gate-red ▶ REWORK            0/h
CERTIFIED        1  waiting spira 1
  │ deliver                       0/h
  └▶ gate-red ▶ REWORK            0/h
IN_DELIVERY      0
  │ delivered                     0/h
  └▶ returned ▶ REWORK            0/h
LANDED           0  last 24h

REWORK           0  claimable 0
  └▶ claim ▶ WORKING              0/h

terminal 24h    SUPERSEDED 0 · DROPPED 0

REFUSED (1h)
  none

ROUNDS
  none live

BATCH
  OPEN          0
  CI            0
  GREEN         0
  LANDED        0  last 24h";
        assert_eq!(f, want);
    }

    #[test_id(tvf8mgo)]
    #[test]
    fn certified_for_a_day_with_no_exit_to_rework_shows_both_dots_and_the_missing_exit() {
        let mut s = healthy();
        s.rows = vec![
            row("sp-cert-a", "CERTIFIED", 100_000 - 23 * 3600),
            row("sp-cert-b", "CERTIFIED", 100_000 - 18 * 3600),
        ];
        s.graph = graph(false);
        s.dwell = vec![
            dwell("sp-cert-a", "CERTIFIED", 100_000 - 23 * 3600, 3_600),
            dwell("sp-cert-b", "CERTIFIED", 100_000 - 18 * 3600, 3_600),
        ];
        let f = squash(&machine_lines(&s).join("\n"));
        assert!(
            f.contains("CERTIFIED 2 waiting ? 2 · stuck >p95 2 ●"),
            "{f}"
        );
        assert!(f.contains("└▶ (no exit to REWORK) ●"), "{f}");
        assert!(f.contains("│ deliver"), "{f}");
    }

    #[test_id(t37e67u)]
    #[test]
    fn an_orphaned_working_bead_names_its_dead_holder() {
        let mut s = healthy();
        s.rows[1].lease_until = Some(99_000);
        s.rows.push({
            let mut r = row("sp-orphan", "WORKING", 95_000);
            r.holder = None;
            r
        });
        let f = squash(&machine_lines(&s).join("\n"));
        assert!(f.contains("WORKING 2 dead holder 2 ●"), "{f}");
    }

    #[test_id(tbnfshj)]
    #[test]
    fn every_placed_state_says_where_its_beads_are_and_the_parts_sum_to_the_count() {
        let mut s = healthy();
        let mk = |id: &str, st: &str, f: &dyn Fn(&mut Row)| {
            let mut r = row(id, st, 99_000);
            r.repo = "deckdumpster".into();
            r.tip = Some("t1".into());
            f(&mut r);
            r
        };
        let mut rows = Vec::new();
        for i in 0..3 {
            rows.push(mk(&format!("sp-a{i}"), "IN_DELIVERY", &|_| {}));
        }
        rows.push(mk("sp-p0", "IN_DELIVERY", &|_| {}));
        rows.push(mk("sp-lost", "IN_DELIVERY", &|_| {}));
        rows.push(mk("sp-w0", "CERTIFIED", &|_| {}));
        rows.push(mk("sp-w1", "CERTIFIED", &|r| r.repo = "spira".into()));
        rows.push(mk("sp-b0", "CERTIFIED", &|r| {
            r.holds = vec!["wait".into()];
            r.reason = Some("blocked on sp-up1".into());
        }));
        rows.push(mk("sp-h0", "CERTIFIED", &|r| {
            r.holds = vec!["manual".into()];
            r.reason = Some("operator hold".into());
        }));
        rows.push(mk("sp-x0", "CERTIFIED", &|r| {
            r.ejected_red_tip = Some("t1".into())
        }));
        rows.push(mk("sp-g0", "SUBMITTED", &|_| {}));
        rows.push(mk("sp-g1", "SUBMITTED", &|r| {
            r.sifted_tip = Some("t1".into())
        }));
        rows.push(mk("sp-g2", "SUBMITTED", &|r| {
            r.ejected_red_tip = Some("t1".into())
        }));
        s.rows = rows;
        s.batches = vec![
            BatchRow {
                id: "r-auto-26".into(),
                repo: "spira".into(),
                state: "CI_RUNNING".into(),
                phase: "certifying".into(),
                members: vec!["sp-a0".into(), "sp-a1".into(), "sp-a2".into()],
                ..Default::default()
            },
            BatchRow {
                id: "b-1".into(),
                repo: "pokedumpster".into(),
                pr: 209,
                state: "GREEN".into(),
                phase: "merging".into(),
                members: vec!["sp-p0".into()],
                ..Default::default()
            },
        ];
        let v = view(&s);
        let line = |name: &str| {
            squash(&machine_lines(&s).join("\n"))
                .lines()
                .find(|l| l.starts_with(name))
                .unwrap_or("")
                .to_string()
        };
        let d = line("IN_DELIVERY");
        assert!(
            d.contains("IN_DELIVERY 5 r-auto-26 3 · pokedumpster PR 209 1 · unplaced 1 ●"),
            "{d}"
        );
        let c = line("CERTIFIED");
        for part in [
            "blocked 1",
            "excluded 1",
            "held 1",
            "waiting deckdumpster 1",
            "waiting spira 1",
        ] {
            assert!(c.contains(part), "{part} in {c}");
        }
        let g = line("SUBMITTED");
        for part in [
            "awaiting gate/Sift 1",
            "sifted, awaiting gate 1",
            "gate red, awaiting rework 1",
        ] {
            assert!(g.contains(part), "{part} in {g}");
        }
        for st in ["IN_DELIVERY", "CERTIFIED", "SUBMITTED"] {
            let m = v.machine.iter().find(|m| m.name == st).unwrap();
            let sum: usize = m
                .detail
                .split(" · ")
                .filter_map(|p| {
                    p.rsplit_once(' ')
                        .and_then(|(_, n)| n.parse::<usize>().ok())
                })
                .sum();
            assert_eq!(sum, m.count, "{st}: {}", m.detail);
        }
        let notes: Vec<String> = v
            .machine
            .iter()
            .find(|m| m.name == "CERTIFIED")
            .unwrap()
            .beads
            .iter()
            .map(|b| b.note.clone())
            .collect();
        assert!(
            notes
                .iter()
                .any(|n| n == "blocked by sp-up1 (not in the lifecycle)")
                && notes
                    .iter()
                    .any(|n| n.starts_with("held (manual): operator hold")),
            "{notes:?}"
        );
        let d_notes: Vec<String> = v
            .machine
            .iter()
            .find(|m| m.name == "IN_DELIVERY")
            .unwrap()
            .beads
            .iter()
            .map(|b| b.note.clone())
            .collect();
        assert!(
            d_notes.iter().any(|n| n == "pokedumpster PR 209 · merging"),
            "{d_notes:?}"
        );
    }

    #[test_id(td2r512)]
    #[test]
    fn rounds_rows_link_to_the_pr_the_failing_run_and_the_vm_round_log() {
        let mut s = healthy();
        s.forge_base = "https://github.com/acme".into();
        let p = |red: Vec<String>| PassProgress {
            round: "r-vm".into(),
            pass: 2,
            phase: "suites".into(),
            done: 1,
            total: 3,
            red,
            updated_at: s.now,
            ..Default::default()
        };
        let root = testkit::TempDir::new("lcview-round-log");
        s.batches = vec![
            BatchRow {
                id: "b-609".into(),
                repo: "pokedumpster".into(),
                pr: 609,
                state: "CI_RUNNING".into(),
                phase: "red".into(),
                run_url: "https://github.com/acme/pokedumpster/actions/runs/77".into(),
                members: vec!["sp-p0".into()],
                progress: Some(p(vec!["test-x".into()])),
                ..Default::default()
            },
            BatchRow {
                id: "r-vm".into(),
                repo: "spira".into(),
                state: "CI_RUNNING".into(),
                phase: "certifying pass 2".into(),
                log: root
                    .join("run/round/r-vm.log")
                    .to_string_lossy()
                    .into_owned(),
                members: vec!["sp-a0".into(), "sp-a1".into()],
                ..Default::default()
            },
        ];
        let v = view(&s);
        let text = render(&v, 160).join("\n");
        assert!(
            text.contains(&osc8("https://github.com/acme/pokedumpster/pull/609")),
            "{text}"
        );
        assert!(
            text.contains(&osc8(
                "https://github.com/acme/pokedumpster/actions/runs/77"
            )),
            "{text}"
        );
        assert!(
            text.contains(&osc8(&format!(
                "file://{}/run/round/r-vm.log",
                root.display()
            ))),
            "{text}"
        );
        s.loom_base = Some("http://loom:9".into());
        let text = render(&view(&s), 160).join("\n");
        assert!(
            text.contains(&osc8("http://loom:9/rounds/r-vm")) && !text.contains("file://"),
            "{text}"
        );
        assert!(
            text.contains("certifying pass 2 · members sp-a0 sp-a1"),
            "{text}"
        );
    }

    #[test_id(tsfx905)]
    #[test]
    fn ready_splits_into_claimable_blocked_with_its_blocker_held_and_poison() {
        let mut s = healthy();
        let mut blocked = row("sp-b", "READY", 1);
        blocked.holds = vec!["wait".into()];
        blocked.reason = Some("blocked on sp-blk1, sp-blk1".into());
        let mut held = row("sp-h", "READY", 1);
        held.holds = vec!["ask".into()];
        let mut poison = row("sp-p", "READY", 1);
        poison.holds = vec!["poison".into(), "wait".into()];
        s.rows.extend([blocked, held, poison]);
        let f = squash(&machine_lines(&s).join("\n"));
        assert!(
            f.contains("READY 4 claimable 1 · blocked 1 ← sp-blk1 · held 1 · poison 1"),
            "{f}"
        );
    }

    #[test_id(tq8w5mc)]
    #[test]
    fn the_closed_window_names_the_pass_that_counted_it_and_says_nothing_of_one_that_is_not_known()
    {
        let mut s = healthy();
        s.closed = Some(Closed24h {
            batches_landed: 1,
            at: s.now - 600,
            ..Default::default()
        });
        assert_eq!(
            closed_window(&s),
            format!("last 24h as of {} ago", age(600))
        );
        s.closed = Some(Closed24h {
            batches_landed: 1,
            ..Default::default()
        });
        assert_eq!(
            closed_window(&s),
            "last 24h",
            "counts with no time of their own keep the plain window"
        );
    }

    #[test_id(trtsc9g)]
    #[test]
    fn a_batch_stuck_green_past_its_delivery_p95_is_a_stuck_dot() {
        let mut s = healthy();
        s.closed = Some(Closed24h {
            batches_landed: 1,
            ..Default::default()
        });
        s.dwell.push(dwell("sp-x", "IN_DELIVERY", 99_000, 1_800));
        s.batches = vec![
            BatchRow {
                id: "r-1".into(),
                state: "GREEN".into(),
                last_at: 100_000 - 4 * 3600,
                members: vec![],
                ..Default::default()
            },
            BatchRow {
                id: "r-0".into(),
                state: "LANDED".into(),
                last_at: 90_000,
                members: vec![],
                ..Default::default()
            },
        ];
        let f = squash(&plain(&render(&view(&s), 120)));
        assert!(f.contains("GREEN 1 stuck 4h ●"), "{f}");
        assert!(f.contains("LANDED 1 last 24h"), "{f}");
    }

    fn closed_fixture(
        landed: u64,
        dropped: u64,
        superseded: u64,
        batches: u64,
    ) -> spira_otel::vlogs::fake::FakeLogs {
        use spira_otel::vlogs::fake::Script;
        let logs = spira_otel::vlogs::fake::FakeLogs::start();
        for (machine, to, n) in [
            ("bead", "LANDED", landed),
            ("bead", "DROPPED", dropped),
            ("bead", "SUPERSEDED", superseded),
            ("batch", "LANDED", batches),
        ] {
            logs.answer(
                &format!("_time:86400s _msg:transition machine:\"{machine}\" to:\"{to}\""),
                Script {
                    status: 200,
                    body: format!("{{\"n\":\"{n}\"}}\n"),
                    hang: false,
                },
            );
        }
        logs
    }

    #[test_id(tht511r)]
    #[test]
    fn closed_in_24h_equals_the_logsql_count_and_lists_the_landed_rows_newest_first_with_their_round(
    ) {
        let logs = closed_fixture(7, 2, 3, 4);
        let mut s = healthy();
        s.closed = Some(closed_24h(&spira_otel::vlogs::Logs::new(&logs.url()).unwrap()).unwrap());
        let now = s.now;
        for (i, id) in ["sp-l0", "sp-l1", "sp-l2"].iter().enumerate() {
            s.rows.push(row(id, "LANDED", now - 100 * (i as i64 + 1)));
        }
        s.batches = vec![BatchRow {
            id: "r-9".into(),
            repo: "spira".into(),
            state: "LANDED".into(),
            members: vec!["sp-l1".into()],
            ..Default::default()
        }];
        let v = view(&s);
        let landed = v.machine.iter().find(|m| m.name == "LANDED").unwrap();
        assert_eq!(
            (landed.count, landed.unknown),
            (7, false),
            "the count is the store's, not the rows listed"
        );
        assert_eq!(
            landed
                .beads
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>(),
            ["sp-l0", "sp-l1", "sp-l2"]
        );
        assert_eq!(landed.beads[1].note, "spira · r-9");
        assert!(v.flow.contains(&("LANDED/24h".to_string(), Some(7))));
        assert_eq!(
            (v.dropped_24h, v.superseded_24h, v.landed_total),
            (Some(2), Some(3), Some(7))
        );
        assert_eq!(v.terminal, "SUPERSEDED 3 · DROPPED 2");
        assert_eq!(
            v.batch.iter().find(|b| b.name == "LANDED").map(|b| b.count),
            Some(4)
        );
        let asked = logs.queries();
        assert!(
            asked
                .iter()
                .all(|q| q.starts_with("_time:86400s _msg:transition machine:"))
                && asked.iter().any(|q| q.contains("to:\"LANDED\"")),
            "{asked:?}"
        );
        assert!(plain(&render(&v, 120)).contains("terminal 24h    SUPERSEDED 3 · DROPPED 2"));
    }

    #[test_id(tteogxl)]
    #[test]
    fn the_edge_rates_and_the_landed_count_read_transitions_as_the_insert_path_stores_them() {
        use spira_otel::vlogs::fake::Script;
        let logs = spira_otel::vlogs::fake::FakeLogs::start();
        logs.answer("_time:3600s _msg:transition machine:\"bead\" | stats by (from, to)", Script { status: 200, body: "{\"from\":\"IN_DELIVERY\",\"to\":\"LANDED\",\"n\":\"10\"}\n{\"from\":\"READY\",\"to\":\"WORKING\",\"n\":\"4\"}\n".into(), hang: false });
        logs.answer(
            "_time:86400s _msg:transition machine:\"bead\" to:\"LANDED\"",
            Script {
                status: 200,
                body: "{\"n\":\"10\"}\n".into(),
                hang: false,
            },
        );
        let reader = spira_otel::vlogs::Logs::new(&logs.url()).unwrap();
        let mut s = healthy();
        s.edges = applied_edges_1h(&reader).unwrap();
        s.closed = Some(closed_24h(&reader).unwrap());
        let f = plain(&render(&view(&s), 120));
        let rate = |from: &str, to: &str| {
            s.edges
                .iter()
                .find(|e| e.from_state == from && e.to_state.as_deref() == Some(to))
                .map(|e| e.n_1h)
        };
        assert_eq!(
            (rate("IN_DELIVERY", "LANDED"), rate("READY", "WORKING")),
            (Some(10), Some(4))
        );
        assert!(squash(&f).contains("LANDED 10 last 24h"), "{f}");
        let v = view(&s);
        let working = v.machine.iter().find(|m| m.name == "READY").unwrap();
        assert!(
            working
                .edges
                .iter()
                .any(|e| e.to == "WORKING" && e.rate_1h == 4),
            "{:?}",
            working.edges
        );
    }

    #[test_id(tu8w24g)]
    #[test]
    fn an_unreadable_store_leaves_the_closed_counts_unknown_not_zero() {
        let url = "http://127.0.0.1:0".to_string();
        let err = closed_24h(&spira_otel::vlogs::Logs::new(&url).unwrap()).unwrap_err();
        assert!(err.contains("victorialogs-unreachable"), "{err}");
        let mut s = healthy();
        s.rows.push(row("sp-l0", "LANDED", s.now - 10));
        s.closed = None;
        s.errors.push(err);
        let v = view(&s);
        let landed = v.machine.iter().find(|m| m.name == "LANDED").unwrap();
        assert!(
            landed.unknown
                && v.landed_total.is_none()
                && v.dropped_24h.is_none()
                && v.superseded_24h.is_none()
        );
        assert!(v.flow.contains(&("LANDED/24h".to_string(), None)));
        assert_eq!(v.terminal, "SUPERSEDED ? · DROPPED ?");
        assert!(v
            .batch
            .iter()
            .find(|b| b.name == "LANDED")
            .is_some_and(|b| b.unknown));
        let pane = plain(&render(&v, 120));
        assert!(
            pane.contains("LANDED")
                && pane.contains("source failed")
                && pane.contains("victorialogs-unreachable"),
            "{pane}"
        );
    }

    #[test_id(tvblyjp)]
    #[test]
    fn repeated_refusals_are_listed_by_state_and_event_and_the_edges_use_the_graph() {
        let mut s = healthy();
        s.edges
            .push(refused("WORKING", "Claim", "double-claim", 14));
        s.edges
            .push(refused("CERTIFIED", "GateRed", "no legal exit", 3));
        s.edges.push(refused("READY", "Submit", "wrong state", 1));
        let f = squash(&machine_lines(&s).join("\n"));
        assert!(f.contains("Claim@WORKING 14 double-claim ●"), "{f}");
        assert!(f.contains("GateRed@CERTIFIED 3 no legal exit ●"), "{f}");
        assert!(
            f.contains("Submit@READY 1 wrong state\n") || f.ends_with("wrong state"),
            "{f}"
        );
        assert!(!f.contains("wrong state ●"), "{f}");
    }

    #[test_id(taa16tl)]
    #[test]
    fn skipped_for_conflict_is_counted_under_submitted() {
        let mut s = healthy();
        let mut r = row("sp-s", "SUBMITTED", 99_000);
        r.reason = Some("skipped: Conflict in round".into());
        s.rows.push(r);
        assert!(squash(&machine_lines(&s).join("\n")).contains("SUBMITTED 1 skipped: conflict 1"));
    }

    #[test_id(t30itoe)]
    #[test]
    fn the_listings_are_shortened_to_make_room() {
        let mut s = healthy();
        for i in 0..9 {
            s.rows.push(row(&format!("sp-n{i}"), "READY", i));
            s.rows.push(row(&format!("sp-k{i}"), "REWORK", i));
        }
        let f = plain(&render(&view(&s), 120));
        assert!(!f.contains("FLOW"), "{f}");
        let after = |head: &str| {
            f.lines()
                .skip_while(|l| !l.starts_with(head))
                .skip(1)
                .take_while(|l| l.starts_with("  "))
                .count()
        };
        assert!(
            after("NEXT") <= 5 && after("RECENT") <= 5 && after("REWORK") <= 4,
            "{f}"
        );
    }

    fn mender(batch: &str, suite: &str, state: &str, deadline: Option<i64>) -> MenderRow {
        MenderRow {
            batch_id: batch.into(),
            pass: 1,
            suite: suite.into(),
            state: state.into(),
            deadline,
        }
    }

    #[test_id(tk8b03z)]
    #[test]
    fn each_running_mender_is_listed_under_the_pass_with_its_deadline() {
        let mut s = snap(vec![]);
        s.menders = vec![
            mender("r-7", "test-b.sh", "MENDING", Some(100_000 + 240)),
            mender("r-7", "test-a.sh", "MENDING", Some(100_000 + 80)),
            mender("r-7", "test-w.sh", "WAITING", None),
            mender("r-7", "test-done.sh", "MENDED", Some(99_000)),
        ];
        let f = squash(&plain(&render(&view(&s), 120)));
        assert!(f.contains("MENDERS"), "{f}");
        let a = f
            .find("r-7 #1 test-a.sh deadline in 80s")
            .unwrap_or(usize::MAX);
        let b = f
            .find("r-7 #1 test-b.sh deadline in 4m")
            .unwrap_or(usize::MAX);
        assert!(a < b, "soonest deadline first: {f}");
        assert!(
            f.contains("1 failure(s) waiting for a mender")
                && !f.contains("test-done.sh")
                && !f.contains("●"),
            "{f}"
        );
    }

    #[test_id(tqbd7pv)]
    #[test]
    fn a_mender_past_its_deadline_is_a_red_dot_and_no_menders_is_no_section() {
        let mut s = snap(vec![]);
        s.menders = vec![mender("r-7", "test-a.sh", "MENDING", Some(100_000 - 30))];
        assert!(squash(&plain(&render(&view(&s), 120))).contains("test-a.sh OVERDUE 30s ●"));
        assert!(!plain(&render(&view(&snap(vec![])), 120)).contains("MENDERS"));
    }

    #[test_id(tv54gsd)]
    #[test]
    fn an_old_snapshot_file_without_the_machine_fields_still_loads() {
        let old = serde_json::json!({"now":1,"release":"","world":"","base":"","rows":[],"meta":{},"on_base":{},"ceiling":0,"tails":{},"errors":[]});
        let s: Snapshot = serde_json::from_value(old).unwrap();
        assert!(s.graph.is_empty() && s.dwell.is_empty());
    }

    #[test_id(t8dv95b)]
    #[test]
    fn a_published_failure_total_draws_no_failure_on_the_first_frame() {
        let old = serde_json::json!({"now":1,"release":"","world":"","base":"","rows":[],"meta":{},"on_base":{},"ceiling":0,"tails":{},"errors":[],"store_errors":[],"failures":2849});
        let s: Snapshot = serde_json::from_value(old).unwrap();
        let f = aged(s, 0, 2);
        let banner = plain(&render(&view(&f), 120));
        assert!(
            !banner.contains("2849") && !banner.contains("failing"),
            "{banner}"
        );
    }

    #[test_id(tvvtwea)]
    #[test]
    fn a_clean_gather_after_a_failed_one_draws_no_failure() {
        let last = Snapshot {
            failed: vec!["victorialogs: refused".into()],
            ..snap(vec![])
        };
        let mut new = snap(vec![]);
        carry_forward(&mut new, &last);
        assert!(!plain(&render(&view(&new), 120)).contains("failing"));
        let two = Snapshot {
            failed: vec![
                "spira-lc list: exit 124".into(),
                "victorialogs: refused".into(),
            ],
            ..snap(vec![])
        };
        let text = plain(&render(&view(&two), 120));
        assert!(
            text.contains("2 sources failing: spira-lc list: exit 124 (+1 more)"),
            "{text}"
        );
    }

    #[test_id(twcb85o)]
    #[test]
    fn a_server_row_without_the_repo_column_fails_and_null_is_no_repo() {
        let rows: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"bead_id":"sp-a","state":"READY","repo":"cubby"},{"bead_id":"sp-b","state":"READY","repo":"spira"},{"bead_id":"sp-c","state":"READY","repo":null},{"bead_id":"sp-d","state":"READY"}]"#,
        )
        .unwrap();
        let got: Vec<Result<String, String>> = rows.iter().map(repo_column).collect();
        assert_eq!(got[0], Ok("cubby".into()));
        assert_eq!(got[1], Ok("spira".into()));
        assert_eq!(got[2], Ok(String::new()));
        assert!(got[3].as_ref().unwrap_err().contains("sp-d"), "{got:?}");
        assert!(
            repo_tag("cubby").contains("cubby") && repo_tag(&got[2].clone().unwrap()).contains('?')
        );
    }

    #[test_id(t2ytwv0)]
    #[test]
    fn a_stored_row_without_repo_does_not_parse() {
        let row = serde_json::json!({"id":"sp-a","state":"READY","holder":null,"holds":[],"reason":null,"updated_at":1,"since":1,"lease_until":null});
        assert!(serde_json::from_value::<Row>(row).is_err());
    }

    const STATUS: &str = r#"[{"name":"source-disk","kind":"source","state":"waiting","requests":0,"how":null,"since":null,"observed_at":9},{"name":"worker-git","kind":"worker","state":"stopped","requests":0,"how":"worker-git exited: exit status: 3","since":1000000,"observed_at":9},{"name":"source-net","kind":"source","state":"running","requests":2,"how":null,"since":null,"observed_at":9}]"#;

    fn seen(reply: Result<String, String>) -> Snapshot {
        let mut s = Snapshot {
            now: 1_000 + 7_200,
            ..Default::default()
        };
        match stopped_programs(reply) {
            Ok(p) => s.programs_stopped = p,
            Err(e) => s.programs_error = Some(e),
        }
        s
    }

    #[test_id(tb7ws3k)]
    #[test]
    fn a_stuck_batcher_is_drawn_with_its_repository_and_whole_error_and_nothing_when_none_is() {
        let why = format!(
            "git fetch base: Unable to create '{}.lock'",
            "long/".repeat(60)
        );
        let reply =
            serde_json::json!({ "rev": 1, "conditions": [{ "key": "repo-a", "message": why }] });
        let mut s = Snapshot {
            batcher_stuck: Some(stuck_batchers(&reply.to_string()).unwrap()),
            ..Default::default()
        };
        let drawn = render(&view(&s), 80).join("\n");
        assert!(
            drawn.contains("BATCHER STUCK") && drawn.contains("repo-a"),
            "{drawn}"
        );
        assert!(drawn.matches("long/").count() >= 55, "{drawn}");
        assert_eq!(
            wrap(&why, 40).concat().matches('/').count(),
            why.matches('/').count()
        );
        s.batcher_stuck = Some(stuck_batchers(r#"{"conditions":[]}"#).unwrap());
        assert!(!render(&view(&s), 80).join("\n").contains("BATCHER STUCK"));
        assert!(stuck_batchers("{}").is_err());
    }

    #[test_id(t3xg71l)]
    #[test]
    fn the_view_names_a_stopped_program_and_since_when_and_adds_no_line_when_none_is_stopped() {
        let v = view(&seen(Ok(STATUS.into())));
        assert_eq!(v.programs.lines.len(), 1, "{:?}", v.programs.lines);
        let line = &v.programs.lines[0];
        assert!(
            line.contains("worker-git")
                && line.contains("2h ago")
                && line.contains("exit status: 3"),
            "{line}"
        );
        assert!(view(&seen(Ok("[]".into()))).programs.lines.is_empty());
    }

    #[test_id(teowl9l)]
    #[test]
    fn the_view_says_the_programs_are_unknown_when_the_status_cannot_be_read() {
        for bad in [
            Err("the scheduler is not answering".to_string()),
            Ok("not json".to_string()),
        ] {
            let v = view(&seen(bad));
            assert_eq!(v.programs.lines.len(), 1);
            assert!(
                v.programs.lines[0].contains("unknown"),
                "{:?}",
                v.programs.lines
            );
        }
    }

    #[test_id(t3intkj)]
    #[test]
    fn the_lifecycle_view_carries_the_incoming_hold_text_the_probe_composed() {
        let seg = "\u{2699} incoming held \u{b7} 3 (by ryan, since 2026-12-07 18:15Z, review by 2026-12-14) \u{b7} idle";
        let snap = crate::health::model::Snapshot::parse(&format!("SP_INFLIGHT_SEG='{seg}'\n"));
        let view = Inflight::from_cockpit_env(&snap);
        assert_eq!(view.seg, seg);
        assert!(!view.seg.contains('?'));
    }

    fn bias_snapshot(bias: bool) -> Snapshot {
        let mut s = snap(vec![
            row("sp-rest", "READY", 10),
            row("sp-b", "READY", 20),
            row("sp-a", "READY", 30),
        ]);
        for (id, p) in [("sp-rest", 1), ("sp-b", 2), ("sp-a", 3)] {
            s.meta.insert(
                id.into(),
                Meta {
                    priority: Some(p),
                    ..Default::default()
                },
            );
        }
        let bead = |id: &str, label: &str| serde_json::json!({"content": {"id": id, "priority": 2, "labels": [label]}});
        let answer = serde_json::json!({
            "bias": {"rules": ["label:a", "label:b"], "set_by": "ryan", "set_at": 99_000},
            "beads": [bead("sp-rest", "x"), bead("sp-b", "b"), bead("sp-a", "a")],
        });
        if bias {
            s.bias = crate::biasview::BiasRead::from_claimable(
                &answer.to_string(),
                &spira_claim::store::RepairLabels::answering(|| Ok(vec![])),
            )
            .unwrap();
        }
        s
    }

    fn next_ids(frame: &str) -> Vec<&str> {
        frame
            .lines()
            .skip_while(|l| !l.starts_with("NEXT"))
            .skip(1)
            .take_while(|l| l.starts_with("  "))
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect()
    }

    #[test_id(tgl0yjg)]
    #[test]
    fn a_bias_orders_next_by_group_and_names_itself_under_now() {
        let frame = plain(&render(&view(&bias_snapshot(true)), 120));
        let lines: Vec<&str> = frame.lines().collect();
        let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
        assert!(at("bias: label:a › label:b › rest") > at("NOW"), "{frame}");
        assert!(at("bias: label:a › label:b › rest") < at("NEXT"), "{frame}");
        assert!(lines[at("bias:")].contains("ryan"), "{frame}");
        assert!(lines[at("NEXT")].contains("then group (label:a › label:b › rest)"));
        assert_eq!(next_ids(&frame), ["sp-a", "sp-b", "sp-rest"], "{frame}");
    }

    #[test_id(t3a0tbd)]
    #[test]
    fn with_no_bias_next_is_in_priority_order_under_todays_caption_and_no_bias_line() {
        let frame = plain(&render(&view(&bias_snapshot(false)), 120));
        assert!(!frame.contains("bias"), "{frame}");
        assert!(frame.contains("(claim order: express, REWORK, then priority)"));
        assert_eq!(next_ids(&frame), ["sp-rest", "sp-b", "sp-a"], "{frame}");
    }
}

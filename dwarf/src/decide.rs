//! The pure decisions (DESIGN.md §4): each was a lib.sh function dwarf.sh called with
//! gathered inputs, each is now a Rust function with its table as a test.

use crate::bd;
use spira_config::nonwork;

/// `world_stop_decide`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldStop {
    None,
    Refuse,
    Stop,
}

pub fn world_stop(has_label: bool, live: &str, skip: bool) -> WorldStop {
    if !has_label {
        WorldStop::None
    } else if !live.is_empty() && !skip {
        WorldStop::Refuse
    } else {
        WorldStop::Stop
    }
}

/// `hb_tick`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HbTick {
    Ok,
    Renew,
    Lapse,
    Thrash,
}

/// Trace growth renews unconditionally; only a still trace can lapse; only a trace that
/// neither grew nor lapsed can thrash. A harness wait renews ahead of both. A fuse that is not a plain integer never trips.
#[allow(clippy::too_many_arguments)]
pub fn hb_tick(
    prev_mtime: i64,
    cur_mtime: i64,
    now: i64,
    deadline: i64,
    waiting: bool,
    fuse: &str,
    wall_min: i64,
    session_start: i64,
) -> HbTick {
    if waiting || cur_mtime != prev_mtime {
        return HbTick::Renew;
    }
    if now >= deadline {
        return HbTick::Lapse;
    }
    let dsess = (now - session_start) / 60;
    if let Ok(f) = fuse.parse::<i64>() {
        if !fuse.is_empty()
            && fuse.chars().all(|c| c.is_ascii_digit())
            && f >= wall_min
            && dsess >= wall_min
        {
            return HbTick::Thrash;
        }
    }
    HbTick::Ok
}

/// `dwarf_disposition`'s note keys (DESIGN.md §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKey {
    SentBack,
    Capacity,
    Slain,
    ThrashCharged,
    Thrash,
    Lapsed,
    DecisionBlocked,
    Timeout,
    Requeue,
    OperatorWait,
    Submitted,
    YieldHeadless,
    PreSession,
    ActivationStopped,
    HarnessRed,
    LeaseRefused,
    ResultPending,
    Unlanded,
    NoProgress,
    NotJudged,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispositionIn {
    pub sent_back: bool,
    /// bd status at teardown (`?` when unreadable).
    pub status: String,
    pub capacity: bool,
    pub slain: bool,
    pub thrash: bool,
    pub thrash_charged: bool,
    pub lapsed: bool,
    pub decision_blocked: bool,
    pub session_rc: i32,
    pub committed: bool,
    pub requeue_cause: Option<String>,
    pub operator_wait: bool,
    pub yield_headless: bool,
    pub session_started: bool,
    /// The release whose activation ran while this run lived.
    pub activation: Option<String>,
    pub harness_red: bool,
    pub lease_refused: bool,
    /// The session's completed result awaits its sync: the attempt is pending, nothing is released.
    pub result_pending: bool,
    pub outcome: Option<String>,
    pub submitted: bool,
    /// Did THIS session's own turn move the branch tip (sp-1zxru-2)? Distinct from
    /// `committed` (a commit naming this bead ANYWHERE in the window — the right question
    /// for the close/SOP/groom/eviction checks, the wrong one here): a branch an earlier
    /// session already moved reads `committed` forever, so the Unlanded/NoProgress split
    /// needs its own, narrower answer or a bead resumed enough times after a single real
    /// commit never again sees a no-progress exit (sp-iku03, sp-al5ng).
    pub tip_moved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disposition {
    pub ledger_status: String,
    pub charge: bool,
    pub requeue_cause: Option<String>,
    pub note: NoteKey,
}

fn d(status: &str, charge: bool, cause: Option<&str>, note: NoteKey) -> Disposition {
    Disposition {
        ledger_status: status.to_string(),
        charge,
        requeue_cause: cause.map(|s| s.to_string()),
        note,
    }
}

/// The ledger status of a run a release activation stopped before its session started.
pub const ACTIVATION_STOPPED: &str = "activation-stopped";

/// Whether a `done` line says a release activation stopped the run: it is neither a failure
/// of the item nor a recovery from one, so no streak counts it or ends on it.
pub fn stopped_by_activation(line: &str) -> bool {
    line.contains(&format!(" status={ACTIVATION_STOPPED} "))
}

/// `outcome_charges`: only a session that ran to its own end (`unlanded`) may charge —
/// and even then, only once [`disposition`] also finds a commit (see [`NoteKey::NoProgress`]).
pub fn outcome_charges(outcome: &str) -> bool {
    outcome == CHARGING_OUTCOME
}

/// The one outcome that charges; census reads it to rank only `unjudged-<it>` among the
/// `unjudged-*` causes, every other of which `disposition` declares free.
pub const CHARGING_OUTCOME: &str = "unlanded";

/// The exempt requeue cause an `unlanded`-but-uncommitted exit writes (sp-1zxru):
/// `events::is_legacy_exempt` reads the `unjudged-` prefix the same way every other
/// never-judged disposition's cause already does, so this return is never counted toward
/// the poison threshold and CHECK 4 never files its "N attempts" ask over it.
pub const NO_PROGRESS_CAUSE: &str = "unjudged-no-progress";

/// Did THIS session's own turn move the branch tip (sp-1zxru-2)? Both reads are full
/// hashes; `""` (never read) and `"?"` (the git read failed) are both "cannot tell", which
/// this treats as NOT moved — fail closed toward the hold, not toward silently resuming
/// through a signal that never answered the question. A branch an earlier session already
/// advanced, with nothing added since, answers `false` here even though a commit naming
/// the bead sits on it somewhere — that is exactly the case `committed` (`verdict_committed`)
/// cannot distinguish from real progress this session made (sp-iku03, sp-al5ng).
pub fn tip_moved(start: &str, now: &str) -> bool {
    !start.is_empty() && start != "?" && !now.is_empty() && now != "?" && start != now
}

/// A fact about a running session that is published once: an age reached, in minutes, or that
/// it outlived its item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Age(i64),
    Lingering,
}

/// The dwarf's own ages, each published under `session/<bead>/age/`.
const SESSION_AGES_MIN: [i64; 3] = [15, 30, 60];

/// The marks a session has reached by `now` and not yet `published`.
pub fn session_marks(
    started_at: i64,
    now: i64,
    published: &[Mark],
    left_working_at: Option<i64>,
    linger_s: i64,
) -> Vec<Mark> {
    let ages = SESSION_AGES_MIN
        .iter()
        .filter(|&&m| now - started_at >= m * 60)
        .map(|&m| Mark::Age(m));
    let lingering = left_working_at
        .filter(|&left| now - left >= linger_s)
        .map(|_| Mark::Lingering);
    ages.chain(lingering)
        .filter(|m| !published.contains(m))
        .collect()
}

/// The row's state and reason once a refused renewal shows the bead claimable again.
pub fn sent_back(row: Option<&spira_store::lc_state::Row>, renew_refused: bool) -> Option<String> {
    let row = row.filter(|r| renew_refused && r.claimable())?;
    Some(
        match row.disposition_note.as_deref().filter(|n| !n.is_empty()) {
            Some(n) => format!("{} {n}", row.state),
            None => row.state.clone(),
        },
    )
}

pub fn disposition(i: &DispositionIn) -> Disposition {
    use NoteKey::*;
    let status = if i.status.is_empty() {
        "?"
    } else {
        i.status.as_str()
    };
    if i.sent_back {
        return d("sent-back", false, None, SentBack);
    }
    if i.result_pending {
        return d("result-pending", false, None, ResultPending);
    }
    if i.capacity {
        return d("capacity", false, Some("unjudged-capacity"), Capacity);
    }
    if i.slain {
        return d("slain", false, Some("unjudged-slain"), Slain);
    }
    if i.harness_red {
        return d(
            "harness-red",
            false,
            Some("unjudged-harness-red"),
            HarnessRed,
        );
    }
    if i.lease_refused {
        return d(
            "lease-refused",
            false,
            Some("unjudged-lease-refused"),
            LeaseRefused,
        );
    }
    if i.thrash {
        return if i.thrash_charged {
            d(
                "requeue-thrash-charged",
                true,
                Some("thrash-stale"),
                ThrashCharged,
            )
        } else {
            d("requeue-thrash", false, Some("thrash"), Thrash)
        };
    }
    if i.lapsed {
        return d("lapsed", true, None, Lapsed);
    }
    if i.decision_blocked {
        return d(
            "decision-blocked",
            false,
            Some("unjudged-decision-blocked"),
            DecisionBlocked,
        );
    }
    if i.session_rc == 124 && !i.committed {
        return d("timeout", false, Some("unjudged-timeout"), Timeout);
    }
    if let Some(c) = i
        .requeue_cause
        .as_deref()
        .filter(|c| !c.is_empty() && *c != "-")
    {
        return Disposition {
            ledger_status: format!("requeue-{c}"),
            charge: false,
            requeue_cause: Some(c.to_string()),
            note: Requeue,
        };
    }
    if i.operator_wait {
        return d(
            "operator-wait",
            false,
            Some("unjudged-operator-wait"),
            OperatorWait,
        );
    }
    if i.submitted {
        return d("submitted", false, None, Submitted);
    }
    if i.yield_headless {
        return d("yield-headless", true, None, YieldHeadless);
    }
    if !i.session_started {
        if i.activation.is_some() {
            return d(
                ACTIVATION_STOPPED,
                false,
                Some("unjudged-activation"),
                ActivationStopped,
            );
        }
        return d("pre-session", true, None, PreSession);
    }
    let outcome = i.outcome.clone().filter(|o| o != "-").unwrap_or_default();
    if outcome_charges(&outcome) {
        // sp-1zxru-2: THIS session's own tip movement, not `committed` (which answers
        // "is there a commit for this bead anywhere in the window" — true forever once any
        // session ever commits, even if every session since has moved nothing).
        if i.tip_moved {
            d(status, true, None, Unlanded)
        } else {
            // sp-1zxru: the session ran to its own end and left the bead in_progress, but
            // nothing it did moved the branch — no new commit naming this bead. That is
            // the no-progress exit (law-attempts-count-the-harness: a retry that cannot
            // change an input is the harness's loop, not the work's failure), not a
            // judged attempt. teardown.rs holds it for a backoff instead of resuming it.
            d(status, false, Some(NO_PROGRESS_CAUSE), NoProgress)
        }
    } else {
        Disposition {
            ledger_status: status.to_string(),
            charge: false,
            requeue_cause: Some(format!("unjudged-{outcome}")),
            note: NotJudged,
        }
    }
}

/// A restricted session handed its bead on by `work submit`: the row stands SUBMITTED. The
/// close guards (prod-dirty, close-reason, groom escalation) judge this hand-on as they judge an
/// unrestricted close; without it they never ran, since every session is restricted.
pub fn builder_submitted(restricted: bool, row: Option<&spira_store::lc_state::Row>) -> bool {
    restricted && row.is_some_and(|r| r.state == "SUBMITTED")
}

/// The status word the dwarf ledger has always recorded (`done … status=<word>`), from the
/// lifecycle row: `?` when there is none.
pub fn ledger_word(row: Option<&spira_store::lc_state::Row>) -> &'static str {
    match row {
        None => "?",
        Some(r) if r.working() => "in_progress",
        Some(r) if r.claimable() => "open",
        Some(r) if r.past_builder() => "closed",
        Some(_) => "?",
    }
}

/// The ids a bead's `blocks` edges point at, from its row: what the teardown reads next.
pub fn blocks_targets(row_json: &str) -> Vec<String> {
    let Some(row) = bd::first_row(row_json) else {
        return vec![];
    };
    row.dependencies
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|d| d.kind() == Some("blocks"))
        .filter_map(|d| d.depends_on_id.clone())
        .filter(|i| !i.is_empty())
        .collect()
}

/// Does the bead carry an open, ask-labelled `blocks` dependency? (the teardown's
/// decision_blocked input). `row_json` is the bead's row, `targets_json` the rows of the
/// beads its `blocks` edges point at. Unparseable or empty input fails closed — not blocked,
/// proceeds (sp-eq8a4.2.1).
///
/// A RELATES-TO EDGE IS NOT A BLOCKER (sp-dvsqc): mail wires a non-decision cited bead's ask
/// via `dep relate`, type "relates-to", not "blocks".
///
/// THIS BEAD'S OWN gh-closeout ASK IS NOT ITS OWN BLOCKER (sp-2a4hd): a "Close GitHub issue
/// ... for bead <id>" ask targeting this same bead is excluded, or a reopened bead would
/// decision-block on the ask it is itself waiting to close.
pub fn open_ask_blocker(
    row_json: &str,
    targets_json: &str,
    bead_id: &str,
    ask_label: &str,
) -> bool {
    let Some(row) = bd::first_row(row_json) else {
        return false;
    };
    let Ok(serde_json::Value::Array(targets)) =
        serde_json::from_str::<serde_json::Value>(targets_json.trim())
    else {
        return false;
    };
    let close_sfx = (!bead_id.is_empty()).then(|| format!(" for bead {bead_id}"));
    row.dependencies
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|d| d.kind() == Some("blocks"))
        .any(|d| {
            let Some(t) = targets
                .iter()
                .filter_map(|t| serde_json::from_value::<bd::BeadRow>(t.clone()).ok())
                .find(|t| Some(t.id.as_str()) == d.depends_on_id.as_deref())
            else {
                return false;
            };
            // An ask is not a work bead: bd's status is its only state (spira_config::nonwork).
            let open = !nonwork::is_closed(nonwork::Kind::Ask, t.status.as_deref().unwrap_or(""));
            let has_ask = t.has_label(ask_label);
            let title = t.title.as_deref().unwrap_or("");
            let own_closeout = close_sfx
                .as_deref()
                .is_some_and(|sfx| title.contains("Close GitHub issue ") && title.contains(sfx));
            open && has_ask && !own_closeout
        })
}

/// `session_outcome`'s classification over an already-extracted trace segment (lib.sh's
/// "WHAT ENDED THIS SESSION" doc). `None` means the trace file itself is missing or
/// unreadable — `unknown`, never guessed at as a verdict about the work
/// (law-absence-needs-a-positive-control).
///
/// Deterministic and cheap: the presence of one tool call and of a terminal `result` record
/// answers the whole question. Only `unlanded` may charge an attempt (`outcome_charges`).
pub fn session_outcome(segment: Option<&str>) -> &'static str {
    let Some(seg) = segment else { return "unknown" };
    if !seg.lines().any(|l| l.starts_with('{')) {
        return "refused";
    }
    let acted = seg.lines().any(|l| l.contains("\"type\":\"tool_use\""));
    let last = seg.lines().rfind(|l| l.contains("\"type\":\"result\""));
    match last {
        None => {
            if acted {
                "killed"
            } else {
                "refused"
            }
        }
        Some(l) if l.contains("\"api_error_status\":null") => {
            if acted {
                "unlanded"
            } else {
                "refused"
            }
        }
        Some(l) if l.contains("\"api_error_status\"") || l.contains("\"error\":\"rate_limit\"") => {
            "refused"
        }
        Some(_) => {
            if acted {
                "unlanded"
            } else {
                "refused"
            }
        }
    }
}

/// `session_yield_headless`: did the session's last turn end waiting for a background task
/// notification with no channel for the wakeup to arrive on (headless has none)? Two ways
/// in: the model's own closing prose says so, OR the trace shows a tool call the harness
/// moved to the background with no later `tool_result` for that same `tool_use_id` (sp-47d49
/// — most sessions cut off this way just end their turn on unrelated text).
pub fn session_yield_headless(segment: &str) -> bool {
    const PATTERNS: &[&str] = &[
        r"background task notification",
        r"background.{0,30}(wait|waiting|woken|wake|notification)",
        r"(wait|waiting).{0,40}background.{0,30}task",
        r"will be woken",
        r"run_in_background",
    ];
    let backgrounded = regex::Regex::new(r"(?i)moved to the background").unwrap();
    let mut last_text = String::new();
    let mut pending: std::collections::BTreeMap<String, bool> = std::collections::BTreeMap::new();
    for line in segment.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(e) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let etype = e.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let content: Vec<serde_json::Value> = e
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        match etype {
            "assistant" => {
                for c in &content {
                    match c.get("type").and_then(|t| t.as_str()) {
                        Some("text") => {
                            if let Some(t) = c.get("text").and_then(|t| t.as_str()) {
                                if !t.trim().is_empty() {
                                    last_text = t.to_string();
                                }
                            }
                        }
                        Some("tool_use") => {
                            if let (Some(id), Some(input)) =
                                (c.get("id").and_then(|i| i.as_str()), c.get("input"))
                            {
                                if truthy(input.get("run_in_background")) {
                                    pending.insert(id.to_string(), true);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                for c in &content {
                    if c.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
                        continue;
                    }
                    let Some(tid) = c.get("tool_use_id").and_then(|t| t.as_str()) else {
                        continue;
                    };
                    let text = match c.get("content") {
                        Some(serde_json::Value::String(s)) => s.clone(),
                        Some(v) => v.to_string(),
                        None => "null".to_string(),
                    };
                    if backgrounded.is_match(&text) {
                        pending.insert(tid.to_string(), true);
                    } else {
                        pending.remove(tid);
                    }
                }
            }
            _ => {}
        }
    }
    if !pending.is_empty() {
        return true;
    }
    if last_text.is_empty() {
        return false;
    }
    PATTERNS.iter().any(|p| {
        regex::Regex::new(&format!("(?is){p}"))
            .unwrap()
            .is_match(&last_text)
    })
}

/// The session's own last word (sp-1zxru): the last non-empty assistant text block in the
/// trace segment, trimmed. Used only to label a no-progress exit with the dwarf's own
/// one-line reason — never to decide anything (that stays [`session_outcome`]'s).
/// `None` for a segment with no readable assistant text at all (missing trace, pure tool
/// noise, or nothing parses).
pub fn last_assistant_text(segment: Option<&str>) -> Option<String> {
    let seg = segment?;
    let mut last = String::new();
    for line in seg.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(e) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if e.get("type").and_then(|t| t.as_str()) != Some("assistant") {
            continue;
        }
        let content: Vec<serde_json::Value> = e
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        for c in &content {
            if c.get("type").and_then(|t| t.as_str()) == Some("text") {
                if let Some(t) = c.get("text").and_then(|t| t.as_str()) {
                    if !t.trim().is_empty() {
                        last = t.trim().to_string();
                    }
                }
            }
        }
    }
    (!last.is_empty()).then_some(last)
}

/// The no-progress backoff window (sp-1zxru): starts at 30 minutes and doubles with every
/// consecutive no-progress exit the streak counts for the same own work ([`thrash_streak_bump`
/// in counters.rs] drives the streak; this is pure arithmetic over its result, capped at
/// 2^6 so a runaway streak before the poison cap still returns a plain number). The caller
/// stops calling this at all once the streak reaches `SPIRA_THRASH_STREAK_CAP` — see
/// teardown.rs's `NoteKey::NoProgress`.
pub fn no_progress_backoff_minutes(streak: i64) -> i64 {
    let shift = streak.saturating_sub(1).clamp(0, 6) as u32;
    30i64 << shift
}

/// Python truthiness over a JSON value (`None`/`false`/`0`/`""`/`[]`/`{}` are the only falsy
/// shapes) — `run_in_background`'s own test in the original lib.sh helper.
fn truthy(v: Option<&serde_json::Value>) -> bool {
    match v {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(serde_json::Value::String(s)) => !s.is_empty(),
        Some(serde_json::Value::Array(a)) => !a.is_empty(),
        Some(serde_json::Value::Object(o)) => !o.is_empty(),
    }
}

/// `rapid_recur_streak <threshold>`: the count of trailing `done` lines (already
/// grep/tail-limited by the caller to one bead's last `<threshold>`) whose `wall_s` reads
/// `?` or under 10 seconds, reset to 0 by any line that does not.
pub fn rapid_recur_streak(lines: &[&str]) -> i64 {
    let re = regex::Regex::new(r"wall_s=(\?|[0-9.]+)").unwrap();
    let mut count = 0i64;
    for line in lines.iter().filter(|l| !stopped_by_activation(l)) {
        match re.captures(line) {
            Some(m) if &m[1] == "?" || m[1].parse::<f64>().is_ok_and(|f| f < 10.0) => count += 1,
            _ => count = 0,
        }
    }
    count
}

/// The count of trailing `done` lines carrying `status=harness-red`, reset to 0 by any other
/// line. Wall time plays no part: a start that works for minutes before failing still streaks.
pub fn harness_red_streak(lines: &[&str]) -> i64 {
    let mut count = 0i64;
    for line in lines.iter().filter(|l| !stopped_by_activation(l)) {
        if line.contains(" status=harness-red ") {
            count += 1;
        } else {
            count = 0;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    #[test_id(tk0hs47)]
    #[test]
    fn a_result_pending_is_neither_a_release_nor_a_charge_whatever_else_the_row_reads() {
        let i = DispositionIn {
            result_pending: true,
            submitted: true,
            session_rc: 1,
            status: "SUBMITTED".into(),
            ..Default::default()
        };
        assert_eq!(
            disposition(&i),
            d("result-pending", false, None, NoteKey::ResultPending)
        );
    }

    #[test_id(t6s7du3)]
    #[test]
    fn a_session_under_fifteen_minutes_old_has_no_marks() {
        for now in [1000, 1000 + 14 * 60, 1000 + 15 * 60 - 1] {
            assert_eq!(session_marks(1000, now, &[], None, 300), [], "now={now}");
        }
    }

    #[test_id(tac1zgo)]
    #[test]
    fn the_fifteen_minute_mark_is_alone_at_fifteen_minutes() {
        assert_eq!(
            session_marks(1000, 1000 + 900, &[], None, 300),
            [Mark::Age(15)]
        );
    }

    #[test_id(t8we2vk)]
    #[test]
    fn a_published_mark_is_not_repeated_and_a_late_beat_returns_every_mark_it_passed() {
        assert_eq!(session_marks(0, 901, &[Mark::Age(15)], None, 300), []);
        assert_eq!(
            session_marks(0, 7200, &[], None, 300),
            [Mark::Age(15), Mark::Age(30), Mark::Age(60)]
        );
        assert_eq!(
            session_marks(0, 7200, &[Mark::Age(15), Mark::Age(60)], None, 300),
            [Mark::Age(30)]
        );
        assert_eq!(
            session_marks(
                0,
                7200,
                &[Mark::Age(15), Mark::Age(30), Mark::Age(60), Mark::Lingering],
                Some(10),
                300
            ),
            []
        );
    }

    #[test_id(t3c5g8d)]
    #[test]
    fn lingering_comes_the_configured_time_after_the_item_left_working_and_not_before() {
        assert_eq!(session_marks(0, 399, &[], Some(100), 300), []);
        assert_eq!(
            session_marks(0, 400, &[], Some(100), 300),
            [Mark::Lingering]
        );
        assert_eq!(
            session_marks(0, 400, &[Mark::Lingering], Some(100), 300),
            []
        );
        assert_eq!(session_marks(0, 400, &[], Some(100), 301), []);
        assert_eq!(session_marks(0, 400, &[], None, 300), []);
    }

    #[test_id(t9b7mqc)]
    #[test]
    fn harness_red_streak_table() {
        let done = |status: &str, wall: &str| {
            format!(
                "2026-11-18T09:38:46Z done pilgrim sp-a rc=1 status={status} wall_s={wall} api_s=1"
            )
        };
        let (r, u, q) = (
            done("harness-red", "342"),
            done("unlanded", "342"),
            done("harness-red", "2"),
        );
        assert_eq!(harness_red_streak(&[&r, &r, &r]), 3, "wall_s plays no part");
        assert_eq!(
            harness_red_streak(&[&r, &u, &r]),
            1,
            "another status resets the count"
        );
        assert_eq!(harness_red_streak(&[&r, &r, &u]), 0);
        assert_eq!(harness_red_streak(&[&q, &r]), 2);
        assert_eq!(harness_red_streak(&[]), 0);
    }

    #[test_id(tb29hhz)]
    #[test]
    fn deadline_kills_with_harness_wall_do_not_streak() {
        let line = |f: &crate::ledger::SessionFields| {
            format!(
                "2026-10-28T10:49:05Z done mender sp-x rc=124 status=in_progress {}",
                f.render()
            )
        };
        let lines = |wall: Option<i64>| {
            let mut f = crate::ledger::SessionFields::default();
            f.fill_wall(wall);
            let l = line(&f);
            vec![l.clone(), l.clone(), l]
        };
        let killed = lines(Some(430));
        let refs: Vec<&str> = killed.iter().map(String::as_str).collect();
        assert_eq!(
            rapid_recur_streak(&refs),
            0,
            "three seven-minute deadline kills are not a setup loop"
        );
        let setup = lines(None);
        let refs: Vec<&str> = setup.iter().map(String::as_str).collect();
        assert_eq!(rapid_recur_streak(&refs), 3, "no wall known still streaks");
        let mut f = crate::ledger::SessionFields {
            wall_s: Some(2),
            ..Default::default()
        };
        f.fill_wall(Some(430));
        assert_eq!(
            f.wall_s,
            Some(2),
            "a reported wall time is never overwritten"
        );
    }

    #[test_id(tljuc5i)]
    #[test]
    fn a_restricted_submission_is_judged_by_the_close_guards() {
        let row = |st: &str| spira_store::lc_state::Row {
            bead_id: "sp-x".into(),
            state: st.into(),
            ..Default::default()
        };
        // Every session is restricted: its hand-on is SUBMITTED, never a bd close.
        assert!(builder_submitted(true, Some(&row("SUBMITTED"))));
        assert!(!builder_submitted(true, Some(&row("WORKING"))));
        assert!(!builder_submitted(true, Some(&row("REWORK"))));
        assert!(!builder_submitted(true, None));
        // An unrestricted session is judged by its close, not here.
        assert!(!builder_submitted(false, Some(&row("SUBMITTED"))));
    }

    use super::*;

    #[test_id(t8tz8au)]
    #[test]
    fn world_stop_table() {
        assert_eq!(world_stop(false, "dwarf-x", false), WorldStop::None);
        assert_eq!(world_stop(true, "dwarf-x", false), WorldStop::Refuse);
        assert_eq!(world_stop(true, "dwarf-x", true), WorldStop::Stop);
        assert_eq!(world_stop(true, "", false), WorldStop::Stop);
    }

    // covers: UC-dwarf-execution-09
    #[test_id(tqg5khp)]
    #[test]
    fn the_thrash_wall_trips_only_when_the_fuse_and_the_session_age_both_clear_it() {
        let now = 1_000_000;
        let thrash = |fuse: &str, age_min: i64| {
            hb_tick(1, 1, now, now + 600, false, fuse, 20, now - age_min * 60)
        };
        assert_eq!(thrash("20", 20), HbTick::Thrash, "both at the wall");
        assert_eq!(
            thrash("19", 90),
            HbTick::Ok,
            "an old session with a fresh fuse"
        );
        assert_eq!(
            thrash("90", 19),
            HbTick::Ok,
            "an old fuse in a young session"
        );
        for unknown in ["?", "gate", "", "-5", "+30"] {
            assert_eq!(
                thrash(unknown, 90),
                HbTick::Ok,
                "fuse {unknown:?} is not a number of minutes"
            );
        }
    }

    #[test_id(t525kuq)]
    #[test]
    fn hb_tick_table() {
        let t0 = 1_000_000;
        assert_eq!(
            hb_tick(1, 2, t0, t0 + 600, false, "0", 20, t0),
            HbTick::Renew
        );
        assert_eq!(
            hb_tick(1, 2, t0 + 700, t0, false, "99", 20, t0 - 9999),
            HbTick::Renew,
            "grew, deadline past, fuse past wall → still renew"
        );
        assert_eq!(hb_tick(1, 1, t0, t0 + 10, false, "0", 20, t0), HbTick::Ok);
        assert_eq!(
            hb_tick(1, 1, t0 + 700, t0 + 10, true, "99", 20, t0 - 9999),
            HbTick::Renew,
            "waiting on a harness slot: past the deadline, still trace → renew"
        );
        assert_eq!(
            hb_tick(1, 1, t0 + 10, t0 + 10, false, "0", 20, t0),
            HbTick::Lapse,
            "now at the deadline"
        );
        assert_eq!(
            hb_tick(1, 1, t0 + 11, t0 + 10, false, "0", 20, t0),
            HbTick::Lapse
        );
        assert_eq!(
            hb_tick(1, 1, t0, t0 - 1, false, "99", 20, t0 - 9999),
            HbTick::Lapse,
            "lapse wins over thrash"
        );
        let start = t0 - 20 * 60;
        assert_eq!(
            hb_tick(1, 1, t0, t0 + 600, false, "20", 20, start),
            HbTick::Thrash
        );
        assert_eq!(
            hb_tick(1, 1, t0, t0 + 600, false, "20", 20, t0 - 19 * 60),
            HbTick::Ok,
            "session just under the wall"
        );
        assert_eq!(
            hb_tick(1, 1, t0, t0 + 600, false, "5", 20, t0 - 30 * 60),
            HbTick::Ok,
            "fuse below the wall"
        );
        assert_eq!(
            hb_tick(1, 1, t0, t0 + 600, false, "?", 20, t0 - 30 * 60),
            HbTick::Ok,
            "probe failed never trips"
        );
        assert_eq!(
            hb_tick(1, 1, t0, t0 + 600, false, "gate", 20, t0 - 30 * 60),
            HbTick::Ok
        );
        assert_eq!(
            hb_tick(1, 1, t0, t0 + 600, false, "43", 20, t0),
            HbTick::Ok,
            "old fuse, fresh session"
        );
        assert_eq!(
            hb_tick(1, 1, t0, t0 + 600, false, "43", 20, t0 - 21 * 60),
            HbTick::Thrash
        );
    }

    fn base() -> DispositionIn {
        DispositionIn {
            status: "open".into(),
            session_started: true,
            outcome: Some("unlanded".into()),
            ..Default::default()
        }
    }

    // test-dwarf-disposition.sh: one row per precedence level, and precedence itself.
    #[test_id(tj19lhb)]
    #[test]
    fn disposition_table() {
        let mut i = base();
        assert_eq!(
            disposition(&i),
            d("open", false, Some(NO_PROGRESS_CAUSE), NoteKey::NoProgress),
            "unlanded with no commit is a no-progress exit, not charged (sp-1zxru)"
        );
        i.committed = true; // ambient: a commit exists somewhere in the window, but not from THIS session
        assert_eq!(disposition(&i), d("open", false, Some(NO_PROGRESS_CAUSE), NoteKey::NoProgress), "sp-1zxru-2: committed alone (an earlier session's work) is still no-progress — tip_moved is the question, not committed");
        i.tip_moved = true;
        assert_eq!(
            disposition(&i),
            d("open", true, None, NoteKey::Unlanded),
            "a real failed attempt — THIS session moved the tip, still open — still counts"
        );
        i.committed = false;
        i.tip_moved = false;
        i.outcome = Some("killed".into());
        assert_eq!(
            disposition(&i),
            d("open", false, Some("unjudged-killed"), NoteKey::NotJudged)
        );
        i.session_started = false;
        assert_eq!(
            disposition(&i),
            d("pre-session", true, None, NoteKey::PreSession)
        );
        i.harness_red = true;
        assert_eq!(
            disposition(&i),
            d(
                "harness-red",
                false,
                Some("unjudged-harness-red"),
                NoteKey::HarnessRed
            ),
            "a session the harness could not start is not an attempt"
        );
        i.harness_red = false;
        i.yield_headless = true;
        assert_eq!(disposition(&i).note, NoteKey::YieldHeadless);
        i.submitted = true;
        assert_eq!(
            disposition(&i),
            d("submitted", false, None, NoteKey::Submitted)
        );
        i.operator_wait = true;
        assert_eq!(disposition(&i).note, NoteKey::OperatorWait);
        i.requeue_cause = Some("rebase-conflict".into());
        assert_eq!(
            disposition(&i),
            d(
                "requeue-rebase-conflict",
                false,
                Some("rebase-conflict"),
                NoteKey::Requeue
            )
        );
        i.session_rc = 124;
        assert_eq!(disposition(&i).note, NoteKey::Timeout);
        i.committed = true;
        assert_eq!(
            disposition(&i).note,
            NoteKey::Requeue,
            "a timeout with work committed is not a timeout"
        );
        i.decision_blocked = true;
        assert_eq!(disposition(&i).note, NoteKey::DecisionBlocked);
        i.lapsed = true;
        assert_eq!(disposition(&i), d("lapsed", true, None, NoteKey::Lapsed));
        i.thrash = true;
        assert_eq!(
            disposition(&i),
            d("requeue-thrash", false, Some("thrash"), NoteKey::Thrash)
        );
        i.thrash_charged = true;
        assert_eq!(
            disposition(&i),
            d(
                "requeue-thrash-charged",
                true,
                Some("thrash-stale"),
                NoteKey::ThrashCharged
            )
        );
        i.slain = true;
        assert_eq!(
            disposition(&i),
            d("slain", false, Some("unjudged-slain"), NoteKey::Slain)
        );
        i.capacity = true;
        assert_eq!(
            disposition(&i),
            d(
                "capacity",
                false,
                Some("unjudged-capacity"),
                NoteKey::Capacity
            )
        );
    }

    fn row(state: &str) -> spira_store::lc_state::Row {
        spira_store::lc_state::Row {
            bead_id: "sp-a".into(),
            state: state.into(),
            ..Default::default()
        }
    }

    #[test_id(tcj2ls5)]
    #[test]
    fn sent_back_needs_a_refused_renewal_and_a_claimable_row() {
        for s in ["REWORK", "READY"] {
            assert_eq!(
                sent_back(Some(&row(s)), false),
                None,
                "renewal applied: the session still holds it ({s})"
            );
            assert_eq!(sent_back(Some(&row(s)), true), Some(s.to_string()));
        }
        for s in ["SUBMITTED", "CERTIFIED", "IN_DELIVERY", "LANDED"] {
            assert_eq!(sent_back(Some(&row(s)), true), None, "{s} is not claimable");
        }
        assert_eq!(
            sent_back(None, true),
            None,
            "an unreadable row is not a send-back"
        );
        let mut r = row("REWORK");
        r.disposition_note = Some("suites-failed".into());
        assert_eq!(
            sent_back(Some(&r), true),
            Some("REWORK suites-failed".to_string())
        );
    }

    #[test_id(t6cizks)]
    #[test]
    fn a_send_back_outranks_every_other_outcome() {
        let i = DispositionIn {
            sent_back: true,
            slain: true,
            thrash: true,
            lapsed: true,
            capacity: true,
            ..base()
        };
        assert_eq!(
            disposition(&i),
            d("sent-back", false, None, NoteKey::SentBack)
        );
    }

    #[test_id(tdgltym)]
    #[test]
    fn disposition_unreadable_status_renders_question_mark() {
        let i = DispositionIn {
            status: String::new(),
            ..base()
        };
        assert_eq!(disposition(&i).ledger_status, "?");
        let r = DispositionIn {
            requeue_cause: Some("-".into()),
            tip_moved: true,
            ..base()
        };
        assert_eq!(disposition(&r).note, NoteKey::Unlanded, "`-` is no cause");
    }

    // test-dwarf-disposition.sh's open_ask_blocker table.
    #[test_id(t1vmuj0)]
    #[test]
    fn open_ask_blocker_table() {
        // literal-ok: a test fixture's own ask label, substituted into every row below so the literal appears exactly once, here.
        let ask = "needs-operator";
        let own = |kind: &str| {
            format!(
                r#"[{{"id":"sp-x","dependencies":[{{"issue_id":"sp-x","depends_on_id":"sp-ask","type":"{kind}"}}]}}]"#
            )
        };
        let target = |status: &str, label: &str, title: &str| {
            format!(
                r#"[{{"id":"sp-ask","status":"{status}","labels":["{label}"],"title":"{title}"}}]"#
            )
        };
        let blocked = |kind: &str, status: &str, label: &str, title: &str| {
            open_ask_blocker(&own(kind), &target(status, label, title), "sp-x", ask)
        };
        assert!(
            blocked("blocks", "open", ask, "decide"),
            "positive control: an open ask-labelled blocks dep IS a blocker"
        );
        assert!(
            !blocked("relates-to", "open", ask, "decide"),
            "sp-dvsqc: relates-to is not a blocker"
        );
        assert!(
            !blocked("blocks", "closed", ask, "decide"),
            "a closed ask dep is not a blocker"
        );
        assert!(
            !blocked("blocks", "open", "plan", "decide"),
            "an open blocks dep with no ask label is not a blocker"
        );
        assert!(
            !blocked("blocks", "open", ask, "Close GitHub issue 5 for bead sp-x"),
            "sp-2a4hd: this bead's own gh-closeout ask is not its own blocker"
        );
        assert!(
            blocked(
                "blocks",
                "open",
                ask,
                "Close GitHub issue 5 for bead sp-OTHER"
            ),
            "a gh-closeout ask for a DIFFERENT bead IS still a blocker"
        );
        assert!(
            !open_ask_blocker("", &target("open", ask, "decide"), "sp-x", ask),
            "unparseable row fails closed"
        );
        assert!(
            !open_ask_blocker(&own("blocks"), "", "sp-x", ask),
            "unparseable targets fail closed"
        );
        assert_eq!(blocks_targets(&own("blocks")), vec!["sp-ask".to_string()]);
        assert!(blocks_targets(&own("relates-to")).is_empty());
    }

    #[test_id(t5dmwov)]
    #[test]
    fn session_outcome_table() {
        assert_eq!(
            session_outcome(None),
            "unknown",
            "a missing/unreadable trace is not classified at all"
        );
        assert_eq!(
            session_outcome(Some("")),
            "refused",
            "an empty trace is a session that never ran"
        );
        assert_eq!(
            session_outcome(Some(
                "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"x\"}\n\
                 {\"type\":\"assistant\",\"message\":{\"model\":\"<synthetic>\",\"content\":[{\"type\":\"text\",\"text\":\"session limit reached\"}]},\"error\":\"rate_limit\"}\n\
                 {\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"api_error_status\":429,\"result\":\"session limit reached\"}\n"
            )),
            "refused",
            "a rate-limited session is not an attempt"
        );
        assert_eq!(
            session_outcome(Some(
                "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"x\"}\n\
                 {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{}}]}}\n\
                 {\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"api_error_status\":429}\n"
            )),
            "refused",
            "a session refused after it acted is still not an attempt"
        );
        assert_eq!(
            session_outcome(Some(
                "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"x\"}\n\
                 {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Edit\",\"input\":{}}]}}\n\
                 {\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"num_turns\":40}\n"
            )),
            "unlanded",
            "a session that ran to its own end and left the bead open IS an attempt"
        );
        assert_eq!(
            session_outcome(Some(
                "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{}}]}}\n\
                 {\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"api_error_status\":null}\n"
            )),
            "unlanded",
            "api_error_status:null is an attempt, not a refusal (sp-1g37h)"
        );
        assert_eq!(
            session_outcome(Some(
                "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{}}]}}\n\
                 {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Now I will\"}]}}\n"
            )),
            "killed",
            "a session killed mid-work is not an attempt"
        );
        assert_eq!(
            session_outcome(Some("{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Let me look.\"}]}}\n")),
            "refused",
            "a truncated trace with no tool call is not an attempt"
        );
    }

    // test-rapid-recur.sh's rapid_recur_streak table.
    #[test_id(tovy15h)]
    #[test]
    fn rapid_recur_streak_table() {
        let done = |wall_s: &str| {
            format!("2026-09-27T00:00:00Z done f b rc=0 status=unlanded wall_s={wall_s} api_s=1 turns=1 in_tok=1 cache_read_tok=0 out_tok=1 think_tok=0 cost_usd=0.01")
        };
        let (a, b, c) = (done("1"), done("2.5"), done("9.9"));
        assert_eq!(
            rapid_recur_streak(&[&a, &b, &c]),
            3,
            "three consecutive sub-10s lines streak to 3"
        );
        let q = done("?");
        assert_eq!(
            rapid_recur_streak(&[&q, &q]),
            2,
            "a wall_s=? line still counts (missing spend, never a free pass)"
        );
        let real = done("90");
        assert_eq!(
            rapid_recur_streak(&[&a, &real]),
            0,
            "a real run (wall_s>=10) resets the streak to 0"
        );
        assert_eq!(
            rapid_recur_streak(&[&real, &a]),
            1,
            "the streak resets AFTER the real run, not before it"
        );
    }

    #[test_id(tr0wzpq)]
    #[test]
    fn an_activations_stop_neither_counts_toward_a_streak_nor_resets_it() {
        let done = |status: &str| {
            format!("2026-09-27T00:00:00Z done f b rc=143 status={status} wall_s=1 api_s=1 turns=1")
        };
        let (pre, stopped, red) = (
            done("pre-session"),
            done(ACTIVATION_STOPPED),
            done("harness-red"),
        );
        assert_eq!(rapid_recur_streak(&[&pre, &pre, &stopped, &pre]), 3);
        assert_eq!(
            rapid_recur_streak(&[&stopped, &stopped, &stopped, &stopped]),
            0
        );
        assert_eq!(harness_red_streak(&[&red, &red, &stopped, &red]), 3);
    }

    #[test_id(tn3k9ws)]
    #[test]
    fn a_run_that_died_before_its_session_while_an_activation_ran_is_not_charged() {
        let mut i = base();
        i.session_started = false;
        i.activation = Some("9014d8ef7e56".into());
        assert_eq!(
            disposition(&i),
            d(
                "activation-stopped",
                false,
                Some("unjudged-activation"),
                NoteKey::ActivationStopped
            )
        );
        i.harness_red = true;
        assert_eq!(
            disposition(&i).note,
            NoteKey::HarnessRed,
            "decided earlier, stays"
        );
        i.harness_red = false;
        i.activation = None;
        assert_eq!(disposition(&i).note, NoteKey::PreSession);
    }

    // ---- sp-1zxru: no-progress exits ----------------------------------------------------

    #[test_id(tnosp3d)]
    #[test]
    fn last_assistant_text_takes_the_last_nonempty_block() {
        assert_eq!(last_assistant_text(None), None, "no trace at all");
        assert_eq!(last_assistant_text(Some("")), None, "empty trace");
        assert_eq!(last_assistant_text(Some("not json\nnot json either")), None);
        let seg = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"first\"}]}}\n\
                   {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\"}]}}\n\
                   {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Nothing has changed since the last check, so I'm leaving the bead open with a note\"}]}}\n";
        assert_eq!(last_assistant_text(Some(seg)), Some("Nothing has changed since the last check, so I'm leaving the bead open with a note".to_string()));
        let blank = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"kept\"}]}}\n\
                     {\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"   \"}]}}\n";
        assert_eq!(
            last_assistant_text(Some(blank)),
            Some("kept".to_string()),
            "a later blank text block does not overwrite a real one"
        );
    }

    #[test_id(t7nhnra)]
    #[test]
    fn no_progress_backoff_minutes_doubles_from_thirty() {
        assert_eq!(
            no_progress_backoff_minutes(1),
            30,
            "first no-progress exit: 30m"
        );
        assert_eq!(no_progress_backoff_minutes(2), 60);
        assert_eq!(no_progress_backoff_minutes(3), 120);
        assert_eq!(
            no_progress_backoff_minutes(0),
            30,
            "a streak of 0 (or less) still floors at 30m"
        );
        assert_eq!(no_progress_backoff_minutes(-5), 30);
        assert_eq!(
            no_progress_backoff_minutes(100),
            30 * (1 << 6),
            "the shift is capped so a huge streak is still a plain number"
        );
    }

    // sp-1zxru-2: THIS session's own tip movement — a branch an earlier session already
    // advanced, with nothing added since, must answer false (sp-iku03, sp-al5ng), not
    // "cannot tell" folded into true the way a bare string-equality check would if either
    // side were simply unset.
    #[test_id(tpppxdz)]
    #[test]
    fn tip_moved_table() {
        assert!(tip_moved("abc123", "def456"), "a real move");
        assert!(
            !tip_moved("abc123", "abc123"),
            "same tip start to end — nothing landed this session"
        );
        assert!(
            !tip_moved("", "def456"),
            "start never read — cannot tell, not moved"
        );
        assert!(
            !tip_moved("abc123", ""),
            "now never read — cannot tell, not moved"
        );
        assert!(
            !tip_moved("?", "def456"),
            "start read failed — cannot tell, not moved"
        );
        assert!(
            !tip_moved("abc123", "?"),
            "now read failed — cannot tell, not moved"
        );
        assert!(!tip_moved("", ""), "neither read — cannot tell, not moved");
        assert!(
            !tip_moved("?", "?"),
            "both reads failed — cannot tell, not moved"
        );
    }
}

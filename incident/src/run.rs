//! Orchestration: the dedupe scan, filing a new bead or bumping a recurrence, and the Fenrir
//! escalation. Pure decision-making lives in `decide.rs`; this
//! module only sequences calls to the `Bd`/`Mailer`/`Clock` ports and never contains a
//! judgement call `decide.rs` could have made instead — table-driven parity against the
//! bash is easiest when every "should this fire" answer has exactly one place it is typed.

use crate::decide::{self, DedupHit, Lane, Scope};
use crate::ports::{self, Bd, Clock, Mailer};

#[derive(Clone, Copy)]
pub struct FileConfig<'a> {
    pub db: &'a str,
    pub kind: &'a str,
    pub priority: &'a str,
    pub actor: Option<&'a str>,
    pub cause: &'a str,
    pub fenrir_at: u32,
    pub fenrir_exempt: bool,
    pub watcher_interval_s: i64,
    pub dedup_lookback_days: i64,
    pub repo_declared: Option<&'a str>,
    pub delivers_pref: Option<&'a str>,
    /// The full label set of a plan filing; `None` when the plan label is not configured.
    pub plan_labels: Option<&'a str>,
    pub sop_ledger: &'a str,
    pub spira_run: &'a str,
    pub home_repo: &'a str,
    pub known_repos: &'a [String],
    pub ask_label: &'a str,
    pub express: bool,
    pub provenance: &'a str,
    pub retired_keys: &'a [String],
    /// The `clear:` label the filing carries, whatever lane it lands in.
    pub clear_label: Option<&'a str>,
}

#[derive(Debug)]
pub enum FileOutcome {
    Filed(String),
    /// A store read or `bd create` failed, so the filing could not finish; the string says
    /// why. The caller holds the event on its row.
    Unread(String),
    /// The database was reachable but the `bd create` guards refused the filing outright
    /// (a schema-delete text) — also held on the row, since keeping the event is safer than
    /// silently dropping it, and the guard message is there for a human to fix the caller.
    Refused,
    /// `bd create` refused the filing because the repo's admitted lanes leave out `incident`.
    /// Holds the refusal's first line, which names the repo.
    LaneRefused(String),
    /// The event was activation skew on a key the running release retired: logged, nothing filed.
    Skew,
}

fn since_date(now: i64, lookback_days: i64) -> String {
    let secs = lookback_days.max(0) * 86_400;
    let epoch = (now - secs).max(0);
    epoch_to_date(epoch)
}

/// `date -u -d @<epoch> +%Y-%m-%d`, reimplemented without a libc TZ dependency: days since
/// the epoch via the standard proleptic Gregorian calendar (civil_from_days, Howard
/// Hinnant's algorithm), which is what every other UTC-date site in this codebase would
/// compute too — verified against `date -u` for several sample epochs while writing this.
pub fn epoch_to_date(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// `_dedup_incident`: the four-pass scan (open label-keyed, open fallback, closed
/// label-keyed, closed fallback). `Ok(None)` is "no existing incident, and the store
/// answered"; `Err` says why that could not be told. The fallbacks read by `external_ref`:
/// an unnarrowed handed-on read outgrows the store's deadline.
fn dedup_incident(
    bd: &dyn Bd,
    db: &str,
    reference: &str,
    lookback_days: i64,
    now: i64,
) -> Result<Option<DedupHit>, String> {
    let ref_label = format!("ref:{}", decide::ref_hash(reference));
    let since = since_date(now, lookback_days);
    // Open/closed is each bead's lifecycle row (sp-jgjvh: incident beads are work beads);
    // the closed lookback keeps bd's `closed_at` as content. A pass that could not read —
    // bd or the machine — is not "nothing found": the event stays on its row.
    let passes: [(Scope, Option<&str>, Option<&str>, bool); 4] = [
        (Scope::Unfinished, Some(ref_label.as_str()), None, false),
        (Scope::Unfinished, None, None, true),
        (
            Scope::HandedOn,
            Some(ref_label.as_str()),
            Some(since.as_str()),
            false,
        ),
        (Scope::HandedOn, None, Some(since.as_str()), true),
    ];
    let mut blind = None;
    for (scope, label, closed_after, skip_ref_labeled) in passes {
        let external_ref = skip_ref_labeled.then_some(reference);
        match bd.list(db, scope, label, closed_after, external_ref) {
            Ok(rows) => {
                if let Some(hit) = decide::dedup_scan(
                    &rows,
                    scope == Scope::Unfinished,
                    skip_ref_labeled,
                    reference,
                ) {
                    return Ok(Some(hit));
                }
            }
            Err(e) => {
                let kind = if skip_ref_labeled {
                    "ref fallback"
                } else {
                    "label-keyed"
                };
                blind.get_or_insert(format!("{scope:?} {kind} pass: {e}"));
            }
        }
    }
    match blind {
        Some(why) => Err(why),
        None if bd.reachable(db) => Ok(None),
        None => Err("database unreachable".into()),
    }
}

/// `file_one`: create or dedupe. `labels` is the full label string a fresh filing would
/// carry (`SPIRA_INCIDENT_LABELS`, e.g. "spira,incident"); the dedupe scan itself never
/// filters on it (see `dedup_incident` — only `ref:<hash>` is a safe prefilter, per
/// incident.sh's own comment: two filers declaring different labels must still find each
/// other's bead).
#[allow(clippy::too_many_arguments)]
pub fn file_one(
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    cfg: &FileConfig,
    reference: &str,
    title: &str,
    payload: &[u8],
    labels: &str,
    log: &mut Vec<String>,
) -> FileOutcome {
    let now = clock.now();
    if let Some(key) =
        decide::activation_skew(title, &String::from_utf8_lossy(payload), cfg.retired_keys)
    {
        log.push(format!("{reference}: activation skew — {key} is retired by the running release's config-delta and an older process still resolved it; no bead filed"));
        return FileOutcome::Skew;
    }
    let bounded = decide::bound_ref(reference);
    let reference = bounded.as_str();
    let hit = match dedup_incident(bd, cfg.db, reference, cfg.dedup_lookback_days, now) {
        Err(why) => {
            let why = format!("dedup could not read ({why})");
            log.push(format!("{why} — {reference} stays unfiled"));
            return FileOutcome::Unread(why);
        }
        Ok(h) => h,
    };

    match hit {
        Some(DedupHit::Open { id })
        | Some(DedupHit::Closed {
            id,
            closed_at: None,
        }) => bump_and_note(
            bd, mailer, clock, cfg, &id, reference, title, payload, false, now, log,
        ),
        Some(DedupHit::Closed {
            id,
            closed_at: Some(closed_at),
        }) => {
            let closed_ts = parse_iso8601(&closed_at);
            let cause = closed_ts
                .map(|ts| decide::reopen_cause(ts, now, cfg.watcher_interval_s))
                .unwrap_or("recurrence");
            bd.reopen(cfg.db, &id, cause);
            let note = format!(
                "Recurrence at {} — same failure fingerprint, dedup within {}-day window",
                iso_now_public(now),
                cfg.dedup_lookback_days
            );
            bd.note(cfg.db, &id, &note);
            bump_and_note(
                bd, mailer, clock, cfg, &id, reference, title, payload, true, now, log,
            )
        }
        // sp-nmlna: a terminal row has no move out, so reopening the bead in bd would only
        // pile notes under a row that stays LANDED. The recurrence is a new incident: a fresh
        // bead (and, through `Bd::create`, a fresh row) citing the closed one, linked to it;
        // the closed bead and its row are left exactly as they are.
        Some(DedupHit::Terminal { id: pred, .. }) if bd.live_successor(cfg.db, &pred).is_some() => {
            bump_and_note(
                bd, mailer, clock, cfg, &pred, reference, title, payload, false, now, log,
            )
        }
        Some(DedupHit::Terminal {
            id: pred,
            closed_at,
        }) => {
            let predecessor = Predecessor {
                id: &pred,
                closed_at: closed_at.as_deref(),
            };
            file_new(
                bd,
                cfg,
                reference,
                title,
                payload,
                labels,
                Some(predecessor),
                log,
            )
        }
        None => file_new(bd, cfg, reference, title, payload, labels, None, log),
    }
}

/// Whether a due alarm's firing is filed: its reference has a bead nobody is working (closed,
/// landed), so the recurrence needs an open owner carrying its evidence. A reference with no
/// bead, or an open one, stays an alarm topic only, and so does one the dedup cannot read.
pub fn alarm_wants_filing(
    bd: &dyn Bd,
    clock: &dyn Clock,
    cfg: &FileConfig,
    reference: &str,
) -> bool {
    let bounded = decide::bound_ref(reference);
    !matches!(
        dedup_incident(
            bd,
            cfg.db,
            &bounded,
            alarm_lookback(cfg.dedup_lookback_days),
            clock.now()
        ),
        Ok(Some(DedupHit::Open { .. })) | Ok(None) | Err(_)
    )
}

/// How far back an alarm's owner is looked for: an alarm outlives the week a bead's dedup covers.
pub fn alarm_lookback(configured_days: i64) -> i64 {
    ALARM_LOOKBACK_DAYS.max(configured_days)
}

const ALARM_LOOKBACK_DAYS: i64 = 3650;

/// The terminal incident a fresh filing recurs (sp-nmlna).
struct Predecessor<'a> {
    id: &'a str,
    closed_at: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
fn bump_and_note(
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    _clock: &dyn Clock,
    cfg: &FileConfig,
    id: &str,
    reference: &str,
    title: &str,
    payload: &[u8],
    was_reopened: bool,
    now: i64,
    log: &mut Vec<String>,
) -> FileOutcome {
    let ev_n = ports::recurs_of(bd, id);
    let events_unknown = ev_n.is_none();
    let n = ev_n.unwrap_or(0) + 1;

    bd.label_add(cfg.db, id, &format!("ref:{}", decide::ref_hash(reference)));

    let prev_hash = bd
        .label_list(cfg.db, id)
        .into_iter()
        .find(|l| l.starts_with("payload-hash:"));
    let (note_suffix, new_hash) =
        decide::recur_note_body(prev_hash.as_deref(), payload, was_reopened);
    let reopen_note = if was_reopened {
        "\nReopened by dedup — same external ref seen again within the lookback window."
    } else {
        ""
    };
    if note_suffix.is_some() || was_reopened {
        let note = format!(
            "Recurrence {n} at {}.{reopen_note}{}",
            iso_now_public(now),
            note_suffix.clone().unwrap_or_default()
        );
        bd.note(cfg.db, id, &note);
    }
    for stale in bd
        .label_list(cfg.db, id)
        .into_iter()
        .filter(|l| l.starts_with("recurrence:"))
    {
        bd.label_remove(cfg.db, id, &stale);
    }
    bd.label_add(
        cfg.db,
        id,
        &format!("recurrence:{n}@{}", iso_now_public(now)),
    );
    if note_suffix.is_some() {
        if let Some(prev) = &prev_hash {
            bd.label_remove(cfg.db, id, prev);
        }
        bd.label_add(cfg.db, id, &format!("payload-hash:{new_hash}"));
    }

    if !ports::bump_recur(bd, id, cfg.cause) {
        log.push(format!("{reference}: recurrence fact for {id} failed to write — the FENRIR count is short by one"));
    }
    let log_suffix = if was_reopened {
        " (reopened from closed)"
    } else {
        ""
    };
    log.push(format!("{reference} recurred ({n}) — {id}{log_suffix}"));

    let already_fenrir = bd.label_list(cfg.db, id).iter().any(|l| l == "fenrir");
    if events_unknown {
        log.push(format!("{reference}: recurrence count unknown — events query failed; Fenrir is blind this cycle"));
    } else if cfg.fenrir_exempt && n >= cfg.fenrir_at {
        log.push(format!(
            "{reference} crossed FENRIR_AT={} ({n} recurrences) but is exempt — no escalation",
            cfg.fenrir_at
        ));
    } else if decide::crosses_sin(
        n,
        cfg.fenrir_at,
        cfg.fenrir_exempt,
        events_unknown,
        already_fenrir,
    ) {
        bd.label_add(cfg.db, id, "fenrir");
        let age = bd
            .show_created_at(cfg.db, id)
            .and_then(|c| parse_iso8601(&c))
            .map(|created| now - created)
            .filter(|secs| *secs > 0)
            .map(|secs| format!(" over {}h {}m", secs / 3600, (secs % 3600) / 60))
            .unwrap_or_default();
        let subject = format!(
            "\"{title}\" ({id}, {}, {reference}) — recurred {n} times{age} with no fix holding. Mute it, or keep paging?",
            cfg.cause
        );
        let filed_by = if !decide::provenance_names_unit(cfg.provenance) {
            String::new()
        } else {
            format!("Filed by {}\n", cfg.provenance)
        };
        let default = format!("mute this alert and leave {id} open for Ops to work unpaged; keep paging only if you want a decision on every recurrence");
        let evidence: Vec<u8> = payload.iter().take(2000).copied().collect();
        let body = format!(
            "{id} is \"{title}\". It has fired {n} times{age} and each recurrence pages you while filing nothing new. Its current vital signs are below — if they show nothing you must act on, muting is the right answer.\n{filed_by}Last run: recurrence {n} at {}\n\n{}",
            iso_now_public(now),
            String::from_utf8_lossy(&evidence)
        );
        mailer.send_operator_question(&subject, &default, &body);
        log.push(format!(
            "{reference} is a FENRIR at {n} recurrences — escalated once"
        ));
    }
    FileOutcome::Filed(id.to_string())
}

/// `incident_labels` puts the scope first, so the plan label itself is the last one.
fn plan_label<'a>(cfg: &FileConfig<'a>) -> &'a str {
    cfg.plan_labels
        .and_then(|l| l.rsplit(',').next())
        .unwrap_or_default()
}

/// The repo and lane a new filing of `reference` goes to, which is what the door admits or refuses.
pub(crate) fn destination(cfg: &FileConfig, reference: &str, labels: &str) -> decide::Route {
    match labels
        .split(',')
        .find_map(|l| l.trim().strip_prefix("repo:"))
    {
        Some(repo) => decide::Route {
            repo: repo.to_string(),
            lane: Lane::Incident,
        },
        None => decide::route(
            reference,
            labels,
            cfg.repo_declared,
            cfg.home_repo,
            cfg.known_repos,
            plan_label(cfg),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn file_new(
    bd: &dyn Bd,
    cfg: &FileConfig,
    reference: &str,
    title: &str,
    payload: &[u8],
    labels: &str,
    predecessor: Option<Predecessor>,
    log: &mut Vec<String>,
) -> FileOutcome {
    if decide::contains_schema_delete(title, "") {
        log.push(format!(
            "create FAILED for {reference} — contains a schema_migrations DELETE — stays unfiled"
        ));
        return FileOutcome::Refused;
    }

    let payload_text = String::from_utf8_lossy(payload);
    let body = match &predecessor {
        Some(p) => format!(
            "Recurrence of {} (predecessor) — closed{}, its lifecycle row terminal, so this recurrence within the {}-day dedup window is filed as a fresh incident rather than reopening it.\n\n{payload_text}",
            p.id,
            p.closed_at.map(|c| format!(" {c}")).unwrap_or_default(),
            cfg.dedup_lookback_days
        ),
        None => payload_text.into_owned(),
    };
    // bd create rejects titles over 500 chars; clip (full text stays in the body) so a long
    // dwarf-filed title does not stay unfiled forever.
    let clipped: String = title.chars().take(490).collect();
    let title = clipped.as_str();
    let plan_label = plan_label(cfg);
    let (create_labels, body, lane) = if labels.split(',').any(|l| l.trim().starts_with("repo:")) {
        (labels.to_string(), body, Lane::Incident)
    } else {
        let route = destination(cfg, reference, labels);
        let repo = route.repo;
        match route.lane {
            Lane::Plan => {
                let Some(plan_labels) = cfg.plan_labels else {
                    log.push(format!(
                        "SPIRA_PLAN_LABEL is not set — {reference} stays unfiled"
                    ));
                    return FileOutcome::Refused;
                };
                let spec = format!(
                    "\n{}\nMake {repo}'s landing ref green: fix the failure the evidence above names, in {repo}, in the suite(s) it names.\n",
                    bead::BUILD_HEADING
                );
                (
                    format!("{plan_labels},repo:{repo}"),
                    body + &spec,
                    Lane::Plan,
                )
            }
            Lane::Incident => {
                let body = match cfg.repo_declared.filter(|d| *d != repo) {
                    Some(declared) => {
                        let unmapped = if cfg.known_repos.iter().any(|k| k == declared) {
                            String::new()
                        } else {
                            format!(" — {declared} has no entry in the repository map")
                        };
                        log.push(format!("{reference} concerns {declared}; filed on {repo} (harness fault){unmapped}"));
                        format!("Concerns repository: {declared}\n\n{body}")
                    }
                    None => body,
                };
                (
                    format!(
                        "{},repo:{repo}",
                        decide::in_incident_lane(labels, plan_label)
                    ),
                    body,
                    Lane::Incident,
                )
            }
        }
    };
    let create_labels = match cfg.clear_label {
        Some(l) => format!("{create_labels},{l}"),
        None => create_labels,
    };
    let id = match bd.create(
        cfg.db,
        title,
        cfg.kind,
        cfg.priority,
        &create_labels,
        reference,
        &body,
        cfg.actor,
    ) {
        Ok(id) => id,
        Err(e) if e.contains("does not admit lane") => {
            let reason = e.lines().next().unwrap_or_default().to_string();
            log.push(format!(
                "create REFUSED for {reference} — {reason} — stays unfiled"
            ));
            return FileOutcome::LaneRefused(reason);
        }
        Err(e) => {
            log.push(format!(
                "create FAILED for {reference} — stays unfiled ({e})"
            ));
            return FileOutcome::Unread(format!("create failed ({e})"));
        }
    };
    match &predecessor {
        Some(p) => {
            log.push(format!(
                "filed {id} for {reference} — recurrence of {} (terminal; left untouched)",
                p.id
            ));
            if !bd.relate(cfg.db, &id, p.id) {
                log.push(format!("warning: could not relate {id} to its predecessor {} — the body still cites it", p.id));
            }
        }
        None => log.push(format!("filed {id} for {reference}")),
    }

    if cfg.express {
        if let Err(e) = spira_store::lifecycle_row::set_express(&id) {
            log.push(format!("warning: {id} filed but not marked express: {e}"));
        }
    }

    // A plan filing is builder work: its commit delivers it, so it takes no `delivers:` label.
    if lane == Lane::Incident {
        label_delivers(bd, cfg, &id, log);
    }
    bd.label_add(cfg.db, &id, &format!("ref:{}", decide::ref_hash(reference)));
    FileOutcome::Filed(id)
}

fn label_delivers(bd: &dyn Bd, cfg: &FileConfig, id: &str, log: &mut Vec<String>) {
    match cfg.delivers_pref {
        Some("note") => {
            // Reachable exactly when the ledger is under $SPIRA_RUN (a session here can
            // only ever write there) AND its directory can actually be created — the
            // original bug (sp-obwc's sibling): a bare mtime/prefix check without the
            // mkdir left the criterion looking satisfiable while nothing had made the
            // directory exist, so the eventual write would still fail.
            let under_run = cfg.sop_ledger.starts_with(&format!("{}/", cfg.spira_run));
            let mkdir_ok = under_run
                && std::path::Path::new(cfg.sop_ledger)
                    .parent()
                    .map(|p| std::fs::create_dir_all(p).is_ok())
                    .unwrap_or(false);
            if mkdir_ok {
                bd.label_add(cfg.db, id, &format!("delivers:note:{}", cfg.sop_ledger));
                log.push(format!(
                    "delivers: {id}: delivers:note:{} written (SPIRA_INCIDENT_DELIVERS=note)",
                    cfg.sop_ledger
                ));
            } else {
                bd.label_add(cfg.db, id, "delivers:action");
                if under_run {
                    log.push(format!("delivers: {id}: cannot create the ledger's directory — falling back to delivers:action"));
                } else {
                    log.push(format!(
                        "delivers: {id}: ledger {} is outside {} — falling back to delivers:action",
                        cfg.sop_ledger, cfg.spira_run
                    ));
                }
            }
        }
        Some("action") => {
            bd.label_add(cfg.db, id, "delivers:action");
            log.push(format!(
                "delivers: {id}: delivers:action written (SPIRA_INCIDENT_DELIVERS set by caller)"
            ));
        }
        Some(other) => {
            log.push(format!("delivers: {id}: unrecognised SPIRA_INCIDENT_DELIVERS='{other}' — label not written"));
        }
        None => {
            bd.label_add(cfg.db, id, "delivers:action");
            log.push(format!(
                "delivers: {id}: delivers:action written (default — close reason is the evidence)"
            ));
        }
    }
}

/// A minimal, dependency-free RFC3339/ISO-8601 UTC parser for the subset bd actually
/// prints ("YYYY-MM-DDTHH:MM:SSZ"), returning a Unix epoch. `None` on anything else —
/// the caller already treats an unparseable timestamp as "recurrence", never a crash.
pub fn parse_iso8601(s: &str) -> Option<i64> {
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    let se: i64 = s.get(17..19)?.parse().ok()?;
    // days_from_civil (Hinnant), inverse of epoch_to_date above.
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se)
}

/// Public so `main.rs` has exactly one date formatter in the binary (used for the `ilog`
/// timestamp, matching `date -u +%Y-%m-%dT%H:%M:%SZ`).
pub fn iso_now_public(epoch: i64) -> String {
    let date = epoch_to_date(epoch);
    let secs_of_day = epoch.rem_euclid(86_400);
    format!(
        "{date}T{:02}:{:02}:{:02}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Collapse `dup` into `survivor`: bd's `duplicate`, then the `duplicate-of:` label that
/// keeps the dedup meter from counting the pair as live surplus. Refuses before any write
/// when the two are the same bead or `dup` already carries a `duplicate-of:` label.
pub fn collapse(bd: &dyn Bd, db: &str, dup: &str, survivor: &str) -> Result<(), String> {
    if dup.eq_ignore_ascii_case(survivor) {
        return Err(format!("{dup} cannot be a duplicate of itself"));
    }
    if let Some(l) = bd
        .label_list(db, dup)
        .into_iter()
        .find(|l| l.starts_with("duplicate-of:"))
    {
        return Err(format!("{dup} is already collapsed ({l})"));
    }
    if !bd.duplicate(db, dup, survivor) {
        return Err(format!("bd duplicate {dup} --of {survivor} failed"));
    }
    if !bd.label_add(db, dup, &format!("duplicate-of:{survivor}")) {
        return Err(format!("{dup} was marked duplicate but the duplicate-of:{survivor} label could not be added; the meter will still count it"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `intake::own_alarm` does with the predicate, without its row.
    #[allow(clippy::too_many_arguments)]
    fn alarm_owner(
        bd: &dyn Bd,
        mailer: &dyn Mailer,
        clock: &dyn Clock,
        cfg: &FileConfig,
        reference: &str,
        title: &str,
        payload: &[u8],
        labels: &str,
        log: &mut Vec<String>,
    ) -> Option<FileOutcome> {
        let wide = FileConfig {
            dedup_lookback_days: alarm_lookback(cfg.dedup_lookback_days),
            ..*cfg
        };
        alarm_wants_filing(bd, clock, cfg, reference).then(|| {
            file_one(
                bd, mailer, clock, &wide, reference, title, payload, labels, log,
            )
        })
    }
    use crate::decide::BeadRow;
    use crate::decide::BeadStatus;
    use crate::fake::{cfg, FakeBd, FakeMailer, FixedClock};
    use std::cell::RefCell;

    #[test_id(tji7unx)]
    #[test]
    fn collapse_marks_the_duplicate_and_labels_it_for_the_meter() {
        let bd = FakeBd::new();
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-a".into(),
            status: BeadStatus::Open,
            external_ref: None,
            labels: vec![],
            closed_at: None,
        });
        collapse(&bd, "db", "sp-a", "sp-b").unwrap();
        assert_eq!(
            *bd.duplicated.borrow(),
            vec![("sp-a".to_string(), "sp-b".to_string())]
        );
        assert_eq!(
            bd.label_list("db", "sp-a"),
            vec!["duplicate-of:sp-b".to_string()]
        );
    }

    #[test_id(tqrf8de)]
    #[test]
    fn collapse_refuses_self_and_already_collapsed_before_writing() {
        let bd = FakeBd::new();
        assert!(collapse(&bd, "db", "sp-a", "sp-a").is_err());
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-a".into(),
            status: BeadStatus::Open,
            external_ref: None,
            labels: vec!["duplicate-of:sp-c".into()],
            closed_at: None,
        });
        assert!(collapse(&bd, "db", "sp-a", "sp-b")
            .unwrap_err()
            .contains("already collapsed"));
        assert!(bd.duplicated.borrow().is_empty());
    }

    #[test_id(tmkvxvr)]
    #[test]
    fn first_filing_creates_a_bead() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        match out {
            FileOutcome::Filed(id) => assert!(id.starts_with("sp-fake")),
            _ => panic!("expected Filed"),
        }
        assert_eq!(bd.created.borrow().len(), 1);
    }

    #[test_id(t01b66x)]
    #[test]
    fn a_not_declared_red_for_a_retired_key_files_no_bead() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let retired = vec!["spira.cert_prices".to_string()];
        let mut c = cfg(&known);
        let payload =
            b"SPIRA_CERT_PRICES is not declared: no spira.cert_prices declared - refusing";
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:x",
            "gate red",
            payload,
            "spira,incident",
            &mut log,
        );
        assert!(
            matches!(out, FileOutcome::Filed(_)),
            "control: with the key not retired the red is filed"
        );
        c.retired_keys = &retired;
        let before = bd.created.borrow().len();
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:y",
            "gate red",
            payload,
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out, FileOutcome::Skew));
        assert_eq!(bd.created.borrow().len(), before);
        assert!(log.iter().any(|l| l.contains("activation skew")), "{log:?}");
    }

    // covers: UC-ops-detection-remediation-01
    #[test_id(tyq6f06)]
    #[test]
    fn second_filing_is_a_recurrence_not_a_new_bead() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let c = cfg(&known);
        let first = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        let id1 = match first {
            FileOutcome::Filed(id) => id,
            _ => panic!(),
        };
        let second = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        match second {
            FileOutcome::Filed(id2) => assert_eq!(id1, id2, "recurrence must bump the SAME bead"),
            _ => panic!("expected Filed"),
        }
        assert_eq!(bd.created.borrow().len(), 1, "only one bead ever created");
    }

    // covers: UC-ops-detection-remediation-01
    #[test_id(toxdu0d)]
    #[test]
    fn a_second_filing_from_a_different_repo_is_a_recurrence_not_a_new_bead() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string(), "dumpstar".to_string()];
        let mut log = vec![];
        let mut c = cfg(&known);
        c.repo_declared = Some("spira");
        let FileOutcome::Filed(id1) = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        ) else {
            panic!("expected Filed")
        };
        c.repo_declared = Some("dumpstar");
        let FileOutcome::Filed(id2) = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        ) else {
            panic!("expected Filed")
        };
        assert_eq!(id1, id2, "the other repo's filing must bump the same bead");
        assert_eq!(bd.created.borrow().len(), 1, "one bead, not one per repo");
        let recurred = log
            .iter()
            .filter(|l| l.contains("incident:x recurred"))
            .count();
        assert_eq!(recurred, 1, "exactly one recurrence logged: {log:?}");
    }

    // covers: UC-ops-detection-remediation-01 UC-ops-detection-remediation-06
    #[test_id(t3opt27)]
    #[test]
    fn ten_unchanged_recurrences_leave_one_counter_line_and_no_per_tick_notes() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let c = cfg(&known);
        let mut id = String::new();
        for _ in 0..11 {
            id = match file_one(
                &bd,
                &mailer,
                &clock,
                &c,
                "incident:tick",
                "t",
                b"same",
                "spira,incident",
                &mut log,
            ) {
                FileOutcome::Filed(id) => id,
                _ => panic!(),
            };
        }
        let notes = bd.notes.borrow().get(&id).cloned().unwrap_or_default();
        assert_eq!(notes.len(), 1, "only the first payload is noted: {notes:?}");
        let counters: Vec<String> = bd
            .label_list("", &id)
            .into_iter()
            .filter(|l| l.starts_with("recurrence:"))
            .collect();
        assert_eq!(counters.len(), 1, "{counters:?}");
    }

    #[test_id(tv9lwpp)]
    #[test]
    fn five_payloads_under_one_reference_make_one_bead_and_four_notes() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let c = cfg(&known);
        let mut ids = vec![];
        for i in 0..5 {
            let payload = format!("bead sp-{i} was not judged");
            match file_one(
                &bd,
                &mailer,
                &clock,
                &c,
                "gate-unjudged:spira:deny-list",
                "spira's gate cannot judge: deny-list",
                payload.as_bytes(),
                "spira,incident",
                &mut log,
            ) {
                FileOutcome::Filed(id) => ids.push(id),
                _ => panic!("expected Filed"),
            }
        }
        assert_eq!(bd.created.borrow().len(), 1);
        assert!(ids.iter().all(|i| *i == ids[0]), "{ids:?}");
        let notes = bd.notes.borrow().get(&ids[0]).cloned().unwrap_or_default();
        assert_eq!(notes.len(), 4, "{notes:?}");
    }

    // covers: UC-ops-detection-remediation-06
    #[test_id(toravyc)]
    #[test]
    fn three_identical_filings_write_the_payload_note_exactly_once() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let c = cfg(&known);
        let payload = vec![b'x'; 500];
        let mut id = String::new();
        for _ in 0..3 {
            let out = file_one(
                &bd,
                &mailer,
                &clock,
                &c,
                "incident:bound",
                "t",
                &payload,
                "spira,incident",
                &mut log,
            );
            id = match out {
                FileOutcome::Filed(id) => id,
                _ => panic!(),
            };
        }
        let notes = bd
            .notes
            .borrow()
            .get(&id)
            .cloned()
            .unwrap_or_default()
            .join("\n");
        let payload_str = "x".repeat(500);
        let occurrences = notes.matches(&payload_str).count();
        assert_eq!(occurrences, 1, "notes:\n{notes}");
    }

    // covers: UC-ops-detection-remediation-10
    #[test_id(tppi73a)]
    #[test]
    fn unreachable_database_stays_unfiled() {
        let bd = FakeBd {
            reachable: false,
            next_id: RefCell::new(1),
            ..Default::default()
        };
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out, FileOutcome::Unread(_)));
        assert_eq!(bd.created.borrow().len(), 0);
    }

    /// sp-jgjvh: a lifecycle machine that does not answer cannot say no incident holds the
    /// reference — the event stays unfiled, never filed as a fresh bead.
    // covers: UC-ops-detection-remediation-10
    #[test_id(t017pfj)]
    #[test]
    fn an_unanswering_lifecycle_machine_stays_unfiled() {
        let bd = FakeBd {
            reachable: true,
            lc_down: true,
            next_id: RefCell::new(1),
            ..Default::default()
        };
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out, FileOutcome::Unread(_)));
        assert_eq!(bd.created.borrow().len(), 0);
    }

    // covers: UC-ops-detection-remediation-10
    #[test_id(t5extjn)]
    #[test]
    fn a_new_reference_files_when_only_an_unfiltered_handed_on_read_would_time_out() {
        let bd = FakeBd {
            unfiltered_handed_on_times_out: true,
            ..FakeBd::new()
        };
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:new",
            "new failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out, FileOutcome::Filed(_)), "{log:?}");
        assert_eq!(bd.created.borrow().len(), 1);
    }

    // covers: UC-ops-detection-remediation-10
    #[test_id(tz1fpt2)]
    #[test]
    fn a_blind_dedup_logs_the_pass_and_the_stores_own_error() {
        let bd = FakeBd {
            lc_down: true,
            ..FakeBd::new()
        };
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        file_one(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:x",
            "x failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        assert!(
            log.iter().any(|l| l.contains("spira-lc: down")
                && l.contains("Unfinished label-keyed pass")
                && l.contains("incident:x stays unfiled")),
            "{log:?}"
        );
        assert!(
            !log.iter().any(|l| l.contains("database unreachable")),
            "{log:?}"
        );
    }

    // covers: UC-ops-detection-remediation-10
    #[test_id(twlw39t)]
    #[test]
    fn both_ref_fallbacks_read_by_the_reference() {
        let bd = FakeBd::new();
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        file_one(
            &bd,
            &FakeMailer::default(),
            &FixedClock(1_000_000),
            &cfg(&known),
            "incident:new",
            "new failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        let lists = bd.lists.borrow();
        for want in [Scope::Unfinished, Scope::HandedOn] {
            assert!(
                lists.iter().any(|(s, label, _, x)| *s == want
                    && label.is_none()
                    && x.as_deref() == Some("incident:new")),
                "{want:?} fallback did not read by the reference: {lists:?}"
            );
        }
    }

    // covers: UC-ops-detection-remediation-03
    #[test_id(tyd1h6c)]
    #[test]
    fn the_ref_fallback_finds_only_the_unlabelled_closed_bead_holding_this_reference() {
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_790_812_800); // 2026-10-01T00:00:00Z
        let known = vec!["spira".to_string()];
        let bd = FakeBd {
            unfiltered_handed_on_times_out: true,
            ..FakeBd::new()
        };
        for (id, reference) in [("sp-other", "incident:other"), ("sp-mine", "incident:mine")] {
            bd.rows.borrow_mut().push(BeadRow {
                id: id.into(),
                status: BeadStatus::Closed,
                external_ref: Some(reference.into()),
                labels: vec![],
                closed_at: Some("2026-09-30T00:00:00Z".into()),
            });
        }
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:mine",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        assert!(
            matches!(out, FileOutcome::Filed(ref id) if id == "sp-mine"),
            "{log:?}"
        );
        assert_eq!(*bd.reopened.borrow(), vec!["sp-mine".to_string()]);
        assert!(bd.created.borrow().is_empty());
    }

    /// sp-nmlna: a recurrence inside the lookback that matches an incident whose lifecycle
    /// row is terminal (LANDED) files a FRESH bead citing the closed one as its predecessor
    /// and linked to it; the old bead is not reopened, noted or labelled, and its row stays
    /// terminal. SEEN RED before the fix: the old bead was reopened in bd and noted under a
    /// LANDED row, and no new bead was filed (`created` stayed 0).
    #[test_id(tbe8mp9)]
    #[test]
    fn a_recurrence_whose_fact_fails_to_write_is_logged() {
        let known = vec!["spira".to_string()];
        let mut bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let c = cfg(&known);
        let mut log = vec![];
        file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:x",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        bd.fact_fails = true;
        log.clear();
        file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:x",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        assert!(
            log.iter()
                .any(|l| l.contains("incident:x") && l.contains("failed to write")),
            "{log:?}"
        );
    }

    // covers: UC-ops-detection-remediation-03
    #[test_id(tq51dh0)]
    #[test]
    fn a_recurrence_of_a_landed_incident_files_a_fresh_bead_citing_its_predecessor() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_790_812_800); // 2026-10-01T00:00:00Z
        let known = vec!["spira".to_string()];
        let c = cfg(&known);
        let old_labels = vec![
            format!("ref:{}", decide::ref_hash("incident:landed")),
            "spira".to_string(),
        ];
        let old = BeadRow {
            id: "sp-landed".into(),
            status: BeadStatus::Terminal,
            external_ref: Some("incident:landed".into()),
            labels: old_labels.clone(),
            closed_at: Some("2026-09-30T00:00:00Z".into()),
        };
        bd.rows.borrow_mut().push(old.clone());
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:landed",
            "landed failed again",
            b"fresh payload",
            "spira,incident",
            &mut log,
        );
        let new_id = match out {
            FileOutcome::Filed(id) => id,
            _ => panic!("expected Filed, log: {log:?}"),
        };
        assert_ne!(
            new_id, "sp-landed",
            "a terminal incident must not absorb the recurrence"
        );
        assert_eq!(bd.created.borrow().len(), 1, "exactly one fresh bead filed");
        let body = bd.bodies.borrow().get(&new_id).cloned().unwrap_or_default();
        assert!(
            body.contains("sp-landed"),
            "the fresh bead's body cites its predecessor: {body}"
        );
        assert!(
            body.contains("fresh payload"),
            "and still carries the payload: {body}"
        );
        assert!(
            bd.reopened.borrow().is_empty(),
            "the old bead is never reopened"
        );
        assert!(
            bd.notes.borrow().get("sp-landed").is_none(),
            "no note lands under a terminal row"
        );
        let now_old = bd
            .rows
            .borrow()
            .iter()
            .find(|r| r.id == "sp-landed")
            .cloned()
            .unwrap();
        assert_eq!(now_old, old, "the old bead and its row are untouched");
        assert_eq!(
            *bd.related.borrow(),
            vec![(new_id.clone(), "sp-landed".to_string())],
            "the fresh bead is linked to its predecessor"
        );
        assert!(
            log.iter()
                .any(|l| l.contains(&new_id) && l.contains("sp-landed")),
            "{log:?}"
        );

        // The next recurrence finds the fresh (unfinished) bead and bumps it — no third bead.
        let again = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:landed",
            "landed failed again",
            b"fresh payload",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(again, FileOutcome::Filed(ref id) if *id == new_id));
        assert_eq!(bd.created.borrow().len(), 1);
    }

    #[test_id(tlgm4yp)]
    #[test]
    fn an_alarm_whose_reference_resolves_to_a_closed_bead_files_a_fresh_owner_with_the_evidence() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_792_800_000); // 2026-10-23, well past the 7-day filing window
        let known = vec!["spira".to_string()];
        let c = cfg(&known);
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-old".into(),
            status: BeadStatus::Terminal,
            external_ref: Some("incident:slow-query".into()),
            labels: vec![format!("ref:{}", decide::ref_hash("incident:slow-query"))],
            closed_at: Some("2026-10-08T00:00:00Z".into()),
        });
        let mut log = vec![];
        let out = alarm_owner(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:slow-query",
            "SLOW STORE",
            b"max: 4100ms",
            "spira,incident",
            &mut log,
        );
        let Some(FileOutcome::Filed(id)) = out else {
            panic!("expected a fresh owner, log: {log:?}")
        };
        assert_ne!(id, "sp-old");
        assert!(bd
            .bodies
            .borrow()
            .get(&id)
            .is_some_and(|b| b.contains("max: 4100ms")));

        let again = alarm_owner(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:slow-query",
            "SLOW STORE",
            b"max: 4100ms",
            "spira,incident",
            &mut log,
        );
        assert!(
            again.is_none(),
            "an open owner exists: the alarm files nothing more"
        );
        assert_eq!(bd.created.borrow().len(), 1);
    }

    fn created_repo_of(bd: &FakeBd, id: &str) -> Option<String> {
        let args: Vec<String> = [
            "create",
            "T",
            "--labels",
            bd.create_labels.borrow()[id].as_str(),
        ]
        .map(String::from)
        .to_vec();
        bead::bdq::created_repo(&args)
    }

    #[test_id(tbdfwzk)]
    #[test]
    fn an_alarm_recurrence_of_a_terminal_incident_is_created_carrying_its_repo() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_792_800_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        c.repo_declared = Some("spira");
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-old".into(),
            status: BeadStatus::Terminal,
            external_ref: Some("incident:slow-query".into()),
            labels: vec![format!("ref:{}", decide::ref_hash("incident:slow-query"))],
            closed_at: Some("2026-10-08T00:00:00Z".into()),
        });
        let mut log = vec![];
        let out = alarm_owner(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:slow-query",
            "SLOW STORE",
            b"p",
            "spira,incident",
            &mut log,
        );
        let Some(FileOutcome::Filed(id)) = out else {
            panic!("{log:?}")
        };
        assert!(bd.create_labels.borrow()[&id].contains("repo:spira"));
        assert_eq!(created_repo_of(&bd, &id).as_deref(), Some("spira"));
    }

    #[test_id(t145q7z)]
    #[test]
    fn a_first_filing_is_created_carrying_its_repo_and_an_unmapped_repo_falls_back_to_home() {
        let known = vec!["spira".to_string()];
        for (declared, want, warns) in [("spira", "spira", false), ("nope", "spira", true)] {
            let bd = FakeBd::new();
            let mailer = FakeMailer::default();
            let clock = FixedClock(1_000_000);
            let mut c = cfg(&known);
            c.repo_declared = Some(declared);
            let mut log = vec![];
            let out = file_one(
                &bd,
                &mailer,
                &clock,
                &c,
                "incident:first",
                "t",
                b"p",
                "spira,incident",
                &mut log,
            );
            let FileOutcome::Filed(id) = out else {
                panic!("{log:?}")
            };
            assert_eq!(created_repo_of(&bd, &id).as_deref(), Some(want));
            assert_eq!(
                log.iter()
                    .any(|l| l.contains("no entry in the repository map")),
                warns,
                "{log:?}"
            );
        }
    }

    #[test_id(t8p16lm)]
    #[test]
    fn a_repo_label_the_caller_already_passed_is_not_duplicated_or_overridden() {
        let known = vec!["spira".to_string(), "other".to_string()];
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let mut c = cfg(&known);
        c.repo_declared = Some("spira");
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:own",
            "t",
            b"p",
            "spira,incident,repo:other",
            &mut log,
        );
        let FileOutcome::Filed(id) = out else {
            panic!("{log:?}")
        };
        assert_eq!(bd.create_labels.borrow()[&id].matches("repo:").count(), 1);
        assert_eq!(created_repo_of(&bd, &id).as_deref(), Some("other"));
    }

    #[test_id(tanf5d3)]
    #[test]
    fn an_alarm_with_no_bead_history_stays_a_topic_only() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_792_800_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let out = alarm_owner(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:never-filed",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        assert!(out.is_none());
        assert_eq!(bd.created.borrow().len(), 0);
    }

    /// A terminal incident superseded by a live bead has its fix in flight: the recurrence
    /// bumps it and files nothing (law-a-bug-with-a-fix-in-flight-depends-on-it).
    #[test_id(t2cl1iy)]
    #[test]
    fn a_recurrence_across_a_supersede_to_a_live_bead_files_nothing() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_790_812_800);
        let known = vec!["spira".to_string()];
        let c = cfg(&known);
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-dup".into(),
            status: BeadStatus::Terminal,
            external_ref: Some("basefail:r:test-a.sh".into()),
            labels: vec![],
            closed_at: Some("2026-09-30T00:00:00Z".into()),
        });
        bd.successors
            .borrow_mut()
            .insert("sp-dup".into(), "sp-fix".into());
        let mut log = vec![];
        for _ in 0..2 {
            let out = file_one(
                &bd,
                &mailer,
                &clock,
                &c,
                "basefail:r:test-a.sh",
                "t",
                b"p",
                "spira",
                &mut log,
            );
            assert!(matches!(out, FileOutcome::Filed(ref id) if id == "sp-dup"));
        }
        assert_eq!(
            bd.created.borrow().len(),
            0,
            "no bead filed while the fix is in flight"
        );
        assert_eq!(
            bd.notes.borrow().get("sp-dup").map(Vec::len),
            Some(1),
            "only the first payload is noted; later recurrences update the counter label"
        );
        assert!(
            bd.label_list("", "sp-dup")
                .iter()
                .any(|l| l.starts_with("recurrence:")),
            "the counter label records the recurrence"
        );

        bd.successors.borrow_mut().clear();
        file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "basefail:r:test-a.sh",
            "t",
            b"p",
            "spira",
            &mut log,
        );
        assert_eq!(
            bd.created.borrow().len(),
            1,
            "with no live successor the recurrence files fresh"
        );
    }

    /// A handed-on but non-terminal incident (SUBMITTED) still absorbs the recurrence: its
    /// row can still move, so the existing bead stays the incident's identity.
    // covers: UC-ops-detection-remediation-03
    #[test_id(tdrdak5)]
    #[test]
    fn a_recurrence_of_a_submitted_incident_still_reopens_it() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_790_812_800);
        let known = vec!["spira".to_string()];
        let c = cfg(&known);
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-submitted".into(),
            status: BeadStatus::Closed,
            external_ref: Some("incident:sub".into()),
            labels: vec![],
            closed_at: Some("2026-09-30T00:00:00Z".into()),
        });
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:sub",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out, FileOutcome::Filed(ref id) if id == "sp-submitted"));
        assert_eq!(bd.created.borrow().len(), 0);
        assert_eq!(*bd.reopened.borrow(), vec!["sp-submitted".to_string()]);
    }

    #[test_id(tmryrh7)]
    #[test]
    fn a_fenrir_page_names_the_incident_not_the_filing_process() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        let prov = decide::provenance(
            "spira-run-landing_2dstart-landing.service",
            "agent-swarm-test",
            "?",
        );
        c.provenance = &prov;
        c.cause = "gate-unjudged";
        c.fenrir_at = 5;
        let mut log = vec![];
        let mut id = String::new();
        for _ in 0..6 {
            let FileOutcome::Filed(i) = file_one(
                &bd,
                &mailer,
                &FixedClock(1_000_000),
                &c,
                "gate-unjudged:remarkable-pipeline:phase-cap",
                "remarkable-pipeline's gate cannot judge: phase-cap",
                b"p",
                "spira,incident",
                &mut log,
            ) else {
                panic!()
            };
            id = i;
        }
        let sent = mailer.sent.borrow();
        assert_eq!(sent.len(), 1);
        let s = &sent[0];
        assert!(
            s.contains(&id) && s.contains("phase-cap") && s.contains("gate-unjudged"),
            "{s}"
        );
        assert!(
            !s.contains("spira-run-sentinel") && !s.contains(": ?"),
            "{s}"
        );
        assert!(
            !s.starts_with(&id),
            "mail lint refuses a subject that leads with a bead id: {s}"
        );
        let body = &mailer.bodies.borrow()[0];
        assert!(
            body.contains(
                "Filed by spira-run-landing_2dstart-landing.service on agent-swarm-test\n"
            ),
            "{body}"
        );
        assert!(body.contains("Last run: recurrence 5 at "), "{body}");
        let default = mailer.defaults.borrow()[0].clone();
        let (args, wire) = crate::real::question(s, &default, body);
        let kinds = testkit::manifest_dir().join("../spira/mail/kinds");
        let input = mail::lint::LintInput {
            from: "Incident <incident@spira>",
            subject: s,
            kind: "question",
            default: args.default,
            urgent: false,
            body: &wire,
            digest: false,
        };
        assert_eq!(mail::lint::lint_check(&input, &kinds, "sp"), Ok(()));
    }

    #[test_id(tuyihe3)]
    #[test]
    fn a_fenrir_body_omits_filed_by_when_no_unit_is_known() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        let prov = decide::provenance("?", "h", "?");
        c.provenance = &prov;
        c.fenrir_at = 1;
        let mut log = vec![];
        for _ in 0..2 {
            file_one(
                &bd,
                &mailer,
                &FixedClock(1_000_000),
                &c,
                "incident:z",
                "z",
                b"p",
                "spira,incident",
                &mut log,
            );
        }
        let body = &mailer.bodies.borrow()[0];
        assert!(!body.contains("Filed by"), "{body}");
        assert!(body.contains("Last run: recurrence 1 at "), "{body}");
    }

    #[test_id(tb084tk)]
    #[test]
    fn a_failed_unit_fenrir_carries_its_run_and_exit_status() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        c.fenrir_at = 1;
        let payload = crate::intake::systemd_payload(
            "x.service",
            "h",
            "2026-11-17T00:00:00Z",
            "Result=exit-code\nExecMainStatus=3\nInvocationID=abc\n",
        );
        let mut log = vec![];
        for _ in 0..2 {
            file_one(
                &bd,
                &mailer,
                &FixedClock(1_000_000),
                &c,
                "incident:x.service",
                "incident: x.service failed",
                payload.as_bytes(),
                "spira,incident",
                &mut log,
            );
        }
        let sent = mailer.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("x.service"), "{}", sent[0]);
        let body = &mailer.bodies.borrow()[0];
        assert!(
            body.contains("ExecMainStatus=3") && body.contains("InvocationID=abc"),
            "{body}"
        );
    }

    // covers: UC-ops-detection-remediation-07
    #[test_id(tst681j)]
    #[test]
    fn fenrir_threshold_escalates_exactly_once() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-existing".into(),
            status: BeadStatus::Open,
            external_ref: Some("incident:y".into()),
            labels: vec![],
            closed_at: None,
        });
        c.fenrir_at = 1;
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:y",
            "y failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out, FileOutcome::Filed(_)));
        assert_eq!(
            mailer.sent.borrow().len(),
            1,
            "first crossing escalates once"
        );

        let out2 = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:y",
            "y failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out2, FileOutcome::Filed(_)));
        assert_eq!(
            mailer.sent.borrow().len(),
            1,
            "a bead already labelled fenrir is never paged twice"
        );
    }

    struct NoStore;

    impl mail::bead::Bd for NoStore {
        fn run(&self, _args: &[String], _stdin: Option<&str>) -> mail::bead::BdOut {
            mail::bead::BdOut::ok("")
        }
        fn close(&self, _id: &str, _reason: &str) -> Result<(), spira_store::lc_call::LcError> {
            Ok(())
        }
        fn ensure_ask(&self, _id: &str, _work_bead: &str, _subject: &str) -> Result<(), String> {
            Ok(())
        }
    }

    // covers: UC-operator-channel-05
    #[test_id(te9uh2x)]
    #[test]
    fn the_fenrir_escalation_clears_the_mail_lint_unmodified() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        bd.rows.borrow_mut().push(BeadRow {
            id: "sp-existing".into(),
            status: BeadStatus::Open,
            external_ref: Some("incident:y".into()),
            labels: vec![],
            closed_at: None,
        });
        c.fenrir_at = 1;
        file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:y",
            "y failed",
            b"payload",
            "spira,incident",
            &mut vec![],
        );
        let (subject, default, body) = (
            mailer.sent.borrow()[0].clone(),
            mailer.defaults.borrow()[0].clone(),
            mailer.bodies.borrow()[0].clone(),
        );

        let tmp = testkit::TempDir::new("incident-fenrir");
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("run")).unwrap();
        let env = mail::env::Env {
            mail_root: root.join("mail"),
            kinds_dir: testkit::manifest_dir().join("../spira/mail/kinds"),
            index_file: root.join("index"),
            mute: false,
            loom_budget_ms: 1000,
            repeat_window_s: 0,
            tidy_fresh_s: 0,
            id_prefix: "sp".into(),
            ask_label: String::new(),
            db: String::new(),
            bd_conn_retries: 1,
            operator_actor: "operator".into(),
            run_dir: root.join("run"),
            home: root.clone(),
            mail_from: None,
            lint_considered: None,
            repeat_considered: None,
            operator_considered: None,
            statute_guards: String::new(),
            statute_considered: None,
            allow_blocking: false,
            bead_id: None,
            lock_timeout_ms: 1000,
            condition: None,
        };
        let (args, full_body) = crate::real::question(&subject, &default, &body);
        mail::cmds::send(&NoStore, &env, &args, full_body).unwrap();
        let files: Vec<_> = std::fs::read_dir(root.join("mail/operator/new"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(files.len(), 1);
        let text = std::fs::read_to_string(files[0].path()).unwrap();
        assert!(
            text.contains("## Default") && text.contains("recurred"),
            "{text}"
        );
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(to78odn)]
    #[test]
    fn declared_repo_is_written_to_the_lifecycle_row() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string(), "dumpstar".to_string()];
        let mut c = cfg(&known);
        c.repo_declared = Some("dumpstar");
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "basefail-local:dumpstar:t:FAIL:1",
            "r failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        let FileOutcome::Filed(id) = out else {
            panic!()
        };
        assert_eq!(created_repo_of(&bd, &id).as_deref(), Some("dumpstar"));
        assert!(bd.create_labels.borrow()[&id]
            .split(',')
            .any(|l| l == "plan"));
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(taeqrrn)]
    #[test]
    fn an_undeclared_repo_files_against_the_home_repo_with_no_triage_label() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        c.repo_declared = None;
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:z",
            "z failed",
            b"payload",
            "spira,incident",
            &mut log,
        );
        let id = match out {
            FileOutcome::Filed(id) => id,
            _ => panic!(),
        };
        assert_eq!(created_repo_of(&bd, &id).as_deref(), Some("spira"));
        assert!(!bd
            .label_list("db", &id)
            .contains(&"needs-repo-triage".to_string()));
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(tgb2qup)]
    #[test]
    fn a_plan_route_with_no_plan_label_stays_unfiled_naming_the_key() {
        let bd = FakeBd::new();
        let known = vec!["spira".to_string(), "dumpstar".to_string()];
        let mut c = cfg(&known);
        c.repo_declared = Some("dumpstar");
        c.plan_labels = None;
        let mut log = vec![];
        let out = file_one(
            &bd,
            &FakeMailer::default(),
            &FixedClock(1_000_000),
            &c,
            "basefail-local:dumpstar:t:FAIL:1",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        assert!(matches!(out, FileOutcome::Refused), "{out:?}");
        assert!(
            log.last().is_some_and(|l| l.contains("SPIRA_PLAN_LABEL")),
            "{log:?}"
        );
        assert!(bd.created.borrow().is_empty());
    }

    // covers: UC-ops-detection-remediation-08
    #[test_id(tnwnzhs)]
    #[test]
    fn delivers_default_is_action() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &cfg(&known),
            "incident:d1",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        let id = match out {
            FileOutcome::Filed(id) => id,
            _ => panic!(),
        };
        let labels = bd.label_list("db", &id);
        assert!(labels.contains(&"delivers:action".to_string()));
        assert!(!labels.iter().any(|l| l.starts_with("delivers:note:")));
    }

    // covers: UC-ops-detection-remediation-08
    #[test_id(tzzkdsl)]
    #[test]
    fn delivers_note_inside_run_creates_the_ledger_directory_and_is_stamped() {
        let run_dir = testkit::TempDir::new("sp-0ekp7-run-rs-note-in");
        let ledger = run_dir.join("sop/applied.jsonl");
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        let run_str = run_dir.to_str().unwrap().to_string();
        let ledger_str = ledger.to_str().unwrap().to_string();
        c.spira_run = &run_str;
        c.sop_ledger = &ledger_str;
        c.delivers_pref = Some("note");
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:d2",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        let id = match out {
            FileOutcome::Filed(id) => id,
            _ => panic!(),
        };
        let labels = bd.label_list("db", &id);
        assert!(
            labels.contains(&format!("delivers:note:{ledger_str}")),
            "{labels:?}"
        );
        assert!(!labels.contains(&"delivers:action".to_string()));
        assert!(ledger.parent().unwrap().is_dir(), "the ledger's directory must exist — the criterion must be reachable, not just look reachable");
    }

    // covers: UC-ops-detection-remediation-08
    #[test_id(t2vp078)]
    #[test]
    fn delivers_note_outside_run_falls_back_to_action_and_logs_outside() {
        let run_dir = testkit::TempDir::new("sp-0ekp7-run-rs-note-out");
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        let run_str = run_dir.to_str().unwrap().to_string();
        c.spira_run = &run_str;
        c.sop_ledger = "somewhere/else/applied.jsonl";
        c.delivers_pref = Some("note");
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:d3",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        let id = match out {
            FileOutcome::Filed(id) => id,
            _ => panic!(),
        };
        let labels = bd.label_list("db", &id);
        assert!(labels.contains(&"delivers:action".to_string()));
        assert!(!labels.iter().any(|l| l.starts_with("delivers:note:")));
        assert!(log.iter().any(|l| l.contains("outside")), "{log:?}");
    }

    // covers: UC-ops-detection-remediation-08
    #[test_id(t0hnpq0)]
    #[test]
    fn delivers_action_mode_writes_that_label_verbatim() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        c.delivers_pref = Some("action");
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:d5",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        let id = match out {
            FileOutcome::Filed(id) => id,
            _ => panic!(),
        };
        let labels = bd.label_list("db", &id);
        assert!(labels.contains(&"delivers:action".to_string()));
    }

    // covers: UC-ops-detection-remediation-08
    #[test_id(tag3xpe)]
    #[test]
    fn delivers_unrecognised_value_writes_no_label_and_logs_it() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let mut c = cfg(&known);
        c.delivers_pref = Some("bogus");
        let mut log = vec![];
        let out = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:d4",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        );
        let id = match out {
            FileOutcome::Filed(id) => id,
            _ => panic!(),
        };
        let labels = bd.label_list("db", &id);
        assert!(
            !labels.iter().any(|l| l.starts_with("delivers:")),
            "{labels:?}"
        );
        assert!(log.iter().any(|l| l.contains("unrecognised")), "{log:?}");
    }

    #[test_id(thqg9n8)]
    #[test]
    fn epoch_date_matches_known_values() {
        // Verified against `date -u -d @1790812800 +%Y-%m-%d` => 2026-10-01.
        assert_eq!(epoch_to_date(1_790_812_800), "2026-10-01");
        assert_eq!(parse_iso8601("2026-10-01T00:00:00Z"), Some(1_790_812_800));
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
    }

    #[test_id(tc78irl)]
    #[test]
    fn since_date_subtracts_lookback_days() {
        // 1_790_812_800 - 7*86400 = 1_790_208_000 => `date -u` 2026-09-24.
        assert_eq!(since_date(1_790_812_800, 7), "2026-09-24");
    }

    #[test_id(tdsh2ao)]
    #[test]
    fn provenance_format() {
        assert_eq!(
            decide::provenance("foo.service", "host1", "tmp/x"),
            "foo.service on host1: tmp/x"
        );
    }

    fn row(
        id: &str,
        status: BeadStatus,
        reference: &str,
        labels: Vec<String>,
        closed_at: Option<&str>,
    ) -> BeadRow {
        BeadRow {
            id: id.into(),
            status,
            external_ref: Some(reference.into()),
            labels,
            closed_at: closed_at.map(str::to_string),
        }
    }

    // covers: UC-ops-detection-remediation-01
    #[test_id(twumf16)]
    #[test]
    fn n_filings_of_one_ref_leave_one_bead_and_log_n_minus_one_recurrences_whatever_the_labels_or_repo(
    ) {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string(), "dumpstar".to_string()];
        let mut log = vec![];
        let mut c = cfg(&known);
        let callers = [
            ("spira,incident", "spira"),
            ("spira,incident,extra", "dumpstar"),
            ("other", "spira"),
            ("spira,incident", "dumpstar"),
        ];
        for (labels, repo) in callers {
            c.repo_declared = Some(repo);
            file_one(
                &bd,
                &mailer,
                &clock,
                &c,
                "incident:same",
                "t",
                b"p",
                labels,
                &mut log,
            );
        }
        assert_eq!(bd.created.borrow().len(), 1);
        assert_eq!(
            log.iter()
                .filter(|l| l.contains("incident:same recurred"))
                .count(),
            callers.len() - 1,
            "{log:?}"
        );
    }

    // covers: UC-ops-detection-remediation-03
    #[test_id(trhfhux)]
    #[test]
    fn a_recurrence_inside_the_lookback_reopens_the_closed_bead_and_one_outside_files_a_new_one() {
        let known = vec!["spira".to_string()];
        let c = cfg(&known); // lookback: 7 days
        let clock = FixedClock(1_790_812_800); // 2026-10-01
        for (closed_at, reopened) in [
            ("2026-09-28T00:00:00Z", true),
            ("2026-09-01T00:00:00Z", false),
        ] {
            let bd = FakeBd::new();
            let mailer = FakeMailer::default();
            bd.rows.borrow_mut().push(row(
                "sp-closed",
                BeadStatus::Closed,
                "incident:lb",
                vec![],
                Some(closed_at),
            ));
            let mut log = vec![];
            let out = file_one(
                &bd,
                &mailer,
                &clock,
                &c,
                "incident:lb",
                "t",
                b"p",
                "spira,incident",
                &mut log,
            );
            let FileOutcome::Filed(id) = out else {
                panic!("expected Filed")
            };
            assert_eq!(
                *bd.reopened.borrow() == vec!["sp-closed".to_string()],
                reopened,
                "closed {closed_at}: {log:?}"
            );
            assert_eq!(id == "sp-closed", reopened, "closed {closed_at}");
            assert_eq!(
                bd.created.borrow().len(),
                usize::from(!reopened),
                "closed {closed_at}"
            );
        }
    }

    // covers: UC-ops-detection-remediation-04
    #[test_id(tnuwazb)]
    #[test]
    fn the_dedup_lookup_is_label_keyed_makes_no_bd_show_and_still_finds_a_legacy_bead() {
        let bd = FakeBd::new();
        let mailer = FakeMailer::default();
        let clock = FixedClock(1_000_000);
        let known = vec!["spira".to_string()];
        let c = cfg(&known);
        let mut log = vec![];
        let FileOutcome::Filed(first) = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:keyed",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        ) else {
            panic!()
        };
        assert!(bd
            .label_list("db", &first)
            .contains(&format!("ref:{}", decide::ref_hash("incident:keyed"))));
        bd.rows.borrow_mut().push(row(
            "sp-legacy",
            BeadStatus::Open,
            "incident:old",
            vec!["spira".into()],
            None,
        ));
        let FileOutcome::Filed(again) = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:keyed",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        ) else {
            panic!()
        };
        let FileOutcome::Filed(legacy) = file_one(
            &bd,
            &mailer,
            &clock,
            &c,
            "incident:old",
            "t",
            b"p",
            "spira,incident",
            &mut log,
        ) else {
            panic!()
        };
        assert_eq!((again, legacy), (first, "sp-legacy".to_string()));
        assert_eq!(
            bd.created.borrow().len(),
            1,
            "only the first filing created a bead"
        );
        assert_eq!(*bd.shows.borrow(), 0, "no bd show on the dedup path");
    }

    // covers: UC-ops-detection-remediation-07
    #[test_id(trbq8jb)]
    #[test]
    fn an_exempt_ref_still_counts_its_recurrences_but_is_never_labelled_or_paged() {
        let known = vec!["spira".to_string()];
        for exempt in [false, true] {
            let bd = FakeBd::new();
            let mailer = FakeMailer::default();
            let mut c = cfg(&known);
            c.fenrir_at = 3;
            c.fenrir_exempt = exempt;
            let mut log = vec![];
            let mut id = String::new();
            for _ in 0..5 {
                let FileOutcome::Filed(i) = file_one(
                    &bd,
                    &mailer,
                    &FixedClock(1_000_000),
                    &c,
                    "incident:fx",
                    "t",
                    b"p",
                    "spira,incident",
                    &mut log,
                ) else {
                    panic!()
                };
                id = i;
            }
            let labels = bd.label_list("db", &id);
            let counter = labels
                .iter()
                .find(|l| l.starts_with("recurrence:"))
                .cloned()
                .unwrap_or_default();
            assert!(
                counter.starts_with("recurrence:4@"),
                "exempt={exempt}: {counter}"
            );
            assert_eq!(
                labels.contains(&"fenrir".to_string()),
                !exempt,
                "exempt={exempt}"
            );
            assert_eq!(
                mailer.sent.borrow().len(),
                usize::from(!exempt),
                "exempt={exempt}"
            );
        }
    }
}

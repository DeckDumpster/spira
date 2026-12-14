//! The broker's side of the steward: dispatching the pass when a Skuld request finishes with
//! drafts, and `work verdict`. The steward files nothing: a pass and a returned draft's redraft
//! are filed here.

use ::bead::steward::{self, Called, Pass, Said, Sources, Target, Verdict};
use ::bead::{draft_key, DraftMark};
use spira_config::fact_kind::{FactKind, STEWARD_DEPARTURE, STEWARD_DRAFT_RETURN};

mod change;

use crate::{CANNOT_TELL, REFUSED};

pub struct Row {
    pub title: String,
    pub description: String,
    pub notes: String,
    pub priority: i64,
    pub labels: Vec<String>,
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

impl Row {
    /// The drafts side of `id`'s notes: what its own session wrote.
    fn session(&self, id: &str) -> Result<::bead::Session, (i32, String)> {
        ::bead::Session::read(&self.notes, &self.metadata).map_err(|e| (CANNOT_TELL, e.why(id)))
    }

    fn contract_fix(&self) -> bool {
        let fix = spira_config::scoped_stop::CONTRACT_FIX_LABEL;
        self.labels.iter().any(|l| l == fix)
    }

    fn repo(&self) -> Option<&str> {
        self.labels.iter().find_map(|l| l.strip_prefix("repo:"))
    }
}

/// A submitted item's row: the tip it stands at, and whether that tip still awaits delivery.
#[derive(Clone, Debug)]
pub struct Standing {
    pub tip: String,
    pub awaits: bool,
}

/// The newest applied `Submit` of an `ops-bead` timeline.
pub(crate) fn last_submit(timeline: &str) -> Option<i64> {
    let timeline: serde_json::Value = serde_json::from_str(timeline).ok()?;
    timeline["events"]
        .as_array()?
        .iter()
        .filter(|e| e["event"] == "Submit" && e["applied"] == "1")
        .filter_map(|e| e["at"].as_str()?.parse().ok())
        .max()
}

/// What the broker reads and writes for the steward.
pub trait World {
    fn row(&self, id: &str) -> Result<Row, String>;
    fn has_brief(&self, repo: &str) -> Result<bool, String>;
    /// The brief and tree at `rev`, or at the landing ref.
    fn sources(&self, repo: &str, rev: Option<&str>) -> Result<Box<dyn Sources>, String>;
    /// The paths `base..tip` changes, and its diff.
    fn changed(&self, repo: &str, base: &str, tip: &str) -> Result<(Vec<String>, String), String>;
    fn facts(&self, item: &str) -> Result<spira_config::change_pass::Facts, String>;
    fn record(&mut self, item: &str, kind: FactKind, cause: &str) -> Result<(), String>;
    fn captured(&self, item: &str, tip: &str) -> Result<Vec<String>, String>;
    fn standing(&self, item: &str) -> Result<Standing, String>;
    /// When the item was last submitted, if its history says.
    fn submitted_at(&self, item: &str) -> Option<i64>;
    fn send_back(&mut self, item: &str, tip: &str, why: &str) -> Result<(), String>;
    fn is_home(&self, repo: &str) -> Result<bool, String>;
    /// The bead's own `github:` reference, if it has one.
    fn github_ref(&self, id: &str) -> Result<Option<String>, String>;
    /// The surfaces the repository's open amendments name, which the change pass treats as listed.
    fn covered(&self, _repo: &str) -> Vec<String> {
        Vec::new()
    }
    #[allow(clippy::too_many_arguments)]
    fn file(
        &mut self,
        title: &str,
        persona: &str,
        repo: &str,
        body: &str,
        priority: i64,
        issue: crate::bd::Issue,
        contract_fix: bool,
    ) -> Result<String, String>;
    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String>;
    fn note(&mut self, id: &str, text: &str) -> Result<(), String>;
    fn now(&self) -> i64;
    fn count(&mut self, verdict: &Counted);
}

pub(crate) const DRAFT_PASS: &str = "draft";
pub(crate) const CHANGE_PASS: &str = "change";

/// One verdict, as telemetry sends it.
#[derive(Debug, PartialEq, Eq)]
pub struct Counted {
    pub product: String,
    /// [`DRAFT_PASS`] or [`CHANGE_PASS`].
    pub pass: &'static str,
    pub verdict: &'static str,
    pub seconds: i64,
    pub adds_mechanism: String,
    pub existing: String,
}

fn cannot<T>(what: &str, r: Result<T, String>) -> Result<T, (i32, String)> {
    r.map_err(|e| (CANNOT_TELL, format!("cannot tell: {what}: {e}")))
}

fn refused(why: impl std::fmt::Display) -> (i32, String) {
    (REFUSED, format!("refused: work verdict: {why}"))
}

fn unfiled(session: &::bead::Session, row: &Row) -> Vec<String> {
    ::bead::draft_dispositions(session, &row.metadata)
        .into_iter()
        .filter(|(_, d)| *d == ::bead::Disposition::Unfiled)
        .map(|(t, _)| t)
        .collect()
}

/// Whether `request`'s source is a GitHub issue the intake trusted ([`drafts::issue`]).
pub(crate) fn issue_sourced(request: &str, world: &dyn World) -> Result<bool, String> {
    let github = |id: &str| world.github_ref(id).map(Option::unwrap_or_default);
    drafts::issue::sourced_by(
        &world.row(request)?.description,
        &github(request)?,
        |origin| Ok((world.row(origin)?.description, github(origin)?)),
    )
}

/// [`issue_sourced`] of the request a pass reads, or of the one its item was drafted from.
fn reads_an_issue(target: &Target, row: &Row, world: &dyn World) -> Result<bool, String> {
    let request = match target {
        Target::Request(id) => Some(id.as_str()),
        Target::Item(_) => row
            .metadata
            .get(drafts::DRAFTED_BY_KEY)
            .and_then(|v| v.as_str()),
        Target::Upkeep(_) => None,
    };
    request.map_or(Ok(false), |r| issue_sourced(r, world))
}

/// The pass that reads an issue-sourced draft asks nobody: the departure note is the record.
pub fn ask_refusal(verb: &str, bound: &str, world: &dyn World) -> Option<(i32, String)> {
    let found = (|| {
        let Some(pass) = Pass::parse(&world.row(bound)?.description) else {
            return Ok(None);
        };
        let (Target::Request(id) | Target::Item(id)) = &pass.target else {
            return Ok(None);
        };
        // The change pass at submit reads an issue item as any other.
        if change_of(&pass, world).map_err(|(_, why)| why)?.is_some() {
            return Ok(None);
        }
        let row = world.row(id)?;
        Ok::<_, String>(reads_an_issue(&pass.target, &row, world)?.then(|| (id.clone(), row.title)))
    })();
    match found {
        Ok(None) => None,
        Ok(Some((id, title))) => Some((
            REFUSED,
            format!("refused: work {verb}: {bound} reads {id}, from a GitHub issue the operator filed, which takes precedence over the brief, so this pass asks nobody. The departure note is the record: `work verdict \"{title}\" departs --quote \"<the draft's words>\"` with brief: \"<line>\" on stdin"),
        )),
        Err(e) => Some((CANNOT_TELL, format!("cannot tell: work {verb}: {e}"))),
    }
}

/// Files the pass for `request` when its repository has a brief and it holds a draft to file.
/// `Ok` carries the pass filed, if one was.
pub fn dispatch(request: &str, world: &mut dyn World) -> Result<Option<String>, (i32, String)> {
    let left = |e: String| {
        (CANNOT_TELL, format!("cannot tell: {request} was left WORKING; its steward pass was not dispatched (run work done again): {e}"))
    };
    let row = world.row(request).map_err(left)?;
    let Some(repo) = row.repo().map(str::to_string) else {
        return Ok(None);
    };
    let session = row.session(request)?;
    let waiting = steward::unjudged(&session, &row.metadata);
    if waiting.is_empty() {
        return Ok(None);
    }
    if issue_sourced(request, world).map_err(left)? {
        return Ok(None);
    }
    let drafts = Called::drafts_of(&session, &waiting);
    if Called::recorded(&row.metadata).is_some_and(|c| c.drafts == drafts)
        || !world.has_brief(&repo).map_err(left)?
    {
        return Ok(None);
    }
    let ready = world.now();
    let pass = Pass {
        target: Target::Request(request.to_string()),
        repo: repo.clone(),
        ready,
        change: None,
    };
    let id = world
        .file(
            &format!("Steward pass: {request}"),
            steward::RUNE,
            &repo,
            &pass.body(),
            row.priority,
            crate::bd::Issue::Unstated,
            row.contract_fix(),
        )
        .map_err(left)?;
    world
        .set_metadata(
            request,
            steward::PASS_KEY,
            &Called {
                pass: id.clone(),
                ready,
                drafts,
            }
            .encode(),
        )
        .map_err(left)?;
    Ok(Some(id))
}

fn pass_of(bound: &str, world: &dyn World) -> Result<Pass, (i32, String)> {
    let row = cannot(&format!("reading {bound}"), world.row(bound))?;
    Pass::parse(&row.description).ok_or_else(|| {
        refused(format!(
            "{bound} is not a steward pass: its body names no Request or Item"
        ))
    })
}

/// The tip a pass on an item reads. A pass filed with an express item names none, and takes the
/// one its landing recorded as skipped.
fn change_of(
    pass: &Pass,
    world: &dyn World,
) -> Result<Option<(String, steward::Change)>, (i32, String)> {
    let Target::Item(item) = &pass.target else {
        return Ok(None);
    };
    if let Some(change) = &pass.change {
        return Ok(Some((item.clone(), change.clone())));
    }
    let facts = cannot(&format!("reading {item}'s facts"), world.facts(item))?;
    Ok(
        spira_config::change_pass::skipped(&facts).map(|(tip, base)| {
            let change = steward::Change {
                tip: tip.to_string(),
                base: base.to_string(),
            };
            (item.clone(), change)
        }),
    )
}

/// A pass ends only once every draft it was called for has a verdict.
pub fn unjudged(bound: &str, world: &dyn World) -> Option<(i32, String)> {
    let found = (|| {
        let pass = pass_of(bound, world)?;
        if let Some((id, change)) = change_of(&pass, world)? {
            return change::unjudged(&id, &change, world);
        }
        Ok::<_, (i32, String)>(match &pass.target {
            Target::Upkeep(_) => vec![],
            Target::Request(id) => {
                let row = cannot(&format!("reading {id}"), world.row(id))?;
                steward::unjudged(&row.session(id)?, &row.metadata)
            }
            Target::Item(id) => {
                let row = cannot(&format!("reading {id}"), world.row(id))?;
                steward::recorded(&row.metadata, &row.title)
                    .map_or_else(|| vec![row.title.clone()], |_| vec![])
            }
        })
    })();
    match found {
        Ok(missing) if missing.is_empty() => None,
        Ok(missing) => Some((
            REFUSED,
            format!(
                "refused: work done: no verdict yet for {}; record each with `work verdict`",
                missing
                    .iter()
                    .map(|t| format!("\"{t}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
        Err(refusal) => Some(refusal),
    }
}

/// The request as the operator filed it, and its id: a redraft's origin, else the row itself.
fn as_filed(id: &str, row: &Row, world: &dyn World) -> Result<(String, String), (i32, String)> {
    match steward::redraft_of(&row.description) {
        Some(origin) => {
            let first = cannot(&format!("reading {origin}"), world.row(origin))?;
            Ok((origin.to_string(), first.description))
        }
        None => Ok((id.to_string(), row.description.clone())),
    }
}

/// `work verdict show`: the request as filed, its drafts and the brief, and nothing else the
/// request's notes hold.
pub fn show(bound: &str, world: &dyn World) -> Result<String, (i32, String)> {
    let pass = pass_of(bound, world)?;
    if let Some((id, change)) = change_of(&pass, world)? {
        return change::show(&id, &pass.repo, &change, world);
    }
    if let Target::Upkeep(head) = &pass.target {
        let row = cannot(&format!("reading {bound}"), world.row(bound))?;
        let sources = cannot("reading the brief", world.sources(&pass.repo, None))?;
        return Ok(format!(
            "# Upkeep of the brief after a landing, read at {head}\n\n{}\n\n# The brief\n\n{}\n",
            row.description.trim(),
            sources.brief().trim()
        ));
    }
    let (Target::Request(id) | Target::Item(id)) = &pass.target else {
        unreachable!("an upkeep pass was answered above")
    };
    let row = cannot(&format!("reading {id}"), world.row(id))?;
    let mut out = match &pass.target {
        Target::Upkeep(_) => unreachable!("an upkeep pass was answered above"),
        Target::Request(id) => {
            let (origin, filed) = as_filed(id, &row, world)?;
            format!(
                "# The request as filed ({origin}): {}\n\n{}\n",
                row.title,
                filed.trim()
            )
        }
        Target::Item(id) => {
            let heading = if cannot(
                "reading the request's source",
                reads_an_issue(&pass.target, &row, world),
            )? {
                "An item from a GitHub issue the operator filed, which takes precedence over the brief: your verdict (fits, fits-with or departs) is a note and holds nothing"
            } else {
                "An express item, read after it lands"
            };
            format!(
                "# {heading} ({id}): {}\n\nVerdict title: {}\n\n{}\n",
                row.title,
                row.title,
                row.description.trim()
            )
        }
    };
    if let Target::Request(id) = &pass.target {
        let session = row.session(id)?;
        for title in unfiled(&session, &row) {
            if let Some(draft) = ::bead::proposed_body(&session, &title) {
                let open = draft.open.map(|o| format!("\n\n{o}")).unwrap_or_default();
                let of = ::bead::replaced_by(&session, &title)
                    .map_or("Draft".to_string(), |item| format!("Replacement of {item}"));
                out.push_str(&format!("\n# {of}: {title}\n\n{}{open}\n", draft.body));
            }
        }
    }
    let sources = cannot("reading the brief", world.sources(&pass.repo, None))?;
    out.push_str(&format!(
        "\n# The product brief of {}, at its landing ref\n\n{}\n",
        pass.repo,
        sources.brief().trim()
    ));
    Ok(out)
}

fn parse(args: &[String], stdin: Option<&str>) -> Result<(String, Said), (i32, String)> {
    const USAGE: &str = "work verdict show | work verdict \"<draft title>\" fits|fits-with|return|departs [--quote <text>] [--adds-mechanism yes|no] [--existing <name|nothing>] [--unused-because <why>] [-]";
    let (Some(title), Some(call)) = (args.first(), args.get(1)) else {
        return Err(refused(format!("usage: {USAGE}")));
    };
    let mut said = Said {
        call: call.clone(),
        text: stdin.unwrap_or_default().to_string(),
        ..Said::default()
    };
    let mut rest = args[2..].iter();
    while let Some(flag) = rest.next() {
        let into = match flag.as_str() {
            "-" => continue,
            "--body-file" => {
                rest.next();
                continue;
            }
            "--quote" => &mut said.quote,
            "--adds-mechanism" => &mut said.adds_mechanism,
            "--existing" => &mut said.existing,
            "--unused-because" => &mut said.unused_because,
            other => return Err(refused(format!("unknown argument {other}; usage: {USAGE}"))),
        };
        *into = Some(
            rest.next()
                .ok_or_else(|| refused(format!("{flag} takes a value; usage: {USAGE}")))?
                .clone(),
        );
    }
    Ok((title.trim().to_string(), said))
}

fn redraft_body(
    request: &str,
    replacing: Option<&str>,
    title: &str,
    verdict: &Verdict,
    quote: &str,
    filed: &str,
    draft: &str,
) -> String {
    let quoted = |text: &str| {
        text.trim()
            .lines()
            .map(|l| format!("> {l}").trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let again = replacing.map_or("Draft it again under that title".to_string(), |item| {
        format!(
            "Send it again as `{}`",
            ::bead::replace_heading(item, title)
        )
    });
    format!(
        "The steward returned the draft \"{title}\" of {request}. {again}, answering what it missed.\n\n## What the draft missed\n\n{}\n\nThe words it objects to: \"{quote}\"\n\n## The request as filed\n\n{}\n\n## The returned draft\n\n{}\n\n{}",
        verdict.text,
        filed.trim(),
        quoted(draft),
        steward::drafts_section(&[title])
    )
}

/// Whether the returned request resolves to a GitHub issue: its own reference, else its first origin's.
pub(crate) fn has_issue(
    request: &str,
    origin: &str,
    github_ref: impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<bool, String> {
    if github_ref(request)?.is_some() {
        return Ok(true);
    }
    Ok(origin != request && github_ref(origin)?.is_some())
}

/// `work verdict`: records one verdict against a draft of the pass's request, or against its
/// express item. A return files the redraft request with the return as its input.
pub fn verdict(
    bound: &str,
    args: &[String],
    stdin: Option<&str>,
    world: &mut dyn World,
) -> Result<String, (i32, String)> {
    if args == ["show"] {
        return show(bound, world);
    }
    let (title, said) = parse(args, stdin)?;
    let pass = pass_of(bound, world)?;
    if let Some((item, change)) = change_of(&pass, world)? {
        return change::verdict(&item, &pass, &change, &title, said, world);
    }
    let (Target::Request(target) | Target::Item(target)) = &pass.target else {
        return Err(refused(format!(
            "{bound} is an upkeep pass: it owes no verdict; note any brief amendment you propose with `work note`, then `work done`"
        )));
    };
    let row = cannot(&format!("reading {target}"), world.row(target))?;
    let (origin, filed) = as_filed(target, &row, world)?;
    let issue = cannot(
        "reading the request's source",
        reads_an_issue(&pass.target, &row, world),
    )?;
    match (steward::Call::parse(&said.call), issue) {
        (Some(steward::Call::Return), true) => return Err(refused(format!(
            "{target} is from a GitHub issue the operator filed, which takes precedence over the brief, so nothing returns it; record the departure with `work verdict \"{title}\" departs --quote \"<the draft's words>\"` and brief: \"<line>\" on stdin, or give fits or fits-with"
        ))),
        (Some(steward::Call::Departs), false) => return Err(refused(
            "departs is for a draft or item from a GitHub issue the operator filed; give fits, fits-with or return",
        )),
        _ => {}
    }
    let (draft, request_body) = match &pass.target {
        Target::Request(_) => {
            let session = row.session(target)?;
            let draft = ::bead::proposed_body(&session, &title).ok_or_else(|| {
                refused(format!(
                    "{target} holds no draft titled \"{title}\"; {}",
                    ::bead::draft_titles_held(&session)
                ))
            })?;
            (draft.body, filed.clone())
        }
        Target::Item(_) if title != row.title.trim() => {
            return Err(refused(format!(
                "{target} is titled \"{}\"; give its verdict under that title",
                row.title
            )))
        }
        // A landed item has no request of its own here, so no quote is the request's.
        Target::Item(_) => (row.description.clone(), String::new()),
        Target::Upkeep(_) => unreachable!("an upkeep pass was refused above"),
    };
    if steward::recorded(&row.metadata, &title).is_some_and(|v| v.draft == steward::digest(&draft))
    {
        return Err(refused(format!(
            "\"{title}\" already has a verdict on this text; a draft takes one"
        )));
    }
    let sources = cannot(
        "reading what citations resolve against",
        world.sources(&pass.repo, None),
    )?;
    let asks_mechanism = cannot("reading the home repository", world.is_home(&pass.repo))?;
    let verdict = steward::judge(
        &said,
        &steward::Judged {
            draft: &draft,
            request_body: &request_body,
            asks_mechanism,
        },
        sources.as_ref(),
    )
    .map_err(refused)?;

    let mut answer = format!(
        "recorded {} for \"{title}\" on {target}",
        verdict.call.as_str()
    );
    if let (Target::Request(request), steward::Call::Return) = (&pass.target, verdict.call) {
        let body = redraft_body(
            request,
            ::bead::replaced_by(&row.session(request)?, &title).as_deref(),
            &title,
            &verdict,
            said.quote.as_deref().unwrap_or_default(),
            &filed,
            &draft,
        );
        let resolves = cannot(
            &format!("reading the issue of {request}"),
            has_issue(request, &origin, |id| world.github_ref(id)),
        )?;
        let redraft = cannot(
            "filing the redraft request; nothing was recorded",
            world.file(
                &format!("Redraft: {title}"),
                "skuld",
                &pass.repo,
                &body,
                row.priority,
                crate::bd::Issue::Redraft { request, resolves },
                row.contract_fix(),
            ),
        )?;
        cannot(&format!("{redraft} was filed (do not return it again) but the draft was not declined on {request}"), world.set_metadata(request, &draft_key(DraftMark::Declined, &title), &format!("returned by the steward; redraft requested in {redraft}")))?;
        answer.push_str(&format!("; {redraft} asks Skuld to redraft it"));
    }
    let fact = match verdict.call {
        steward::Call::Return => Some(STEWARD_DRAFT_RETURN),
        steward::Call::Departs => Some(STEWARD_DEPARTURE),
        steward::Call::Fits | steward::Call::FitsWith => None,
    };
    if let Some(kind) = fact {
        cannot(
            "recording the fact; the verdict was not recorded",
            world.record(target, kind, &format!("{} {title}", verdict.draft)),
        )?;
    }
    cannot(
        "recording the verdict",
        world.set_metadata(
            target,
            &draft_key(DraftMark::Verdict, &title),
            &verdict.encode(),
        ),
    )?;
    let departs = verdict.call == steward::Call::Departs;
    if matches!(pass.target, Target::Item(_)) || departs {
        let quoted = said
            .quote
            .as_deref()
            .filter(|_| departs)
            .map_or(String::new(), |q| {
                format!("The draft says: \"{}\"\n\n", q.trim())
            });
        let text = format!(
            "Steward verdict: {}\n\n{quoted}{}",
            verdict.call.as_str(),
            verdict.text
        );
        cannot(
            "noting the verdict on the item",
            world.note(target, text.trim_end()),
        )?;
    }
    let seconds = (world.now() - pass.ready).max(0);
    world.count(&Counted {
        product: pass.repo.clone(),
        pass: match pass.target {
            Target::Request(_) => DRAFT_PASS,
            Target::Item(_) | Target::Upkeep(_) => CHANGE_PASS,
        },
        verdict: verdict.call.as_str(),
        seconds,
        adds_mechanism: said.adds_mechanism.unwrap_or_default(),
        existing: said.existing.unwrap_or_default(),
    });
    Ok(answer)
}

/// The event a returned tip is sent back with; its reason bars that tip from being certified again.
pub(crate) fn return_event(tip: &str, why: &str) -> lifecycle::bead::BeadEventKind {
    lifecycle::bead::BeadEventKind::GateRed {
        tip: tip.to_string(),
        reason: lifecycle::reason::GateRedReason::PolicyViolation,
        step: Some(steward::RUNE.to_string()),
        message: Some(why.to_string()),
        deny: None,
    }
}

/// The real broker: the content store, `bead.sh`, the repository registry and `steward machinery`.
pub struct Live;

struct Tree {
    brief: String,
    root: std::path::PathBuf,
    land_ref: String,
    mechanisms: std::cell::OnceCell<Result<Vec<String>, String>>,
}

impl Sources for Tree {
    fn brief(&self) -> &str {
        &self.brief
    }

    fn path_exists(&self, path: &str) -> bool {
        let object = format!("{}:{path}", self.land_ref);
        state_store::phases::child("git", || {
            crate::proc::bounded("git")
                .map_err(std::io::Error::other)?
                .arg("-C")
                .arg(&self.root)
                .args(["cat-file", "-e", &object])
                .output()
        })
        .is_ok_and(|o| o.status.success())
    }

    fn mechanisms(&self) -> Result<Vec<String>, String> {
        self.mechanisms
            .get_or_init(|| {
                let checkout = self.root.to_string_lossy();
                let mut names = Vec::new();
                for kind in ["tables", "topics", "tasks", "verbs", "keys"] {
                    let args = ["machinery", kind, "--checkout", &checkout].map(String::from);
                    match crate::bd::tool("steward", &args, None, steward::RUNE, 60) {
                        (0, out) => names.extend(machinery_names(&out)),
                        // A product need not have every kind: a scan that found none exits 1.
                        (1, _) => {}
                        (code, out) => {
                            return Err(format!("steward machinery {kind} exited {code}: {out}"))
                        }
                    }
                }
                Ok(names)
            })
            .clone()
    }
}

/// The names in a `steward machinery` answer: its unindented lines after the heading.
fn machinery_names(answer: &str) -> impl Iterator<Item = String> + '_ {
    answer
        .lines()
        .skip(1)
        .filter(|l| !l.starts_with(' ') && !l.starts_with("running system:") && !l.is_empty())
        .map(str::to_string)
}

impl World for Live {
    fn row(&self, id: &str) -> Result<Row, String> {
        Ok(Row {
            title: crate::bd::title(id)?.ok_or_else(|| format!("no such bead {id}"))?,
            description: crate::bd::description(id)?,
            notes: crate::bd::notes(id)?,
            priority: crate::bd::priority(id)?,
            labels: crate::bd::labels(id)?,
            metadata: crate::bd::metadata(id)?,
        })
    }

    fn has_brief(&self, repo: &str) -> Result<bool, String> {
        steward::brief_of(repo).map(|b| b.is_some())
    }

    fn sources(&self, repo: &str, rev: Option<&str>) -> Result<Box<dyn Sources>, String> {
        let (root, land_ref) =
            steward::checkout_of(repo)?.ok_or_else(|| format!("{repo} has no checkout"))?;
        let land_ref = rev.map_or(land_ref, str::to_string);
        let brief = steward::brief_in(&root, &land_ref)?
            .ok_or_else(|| format!("{repo} holds no product brief at {land_ref}"))?;
        Ok(Box::new(Tree {
            brief,
            root,
            land_ref,
            mechanisms: Default::default(),
        }))
    }

    fn changed(&self, repo: &str, base: &str, tip: &str) -> Result<(Vec<String>, String), String> {
        let (root, _) =
            steward::checkout_of(repo)?.ok_or_else(|| format!("{repo} has no checkout"))?;
        let range = format!("{base}..{tip}");
        let git = |args: &[&str]| -> Result<String, String> {
            let out = state_store::phases::child("git", || {
                crate::proc::bounded("git")
                    .map_err(std::io::Error::other)?
                    .arg("-C")
                    .arg(&root)
                    .args(args)
                    .output()
            })
            .map_err(|e| format!("git {args:?}: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let paths = git(&["diff", "--name-only", "--no-renames", &range])?; // BDQ_READ_CONSIDERED="git diff, no bead store"
        let diff = git(&["diff", &range])?; // BDQ_READ_CONSIDERED="git diff, no bead store"
        Ok((paths.lines().map(str::to_string).collect(), diff))
    }

    fn facts(&self, item: &str) -> Result<spira_config::change_pass::Facts, String> {
        let kinds = spira_config::change_pass::KINDS.map(|k| k.to_string());
        let rows = crate::facts::read(&[item.to_string()], &kinds, None)?;
        spira_config::change_pass::facts_from_list(&serde_json::Value::from(rows).to_string())
    }

    fn record(&mut self, item: &str, kind: FactKind, cause: &str) -> Result<(), String> {
        crate::facts::append(&[crate::facts::fact_of(
            item,
            kind,
            cause,
            steward::RUNE,
            self.now(),
        )])
    }

    fn captured(&self, item: &str, tip: &str) -> Result<Vec<String>, String> {
        let run = spira_config::process::cfg("SPIRA_RUN")?;
        Ok(spira_config::change_pass::captured(
            std::path::Path::new(&run),
            item,
            tip,
        ))
    }

    fn standing(&self, item: &str) -> Result<Standing, String> {
        use lifecycle::bead::BeadState::{Certified, InDelivery, Submitted};
        let row = crate::plane::bead(item)
            .map_err(|e| format!("{e:?}"))?
            .ok_or_else(|| format!("no lifecycle row for {item}"))?;
        Ok(Standing {
            awaits: matches!(row.state, Submitted | Certified | InDelivery),
            tip: row.tip.unwrap_or_default(),
        })
    }

    fn submitted_at(&self, item: &str) -> Option<i64> {
        match crate::plane::call(&["ops-bead".to_string(), item.to_string()]) {
            (0, timeline) => last_submit(&timeline),
            _ => None,
        }
    }

    fn send_back(&mut self, item: &str, tip: &str, why: &str) -> Result<(), String> {
        match crate::plane::apply(item, steward::RUNE, return_event(tip, why)) {
            (0, _) => Ok(()),
            (code, said) => Err(format!("rc={code}: {said}")),
        }
    }

    fn is_home(&self, repo: &str) -> Result<bool, String> {
        spira_config::process::cfg("SPIRA_HOME_REPO").map(|h| h == repo)
    }

    fn github_ref(&self, id: &str) -> Result<Option<String>, String> {
        crate::bd::github_ref(id)
    }

    fn covered(&self, repo: &str) -> Vec<String> {
        match steward::checkout_of(repo) {
            Ok(Some((root, _))) => spira_config::change_pass::covered(&root),
            _ => Vec::new(),
        }
    }

    fn file(
        &mut self,
        title: &str,
        persona: &str,
        repo: &str,
        body: &str,
        priority: i64,
        issue: crate::bd::Issue,
        contract_fix: bool,
    ) -> Result<String, String> {
        let priority = priority.to_string();
        crate::bd::file_child(
            title,
            persona,
            repo,
            None,
            Some(body),
            None,
            Some(&priority),
            issue,
            None,
            contract_fix,
        )
    }

    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String> {
        crate::bd::request_metadata(id, key, value)
    }

    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        crate::bd::note(id, text).map(|_| ())
    }

    fn now(&self) -> i64 {
        crate::db::now_epoch()
    }

    fn count(&mut self, c: &Counted) {
        use spira_otel::metrics::{MetricsSink, Point};
        let Ok(endpoint) = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT") else {
            return;
        };
        let sink = MetricsSink::new(
            Some(&endpoint),
            "spira-lc",
            std::time::Duration::from_millis(250),
        );
        let labels = [
            ("product", c.product.as_str()),
            ("pass", c.pass),
            ("verdict", c.verdict),
            ("adds_mechanism", &c.adds_mechanism),
            ("existing", &c.existing),
        ];
        let points = [
            Point::Count {
                name: "spira_steward_verdicts",
                value: 1,
            },
            Point::Seconds {
                name: "spira_steward_pass_seconds",
                value: c.seconds as f64,
            },
        ];
        spira_lc::metrics_handoff::push(&sink, &points, &labels);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const BRIEF: &str = "## Surfaces\n- Cards: at `/cards`, served by `web/cards.rs`; siblings: Decks\n- Decks: at `/decks`, served by `web/decks.rs`\n\n## Conventions\n- use the helper\n";

    struct Tree;

    impl Sources for Tree {
        fn brief(&self) -> &str {
            BRIEF
        }
        fn path_exists(&self, _: &str) -> bool {
            false
        }
        fn mechanisms(&self) -> Result<Vec<String>, String> {
            Ok(vec![])
        }
    }

    #[derive(Default)]
    struct Fake {
        rows: BTreeMap<String, Row>,
        briefed: bool,
        filed: Vec<(String, String, String, String)>,
        refs: BTreeMap<String, String>,
        issues: Vec<String>,
        counted: Vec<Counted>,
        priorities: Vec<i64>,
        fixes: Vec<bool>,
        changed: Vec<String>,
        facts: spira_config::change_pass::Facts,
        captured: Vec<String>,
        standing: Option<Standing>,
        submitted: Option<i64>,
        sent_back: Vec<(String, String)>,
    }

    impl World for Fake {
        fn row(&self, id: &str) -> Result<Row, String> {
            let r = self.rows.get(id).ok_or("no such row")?;
            Ok(Row {
                title: r.title.clone(),
                description: r.description.clone(),
                notes: r.notes.clone(),
                priority: r.priority,
                labels: r.labels.clone(),
                metadata: r.metadata.clone(),
            })
        }
        fn has_brief(&self, _: &str) -> Result<bool, String> {
            Ok(self.briefed)
        }
        fn sources(&self, _: &str, _: Option<&str>) -> Result<Box<dyn Sources>, String> {
            Ok(Box::new(Tree))
        }
        fn is_home(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn github_ref(&self, id: &str) -> Result<Option<String>, String> {
            Ok(self.refs.get(id).cloned())
        }
        fn file(
            &mut self,
            title: &str,
            persona: &str,
            repo: &str,
            body: &str,
            priority: i64,
            issue: crate::bd::Issue,
            contract_fix: bool,
        ) -> Result<String, String> {
            self.fixes.push(contract_fix);
            let id = format!("sp-new{}", self.filed.len());
            self.priorities.push(priority);
            self.issues.push(format!("{issue:?}"));
            self.filed
                .push((title.into(), persona.into(), repo.into(), body.into()));
            let held = match issue {
                crate::bd::Issue::Redraft { request, .. } => {
                    let origin = steward::redraft_of(&self.rows[request].description)
                        .unwrap_or(request)
                        .to_string();
                    format!("{}\n\n{body}", steward::redraft_line(&origin))
                }
                _ => body.to_string(),
            };
            self.rows.insert(id.clone(), row(title, &held, ""));
            Ok(id)
        }
        fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String> {
            self.rows
                .get_mut(id)
                .ok_or("no such row")?
                .metadata
                .insert(key.into(), value.into());
            Ok(())
        }
        fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
            append(
                self.rows.get_mut(id).ok_or("no such row")?,
                "spira-lc",
                text,
            );
            Ok(())
        }
        fn changed(&self, _: &str, _: &str, _: &str) -> Result<(Vec<String>, String), String> {
            Ok((self.changed.clone(), "+fn draw_cards_by_hand()\n".into()))
        }
        fn facts(&self, _: &str) -> Result<spira_config::change_pass::Facts, String> {
            Ok(self.facts.clone())
        }
        fn record(&mut self, _: &str, kind: FactKind, cause: &str) -> Result<(), String> {
            self.facts.push((kind.as_str().into(), cause.into()));
            Ok(())
        }
        fn captured(&self, _: &str, _: &str) -> Result<Vec<String>, String> {
            Ok(self.captured.clone())
        }
        fn standing(&self, _: &str) -> Result<Standing, String> {
            self.standing.clone().ok_or_else(|| "no row".to_string())
        }
        fn submitted_at(&self, _: &str) -> Option<i64> {
            self.submitted
        }
        fn send_back(&mut self, item: &str, _: &str, why: &str) -> Result<(), String> {
            self.sent_back.push((item.into(), why.into()));
            if let Some(s) = &mut self.standing {
                s.awaits = false;
            }
            Ok(())
        }
        fn now(&self) -> i64 {
            160
        }
        fn count(&mut self, c: &Counted) {
            self.counted.push(Counted {
                product: c.product.clone(),
                pass: c.pass,
                verdict: c.verdict,
                seconds: c.seconds,
                adds_mechanism: c.adds_mechanism.clone(),
                existing: c.existing.clone(),
            });
        }
    }

    fn append(row: &mut Row, writer: &str, text: &str) {
        let record = drafts::notes::record_of(&row.metadata);
        let (notes, record) = drafts::notes::write(&row.notes, record, writer, text);
        row.notes = notes;
        row.metadata
            .insert(drafts::notes::RECORD_KEY.into(), record.into());
    }

    /// `notes` as the row's own session wrote them.
    fn session_notes(row: &mut Row, notes: String) {
        let record = drafts::notes::entry(0, notes.len(), drafts::notes::SESSION);
        row.metadata
            .insert(drafts::notes::RECORD_KEY.into(), record.into());
        row.notes = notes;
    }

    fn row(title: &str, description: &str, notes: &str) -> Row {
        let mut row = Row {
            title: title.into(),
            description: description.into(),
            notes: notes.into(),
            priority: 1,
            labels: vec!["repo:deck".into()],
            metadata: Default::default(),
        };
        session_notes(&mut row, notes.into());
        row
    }

    const NOTES: &str =
        "### Draft: A\n\n## Build\nthe A thing\n\n### Draft: B\n\n## Build\nthe B thing\n";

    /// The metadata entries that are not the writer record.
    fn marks(row: &Row) -> usize {
        let record = drafts::notes::RECORD_KEY;
        row.metadata.keys().filter(|k| *k != record).count()
    }

    fn drafted() -> ::bead::Session {
        drafts::notes::Notebook::session(&[NOTES]).read()
    }

    fn requested(briefed: bool) -> Fake {
        let mut w = Fake {
            briefed,
            ..Fake::default()
        };
        w.rows
            .insert("sp-req".into(), row("Ask", "do both things", NOTES));
        w
    }

    /// A world with the pass dispatched, and the pass's id.
    fn dispatched() -> (Fake, String) {
        let mut w = requested(true);
        let id = dispatch("sp-req", &mut w).unwrap().expect("a pass");
        (w, id)
    }

    fn say(
        w: &mut Fake,
        pass: &str,
        args: &[&str],
        stdin: Option<&str>,
    ) -> Result<String, (i32, String)> {
        verdict(
            pass,
            &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            stdin,
            w,
        )
    }

    #[test_id(tq87p8j)]
    #[test]
    fn a_verdict_on_an_upkeep_pass_is_told_to_note_and_not_to_ask() {
        let mut w = Fake::default();
        let body = steward::upkeep_body("deck", "abc123", 1, &["a ruling".into()]);
        w.rows.insert("sp-up".into(), row("Upkeep", &body, ""));
        let (_, why) = say(&mut w, "sp-up", &["A", "fits"], None).unwrap_err();
        assert!(why.contains("`work note`"), "{why}");
        assert!(!why.contains("work ask"), "{why}");
    }

    #[test_id(t5xfz59)]
    #[test]
    fn the_stewards_pass_and_redraft_of_a_contract_fix_request_are_contract_fixes_and_no_others() {
        for fix in [true, false] {
            let mut w = requested(true);
            if fix {
                let labels = &mut w.rows.get_mut("sp-req").expect("the request").labels;
                labels.push(spira_config::scoped_stop::CONTRACT_FIX_LABEL.into());
            }
            let pass = dispatch("sp-req", &mut w).unwrap().expect("a pass");
            say(
                &mut w,
                &pass,
                &["A", "return", "--quote", "the A thing", "-"],
                Some("it skips brief: \"use the helper\""),
            )
            .unwrap();
            assert_eq!(w.fixes, [fix, fix]);
        }
    }

    #[test_id(t8bdcc0)]
    #[test]
    fn a_request_with_drafts_for_a_repository_with_a_brief_dispatches_one_steward_pass() {
        let (mut w, id) = dispatched();
        let (title, persona, repo, body) = &w.filed[0];
        assert_eq!(
            (title.as_str(), persona.as_str(), repo.as_str()),
            ("Steward pass: sp-req", "steward", "deck")
        );
        assert!(
            body.starts_with("Request: sp-req\nRepo: deck\nReady: 160\n"),
            "{body}"
        );
        let called = Called::recorded(&w.rows["sp-req"].metadata).expect("the mark");
        assert_eq!((called.pass, called.ready), (id, 160));
        assert_eq!(
            dispatch("sp-req", &mut w),
            Ok(None),
            "a repeat of work done files no second pass"
        );
        assert_eq!(w.filed.len(), 1);
        session_notes(
            w.rows.get_mut("sp-req").unwrap(),
            NOTES.replace("the A thing", "another A thing"),
        );
        assert!(
            dispatch("sp-req", &mut w).unwrap().is_some(),
            "a redraft on the same request is read again"
        );
    }

    #[test_id(t6vv4q9)]
    #[test]
    fn a_replacement_is_read_by_the_steward_and_a_return_asks_for_it_again() {
        let mut w = requested(true);
        session_notes(
            w.rows.get_mut("sp-req").unwrap(),
            "### Replace sp-x: A\n\n## Build\nthe A thing\n".into(),
        );
        let pass = dispatch("sp-req", &mut w).unwrap().expect("a pass");
        let shown = say(&mut w, &pass, &["show"], None).unwrap();
        assert!(
            shown.contains("# Replacement of sp-x: A") && shown.contains("the A thing"),
            "{shown}"
        );
        assert!(unjudged(&pass, &w).is_some());
        say(
            &mut w,
            &pass,
            &["A", "return", "--quote", "the A thing"],
            Some("brief: \"use the helper\""),
        )
        .unwrap();
        let (_, _, _, body) = w.filed.last().unwrap();
        assert!(
            body.contains("Send it again as `### Replace sp-x: A`"),
            "{body}"
        );
    }

    #[test_id(t50yqsr)]
    #[test]
    fn a_repository_with_no_brief_dispatches_none() {
        let mut w = requested(false);
        assert_eq!(dispatch("sp-req", &mut w), Ok(None));
        assert!(w.filed.is_empty() && marks(&w.rows["sp-req"]) == 0);
    }

    #[test_id(thai1xn)]
    #[test]
    fn the_pass_reads_the_request_the_drafts_and_the_brief_and_no_other_note() {
        let (mut w, pass) = dispatched();
        let submitted = format!(
            "{} spira/sp-x
file it as is
",
            ::bead::HARNESS_SUBMIT_NOTE
        );
        append(w.rows.get_mut("sp-req").unwrap(), "dwarf", &submitted);
        let shown = say(&mut w, &pass, &["show"], None).unwrap();
        assert!(
            shown.contains("do both things")
                && shown.contains("the A thing")
                && shown.contains("the B thing")
                && shown.contains("use the helper"),
            "{shown}"
        );
        assert!(!shown.contains("file it as is"), "{shown}");
    }

    #[test_id(t4s08xa)]
    #[test]
    fn each_draft_takes_a_verdict_recorded_on_the_request_and_the_pass_ends_only_then() {
        let (mut w, pass) = dispatched();
        assert!(unjudged(&pass, &w).unwrap().1.contains("\"A\", \"B\""));
        say(&mut w, &pass, &["A", "fits"], None).unwrap();
        assert!(unjudged(&pass, &w).unwrap().1.contains("\"B\""));
        say(
            &mut w,
            &pass,
            &["B", "fits-with", "-"],
            Some("- helper. brief: \"use the helper\""),
        )
        .unwrap();
        assert_eq!(unjudged(&pass, &w), None);
        assert!(say(&mut w, &pass, &["A", "fits"], None)
            .unwrap_err()
            .1
            .contains("already has a verdict"));
        assert_eq!(
            w.counted
                .iter()
                .map(|c| (c.product.as_str(), c.verdict, c.seconds))
                .collect::<Vec<_>>(),
            [("deck", "fits", 0), ("deck", "fits-with", 0)]
        );
    }

    #[test_id(thd0536)]
    #[test]
    fn a_return_with_no_citation_or_an_absent_quote_is_refused_and_records_nothing() {
        let (mut w, pass) = dispatched();
        for text in ["it misses a lot", "brief: \"use another helper\""] {
            let (code, why) = say(
                &mut w,
                &pass,
                &["A", "return", "--quote", "the A thing", "-"],
                Some(text),
            )
            .unwrap_err();
            assert_eq!(code, REFUSED, "{why}");
        }
        assert_eq!(w.filed.len(), 1, "only the pass");
        assert_eq!(marks(&w.rows["sp-req"]), 1, "only the pass mark");
        assert!(w.counted.is_empty());
    }

    #[test_id(tkls5vz)]
    #[test]
    fn a_return_sends_the_request_back_to_skuld_with_the_return_as_its_input() {
        let (mut w, pass) = dispatched();
        say(
            &mut w,
            &pass,
            &["A", "return", "--quote", "the A thing", "-"],
            Some("it skips brief: \"use the helper\""),
        )
        .unwrap();
        let (title, persona, repo, body) = &w.filed[1];
        assert_eq!(
            (title.as_str(), persona.as_str(), repo.as_str()),
            ("Redraft: A", "skuld", "deck")
        );
        assert!(
            body.contains("brief: \"use the helper\"")
                && body.contains("do both things")
                && body.contains("> the A thing")
                && !body.contains("Redraft of:"),
            "{body}"
        );
        assert_eq!(
            w.issues[1],
            r#"Redraft { request: "sp-req", resolves: false }"#
        );
        let drafts = ::bead::draft_dispositions(&drafted(), &w.rows["sp-req"].metadata);
        assert!(
            matches!(&drafts[0].1, ::bead::Disposition::Declined(why) if why.contains("sp-new1")),
            "{drafts:?}"
        );
        assert!(::bead::steward::admit(
            "A",
            "## Build\nthe A thing",
            "sp-req",
            &w.rows["sp-req"].metadata
        )
        .is_err());
    }

    #[test_id(tda8lyl)]
    #[test]
    fn a_returned_drafts_redraft_is_titled_for_it_and_names_it_in_its_body() {
        let (mut w, pass) = dispatched();
        let ret = ["A", "return", "--quote", "the A thing", "-"];
        say(&mut w, &pass, &ret, Some("brief: \"use the helper\"")).unwrap();
        let (title, _, _, body) = &w.filed[1];
        assert_eq!(title, "Redraft: A");
        let section = body
            .split_once("## Drafts to redraft\n")
            .map(|(_, s)| s.trim());
        assert_eq!(section, Some("- A"), "{body}");
    }

    #[test_id(thelfi9)]
    #[test]
    fn a_returned_draft_is_recorded_as_a_fact_and_counted_as_a_draft_pass() {
        let (mut w, pass) = dispatched();
        say(&mut w, &pass, &["B", "fits"], None).unwrap();
        assert!(w.facts.is_empty(), "only a return is a fact");
        say(
            &mut w,
            &pass,
            &["A", "return", "--quote", "the A thing", "-"],
            Some("brief: \"use the helper\""),
        )
        .unwrap();
        let digest = ::bead::steward::digest(&::bead::draft_body(&drafted(), "A").unwrap().body);
        assert_eq!(
            w.facts,
            [("steward-draft-return".to_string(), format!("{digest} A"))]
        );
        assert_eq!(
            w.counted.iter().map(|c| c.pass).collect::<Vec<_>>(),
            ["draft", "draft"]
        );
    }

    #[test_id(tqsqgmb)]
    #[test]
    fn a_redraft_keeps_the_priority_and_is_judged_against_the_request_as_first_filed() {
        let (mut w, pass) = dispatched();
        let ret = ["A", "return", "--quote", "the A thing", "-"];
        let why = Some("brief: \"use the helper\"");
        say(&mut w, &pass, &ret, why).unwrap();
        assert_eq!(w.priorities, [1, 1]);
        let redraft = w.rows.get_mut("sp-new1").unwrap();
        session_notes(redraft, NOTES.into());
        let second = dispatch("sp-new1", &mut w).unwrap().expect("a fresh pass");
        let shown = say(&mut w, &second, &["show"], None).unwrap();
        assert!(
            shown.contains("# The request as filed (sp-req)")
                && !shown.contains("What the draft missed"),
            "{shown}"
        );
        say(&mut w, &second, &ret, why).expect("the objected words are not the request's own");
        let again = &w.filed.last().unwrap().3;
        assert!(
            !again.contains("Redraft of:") && again.contains("do both things"),
            "{again}"
        );
        assert_eq!(
            w.issues.last().unwrap(),
            r#"Redraft { request: "sp-new1", resolves: false }"#
        );
        assert!(w.rows["sp-new3"]
            .description
            .starts_with("Redraft of: sp-req\n"));
    }

    #[test_id(trj6hy2)]
    #[test]
    fn a_return_of_a_request_with_an_issue_is_refused_and_files_no_redraft() {
        for holder in ["sp-req", "sp-orig"] {
            let (mut w, pass) = dispatched();
            if holder == "sp-orig" {
                w.rows.get_mut("sp-req").unwrap().description =
                    "Redraft of: sp-orig\n\nthe request".into();
                w.rows
                    .insert("sp-orig".into(), row("Orig", "the request as filed", ""));
            }
            w.refs.insert(holder.into(), "github:o/r#7".into());
            let (code, why) = say(
                &mut w,
                &pass,
                &["A", "return", "--quote", "the A thing", "-"],
                Some("brief: \"use the helper\""),
            )
            .unwrap_err();
            assert_eq!(code, REFUSED, "{holder}: {why}");
            assert!(
                why.contains("work verdict \"A\" departs"),
                "{holder}: {why}"
            );
            assert_eq!(w.filed.len(), 1, "{holder}: only the pass itself");
            assert!(
                w.facts.is_empty() && marks(&w.rows["sp-req"]) == 1,
                "{holder}"
            );
        }
    }

    /// An item drafted from `sp-req`, and the pass that reads it.
    fn reading_an_item(request_ref: &str) -> Fake {
        let mut w = requested(true);
        if !request_ref.is_empty() {
            w.refs.insert("sp-req".into(), request_ref.into());
        }
        let mut item = row("Hotfix", "## Build\nfix the thing", "");
        item.metadata
            .insert(drafts::DRAFTED_BY_KEY.into(), "sp-req".into());
        w.rows.insert("sp-x".into(), item);
        let pass = Pass {
            target: Target::Item("sp-x".into()),
            repo: "deck".into(),
            ready: 40,
            change: None,
        };
        w.rows.insert("sp-pass".into(), row("p", &pass.body(), ""));
        w
    }

    const DEPARTS: [&str; 5] = ["Hotfix", "departs", "--quote", "fix the thing", "-"];
    const CITED: &str = "against brief: \"use the helper\"";

    #[test_id(tndv1h5)]
    #[test]
    fn a_departure_from_an_issue_is_recorded_noted_on_the_item_and_files_nothing() {
        let mut w = reading_an_item("github:o/r#7");
        let shown = say(&mut w, "sp-pass", &["show"], None).unwrap();
        assert!(shown.contains("takes precedence over the brief"), "{shown}");
        say(&mut w, "sp-pass", &DEPARTS, Some(CITED)).unwrap();
        let note = &w.rows["sp-x"].notes;
        assert!(
            note.contains("Steward verdict: departs")
                && note.contains("fix the thing")
                && note.contains("use the helper"),
            "{note}"
        );
        assert_eq!(w.facts.len(), 1);
        assert_eq!(w.facts[0].0, "steward-departure");
        assert!(w.filed.is_empty() && w.sent_back.is_empty());
        assert_eq!(unjudged("sp-pass", &w), None);
    }

    #[test_id(tk5bsfk)]
    #[test]
    fn a_return_of_an_item_from_an_issue_is_refused_naming_departs() {
        let mut w = reading_an_item("github:o/r#7");
        let (code, why) = say(
            &mut w,
            "sp-pass",
            &["Hotfix", "return", "--quote", "fix the thing", "-"],
            Some(CITED),
        )
        .unwrap_err();
        assert_eq!(code, REFUSED);
        assert!(why.contains("departs"), "{why}");
        assert!(w.facts.is_empty() && w.rows["sp-x"].notes.is_empty());
    }

    #[test_id(t56n8b0)]
    #[test]
    fn departs_is_refused_where_the_request_is_not_an_issue() {
        for request_ref in ["", "github-untrusted:o/r#7"] {
            let mut w = reading_an_item(request_ref);
            let (code, why) = say(&mut w, "sp-pass", &DEPARTS, Some(CITED)).unwrap_err();
            assert_eq!(code, REFUSED, "{why}");
            assert!(why.contains("fits-with or return"), "{why}");
        }
    }

    #[test_id(twwisbz)]
    #[test]
    fn a_change_pass_over_an_item_from_an_issue_can_still_ask() {
        let mut w = submitted(&["web/cards.rs"]);
        w.refs.insert("sp-req".into(), "github:o/r#7".into());
        w.rows
            .insert("sp-req".into(), row("Plan the work", "x", ""));
        w.rows
            .get_mut("sp-x")
            .unwrap()
            .metadata
            .insert(drafts::DRAFTED_BY_KEY.into(), "sp-req".into());
        for verb in ["ask", "blocked"] {
            assert_eq!(ask_refusal(verb, "sp-pass", &w), None);
        }
    }

    #[test_id(tu3gzdb)]
    #[test]
    fn an_express_items_verdict_goes_on_the_item() {
        let mut w = Fake {
            briefed: true,
            ..Fake::default()
        };
        w.rows
            .insert("sp-x".into(), row("Hotfix", "## Build\nfix", ""));
        w.rows.insert(
            "sp-pass".into(),
            row(
                "p",
                &Pass {
                    target: Target::Item("sp-x".into()),
                    repo: "deck".into(),
                    ready: 40,
                    change: None,
                }
                .body(),
                "",
            ),
        );
        assert!(unjudged("sp-pass", &w).is_some());
        say(&mut w, "sp-pass", &["Hotfix", "fits"], None).unwrap();
        assert!(w.rows["sp-x"].notes.starts_with("Steward verdict: fits"));
        assert_eq!(unjudged("sp-pass", &w), None);
        assert_eq!(w.counted[0].seconds, 120);
    }

    #[test_id(t6en63m)]
    #[test]
    fn machinery_names_are_the_unindented_lines_of_its_answer() {
        let answer = "machinery \"tasks\" of /x\nrunning system: read\nwatch.skew\n    cause: tick\nbead-sweep\n";
        assert_eq!(
            machinery_names(answer).collect::<Vec<_>>(),
            ["watch.skew", "bead-sweep"]
        );
    }

    /// A submitted item at `t1` whose diff changes `paths`, and the pass on it.
    fn submitted(paths: &[&str]) -> Fake {
        let mut w = Fake {
            briefed: true,
            changed: paths.iter().map(|p| p.to_string()).collect(),
            standing: Some(Standing {
                tip: "t1".into(),
                awaits: true,
            }),
            ..Fake::default()
        };
        w.rows.insert(
            "sp-x".into(),
            row("Draw", "## Build\ndraw cards", "builder: trust me"),
        );
        let pass = Pass {
            target: Target::Item("sp-x".into()),
            repo: "deck".into(),
            ready: 40,
            change: Some(steward::Change {
                tip: "t1".into(),
                base: "b0".into(),
            }),
        };
        w.rows.insert("sp-pass".into(), row("p", &pass.body(), ""));
        w
    }

    const RETURNS: [&str; 5] = ["Draw", "return", "--quote", "draw_cards_by_hand", "-"];

    #[test_id(tcryf1p)]
    #[test]
    fn a_verdicts_time_counts_from_the_items_submit_not_the_passes_filing() {
        let mut w = submitted(&["lib/draw.rs"]);
        w.submitted = Some(10);
        say(&mut w, "sp-pass", &["Draw", "fits"], None).unwrap();
        assert_eq!((w.counted[0].pass, w.counted[0].seconds), ("change", 150));
    }

    #[test_id(tb951x8)]
    #[test]
    fn a_change_pass_reads_the_request_the_diff_and_the_brief_and_no_builder_note() {
        let mut w = submitted(&["web/cards.rs"]);
        let shown = say(&mut w, "sp-pass", &["show"], None).unwrap();
        for part in [
            "draw cards",
            "spira/sp-x",
            "draw_cards_by_hand",
            "use the helper",
            "steward look deck spira/sp-x@t1 Cards Decks",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(!shown.contains("trust me"), "{shown}");
    }

    #[test_id(trqipre)]
    #[test]
    fn a_return_on_a_submitted_item_sends_it_to_rework_with_the_citation_in_a_note() {
        let mut w = submitted(&["lib/draw.rs"]);
        assert!(unjudged("sp-pass", &w).is_some());
        say(
            &mut w,
            "sp-pass",
            &RETURNS,
            Some("brief: \"use the helper\""),
        )
        .unwrap();
        assert_eq!(w.sent_back[0].0, "sp-x");
        assert!(
            w.rows["sp-x"].notes.contains("brief: \"use the helper\""),
            "{}",
            w.rows["sp-x"].notes
        );
        assert_eq!(
            spira_config::change_pass::verdict_at(&w.facts, "t1"),
            Some("return")
        );
        assert_eq!(unjudged("sp-pass", &w), None);
        assert_eq!(
            (w.counted[0].verdict, w.counted[0].seconds),
            ("return", 120)
        );
    }

    #[test_id(t141u2l)]
    #[test]
    fn a_verdict_on_a_screen_change_with_no_recorded_sibling_capture_is_refused() {
        let mut w = submitted(&["web/cards.rs"]);
        w.captured = vec!["Cards".into()];
        for args in [vec!["Draw", "fits"], RETURNS.to_vec()] {
            let (code, why) = say(&mut w, "sp-pass", &args, Some("")).unwrap_err();
            assert_eq!(code, REFUSED);
            assert!(why.contains("\"Decks\""), "{why}");
        }
        assert!(w.facts.is_empty() && w.counted.is_empty() && w.sent_back.is_empty());
        w.captured.push("Decks".into());
        say(&mut w, "sp-pass", &["Draw", "fits"], None).unwrap();
        assert_eq!(
            spira_config::change_pass::verdict_at(&w.facts, "t1"),
            Some("fits")
        );
        assert!(w.sent_back.is_empty());
        assert!(w.rows["sp-x"].notes.contains("Captured: Cards, Decks"));
    }

    #[test_id(twsekqk)]
    #[test]
    fn a_tip_takes_one_verdict_and_a_landed_item_is_read_without_being_moved() {
        let mut w = submitted(&["lib/draw.rs"]);
        w.standing.as_mut().unwrap().awaits = false;
        say(
            &mut w,
            "sp-pass",
            &RETURNS,
            Some("brief: \"use the helper\""),
        )
        .unwrap();
        assert!(w.sent_back.is_empty());
        assert!(say(&mut w, "sp-pass", &["Draw", "fits"], None)
            .unwrap_err()
            .1
            .contains("already has a verdict"));
    }

    #[test_id(t2hr69j)]
    #[test]
    fn an_overruled_return_takes_no_further_verdict_and_is_not_sent_back_again() {
        let mut w = submitted(&["lib/draw.rs"]);
        w.facts
            .push(("steward-verdict".into(), "t1 return\nwhy".into()));
        w.facts
            .push(("steward-overrule".into(), "t1 by=pat\nfine".into()));
        let refused = say(
            &mut w,
            "sp-pass",
            &RETURNS,
            Some("brief: \"use the helper\""),
        )
        .unwrap_err();
        assert!(refused.1.contains("overruled"), "{refused:?}");
        assert!(w.sent_back.is_empty());
    }

    #[test_id(tga29oj)]
    #[test]
    fn the_pass_filed_with_an_express_item_reads_the_tip_that_landed() {
        let mut w = submitted(&["lib/draw.rs"]);
        w.standing = Some(Standing {
            tip: "t0".into(),
            awaits: false,
        });
        let filed = Pass {
            target: Target::Item("sp-x".into()),
            repo: "deck".into(),
            ready: 40,
            change: None,
        };
        w.rows.insert("sp-pass".into(), row("p", &filed.body(), ""));
        w.facts
            .push(("steward-skipped".into(), "t1 b0 express".into()));
        let shown = say(&mut w, "sp-pass", &["show"], None).unwrap();
        assert!(shown.contains("draw_cards_by_hand"), "{shown}");
        assert!(unjudged("sp-pass", &w).is_some());
        say(&mut w, "sp-pass", &["Draw", "fits"], None).unwrap();
        assert_eq!(
            spira_config::change_pass::verdict_at(&w.facts, "t1"),
            Some("fits")
        );
        assert_eq!(unjudged("sp-pass", &w), None);
    }
}

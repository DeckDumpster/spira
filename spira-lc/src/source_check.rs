//! The broker's side of the source check: `work source-verdict show` prints what a pass judges,
//! and `work source-verdict match|gaps <n>` records one verdict with its ledger on the request.
//! `work source-verdict show <request>` reads the recorded verdicts back, for anyone.

use std::collections::BTreeMap;

use ::bead::source_check::{self as sc, Call, Judged, Pass, Record};
use ::bead::steward::redraft_of;
use drafts::depends::{Deps, Report};
use drafts::plan::Plan;
use drafts::source_check::{design_path_ok, DESIGN_LINE, ORIGIN_DEPTH};

use crate::{CANNOT_TELL, REFUSED};

mod ledger;

pub use ledger::Ledger;

pub struct Row {
    pub title: String,
    pub description: String,
    pub notes: String,
    pub external_ref: String,
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

/// What the broker reads and writes for the source check.
pub trait World {
    fn row(&self, id: &str) -> Result<Row, String>;
    /// The text of `path` under the wiki checkout; `None` when the checkout holds no such file.
    fn design(&self, path: &str) -> Result<Option<String>, String>;
    fn landing_ref(&self, repo: &str) -> Result<String, String>;
    /// The plan `request` asks for a part of, as Skuld is handed it.
    fn plan(&self, request: &str) -> Plan;
    fn path_exists(&self, repo: &str, path: &str) -> bool;
    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String>;
    /// What the `Depends:` lines of `request`'s unfiled drafts name now.
    fn depends(&self, _request: &str) -> Result<Report, String> {
        Ok(Report::default())
    }
    fn now(&self) -> i64;
    fn count(&mut self, counted: &Counted);
    /// `id`'s lifecycle state and the items it waits on.
    fn waiting(
        &self,
        id: &str,
    ) -> Result<(Option<lifecycle::bead::BeadState>, Vec<String>), String>;
    /// Applies the reviews and amendments of `request` a recorded match allows, and says which
    /// follow-ups it released.
    fn apply_held(&mut self, _request: &str) -> Result<Vec<String>, (i32, String)> {
        Ok(Vec::new())
    }
}

/// One verdict, as telemetry sends it.
#[derive(Debug, PartialEq, Eq)]
pub struct Counted {
    pub verdict: &'static str,
    pub seconds: i64,
}

fn cannot<T>(what: &str, r: Result<T, String>) -> Result<T, (i32, String)> {
    r.map_err(|e| (CANNOT_TELL, format!("cannot tell: {what}: {e}")))
}

fn refused(why: impl std::fmt::Display) -> (i32, String) {
    (REFUSED, format!("refused: work source-verdict: {why}"))
}

/// Where a request's authority is: the source it names, or why it has none to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Design { path: String, text: String },
    Words(String),
    Issue { reference: String, body: String },
    Filed { item: String, text: String },
    Unresolved { named: String, why: String },
    None,
}

const WORDS_LINE: &str = "Source: words";
const FILER_TEXT_HEADING: &str = "## The filer's text";

/// The description and external ref of `id`, or of its origin when it is a redraft.
fn origin_of(id: &str, row: &Row, world: &dyn World) -> Result<(String, String), (i32, String)> {
    let mut at = (
        id.to_string(),
        row.description.clone(),
        row.external_ref.clone(),
    );
    for _ in 0..ORIGIN_DEPTH {
        let Some(origin) = redraft_of(&at.1).map(str::to_string) else {
            break;
        };
        let first = cannot(&format!("reading {origin}"), world.row(&origin))?;
        at = (origin, first.description, first.external_ref);
    }
    Ok((at.1, at.2))
}

/// The source `id` names: its own, or the origin's when it is a redraft.
pub fn source_of(id: &str, row: &Row, world: &dyn World) -> Result<Source, (i32, String)> {
    let (description, external_ref) = origin_of(id, row, world)?;
    if let Some((filer, bound)) = ::bead::review_filed_from(&description) {
        let text = description
            .split_once(FILER_TEXT_HEADING)
            .map_or(String::new(), |(_, t)| t.trim().to_string());
        return Ok(Source::Filed {
            item: format!("{bound} (filed by {filer})"),
            text,
        });
    }
    // A redraft's own trusted ref counts too, as it does where drafts::issue says nothing holds them.
    if let Some(reference) = [external_ref, row.external_ref.clone()]
        .into_iter()
        .find(|r| drafts::issue::trusted_ref(r))
    {
        return Ok(Source::Issue {
            reference,
            body: description.trim().to_string(),
        });
    }
    let line = |prefix: &str| {
        description
            .lines()
            .find_map(|l| l.trim().strip_prefix(prefix))
    };
    if let Some(path) = line(DESIGN_LINE).map(str::trim) {
        let unresolved = |why: &str| Source::Unresolved {
            named: format!("design {path}"),
            why: why.to_string(),
        };
        if !design_path_ok(path) {
            return Ok(unresolved("the path is not one under the wiki checkout"));
        }
        return Ok(
            match cannot("reading the wiki checkout", world.design(path))? {
                Some(text) => Source::Design {
                    path: path.to_string(),
                    text,
                },
                None => unresolved("the wiki checkout holds no such file"),
            },
        );
    }
    if line(WORDS_LINE).is_some() {
        return Ok(
            match ::bead::section(&description, ::bead::INTENT_HEADING) {
                Some(words) => Source::Words(words),
                None => Source::Unresolved {
                    named: "words".into(),
                    why: "the request holds no `## Intent` section quoting them".into(),
                },
            },
        );
    }
    Ok(Source::None)
}

impl Source {
    /// What the drafts of an issue must name by URL; empty for every other source.
    fn artifacts(&self) -> Vec<String> {
        match self {
            Source::Issue { body, .. } => drafts::issue::artifacts(body),
            _ => Vec::new(),
        }
    }

    /// The packet's own section for them; only an issue has one.
    fn printed_artifacts(&self, elsewhere: &BTreeMap<String, String>) -> String {
        if !matches!(self, Source::Issue { .. }) {
            return String::new();
        }
        let listed: String = self
            .artifacts()
            .iter()
            .map(|url| match elsewhere.get(url) {
                Some(title) => format!(
                    "- {url} (named by \"{title}\", which this pass does not judge: it takes no row)\n"
                ),
                None => format!("- {url}\n"),
            })
            .collect();
        let listed = match listed.is_empty() {
            true => "none: the issue embeds no image and links no file\n".to_string(),
            false => listed,
        };
        format!("\n# The issue's artifacts\n\n{listed}")
    }

    fn resolved(&self) -> bool {
        !matches!(self, Source::Unresolved { .. } | Source::None)
    }

    fn printed(&self) -> String {
        match self {
            Source::Design { path, text } => format!("Source: design {path}\n\n{}\n", text.trim()),
            Source::Words(words) => format!("Source: words\n\n{words}\n"),
            Source::Issue { reference, body } => {
                format!("Source: the GitHub issue {reference}\n\n{body}\n")
            }
            Source::Filed { item, text } => {
                format!("Source: the item {item}, as its filer filed it\n\n{text}\n")
            }
            Source::Unresolved { named, why } => {
                format!("Source: {named} — unresolved: {why}\n")
            }
            Source::None => "Source: none — the request names no source\n".to_string(),
        }
    }
}

fn pass_of(bound: &str, world: &dyn World) -> Result<Pass, (i32, String)> {
    let row = cannot(&format!("reading {bound}"), world.row(bound))?;
    Pass::parse(&row.description).ok_or_else(|| {
        refused(format!(
            "{bound} is not a source-check pass: its body names no Request"
        ))
    })
}

/// The drafts and amendments of `row` no recorded verdict lists, with the text each digest is of.
fn owed(id: &str, row: &Row) -> Result<Vec<(Judged, String)>, (i32, String)> {
    let session =
        ::bead::Session::read(&row.notes, &row.metadata).map_err(|e| (CANNOT_TELL, e.why(id)))?;
    let mut all = sc::judgeable_texts(&session, &row.metadata);
    let lacking = sc::uncovered(all.iter().map(|(j, _)| j.clone()).collect(), &row.metadata);
    all.retain(|(j, _)| lacking.contains(j));
    Ok(all)
}

/// The artifacts a draft this pass does not judge names, each with that draft's title.
fn named_elsewhere(
    id: &str,
    row: &Row,
    judging: &[(Judged, String)],
    artifacts: &[String],
) -> Result<BTreeMap<String, String>, (i32, String)> {
    let session =
        ::bead::Session::read(&row.notes, &row.metadata).map_err(|e| (CANNOT_TELL, e.why(id)))?;
    let others: Vec<(String, String)> = sc::standing_texts(&session, &row.metadata)
        .into_iter()
        .filter(|(title, _)| !judging.iter().any(|(j, _)| j.title == *title))
        .collect();
    Ok(artifacts
        .iter()
        .filter_map(|url| {
            let (title, _) = others
                .iter()
                .find(|(_, body)| drafts::issue::names(body, url))?;
            Some((url.clone(), title.clone()))
        })
        .collect())
}

/// Writes onto each draft of a follow-up's review the `Depends:` it will be applied with, so
/// what is judged is what lands. The digests stay the notes'.
fn name_filer(
    items: &mut [(Judged, String)],
    id: &str,
    row: &Row,
    world: &dyn World,
) -> Result<(), (i32, String)> {
    let (description, _) = origin_of(id, row, world)?;
    let Some((followup, bound)) = ::bead::followup_filed_from(&description) else {
        return Ok(());
    };
    let (state, waits_on) = cannot(&format!("reading {bound}"), world.waiting(&bound))?;
    if !crate::work::waits_for_filer(&followup, state, &waits_on) {
        return Ok(());
    }
    let session =
        ::bead::Session::read(&row.notes, &row.metadata).map_err(|e| (CANNOT_TELL, e.why(id)))?;
    let amends = ::bead::amend_notes(&session);
    // The draft the follow-up takes is the one under its title; a sibling draft gets no line.
    let title = cannot(&format!("reading {followup}"), world.row(&followup))?.title;
    for (judged, text) in items {
        if judged.title == title.trim()
            && ::bead::replaced_by(&session, &judged.title).is_none()
            && !amends.iter().any(|a| a.title == judged.title)
        {
            *text = ::bead::with_depends(text, &bound);
        }
    }
    Ok(())
}

/// A pass ends only once every draft and amendment it reads has a verdict over it.
pub fn unjudged(bound: &str, world: &dyn World) -> Option<(i32, String)> {
    let found = (|| {
        let pass = pass_of(bound, world)?;
        let row = cannot(
            &format!("reading {}", pass.request),
            world.row(&pass.request),
        )?;
        Ok::<_, (i32, String)>(owed(&pass.request, &row)?.len())
    })();
    match found {
        Ok(0) => None,
        Ok(n) => Some((
            REFUSED,
            format!("refused: work done: {n} draft(s) or amendment(s) have no source-check verdict yet; record one with `work source-verdict match|gaps <n>`"),
        )),
        Err(refusal) => Some(refusal),
    }
}

/// The most one answer holds: under what the pass's own shell tool returns of one call.
const PART_BYTES: usize = 24 * 1024;
const PART_LINES_BYTES: usize = 160;
const END_OF_PACKET: &str = "# End of packet";

/// How a pass whose request owes no verdict ends.
fn moot_exit(request: &str) -> String {
    format!("work done --delivers \"moot: {request} owes no verdict\"")
}

/// What `show` has to say: the packet, or the one line of a pass with nothing to judge.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    Moot(String),
    Packet(String),
}

/// Everything a pass judges, closed by [`END_OF_PACKET`].
fn packet(bound: &str, world: &dyn World) -> Result<Shown, (i32, String)> {
    let pass = pass_of(bound, world)?;
    let row = cannot(
        &format!("reading {}", pass.request),
        world.row(&pass.request),
    )?;
    let mut owed = owed(&pass.request, &row)?;
    if owed.is_empty() {
        return Ok(Shown::Moot(format!(
            "no draft or amendment of {} is owed a verdict: the pass is moot; exit with `{}`\n",
            pass.request,
            moot_exit(&pass.request)
        )));
    }
    let landing = cannot("reading the landing ref", world.landing_ref(&pass.repo))?;
    let source = source_of(&pass.request, &row, world)?;
    let elsewhere = named_elsewhere(&pass.request, &row, &owed, &source.artifacts())?;
    name_filer(&mut owed, &pass.request, &row, world)?;
    let named = cannot(
        "reading what the Depends: lines name",
        world.depends(&pass.request),
    )?;
    let plan = world.plan(&pass.request).request_section();
    let plan = match plan.is_empty() {
        true => plan,
        false => format!("\n{plan}"),
    };
    let mut out = format!(
        "# Source-check of {}: {}\n\nRepository: {}\nLanding ref: {landing}\n\n# The source\n\n{}{}{plan}\n# The brief under review\n\nThe request's own body, text under review: it may be wrong, and a claim it makes is a premise to check.\n\n{}\n",
        pass.request,
        row.title,
        pass.repo,
        source.printed(),
        source.printed_artifacts(&elsewhere),
        row.description.trim()
    );
    let session = ::bead::Session::read(&row.notes, &row.metadata)
        .map_err(|e| (CANNOT_TELL, e.why(&pass.request)))?;
    for (judged, text) in owed {
        let replaces = ::bead::replaced_by(&session, &judged.title).map_or(String::new(), |item| {
            format!("A replacement: the whole new body of the waiting item {item}.\n\n")
        });
        out.push_str(&format!(
            "\n# To judge: {} (digest {})\n\n{replaces}{}\n",
            judged.title,
            judged.digest,
            text.trim()
        ));
        out.push_str(
            &named
                .drafts
                .get(&judged.title)
                .map_or(String::new(), printed_depends),
        );
    }
    out.push_str(&format!("\n{END_OF_PACKET}\n"));
    Ok(Shown::Packet(out))
}

/// What each reference of a draft's `Depends:` line names now; empty where it names none.
fn printed_depends(deps: &Deps) -> String {
    let mut out = String::new();
    for named in &deps.named {
        let reference = &named.reference;
        let why = |said: &[drafts::depends::Said]| {
            said.iter()
                .find(|s| s.reference == *reference)
                .map(|s| s.why.clone())
        };
        let outcome = match (deps.resolved.get(reference), why(&deps.never)) {
            (Some(items), _) => format!("resolved to {}", items.join(" ")),
            (None, Some(why)) => format!("can never resolve: {why}"),
            (None, None) => format!("waits: {}", why(&deps.waits).unwrap_or_default()),
        };
        out.push_str(&format!("- {reference}: {outcome}\n"));
        for r in &named.requests {
            let state = if r.state.is_empty() {
                "not yet open"
            } else {
                &r.state
            };
            out.push_str(&format!("  - request {} {state}\n", r.id));
            for (title, stands) in &r.drafts {
                out.push_str(&format!("    - \"{title}\": {stands}\n"));
            }
        }
    }
    if out.is_empty() {
        return out;
    }
    format!(
        "\nWhat its `Depends:` line names now, ordered before it (not part of the draft):\n{out}"
    )
}

/// `packet` cut into runs of whole lines of at most `most` bytes; only a longer line is split.
fn cut(packet: &str, most: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = packet;
    while rest.len() > most {
        let mut end = most;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let at = rest[..end].rfind('\n').map_or(end, |n| n + 1);
        parts.push(&rest[..at]);
        rest = &rest[at..];
    }
    parts.push(rest);
    parts
}

/// Names the packet a later part belongs to, so parts of two different packets are never joined.
fn packet_name(packet: &str) -> String {
    let mut name = ::bead::filing::digest(&[packet]);
    name.truncate(16);
    name
}

/// `work source-verdict show`, whole when it fits one answer; `asked` is a later part and the
/// packet it was named in.
fn show(
    bound: &str,
    asked: Option<(usize, &str)>,
    world: &dyn World,
) -> Result<String, (i32, String)> {
    let packet = match packet(bound, world)? {
        Shown::Moot(line) => return Ok(line),
        Shown::Packet(packet) => packet,
    };
    if asked.is_none() && packet.len() <= PART_BYTES {
        return Ok(packet);
    }
    let parts = cut(&packet, PART_BYTES - PART_LINES_BYTES);
    let name = packet_name(&packet);
    let k = match asked {
        None => 1,
        Some((_, of)) if of != name => {
            return Err((
                CANNOT_TELL,
                "cannot tell: the packet changed after its first part was read, so no later part of it can be served".into(),
            ))
        }
        Some((k, _)) => k,
    };
    let n = parts.len();
    let Some(part) = k.checked_sub(1).and_then(|i| parts.get(i)) else {
        return Err((
            CANNOT_TELL,
            format!("cannot tell: part {k} of the packet: it has {n} part(s)"),
        ));
    };
    let next = if k < n {
        format!(
            "next: work source-verdict show --part {} --packet {name}\n",
            k + 1
        )
    } else {
        String::new()
    };
    Ok(format!("part {k} of {n}\n{next}{part}"))
}

/// `work source-verdict show <request>`: every verdict recorded on it. Reads only.
pub fn recorded_on(request: &str, world: &dyn World) -> Result<String, (i32, String)> {
    let row = cannot(&format!("reading {request}"), world.row(request))?;
    let records = row
        .metadata
        .iter()
        .filter(|(key, _)| key.starts_with(sc::VERDICT_PREFIX))
        .map(|(key, value)| {
            let decoded = value.as_str().and_then(Record::decode);
            cannot(
                &format!("reading {request}"),
                decoded.ok_or_else(|| format!("{key} holds no readable verdict")),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    if records.is_empty() {
        return Ok(format!(
            "no verdict is recorded on {request}: the source check has judged none of its drafts"
        ));
    }
    let mut out = format!(
        "# Source-check verdicts on {request}: {} recorded\n\nA row opening FAIL counts toward a gaps verdict.\n",
        records.len()
    );
    for record in records {
        out.push_str(&format!(
            "\n## Verdict: {}\n\nJudged:\n",
            record.call.text()
        ));
        for j in &record.judged {
            out.push_str(&format!("- {} (digest {})\n", j.title, j.digest));
        }
        out.push_str("\nLedger:\n");
        for row in ledger::printed(&record.ledger) {
            out.push_str(&row);
            out.push('\n');
        }
    }
    Ok(out)
}

fn parse_call(args: &[String]) -> Result<Call, (i32, String)> {
    const USAGE: &str = "work source-verdict show [<request> | --part <k> --packet <name>] | work source-verdict match | work source-verdict gaps <n> (the ledger on stdin)";
    match args {
        [m] | [m, _] if m == "match" && args.get(1).is_none_or(|d| d == "-") => Ok(Call::Match),
        [g, n] | [g, n, _] if g == "gaps" && args.get(2).is_none_or(|d| d == "-") => n
            .parse()
            .map(Call::Gaps)
            .map_err(|_| refused(format!("gaps takes a count, got {n:?}; usage: {USAGE}"))),
        _ => Err(refused(format!("usage: {USAGE}"))),
    }
}

/// `work source-verdict`: a `show`, or one verdict with its ledger on stdin.
pub fn verdict(
    bound: &str,
    args: &[String],
    stdin: Option<&str>,
    world: &mut dyn World,
) -> Result<String, (i32, String)> {
    match args {
        [s] if s == "show" => return show(bound, None, world),
        [s, part, k, packet, name] if s == "show" && part == "--part" && packet == "--packet" => {
            let k = k
                .parse()
                .map_err(|_| refused(format!("--part takes a number, got {k:?}")))?;
            return show(bound, Some((k, name)), world);
        }
        _ => {}
    }
    if let Some(request) = sc::ledger_read(args) {
        return recorded_on(request, world);
    }
    let call = parse_call(args)?;
    let pass = pass_of(bound, world)?;
    let row = cannot(
        &format!("reading {}", pass.request),
        world.row(&pass.request),
    )?;
    let mut items = owed(&pass.request, &row)?;
    if items.is_empty() {
        return Err(refused(format!(
            "{} owes no verdict: it holds no draft or amendment without one, so a second verdict over the same digests is refused too; the pass is moot, exit with `{}`",
            pass.request,
            moot_exit(&pass.request)
        )));
    }
    let source = source_of(&pass.request, &row, world)?;
    let text = stdin.ok_or_else(|| refused("the ledger arrives on stdin"))?;
    if text.trim().is_empty() {
        return Err(refused(format!(
            "the ledger is empty: pipe the ledger rows on stdin, one a line, in the forms {}",
            sc::LEDGER_FORMS.join("; ")
        )));
    }
    name_filer(&mut items, &pass.request, &row, world)?;
    let bodies: Vec<&str> = items.iter().map(|(_, t)| t.as_str()).collect();
    let ledger = Ledger::parse(text, &bodies, &|path| world.path_exists(&pass.repo, path))
        .map_err(refused)?;
    let mut artifacts = source.artifacts();
    let elsewhere = named_elsewhere(&pass.request, &row, &items, &artifacts)?;
    artifacts.retain(|url| !elsewhere.contains_key(url));
    let unwalked = ledger.unwalked(&artifacts);
    if !unwalked.is_empty() {
        return Err(refused(format!(
            "the ledger has no `artifact:` row for {}; each artifact the issue lists takes one, named or unnamed",
            unwalked.join(" ")
        )));
    }
    let failures = ledger.failures();
    match call {
        Call::Match if failures > 0 => {
            return Err(refused(format!(
                "match is refused over a ledger holding {failures} failing row(s) (missing, weakened, contradicted, a false premise, a failed acceptance step, an unnamed artifact, another starting point, a finding, an uncarried specification of the plan or a line withholding it); record `gaps {failures}`. {}",
                sc::OBSERVATION_RULE
            )))
        }
        Call::Gaps(n) if n as usize != failures => {
            return Err(refused(format!(
                "gaps {n} does not match the ledger: it holds {failures} failing row(s)"
            )))
        }
        Call::Gaps(0) => return Err(refused("gaps 0 is a match")),
        _ => {}
    }
    if call == Call::Match && !ledger.walks_the_source() {
        return Err(refused(
            "a match needs the source's requirements and its acceptance walked: the ledger holds no `requirement:` row",
        ));
    }
    if call == Call::Match {
        let unreadable = world.plan(&pass.request).unreadable();
        if !unreadable.is_empty() {
            return Err(refused(format!(
                "the plan could not be read whole, so no match rests on it; it is judged gaps, with each unread part as a `finding:` row: {}",
                unreadable.join("; ")
            )));
        }
    }
    match (&source, call) {
        (s, Call::Match) if !s.resolved() => {
            return Err(refused(
                "the request names no source that resolves; it is judged gaps, with \"names no source\" among its findings",
            ))
        }
        (Source::None, _) if !ledger.finds("names no source") => {
            return Err(refused(
                "the request names no source: the ledger needs `finding: names no source`",
            ))
        }
        _ => {}
    }
    let record = Record {
        call,
        judged: items.iter().map(|(j, _)| j.clone()).collect(),
        ledger: ledger.json(),
    };
    cannot(
        "recording the verdict",
        world.set_metadata(&pass.request, &record.key(), &record.encode()),
    )?;
    world.count(&Counted {
        verdict: if call == Call::Match { "match" } else { "gaps" },
        seconds: (world.now() - pass.ready).max(0),
    });
    let mut said = format!(
        "recorded {} on {} over {} draft(s) and amendment(s): {}",
        call.text(),
        pass.request,
        record.judged.len(),
        record
            .judged
            .iter()
            .map(|j| format!("\"{}\" {}", j.title, j.digest))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if call == Call::Match {
        let released = world.apply_held(&pass.request).map_err(|(code, why)| {
            (code, format!("{why}\nthe match is recorded on {}; nothing was applied. Apply it again with `spira-lc skuld-apply {}` once that is cleared, or the operator overrules: steward overrule {} \"<why>\"", pass.request, pass.request, pass.request))
        })?;
        if !released.is_empty() {
            said.push_str(&format!("\napplied: released {}", released.join(" ")));
        }
    }
    Ok(said)
}

/// What the broker reads and writes in a live session.
pub struct Live;

impl World for Live {
    fn waiting(
        &self,
        id: &str,
    ) -> Result<(Option<lifecycle::bead::BeadState>, Vec<String>), String> {
        crate::work::waiting(id)
    }

    fn row(&self, id: &str) -> Result<Row, String> {
        Ok(Row {
            title: crate::bd::title(id)?.ok_or_else(|| format!("no such bead {id}"))?,
            description: crate::bd::description(id)?,
            notes: crate::bd::notes(id)?,
            external_ref: crate::bd::external_ref_of(id)?.unwrap_or_default(),
            metadata: crate::bd::metadata(id)?,
        })
    }

    fn design(&self, path: &str) -> Result<Option<String>, String> {
        let wiki = spira_config::process::cfg("SPIRA_WIKI")?;
        ::bead::read_design(&wiki, path)
    }

    fn plan(&self, request: &str) -> Plan {
        drafts::plan::resolve_request(request, self)
    }

    fn landing_ref(&self, repo: &str) -> Result<String, String> {
        crate::work::declared_landing_ref(repo)
    }

    fn path_exists(&self, repo: &str, path: &str) -> bool {
        let Ok(Some((root, land_ref))) = ::bead::steward::checkout_of(repo) else {
            return false;
        };
        state_store::phases::child("git", || {
            crate::proc::bounded("git")
                .map_err(std::io::Error::other)?
                .arg("-C")
                .arg(&root)
                .args(["cat-file", "-e", &format!("{land_ref}:{path}")])
                .output()
        })
        .is_ok_and(|o| o.status.success())
    }

    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String> {
        crate::bd::request_metadata(id, key, value)
    }

    fn now(&self) -> i64 {
        crate::db::now_epoch()
    }

    fn depends(&self, request: &str) -> Result<Report, String> {
        drafts::depends::evaluate(request, &crate::depends::Live)
    }

    fn apply_held(&mut self, request: &str) -> Result<Vec<String>, (i32, String)> {
        crate::work::apply_allowed(request)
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
        let points = [
            Point::Count {
                name: "spira_source_check_verdicts",
                value: 1,
            },
            Point::Seconds {
                name: "spira_source_check_pass_seconds",
                value: c.seconds as f64,
            },
        ];
        spira_lc::metrics_handoff::push(&sink, &points, &[("verdict", c.verdict)]);
    }
}

impl drafts::plan::Reads for Live {
    fn item(&self, id: &str) -> Result<serde_json::Value, String> {
        crate::depends::answered(&["show", id, "--json"])
    }

    fn drafted_by(&self, request: &str) -> Result<Vec<serde_json::Value>, String> {
        let field = format!("{}={request}", drafts::DRAFTED_BY_KEY);
        crate::depends::listed(&["--metadata-field", &field, "--json"])
    }

    fn children(&self, epic: &str) -> Result<Vec<serde_json::Value>, String> {
        crate::depends::listed(&["--parent", epic, "--json"])
    }

    fn mentioning(&self, text: &str) -> Result<Vec<serde_json::Value>, String> {
        crate::depends::listed(&["--desc-contains", text, "--json"])
    }

    fn state(&self, id: &str) -> Result<String, String> {
        let row = crate::plane::bead(id).map_err(|e| format!("{e:?}"))?;
        Ok(row.map_or_else(
            || "no lifecycle row".to_string(),
            |r| r.state.as_str().to_string(),
        ))
    }

    fn design(&self, path: &str) -> Result<Option<String>, String> {
        World::design(self, path)
    }
}

#[cfg(test)]
mod tests;

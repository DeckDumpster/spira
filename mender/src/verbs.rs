//! The mender's verbs. Every outside fact comes through [`World`], so each verb is a pure
//! function of what the world answers and a test hands in a recorder.

use crate::outcome::{self, Answer, Kind};
use crate::pack::{GithubRed, Member, MemberSpec, MergePack, Moved, Pack, Spec};
use crate::probe::{self, ProbeAnswer, ProbeRequest};
use crate::signature;
use lifecycle::mending::{ProbeRecord, TestOutside, TestReview};

pub const ACTOR: &str = "mender";
const DIFF_CAP: usize = 24_000;
const DESIGN_LINES: usize = 200;

pub trait World {
    /// `spira-lc <args>`: the exit status and the answer.
    fn lc(&self, args: &[&str]) -> (i32, String);
    fn git(&self, repo: &str, args: &[&str]) -> Result<String, String>;
    fn read(&self, path: &str) -> Result<String, String>;
    /// `SPIRA_MENDER_DEADLINE_SECS`, as declared; there is no fallback.
    fn deadline_secs(&self) -> Result<u64, String>;
    /// `SPIRA_WIKI`: the root a bead's `wiki/...` design path is read under.
    fn wiki(&self) -> Result<String, String>;
    /// Epoch seconds.
    fn now(&self) -> i64;
    fn sleep(&self, secs: u64);
    /// Pushes one count of the component's own series; a world that measures nothing drops it.
    fn count(&self, _name: &str, _value: u64) {}
    /// Leaves `req` in the round's probe directory `dir` under `id`; the round runs it.
    fn probe_request(&self, dir: &str, id: &str, req: &ProbeRequest) -> Result<(), String>;
    /// What the round answered to `id`, `None` while it has not.
    fn probe_answer(&self, dir: &str, id: &str) -> Result<Option<ProbeAnswer>, String>;
    /// `cargo metadata --no-deps` of the workspace in `dir`.
    fn cargo_metadata(&self, dir: &str) -> Result<String, String> {
        Err(format!("no cargo metadata of {dir} is available here"))
    }
}

type Reply = Result<String, String>;

fn lc_ok(w: &dyn World, args: &[&str]) -> Reply {
    match w.lc(args) {
        (0, out) => Ok(out),
        (code, out) => Err(format!(
            "spira-lc {} refused ({code}): {out}",
            args.first().copied().unwrap_or("")
        )),
    }
}

pub fn load_spec(w: &dyn World, path: &str) -> Result<Spec, String> {
    let text = w.read(path)?;
    serde_json::from_str(&text).map_err(|e| format!("{path} is not a failure spec: {e}"))
}

fn member(w: &dyn World, spec: &Spec, m: &MemberSpec) -> Result<Member, String> {
    let (bead, tip) = (&m.bead, &m.tip);
    let range = format!("{}...{tip}", spec.base);
    let files = w.git(&spec.repo, &["diff", "--name-only", &range])?;
    let diff = w.git(&spec.repo, &["diff", &range])?;
    Ok(Member {
        bead: bead.into(),
        tip: tip.into(),
        files: files.lines().map(str::to_string).collect(),
        diff,
        moved: Moved::of(m),
    })
}

pub(crate) fn members(w: &dyn World, spec: &Spec) -> Result<Vec<Member>, String> {
    spec.members.iter().map(|m| member(w, spec, m)).collect()
}

pub fn design_paths(description: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in description.split_whitespace() {
        let tok =
            tok.trim_matches(|c: char| matches!(c, '`' | '(' | ')' | ',' | ';' | '"' | '\'' | '.'));
        if let Some(i) = tok.find("wiki/") {
            let rest = &tok[i + "wiki/".len()..];
            if rest.ends_with(".md") && !out.iter().any(|p| p == rest) {
                out.push(rest.to_string());
            }
        }
    }
    out
}

fn merge_pack(w: &dyn World, spec: &Spec, merge: &crate::pack::MergeSpec) -> Reply {
    let tip = &spec
        .members
        .iter()
        .find(|m| m.bead == merge.bead)
        .ok_or_else(|| format!("{} is not a member of {}", merge.bead, spec.batch))?
        .tip;
    let member_diff = w.git(&spec.repo, &["diff", &format!("{}...{tip}", merge.onto)])?;
    let onto_diff = w.git(&spec.repo, &["diff", &format!("{tip}...{}", merge.onto)])?;
    let mut text = MergePack {
        spec,
        merge,
        tip,
        member_diff: &member_diff,
        onto_diff: &onto_diff,
        diff_cap: DIFF_CAP,
    }
    .render();
    text.push_str("\n## Whole bead of the member, then of the item it conflicts with\n");
    for id in std::iter::once(&merge.bead).chain(&merge.onto_beads) {
        text.push_str(&format!("\n{}\n", bead(w, id)?));
    }
    Ok(text)
}

/// The packages a mend may change: those each member's files belong to, and those the red names.
fn mend_candidates(w: &dyn World, spec: &Spec, ms: &[Member]) -> Vec<String> {
    let mut out: std::collections::BTreeSet<String> =
        probe::red_packages(&spec.output).into_iter().collect();
    for m in ms {
        let dirs: std::collections::BTreeSet<String> = m
            .files
            .iter()
            .filter_map(|f| crate_dir(w, &spec.repo, &m.tip, f))
            .collect();
        out.extend(dirs.iter().map(|d| {
            package_name(w, &spec.repo, &m.tip, d)
                .unwrap_or_else(|| d.rsplit('/').next().unwrap_or(d).to_string())
        }));
    }
    out.into_iter().collect()
}

pub fn pack(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    if let Some(merge) = &spec.merge {
        return merge_pack(w, &spec, merge);
    }
    let output = spec.output.clone();
    let ms = members(w, &spec)?;
    let hits = signature::scan(&output);
    let crates = mend_candidates(w, &spec, &ms);
    let mut text = Pack {
        spec: &spec,
        output: &output,
        hits: &hits,
        members: &ms,
        crates: &crates,
        diff_cap: DIFF_CAP,
    }
    .render();
    text.push_str(&format!(
        "\n## Fast tool: paths\n\n{}\n",
        paths_report(&spec, &ms).0
    ));
    text.push_str(&format!(
        "\n## Fast tool: attribution\n\n{}",
        crate::attribution::report(w, &spec, &ms)
    ));
    text.push_str(&format!(
        "\n## Reach in the build graph\n\nWhether each member's change reaches the packages of the failing tests: a reading, not a verdict.\n\n{}",
        crate::reach::report(w, &spec, &ms)
    ));
    if let Some(rerun) = crate::reach::earlier_rerun(w, &spec) {
        text.push_str(&format!(
            "\n## Earlier rerun for unreachability\n\n{}",
            crate::reach::earlier_report(&rerun)
        ));
    }
    text.push_str("\n## Whole bead of each member\n");
    for m in &ms {
        text.push_str(&format!("\n{}\n", bead(w, &m.bead)?));
    }
    Ok(text)
}

pub fn diff(w: &dyn World, spec_path: &str, bead_id: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    let m = spec
        .members
        .iter()
        .find(|m| m.bead == bead_id)
        .ok_or_else(|| format!("{bead_id} is not a member of {}", spec.batch))?;
    Ok(member(w, &spec, m)?.diff)
}

/// Description, acceptance and notes (`content show`), comments, lifecycle history, and the
/// design the description names.
pub fn bead(w: &dyn World, id: &str) -> Reply {
    let (shown, prose) = rendered(&lc_ok(w, &["content", "show", id])?)?;
    let mut out = format!(
        "## Bead {id}\n\n{shown}\n\n### Comments\n\n{}\n\n### History\n\n{}\n",
        lc_ok(w, &["content", "comments", id])?,
        lc_ok(w, &["history", id])?
    );
    for p in design_paths(&prose) {
        out.push_str(&format!("\n### Source design: {p}\n\n"));
        let full = w
            .wiki()
            .map(|root| format!("{}/{p}", root.trim_end_matches('/')));
        match full.and_then(|f| w.read(&f)) {
            Ok(t) => out.push_str(&t.lines().take(DESIGN_LINES).collect::<Vec<_>>().join("\n")),
            Err(e) => out.push_str(&format!("(unreadable: {e})")),
        }
        out.push('\n');
    }
    Ok(out)
}

/// The bead rows `content show` answered, as the pack prints them, and their free text as the
/// design paths are read from it (a JSON string holds its newlines escaped).
fn rendered(shown: &str) -> Result<(String, String), String> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(shown)
        .map_err(|e| format!("content show: not the bead rows ({e})"))?;
    let prose = rows
        .iter()
        .flat_map(|r| {
            ["description", "design", "acceptance_criteria", "notes"]
                .map(|k| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string())
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok((
        serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?,
        prose,
    ))
}

pub fn round_members(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    let mut out = format!(
        "round {} (pass {}), base {}\n",
        spec.batch, spec.pass, spec.base
    );
    for m in &spec.members {
        let state = lc_ok(w, &["show", &m.bead]).unwrap_or_else(|e| e);
        out.push_str(&format!("\n{} @ {}\n{state}\n", m.bead, m.tip));
    }
    Ok(out)
}

pub fn failures(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    lc_ok(w, &["mending", "list", "--batch", &spec.batch])
}

pub fn passes(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    lc_ok(w, &["history", &spec.batch, "--machine", "batch"])
}

pub fn verdicts(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    let ids: Vec<&str> = spec.members.iter().map(|m| m.bead.as_str()).collect();
    lc_ok(w, &["fact", "list", "--ids", &ids.join(",")])
}

pub fn landing(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    w.git(
        &spec.repo,
        &["log", "--format=%h %an %s", "-n", "20", &spec.base],
    )
}

pub(crate) fn record(w: &dyn World, spec: &Spec, rec: ProbeRecord) -> String {
    match event(w, spec, serde_json::json!({"Probe": {"record": rec}})) {
        Ok(_) => String::new(),
        Err(e) => format!("\nWARNING: this call was not recorded on the failure: {e}"),
    }
}

/// Which members' changed paths the failure's own output names, and whether a match is only the failing test's own file or the panic location.
pub fn paths(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    let (mut out, answer) = paths_report(&spec, &members(w, &spec)?);
    out.push_str(&record(
        w,
        &spec,
        ProbeRecord {
            call: "paths".into(),
            without: vec![],
            tests: vec![],
            answer,
            failed: vec![],
            kept: String::new(),
            ..Default::default()
        },
    ));
    Ok(out)
}

/// What `paths` prints, and the one-line answer its call is recorded with.
fn paths_report(spec: &Spec, members: &[Member]) -> (String, String) {
    let matched = probe::match_members(&spec.output, members);
    let mut out = format!(
        "paths {} pass {} {} names, per member:\n",
        spec.batch, spec.pass, spec.suite
    );
    let mut hit: Vec<&str> = Vec::new();
    for (bead, found) in &matched {
        if found.is_empty() {
            out.push_str(&format!("\n{bead}: no match"));
            continue;
        }
        hit.push(bead);
        out.push_str(&format!("\n{bead}:"));
        for (path, marks) in found {
            let marks: Vec<&str> = marks.iter().map(|m| m.label()).collect();
            let marked = if marks.is_empty() {
                String::new()
            } else {
                format!("  [{}]", marks.join("; "))
            };
            out.push_str(&format!("\n  {path}{marked}"));
        }
    }
    let answer = if hit.is_empty() {
        "no member matched".to_string()
    } else {
        format!("matched: {}", hit.join(", "))
    };
    (out, answer)
}

fn earlier_probe(w: &dyn World, spec: &Spec, req: &ProbeRequest) -> Option<(ProbeAnswer, String)> {
    let (code, listed) = w.lc(&["mending", "list", "--batch", &spec.batch]);
    let rows: Vec<serde_json::Value> = if code == 0 {
        serde_json::from_str(&listed).ok()?
    } else {
        return None;
    };
    rows.iter()
        .filter(|r| r["pass"] == spec.pass)
        .flat_map(|r| r["probes"].as_array().cloned().unwrap_or_default())
        .find_map(|p| {
            let rec: ProbeRecord = serde_json::from_value(p).ok()?;
            let same = rec.call == "rerun" && rec.tests == req.tests && rec.without == req.without;
            let by = rec.by.clone();
            match (same, rec.answer.as_str()) {
                (true, "green") => Some((ProbeAnswer::Green { kept: rec.kept }, by)),
                (true, "red") => Some((
                    ProbeAnswer::Red {
                        failed: rec.failed,
                        kept: rec.kept,
                    },
                    by,
                )),
                _ => None,
            }
        })
}

fn await_answer(
    w: &dyn World,
    spec: &Spec,
    dir: &str,
    req: &ProbeRequest,
) -> Result<ProbeAnswer, String> {
    let id = req.id();
    let deadline = match target_row(w, spec).and_then(|r| r["deadline"].as_i64()) {
        Some(at) => at,
        None => w
            .now()
            .saturating_add(i64::try_from(w.deadline_secs()?).unwrap_or(i64::MAX)),
    };
    w.probe_request(dir, &id, req)?;
    loop {
        if let Some(answer) = w.probe_answer(dir, &id)? {
            return Ok(answer);
        }
        if w.now() >= deadline {
            return Ok(ProbeAnswer::NoVerdict {
                why: "deadline".into(),
                kept: String::new(),
            });
        }
        w.sleep(1);
    }
}

fn github_rerun_refusal(spec: &Spec, red: &GithubRed) -> String {
    let what = if red.tests.is_empty() {
        format!(
            "{} pass {} {} lists no failing test to run: the GitHub run named none",
            spec.batch, spec.pass, spec.suite
        )
    } else {
        format!(
            "{} cannot be run here: {} is a GitHub batch",
            red.tests.join(", "),
            spec.batch
        )
    };
    let next = if red.sent_back {
        "The members the red names are already sent back, and the others go to a new batch with its own GitHub run."
    } else {
        "A flaky or environment answer leads to one fresh GitHub run."
    };
    format!("rerun: {what}. Decide from the output in the spec and the members' diffs. {next}")
}

/// Runs the failing tests on the round's tree without `without` (and the members stacked on them), through the round.
pub fn rerun(w: &dyn World, spec_path: &str, without: &[&str]) -> Reply {
    let spec = load_spec(w, spec_path)?;
    let removed = probe::removal(&spec, without)?;
    if let Some(red) = &spec.github {
        return Err(github_rerun_refusal(&spec, red));
    }
    let tests = probe::failing_tests(&spec.output);
    if tests.is_empty() {
        return Err(format!(
            "rerun: {} pass {} {} lists no failing test to run",
            spec.batch, spec.pass, spec.suite
        ));
    }
    let req = ProbeRequest {
        batch: spec.batch.clone(),
        pass: spec.pass,
        suite: spec.suite.clone(),
        tests,
        without: removed,
    };
    let (answer, source, reused_from) = match earlier_probe(w, &spec, &req) {
        Some((had, by)) => (
            had,
            "answered from the probe already made in this pass",
            if by.is_empty() {
                "mender".to_string()
            } else {
                by
            },
        ),
        None => {
            let dir = spec.probes.as_deref().ok_or(
                "rerun: this failure has no probe directory, so the round cannot be asked",
            )?;
            (
                await_answer(w, &spec, dir, &req)?,
                "run on the round's tree",
                String::new(),
            )
        }
    };
    let mut out = format!(
        "rerun without {} ({source})\ntests: {}\nanswer: {}",
        req.without.join(", "),
        req.tests
            .iter()
            .filter_map(|l| batcher::unitattr::failing_words(l).map(|[_, _, t]| t))
            .collect::<Vec<_>>()
            .join(", "),
        answer.label()
    );
    if !answer.failed().is_empty() {
        out.push_str(&format!("\nfailed: {}", answer.failed().join(", ")));
    }
    if !answer.kept().is_empty() {
        out.push_str(&format!("\noutput kept at: {}", answer.kept()));
    }
    let rec = ProbeRecord {
        call: "rerun".into(),
        without: req.without,
        tests: req.tests,
        answer: answer.label(),
        failed: answer.failed().to_vec(),
        kept: answer.kept().to_string(),
        by: String::new(),
        reused_from,
    };
    out.push_str(&record(w, &spec, rec));
    Ok(out)
}

fn target(spec: &Spec) -> [String; 5] {
    [
        spec.batch.clone(),
        "--pass".into(),
        spec.pass.to_string(),
        "--suite".into(),
        spec.suite.clone(),
    ]
}

fn event(w: &dyn World, spec: &Spec, kind: serde_json::Value) -> Reply {
    let t = target(spec);
    let kind = kind.to_string();
    let mut args = vec!["mending", "event"];
    args.extend(t.iter().map(String::as_str));
    args.extend(["--kind", &kind, "--actor", ACTOR]);
    lc_ok(w, &args)
}

/// Takes the failure: the machine stamps the pickup and fixes the deadline from the declared
/// config, never from anything the mender passes.
pub fn start(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    let secs = w.deadline_secs()?.to_string();
    let t = target(&spec);
    let mut args = vec!["mending", "pickup"];
    args.extend(t.iter().map(String::as_str));
    args.extend(["--deadline-secs", &secs, "--actor", ACTOR]);
    // The harness picks the failure up at the session's first line, so a refusal of a row
    // already MENDING is no failure.
    lc_ok(w, &args).or_else(|why| match target_row(w, &spec) {
        Some(r) if r["state"] == "MENDING" => Ok("MENDING".into()),
        _ => Err(why),
    })
}

/// Stamps the end of triage; the machine refuses a second stamp, which is not an error here.
pub fn triaged(w: &dyn World, spec_path: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    event(w, &spec, serde_json::json!({"TriageEnded": {"at": 0}}))
}

/// Writes the diagnosis so far, so a deadline return carries it.
pub fn diagnose(w: &dyn World, spec_path: &str, text: &str) -> Reply {
    let spec = load_spec(w, spec_path)?;
    if text.trim().is_empty() {
        return Err("diagnose: the text goes on stdin".into());
    }
    event(
        w,
        &spec,
        serde_json::json!({"Diagnosis": {"text": text.trim()}}),
    )
}

fn target_row(w: &dyn World, spec: &Spec) -> Option<serde_json::Value> {
    let (code, out) = w.lc(&["mending", "list", "--batch", &spec.batch]);
    let rows: Vec<serde_json::Value> = if code == 0 {
        serde_json::from_str(&out).unwrap_or_default()
    } else {
        vec![]
    };
    rows.into_iter()
        .find(|r| r["pass"] == spec.pass && r["suite"] == spec.suite.as_str())
}

fn settled_state(row: &serde_json::Value) -> Option<&str> {
    row["state"]
        .as_str()
        .filter(|s| !matches!(*s, "WAITING" | "MENDING"))
}

/// A kind, the members it names and the diagnosis to keep, valid for `spec` exactly as an outcome is.
fn answer<'a>(
    spec: &Spec,
    kind: &str,
    diagnosis: &str,
    checks: Option<&str>,
    members: &'a [&'a str],
    own: &'a [&'a str],
    cause: &Cause,
) -> Result<(Kind, String, &'a [&'a str]), String> {
    let kind = Kind::parse(kind).ok_or_else(|| {
        format!(
            "{kind:?} is not an outcome: mended | {} | unreached",
            outcome::PROVISIONAL_KINDS
        )
    })?;
    if spec.merge.is_some() && matches!(kind, Kind::Environment | Kind::Flaky | Kind::Unreached) {
        return Err("a member's merge conflict is neither environment, flaky nor unreached: mend it, return it, or say unsure".into());
    }
    let members = if members.is_empty() && kind == Kind::Return {
        own
    } else {
        members
    };
    let round: Vec<&str> = spec.members.iter().map(|m| m.bead.as_str()).collect();
    let text = outcome::validate(&Answer {
        kind,
        diagnosis,
        checks,
        members,
        round: &round,
        cause: cause.name,
        tests: cause.tests,
    })?;
    Ok((kind, text, members))
}

fn own_members(spec: &Spec) -> Vec<&str> {
    spec.merge.iter().map(|m| m.bead.as_str()).collect()
}

/// Records the verdict the failure settles at if the deadline comes first. It meets the bar an
/// outcome of the same kind meets, and a refusal records nothing.
pub fn provisional(
    w: &dyn World,
    spec_path: &str,
    kind: &str,
    diagnosis: &str,
    members: &[&str],
) -> Reply {
    let spec = load_spec(w, spec_path)?;
    if Kind::parse(kind).is_some_and(|k| !k.provisional()) {
        return Err(format!(
            "a mend is its commit and unreached is the round's rerun, not a leaning: a provisional verdict is {}",
            outcome::PROVISIONAL_KINDS
        ));
    }
    let own = own_members(&spec);
    let (kind, text, members) = answer(
        &spec,
        kind,
        diagnosis,
        None,
        members,
        &own,
        &Cause::default(),
    )?;
    event(w, &spec, outcome::provisional_event(kind, &text, members))
}

/// The cause an outcome names (`--cause`) and the failing test ids it names (`--test`).
#[derive(Default)]
pub struct Cause<'a> {
    pub name: Option<&'a str>,
    pub tests: &'a [&'a str],
}

/// What an outcome says beyond its kind and diagnosis.
pub struct Said<'a> {
    pub checks: Option<&'a str>,
    pub members: &'a [&'a str],
    /// A return that leaves the fixes on the other members' branches behind.
    pub alone: bool,
}

pub fn finish(
    w: &dyn World,
    spec_path: &str,
    kind: &str,
    diagnosis: &str,
    checks: Option<&str>,
    members: &[&str],
) -> Reply {
    finish_caused(
        w,
        spec_path,
        kind,
        diagnosis,
        &Said {
            checks,
            members,
            alone: false,
        },
        &Cause::default(),
    )
}

/// What each named test's review says, read from the notes of every round member.
fn test_outside(w: &dyn World, spec: &Spec, tests: &[&str]) -> Result<Vec<TestOutside>, String> {
    let mut notes = Vec::new();
    for m in &spec.members {
        let shown = lc_ok(w, &["content", "show", &m.bead])?;
        let rows: Vec<serde_json::Value> = serde_json::from_str(&shown)
            .map_err(|e| format!("content show {}: not the bead rows ({e})", m.bead))?;
        notes.extend(
            rows.iter()
                .filter_map(|r| r["notes"].as_str().map(String::from)),
        );
    }
    let notes: Vec<&str> = notes.iter().map(String::as_str).collect();
    Ok(tests
        .iter()
        .map(|t| TestOutside {
            test: (*t).to_string(),
            review: crate::review::of(&notes, t),
        })
        .collect())
}

pub const MISSES: &str = "test_review_misses";
pub const UNREVIEWED_FAILURES: &str = "test_review_unreviewed_failures";

fn count_reviews(w: &dyn World, causes: &[TestOutside]) {
    let count = |f: fn(TestReview) -> bool| causes.iter().filter(|c| f(c.review)).count() as u64;
    for (name, n) in [
        (MISSES, count(TestReview::is_miss)),
        (UNREVIEWED_FAILURES, count(|r| r == TestReview::Unreviewed)),
    ] {
        if n > 0 {
            w.count(name, n);
        }
    }
}

pub fn finish_caused(
    w: &dyn World,
    spec_path: &str,
    kind: &str,
    diagnosis: &str,
    said: &Said,
    cause: &Cause,
) -> Reply {
    let spec = load_spec(w, spec_path)?;
    let own = own_members(&spec);
    let checks = said.checks;
    let (kind, text, members) = answer(&spec, kind, diagnosis, checks, said.members, &own, cause)?;
    if said.alone && (kind != Kind::Return || checks.is_some()) {
        return Err("--alone belongs to a return that keeps no fix, so takes no --checks".into());
    }
    if kind == Kind::Unreached {
        if let Some(rerun) = crate::reach::earlier_rerun(w, &spec) {
            return Err(format!("unreached: {}", rerun.refusal()));
        }
    }
    let causes = match cause.name {
        Some(_) => test_outside(w, &spec, cause.tests)?,
        None => Vec::new(),
    };
    let row = target_row(w, &spec);
    if let Some(state) = row.as_ref().and_then(settled_state) {
        return Ok(format!(
            "no-op: {} pass {} {} is already {state}; no event sent",
            spec.batch, spec.pass, spec.suite
        ));
    }
    let moved = match kind {
        Kind::Mended => {
            let moved = moved_members(w, &spec, &[])?;
            if moved.is_empty() {
                return Err("mended: no member branch has moved since the round last saw it; push the fix to the member's branch first".into());
            }
            moved
        }
        _ => Vec::new(),
    };
    // A return keeps the fixes on every branch that stays; the whole answer stands or none of it.
    let kept = if kind == Kind::Return && !said.alone && spec.merge.is_none() {
        let leaving = probe::removal(&spec, members)?;
        kept_fixes(w, &spec, checks, &leaving).map_err(|why| {
            format!("return: {why}\nnothing is recorded and the failure is still yours; to send {} back without the fixes on other branches, answer with --alone", leaving.join(", "))
        })?
    } else {
        None
    };
    if kind == Kind::Return && checks.is_some() && kept.is_none() {
        return Err("return: --checks says what ran on the fixes a return keeps, and no other member's branch has a fix to keep".into());
    }
    if !row.is_some_and(|r| !r["triage_ended_at"].is_null()) {
        // The machine keeps the first stamp; refusing a second must not lose the verdict.
        let _ = event(w, &spec, serde_json::json!({"TriageEnded": {"at": 0}}));
    }
    event(w, &spec, serde_json::json!({"Diagnosis": {"text": text}}))?;
    if !causes.is_empty() {
        event(
            w,
            &spec,
            serde_json::json!({"TestOutside": {"tests": causes}}),
        )?;
    }
    let reply = match (kind, kept) {
        (Kind::Mended, _) => {
            let mend = assemble_mend(w, &spec, checks.unwrap_or(""), moved, &[])?;
            send_mend(w, &spec, &mend, None)
        }
        (_, Some(mend)) => send_mend(w, &spec, &mend, Some((members, &text))),
        _ => event(w, &spec, outcome::terminal_event(kind, &text, members)),
    }?;
    count_reviews(w, &causes);
    Ok(reply)
}

const SUITE_GLOB: &str = "**/test-*.sh";

use lifecycle::mending::FENCE_LIST;

fn numstat(
    w: &dyn World,
    repo: &str,
    from: &str,
    to: &str,
) -> Result<Vec<(String, u32, u32)>, String> {
    let out = w.git(repo, &["diff", "--numstat", "--no-renames", from, to])?;
    Ok(lifecycle::mending::numstat_changes(&out)
        .into_iter()
        .map(|c| (c.path, c.added, c.deleted))
        .collect())
}

fn crate_dir(w: &dyn World, repo: &str, rev: &str, file: &str) -> Option<String> {
    let mut dir = file.rsplit_once('/')?.0;
    loop {
        if w.git(
            repo,
            &["cat-file", "-e", &format!("{rev}:{dir}/Cargo.toml")],
        )
        .is_ok()
        {
            return Some(dir.to_string());
        }
        dir = dir.rsplit_once('/')?.0;
    }
}

fn suites_naming(w: &dyn World, repo: &str, rev: &str, file: &str) -> Vec<String> {
    let name = file.rsplit('/').next().unwrap_or(file);
    let glob = format!(":(glob){SUITE_GLOB}");
    let prefix = format!("{rev}:");
    w.git(repo, &["grep", "-l", "-F", "-e", name, rev, "--", &glob])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix(&prefix).map(String::from))
        .collect()
}

struct MenderSides<'a> {
    w: &'a dyn World,
    repo: &'a str,
}

impl lifecycle::mending::Sides for MenderSides<'_> {
    fn merge_parent(&self, tip: &str) -> Option<String> {
        self.w
            .git(self.repo, &["rev-parse", "--verify", &format!("{tip}^2")])
            .ok()
            .map(|s| s.trim().to_string())
    }
    fn fork(&self, a: &str, b: &str) -> Option<String> {
        self.w
            .git(self.repo, &["merge-base", a, b])
            .ok()
            .map(|s| s.trim().to_string())
    }
    fn changed(&self, from: &str, to: &str) -> Result<Vec<String>, String> {
        Ok(numstat(self.w, self.repo, from, to)?
            .into_iter()
            .map(|(p, _, _)| p)
            .collect())
    }
    fn text(&self, rev: &str, path: &str) -> String {
        self.w
            .git(self.repo, &["show", &format!("{rev}:{path}")])
            .unwrap_or_default()
    }
}

/// The fixes a return of `leaving` keeps, checked; None when no branch that stays has moved.
fn kept_fixes(
    w: &dyn World,
    spec: &Spec,
    checks: Option<&str>,
    leaving: &[String],
) -> Result<Option<Mend>, String> {
    let moved = moved_members(w, spec, leaving)?;
    if moved.is_empty() {
        return Ok(None);
    }
    let without: Vec<String> = spec
        .members
        .iter()
        .filter(|m| leaving.contains(&m.bead))
        .map(|m| m.tip.clone())
        .collect();
    let mend = assemble_mend(w, spec, checks.unwrap_or(""), moved, &without)?;
    let missing = lifecycle::mending::missing_checks(&mend.facts);
    if !missing.is_empty() {
        return Err(missing.join("; "));
    }
    Ok(Some(mend))
}

/// The checks the mender may claim: its `suite:` words as given, and each required `crate:` only
/// when the row holds a green whole-crate run on a tree carrying every mended tip and none of
/// `without`. A crate with
/// none is refused, naming the command that makes the record.
fn unrun_crates(
    w: &dyn World,
    spec: &Spec,
    required: &[String],
    tips: &[String],
    without: &[String],
    claimed: &str,
) -> Result<Vec<String>, String> {
    let runs: Vec<(Vec<String>, String)> = target_row(w, spec)
        .and_then(|r| r["checked"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|run| {
            let crates = run["crates"].as_array().into_iter().flatten();
            (
                crates
                    .filter_map(|c| c.as_str().map(String::from))
                    .collect(),
                run["head"].as_str().unwrap_or_default().to_string(),
            )
        })
        .filter(|(_, head)| {
            let holds = |t: &String| {
                w.git(&spec.repo, &["merge-base", "--is-ancestor", t, head])
                    .is_ok()
            };
            !head.is_empty() && tips.iter().all(holds) && !without.iter().any(holds)
        })
        .collect();
    let mut checked: Vec<String> = claimed
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|c| c.starts_with("suite:"))
        .map(String::from)
        .collect();
    let mut lacking = Vec::new();
    for want in required.iter().filter_map(|r| r.strip_prefix("crate:")) {
        if runs
            .iter()
            .any(|(crates, _)| crates.iter().any(|c| c == want))
        {
            checked.push(format!("crate:{want}"));
        } else {
            lacking.push(want);
        }
    }
    if lacking.is_empty() {
        return Ok(checked);
    }
    let commands: Vec<String> = lacking
        .iter()
        .map(|dir| {
            let name = tips
                .iter()
                .find_map(|tip| package_name(w, &spec.repo, tip, dir))
                .unwrap_or_else(|| dir.rsplit('/').next().unwrap_or(dir).to_string());
            format!("{dir}: {}", crate::pack::whole_crate_command(&name))
        })
        .collect();
    let apart = if without.is_empty() {
        ""
    } else {
        " and without the returned members"
    };
    Err(format!(
        "no green whole-crate run (unit and integration) of the mended tips{apart} is on record for {}; on a committed tree with the mend merged{apart}, run:\n{}",
        lacking.join(", "),
        commands.join("\n")
    ))
}

/// A crate's package name from its manifest at `rev`.
fn package_name(w: &dyn World, repo: &str, rev: &str, dir: &str) -> Option<String> {
    let manifest = w
        .git(repo, &["show", &format!("{rev}:{dir}/Cargo.toml")])
        .unwrap_or_default();
    manifest
        .lines()
        .skip_while(|l| l.trim() != "[package]")
        .skip(1)
        .take_while(|l| !l.trim_start().starts_with('['))
        .find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "name").then(|| v.trim().trim_matches('"').to_string())
        })
}

/// Each member outside `skip` whose branch moved, as `(bead, recorded tip, branch head)`. An
/// answer refused here is the mender's to correct: nothing is recorded and the row stays open.
fn moved_members(
    w: &dyn World,
    spec: &Spec,
    skip: &[String],
) -> Result<Vec<(String, String, String)>, String> {
    let members: Vec<_> = spec
        .members
        .iter()
        .filter(|m| !skip.contains(&m.bead))
        .collect();
    if members.is_empty() {
        return Ok(Vec::new());
    }
    let beads: Vec<&str> = members.iter().map(|m| m.bead.as_str()).collect();
    let recorded: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&lc_ok(
        w,
        &[
            "mending",
            "tips",
            "--batch",
            &spec.batch,
            "--beads",
            &beads.join(","),
        ],
    )?)
    .map_err(|e| format!("spira-lc mending tips: {e}"))?;
    let mut moved = Vec::new();
    for m in members {
        let current = recorded
            .get(&m.bead)
            .and_then(|t| t.as_str())
            .unwrap_or(&m.tip)
            .to_string();
        let branch = format!("refs/heads/spira/{}", m.bead);
        let tip = w
            .git(
                &spec.repo,
                &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
            )?
            .trim()
            .to_string();
        if tip == current {
            continue;
        }
        if w.git(&spec.repo, &["merge-base", "--is-ancestor", &current, &tip])
            .is_err()
        {
            return Err(format!("mended: {branch} at {tip} is not built on {current}, the tip this round last saw; rebuild the fix on it"));
        }
        if let Some(merge) = &spec.merge {
            let sides = MenderSides {
                w,
                repo: &spec.repo,
            };
            if lifecycle::mending::Sides::merge_parent(&sides, &tip).is_none() {
                let range = format!("{current}..{tip}");
                let merges: Result<Vec<Vec<String>>, String> = w
                    .git(&spec.repo, &["rev-list", "--merges", "--parents", &range])
                    .map(|out| {
                        out.lines()
                            .map(|l| l.split_whitespace().map(String::from).collect())
                            .collect()
                    });
                return Err(format!(
                    "mended: {}",
                    lifecycle::mending::not_a_merge(
                        &m.bead,
                        &current,
                        &tip,
                        Ok(&merge.onto),
                        merges.as_deref().map_err(String::as_str)
                    )
                ));
            }
        }
        moved.push((m.bead.clone(), current, tip));
    }
    Ok(moved)
}

/// The moves of a mend and the facts the machine assesses them on.
struct Mend {
    moves: Vec<String>,
    facts: lifecycle::mending::MendFacts,
    fences: Vec<String>,
}

/// Takes each member's branch head as its mended tip.
fn assemble_mend(
    w: &dyn World,
    spec: &Spec,
    checks: &str,
    moved: Vec<(String, String, String)>,
    without: &[String],
) -> Result<Mend, String> {
    let mut moves = Vec::new();
    let mut changes: std::collections::BTreeMap<String, (u32, u32)> = Default::default();
    let mut required: Vec<String> = Vec::new();
    let mut mended_tips: Vec<String> = Vec::new();
    for (bead, current, tip) in moved {
        if let Some(merge) = &spec.merge {
            let sides = MenderSides {
                w,
                repo: &spec.repo,
            };
            if let Err(why) = lifecycle::mending::resolution_refusal(&sides, &current, &tip) {
                let _ = event(
                    w,
                    spec,
                    serde_json::json!({"Return": {"at": 0, "diagnosis": why, "members": [merge.bead]}}),
                );
                return Err(format!("mended: {why} — the row is returned"));
            }
            for c in lifecycle::mending::resolution_edits(&sides, &current, &tip)? {
                let e = changes.entry(c.path).or_default();
                e.0 += c.added;
                e.1 += c.deleted;
            }
            moves.push(format!("{bead}:{current}:{tip}"));
            continue;
        }
        let stat = numstat(w, &spec.repo, &current, &tip)?;
        let paths: Vec<String> = stat.iter().map(|(p, _, _)| p.clone()).collect();
        for (p, a, d) in stat {
            let e = changes.entry(p).or_default();
            e.0 += a;
            e.1 += d;
        }
        required.extend(lifecycle::mending::required_checks(
            &paths,
            |p| crate_dir(w, &spec.repo, &tip, p),
            |p| suites_naming(w, &spec.repo, &tip, p),
        ));
        mended_tips.push(tip.clone());
        moves.push(format!("{bead}:{current}:{tip}"));
    }
    required.sort();
    required.dedup();
    let checks = unrun_crates(w, spec, &required, &mended_tips, without, checks)?;
    let mut member_files = Vec::new();
    for m in &spec.members {
        member_files.extend(
            numstat(w, &spec.repo, &spec.base, &m.tip)?
                .into_iter()
                .map(|(p, _, _)| p),
        );
    }
    let fences = w
        .git(
            &spec.repo,
            &["show", &format!("{}:{FENCE_LIST}", spec.base)],
        )
        .map_err(|e| {
            format!("{FENCE_LIST} is not at the round's base, so a mend cannot be assessed: {e}")
        })?;
    let fences = lifecycle::mending::fence_list(&fences);
    let facts = lifecycle::mending::MendFacts {
        changes: changes
            .into_iter()
            .map(|(path, (added, deleted))| lifecycle::mending::FileChange {
                path,
                added,
                deleted,
            })
            .collect(),
        member_files,
        required_checks: required,
        checked: checks,
        hand: None,
    };
    Ok(Mend {
        moves,
        facts,
        fences,
    })
}

/// Hands the machine the facts to assess; it, not the mender, decides whether the mend is taken.
/// `returning` sends members back in the same step, with the diagnosis.
fn send_mend(w: &dyn World, spec: &Spec, mend: &Mend, returning: Option<(&[&str], &str)>) -> Reply {
    let Mend {
        moves,
        facts,
        fences,
    } = mend;
    let (members, facts, fences) = (
        moves.join(","),
        serde_json::to_string(&facts).map_err(|e| e.to_string())?,
        serde_json::to_string(&fences).map_err(|e| e.to_string())?,
    );
    let t = target(spec);
    let mut args = vec!["mending", "mend"];
    args.extend(t.iter().map(String::as_str));
    args.extend([
        "--members",
        &members,
        "--facts",
        &facts,
        "--fences",
        &fences,
        "--actor",
        ACTOR,
    ]);
    let returned = returning.map(|(ids, why)| (ids.join(","), why));
    if let Some((ids, why)) = &returned {
        args.extend(["--returns", ids, "--diagnosis", why]);
    }
    lc_ok(w, &args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct Fake {
        files: HashMap<String, String>,
        git_out: HashMap<String, String>,
        lc_answers: HashMap<String, (i32, String)>,
        calls: RefCell<Vec<String>>,
        deadline: Result<u64, String>,
        clock: std::cell::Cell<i64>,
        asked: RefCell<Vec<ProbeRequest>>,
        /// What the round answers to each request, in order; an empty script never answers.
        script: RefCell<Vec<ProbeAnswer>>,
        metadata: Option<String>,
        counts: RefCell<Vec<(String, u64)>>,
    }

    impl Fake {
        fn new() -> Fake {
            let spec = r#"{"batch":"r-9","pass":3,"suite":"test-x.sh","repo":"repo","base":"main","output":"ok 1\nfork: retry: Resource temporarily unavailable\n",
                "members":[{"bead":"sp-a","tip":"aaa"},{"bead":"sp-b","tip":"bbb"}]}"#;
            let mut f = Fake {
                files: HashMap::new(),
                git_out: HashMap::new(),
                lc_answers: HashMap::new(),
                calls: RefCell::new(vec![]),
                deadline: Ok(417),
                clock: std::cell::Cell::new(1000),
                asked: RefCell::new(vec![]),
                script: RefCell::new(vec![]),
                metadata: None,
                counts: RefCell::new(vec![]),
            };
            f.files.insert("spec".into(), spec.into());
            f.lc_answers.insert(
                "content show sp-a".into(),
                (0, r#"[{"id":"sp-a","labels":[]}]"#.into()),
            );
            f.lc_answers.insert(
                "content show sp-b".into(),
                (0, r#"[{"id":"sp-b","labels":[]}]"#.into()),
            );
            for beads in ["sp-a", "sp-b", "sp-a,sp-b"] {
                f.lc_answers.insert(
                    format!("mending tips --batch r-9 --beads {beads}"),
                    (0, "{}".into()),
                );
            }
            for (id, tip) in [("sp-a", "aaa"), ("sp-b", "bbb")] {
                f.git_out.insert(
                    format!("rev-parse --verify refs/heads/spira/{id}^{{commit}}"),
                    tip.into(),
                );
            }
            f.git_out.insert(
                "diff --name-only main...aaa".into(),
                "spira/lib.sh\n".into(),
            );
            f.git_out
                .insert("diff main...aaa".into(), "+changed lib".into());
            f.git_out
                .insert("diff --name-only main...bbb".into(), "docs/a.md\n".into());
            f.git_out
                .insert("diff main...bbb".into(), "+changed doc".into());
            f
        }
        fn lc_calls(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .filter(|c| c.starts_with("lc "))
                .cloned()
                .collect()
        }
    }

    impl World for Fake {
        fn lc(&self, args: &[&str]) -> (i32, String) {
            let key = args.join(" ");
            self.calls.borrow_mut().push(format!("lc {key}"));
            self.lc_answers
                .get(&key)
                .cloned()
                .unwrap_or((0, format!("<{}>", args[..2.min(args.len())].join(" "))))
        }
        fn git(&self, _repo: &str, args: &[&str]) -> Result<String, String> {
            self.git_out
                .get(&args.join(" "))
                .cloned()
                .ok_or_else(|| format!("no git answer for {args:?}"))
        }
        fn read(&self, path: &str) -> Result<String, String> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| format!("no file {path}"))
        }
        fn deadline_secs(&self) -> Result<u64, String> {
            self.deadline.clone()
        }
        fn wiki(&self) -> Result<String, String> {
            Ok("wiki".into())
        }
        fn now(&self) -> i64 {
            self.clock.get()
        }
        fn sleep(&self, secs: u64) {
            self.clock.set(self.clock.get() + secs as i64);
        }
        fn count(&self, name: &str, value: u64) {
            self.counts.borrow_mut().push((name.into(), value));
        }
        fn probe_request(&self, _dir: &str, _id: &str, req: &ProbeRequest) -> Result<(), String> {
            self.asked.borrow_mut().push(req.clone());
            Ok(())
        }
        fn cargo_metadata(&self, dir: &str) -> Result<String, String> {
            self.metadata
                .clone()
                .ok_or_else(|| format!("no cargo metadata of {dir}"))
        }
        fn probe_answer(&self, _dir: &str, _id: &str) -> Result<Option<ProbeAnswer>, String> {
            let mut script = self.script.borrow_mut();
            Ok((!script.is_empty()).then(|| script.remove(0)))
        }
    }

    const TKFUIQ1: &str = "FAIL spira-runtime::task_reads_observed tkfuiq1\nthread 'tkfuiq1' panicked at spira-runtime/tests/task_reads_observed.rs:42:5:\nthe task read reconciler-flow/src/engine.rs wrongly\n";

    fn round(output: &str) -> Fake {
        let mut w = Fake::new();
        let spec = serde_json::json!({
            "batch": "r-9", "pass": 3, "suite": "unit-tests", "repo": "repo", "base": "main", "output": output, "probes": "spool",
            "members": [
                {"bead": "sp-etgz99", "tip": "e"},
                {"bead": "sp-iudkox", "tip": "i"},
                {"bead": "sp-other", "tip": "o"},
                {"bead": "sp-onetgz", "tip": "s", "stack": ["sp-etgz99"]},
            ],
        });
        w.files.insert("spec".into(), spec.to_string());
        for (tip, files) in [
            ("e", "spira-runtime/tests/task_reads_observed.rs\n"),
            ("i", "reconciler-flow/src/engine.rs\n"),
            ("o", "mender/src/pack.rs\n"),
            ("s", "docs/x.md\n"),
        ] {
            w.git_out
                .insert(format!("diff --name-only main...{tip}"), files.into());
            w.git_out
                .insert(format!("diff main...{tip}"), format!("+{tip}"));
        }
        w
    }

    fn rerun_records(w: &Fake) -> Vec<String> {
        w.lc_calls()
            .into_iter()
            .filter(|c| c.contains("mending event") && c.contains("\"Probe\""))
            .collect()
    }

    #[test_id(trpk6wz)]
    #[test]
    fn the_pack_composes_one_check_that_runs_the_test_targets_the_red_names() {
        let red = "integration-tests failed: every_persona_prompt::tbvuewc\nFAIL rule::prompt_paths every_persona_prompt::tbvuewc\n        FAIL [   1.523s] ( 563/3662) rule::prompt_paths every_persona_prompt::tbvuewc\n";
        let mut w = round(red);
        for id in ["sp-etgz99", "sp-iudkox", "sp-other", "sp-onetgz"] {
            let row = format!(r#"[{{"id":"{id}","labels":[]}}]"#);
            w.lc_answers.insert(format!("content show {id}"), (0, row));
        }
        let text = pack(&w, "spec").unwrap();
        assert!(
            text.contains(
                "\n    work test -p rule --test prompt_paths -- every_persona_prompt::tbvuewc\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("\n    work test -p rule --features integration\n"),
            "{text}"
        );
    }

    #[test_id(tziwokn)]
    #[test]
    fn the_pack_names_the_whole_crate_run_of_a_crate_a_member_changes_beside_the_one_test_the_red_names(
    ) {
        let mut w = round("FAIL queue::t one_test\n");
        for id in ["sp-etgz99", "sp-iudkox", "sp-other", "sp-onetgz"] {
            let row = format!(r#"[{{"id":"{id}","labels":[]}}]"#);
            w.lc_answers.insert(format!("content show {id}"), (0, row));
        }
        w.git_out.insert(
            "diff --name-only main...o".into(),
            "spira-config/src/x.rs\n".into(),
        );
        w.git_out.insert(
            "cat-file -e o:spira-config/Cargo.toml".into(),
            String::new(),
        );
        let text = pack(&w, "spec").unwrap();
        assert!(
            text.contains("\n    work test -p spira-config --features integration\n"),
            "{text}"
        );
        assert!(
            text.contains("work test -p queue --test t -- one_test"),
            "{text}"
        );
    }

    #[test_id(tls7s14)]
    #[test]
    fn a_red_with_a_test_whose_package_is_unnamed_gets_no_partial_check() {
        let mut w = round("FAIL rule::code c\nFAIL dir:spira-runtime d::e\n");
        for id in ["sp-etgz99", "sp-iudkox", "sp-other", "sp-onetgz"] {
            let row = format!(r#"[{{"id":"{id}","labels":[]}}]"#);
            w.lc_answers.insert(format!("content show {id}"), (0, row));
        }
        let text = pack(&w, "spec").unwrap();
        assert!(
            !text.contains("work test -p rule --lib") && text.contains("--features integration"),
            "{text}"
        );
    }

    #[test_id(tinhlon)]
    #[test]
    fn paths_marks_the_failing_tests_own_file_and_lists_a_member_with_no_match() {
        let w = round(TKFUIQ1);
        let out = paths(&w, "spec").unwrap();
        assert!(out.contains("sp-etgz99:\n  spira-runtime/tests/task_reads_observed.rs  [the failing test's own file; panic location]"), "{out}");
        assert!(
            out.contains("sp-iudkox:\n  reconciler-flow/src/engine.rs\n"),
            "{out}"
        );
        assert!(out.contains("sp-other: no match"), "{out}");
        assert_eq!(
            rerun_records(&w).len(),
            1,
            "the call is recorded on the failure"
        );
    }

    #[test_id(tjq2hps)]
    #[test]
    fn a_path_named_only_as_the_panic_location_or_by_the_failing_binary_is_marked_as_that() {
        let panic_in_source = "FAIL reconciler-flow::flow t\nthread 't' panicked at reconciler-flow/src/engine.rs:7:1:\nboom\n";
        let out = paths(&round(panic_in_source), "spec").unwrap();
        assert!(
            out.contains("sp-iudkox:\n  reconciler-flow/src/engine.rs  [panic location]\n"),
            "{out}"
        );
        let by_binary = "FAIL spira-runtime::task_reads_observed t\nassertion failed at spira-runtime/tests/task_reads_observed.rs\n";
        let out = paths(&round(by_binary), "spec").unwrap();
        assert!(
            out.contains("task_reads_observed.rs  [the failing test's own file]\n"),
            "{out}"
        );
    }

    #[test_id(tu4vaj2)]
    #[test]
    fn a_rerun_green_without_a_member_names_the_removal_the_kept_output_and_is_recorded() {
        let w = round(TKFUIQ1);
        w.script.borrow_mut().push(ProbeAnswer::Green {
            kept: "probes/b4".into(),
        });
        let out = rerun(&w, "spec", &["sp-iudkox"]).unwrap();
        assert!(
            out.contains("rerun without sp-iudkox")
                && out.contains("tests: tkfuiq1")
                && out.contains("answer: green")
                && out.contains("output kept at: probes/b4"),
            "{out}"
        );
        let asked = w.asked.borrow();
        assert_eq!(
            (asked.len(), asked[0].without.clone()),
            (1, vec!["sp-iudkox".to_string()])
        );
        let records = rerun_records(&w);
        assert!(
            records.len() == 1
                && records[0].contains("\"answer\":\"green\"")
                && records[0].contains("probes/b4")
                && records[0].contains("sp-iudkox"),
            "{records:?}"
        );
    }

    #[test_id(tn8v3qc)]
    #[test]
    fn a_rerun_on_a_github_batch_answers_at_once_and_asks_the_round_for_nothing() {
        let test = "tests/test_box.py::test_the_picker";
        let cases = [
            (
                serde_json::json!({"tests": [test], "sent_back": false}),
                vec![test, "cannot be run here", "one fresh GitHub run"],
            ),
            (
                serde_json::json!({"tests": [], "sent_back": false}),
                vec!["lists no failing test to run", "one fresh GitHub run"],
            ),
            (
                serde_json::json!({"tests": [test], "sent_back": true}),
                vec![test, "cannot be run here", "already sent back"],
            ),
        ];
        for (github, wanted) in cases {
            let mut w = round("Failed step: gate / Run CI\n");
            let mut spec: serde_json::Value = serde_json::from_str(&w.files["spec"]).unwrap();
            spec["github"] = github;
            w.files.insert("spec".into(), spec.to_string());
            let said = rerun(&w, "spec", &["sp-iudkox"]).unwrap_err();
            for part in wanted {
                assert!(said.contains(part), "{part} missing: {said}");
            }
            assert!(w.asked.borrow().is_empty() && w.lc_calls().is_empty());
            assert_eq!(w.now(), 1000, "it did not wait");
        }
    }

    #[test_id(t1xyll4)]
    #[test]
    fn a_rerun_the_round_does_not_answer_by_the_mender_deadline_is_no_verdict_deadline() {
        let mut w = round(TKFUIQ1);
        w.lc_answers.insert(
            "mending list --batch r-9".into(),
            (
                0,
                r#"[{"pass":3,"suite":"unit-tests","deadline":1005,"probes":[]}]"#.into(),
            ),
        );
        let out = rerun(&w, "spec", &["sp-iudkox"]).unwrap();
        assert!(out.contains("answer: no verdict: deadline"), "{out}");
        assert_eq!(w.now(), 1005, "it waited out the deadline and no longer");
        assert!(rerun_records(&w)[0].contains("no verdict: deadline"));
    }

    #[test_id(t3g1uae)]
    #[test]
    fn a_rerun_already_probed_in_the_pass_answers_from_that_probe_and_runs_nothing() {
        let mut w = round(TKFUIQ1);
        let had = serde_json::json!([{"pass": 3, "suite": "other-suite", "probes": [{"call": "rerun", "without": ["sp-iudkox"], "tests": ["FAIL spira-runtime::task_reads_observed tkfuiq1"], "answer": "red", "failed": ["tkfuiq1"], "kept": "probes/b2"}]}]);
        w.lc_answers
            .insert("mending list --batch r-9".into(), (0, had.to_string()));
        let out = rerun(&w, "spec", &["sp-iudkox"]).unwrap();
        assert!(
            out.contains("answer: red")
                && out.contains("failed: tkfuiq1")
                && out.contains("probes/b2")
                && out.contains("already made in this pass"),
            "{out}"
        );
        assert!(w.asked.borrow().is_empty(), "the round was not asked again");
    }

    fn rerun_held(by: &str, answer: &str, without: &[&str], tests: &[&str]) -> serde_json::Value {
        serde_json::json!([{"pass": 3, "suite": "unit-tests", "probes": [{"call": "rerun", "by": by, "without": without, "tests": tests, "answer": answer, "failed": [], "kept": "probes/b7"}]}])
    }

    const HELD_TEST: &str = "FAIL spira-runtime::task_reads_observed tkfuiq1";

    #[test_id(t9lrzsw)]
    #[test]
    fn a_rerun_equal_to_a_probe_the_batcher_made_answers_from_it_and_notes_the_reuse() {
        let mut w = round(TKFUIQ1);
        w.lc_answers.insert(
            "mending list --batch r-9".into(),
            (
                0,
                rerun_held("batcher", "green", &["sp-iudkox"], &[HELD_TEST]).to_string(),
            ),
        );
        let out = rerun(&w, "spec", &["sp-iudkox"]).unwrap();
        assert!(
            out.contains("answer: green")
                && out.contains("probes/b7")
                && out.contains("answered from the probe already made in this pass"),
            "{out}"
        );
        assert!(
            w.asked.borrow().is_empty(),
            "nothing was written to the probe directory"
        );
        let records = rerun_records(&w);
        assert!(
            records.len() == 1 && records[0].contains("\"reused_from\":\"batcher\""),
            "{records:?}"
        );
    }

    #[test_id(txc8h3q)]
    #[test]
    fn a_batcher_probe_with_no_verdict_or_other_tests_or_another_member_set_is_run_fresh() {
        let held = [
            rerun_held(
                "batcher",
                "no verdict: deadline",
                &["sp-iudkox"],
                &[HELD_TEST],
            ),
            rerun_held(
                "batcher",
                "green",
                &["sp-iudkox"],
                &["FAIL spira-runtime::task_reads_observed other"],
            ),
            rerun_held(
                "batcher",
                "green",
                &["sp-etgz99", "sp-onetgz"],
                &[HELD_TEST],
            ),
        ];
        for had in held {
            let w = round(TKFUIQ1);
            w.script.borrow_mut().push(ProbeAnswer::Green {
                kept: "probes/b4".into(),
            });
            let mut w = w;
            w.lc_answers
                .insert("mending list --batch r-9".into(), (0, had.to_string()));
            let out = rerun(&w, "spec", &["sp-iudkox"]).unwrap();
            assert!(out.contains("run on the round's tree"), "{had}: {out}");
            assert_eq!(w.asked.borrow().len(), 1, "{had}");
        }
    }

    #[test_id(tncmnde)]
    #[test]
    fn a_probe_recorded_in_another_pass_answers_nothing() {
        let mut w = round(TKFUIQ1);
        w.script.borrow_mut().push(ProbeAnswer::Green {
            kept: "probes/b4".into(),
        });
        let had = serde_json::json!([{"pass": 2, "suite": "unit-tests", "probes": [{"call": "rerun", "by": "batcher", "without": ["sp-iudkox"], "tests": [HELD_TEST], "answer": "green", "failed": [], "kept": "probes/b7"}]}]);
        w.lc_answers
            .insert("mending list --batch r-9".into(), (0, had.to_string()));
        let out = rerun(&w, "spec", &["sp-iudkox"]).unwrap();
        assert!(out.contains("run on the round's tree"), "{out}");
    }

    #[test_id(tlzsl4o)]
    #[test]
    fn removing_a_member_removes_the_members_stacked_on_it() {
        let w = round(TKFUIQ1);
        w.script.borrow_mut().push(ProbeAnswer::Red {
            failed: vec!["tkfuiq1".into()],
            kept: String::new(),
        });
        rerun(&w, "spec", &["sp-etgz99"]).unwrap();
        assert_eq!(
            w.asked.borrow()[0].without,
            vec!["sp-etgz99".to_string(), "sp-onetgz".to_string()]
        );
        assert!(rerun(&w, "spec", &["sp-nobody"])
            .unwrap_err()
            .contains("not a member"));
    }

    #[test_id(tep9v8f)]
    #[test]
    fn the_pack_gives_each_member_its_files_and_its_whole_bead() {
        let mut w = Fake::new();
        w.lc_answers.insert("content show sp-a".into(), (0, r#"[{"id":"sp-a","title":"T","description":"DESC see brain\nwiki/projects/x/design.md for it","labels":[]}]"#.into()));
        w.files
            .insert("wiki/projects/x/design.md".into(), "THE DESIGN".into());
        let text = pack(&w, "spec").unwrap();
        assert!(text.contains("EAGAIN at output line 2"), "{text}");
        assert!(text.contains("- sp-a @ aaa: spira/lib.sh"), "{text}");
        assert!(
            text.contains("## Bead sp-a") && text.contains("DESC see brain"),
            "{text}"
        );
        assert!(text.contains("THE DESIGN"), "{text}");
        assert!(
            text.contains("- sp-b @ bbb: docs/a.md") && text.contains("## Bead sp-b"),
            "{text}"
        );
        assert!(text.contains("+changed doc"), "every diff is in the pack");
    }

    #[test_id(tib0gpa)]
    #[test]
    fn a_pack_names_the_mend_that_moved_a_member_and_diffs_it_at_the_tip_its_pass_ran() {
        let mut w = Fake::new();
        w.files.insert("spec".into(), r#"{"batch":"r-9","pass":2,"suite":"unit-tests","repo":"repo","base":"main","output":"o",
            "members":[{"bead":"sp-a","tip":"aaa"},{"bead":"sp-b","tip":"bb2","cut_tip":"bbb","moved_by":{"pass":1,"suite":"unit-tests","mender":"sp-m1"}}]}"#.into());
        w.git_out
            .insert("diff --name-only main...bb2".into(), "docs/a.md\n".into());
        w.git_out
            .insert("diff main...bb2".into(), "+moved diff".into());
        let text = pack(&w, "spec").unwrap();
        assert!(
            text.contains("- sp-b @ bb2 (moved from bbb to bb2 by the mend of pass 1 unit-tests (sp-m1)): docs/a.md"),
            "{text}"
        );
        assert!(text.contains("+moved diff"), "{text}");
        assert!(text.contains("- sp-a @ aaa: spira/lib.sh\n"), "{text}");
    }

    #[test_id(tpe6m5t)]
    #[test]
    fn an_unreadable_design_says_so() {
        let mut w = Fake::new();
        w.lc_answers.insert(
            "content show sp-a".into(),
            (
                0,
                r#"[{"id":"sp-a","description":"see wiki/gone.md"}]"#.into(),
            ),
        );
        assert!(pack(&w, "spec")
            .unwrap()
            .contains("(unreadable: no file wiki/gone.md)"));
    }

    #[test_id(tp9fsk9)]
    #[test]
    fn design_paths_are_found_once_and_prose_is_ignored() {
        assert_eq!(
            design_paths("brain wiki/a/b.md, and (wiki/a/b.md) and wiki/c"),
            vec!["a/b.md"]
        );
    }

    #[test_id(twpgjud)]
    #[test]
    fn a_bead_that_cannot_be_read_fails_the_pack_rather_than_hiding() {
        let mut w = Fake::new();
        w.lc_answers
            .insert("content show sp-a".into(), (2, "cannot tell".into()));
        assert!(pack(&w, "spec").unwrap_err().contains("refused"));
    }

    #[test_id(tb72xtp)]
    #[test]
    fn the_pack_of_a_test_failure_carries_what_paths_and_attribution_print_and_records_no_probe() {
        let mut w = Fake::new();
        let spec = serde_json::json!({
            "batch": "r-9", "pass": 3, "suite": "build", "repo": "repo", "base": "main",
            "output": "error[E0425]: cannot find value `gone` in this scope\n --> spira/lib.sh:3:1\n",
            "members": [{"bead": "sp-a", "tip": "aaa"}, {"bead": "sp-b", "tip": "bbb"}],
        });
        w.files.insert("spec".into(), spec.to_string());
        let text = pack(&w, "spec").unwrap();
        assert!(
            rerun_records(&w).is_empty(),
            "reading the pack records nothing on the failure"
        );
        assert!(text.contains("sp-a:\n  spira/lib.sh"), "{text}");
        assert!(
            text.contains("## Compiler errors")
                && text.contains("members touching spira/lib.sh: sp-a"),
            "{text}"
        );
        for printed in [
            paths(&w, "spec").unwrap(),
            crate::attribution::attribution(&w, "spec").unwrap(),
        ] {
            assert!(text.contains(&printed), "{printed}\nnot in\n{text}");
        }
    }

    #[test_id(t2yodgn)]
    #[test]
    fn a_merge_pack_carries_neither_fast_tool() {
        let text = pack(&merge_world(), "spec").unwrap();
        for absent in [
            "names, per member:",
            "what each rule finds",
            "## Compiler errors",
        ] {
            assert!(!text.contains(absent), "{absent}: {text}");
        }
    }

    #[test_id(to3itsi)]
    #[test]
    fn the_mender_rune_says_the_pack_carries_the_fast_tools_and_still_calls_rerun() {
        let rune = include_str!("../../spira/runes/mender.md");
        let from = rune.find("## The sequence").expect("a sequence");
        let sequence = rune[from..from
            + rune[from..]
                .find("## What you may ask for")
                .expect("the next heading")]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for call in ["work mender paths", "work mender attribution"] {
            assert!(
                !sequence.contains(call),
                "{call} is still a call: {sequence}"
            );
        }
        assert!(
            sequence.contains("The pack carries the output of `paths` and `attribution`"),
            "{sequence}"
        );
        assert!(
            sequence.contains("work mender rerun <spec> --without"),
            "{sequence}"
        );
    }

    #[test_id(tqii1zb)]
    #[test]
    fn the_mender_rune_names_diagnose_with_a_kind_as_the_way_to_record_a_provisional_verdict() {
        let rune = include_str!("../../spira/runes/mender.md")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            rune.contains("`work mender diagnose <spec> <kind>`"),
            "{rune}"
        );
    }

    #[test_id(td3kvz7)]
    #[test]
    fn a_provisional_verdict_is_recorded_as_a_typed_event_and_diagnose_without_a_kind_is_as_before()
    {
        let w = Fake::new();
        provisional(&w, "spec", "flaky", "leaning flaky", &[]).unwrap();
        provisional(&w, "spec", "return", "bad at x/y.rs:9", &["sp-a"]).unwrap();
        diagnose(&w, "spec", "plain").unwrap();
        let calls: Vec<String> = w
            .lc_calls()
            .into_iter()
            .filter(|c| c.contains("mending event"))
            .collect();
        assert!(
            calls[0].contains(r#"{"Provisional":{"verdict":"Flaky","diagnosis":"leaning flaky"}}"#),
            "{calls:?}"
        );
        assert!(
            calls[1].contains(r#""verdict":{"Return":{"members":["sp-a"]}}"#),
            "{calls:?}"
        );
        assert!(
            calls[2].contains(r#"{"Diagnosis":{"text":"plain"}}"#),
            "{calls:?}"
        );
    }

    #[test_id(t7iplun)]
    #[test]
    fn a_refused_provisional_verdict_records_nothing_and_names_the_rule() {
        let w = Fake::new();
        for (kind, text, members) in [
            ("return", "no line cited", &["sp-a"][..]),
            ("return", "bad at x/y.rs:9", &[][..]),
            ("return", "bad at x/y.rs:9", &["sp-z"][..]),
            ("mended", "fixed", &[][..]),
            ("flaky", "ok", &["sp-a"][..]),
            ("fixed", "ok", &[][..]),
        ] {
            let err = provisional(&w, "spec", kind, text, members).unwrap_err();
            assert!(!err.is_empty());
        }
        assert!(
            provisional(&w, "spec", "return", "no line cited", &["sp-a"])
                .unwrap_err()
                .contains("<file>:<line>")
        );
        assert!(provisional(&w, "spec", "mended", "fixed", &[])
            .unwrap_err()
            .contains("not a leaning"));
        assert!(
            w.lc_calls().iter().all(|c| !c.contains("mending event")),
            "{:?}",
            w.lc_calls()
        );
    }

    #[test_id(t1dr1g1)]
    #[test]
    fn the_mender_rune_names_unreached_in_its_outcomes_and_says_to_answer_it_at_once() {
        let rune = include_str!("../../spira/runes/mender.md");
        let flat = rune.split_whitespace().collect::<Vec<_>>().join(" ");
        let from = flat.find("## The outcomes").expect("an outcomes table");
        assert!(
            flat[from..].contains("| `unreached` |"),
            "{}",
            &flat[from..]
        );
        assert!(
            flat.contains("answer `unreached` at once; do not rerun without each member"),
            "{flat}"
        );
    }

    fn graph_metadata() -> String {
        r#"{"workspace_root":"/w","packages":[
          {"name":"queue","manifest_path":"/w/queue/Cargo.toml","dependencies":[{"name":"reconciler-flow"}],"targets":[]},
          {"name":"reconciler-flow","manifest_path":"/w/reconciler-flow/Cargo.toml","dependencies":[],"targets":[]},
          {"name":"spira-runtime","manifest_path":"/w/spira-runtime/Cargo.toml","dependencies":[],"targets":[]},
          {"name":"mender","manifest_path":"/w/mender/Cargo.toml","dependencies":[],"targets":[]}]}"#
            .to_string()
    }

    #[test_id(tw4yho1)]
    #[test]
    fn the_pack_reads_for_each_member_whether_its_change_reaches_the_failing_tests() {
        let mut w = round("FAIL queue::t one_test\n");
        w.metadata = Some(graph_metadata());
        for id in ["sp-etgz99", "sp-iudkox", "sp-other", "sp-onetgz"] {
            let row = format!(r#"[{{"id":"{id}","labels":[]}}]"#);
            w.lc_answers.insert(format!("content show {id}"), (0, row));
        }
        let text = pack(&w, "spec").unwrap();
        for want in [
            "failing packages: queue",
            "- sp-iudkox: reaches, through reconciler-flow",
            "- sp-etgz99: does not reach",
            "- sp-other: does not reach",
            "- sp-onetgz: cannot tell: docs/x.md is held by no package",
        ] {
            assert!(text.contains(want), "{want} missing: {text}");
        }
        w.metadata = None;
        let text = pack(&w, "spec").unwrap();
        assert!(
            text.contains("- sp-iudkox: cannot tell: no cargo metadata of repo"),
            "{text}"
        );
    }

    #[test_id(tkaddtk)]
    #[test]
    fn an_unreached_outcome_names_every_member_and_sends_its_own_event() {
        let w = Fake::new();
        let err = finish(&w, "spec", "unreached", "sp-a is in docs", None, &[]).unwrap_err();
        assert!(err.contains("sp-b is not named"), "{err}");
        finish(
            &w,
            "spec",
            "unreached",
            "sp-a and sp-b change docs only",
            None,
            &[],
        )
        .unwrap();
        assert!(
            w.lc_calls().iter().any(|c| c.contains("\"Unreached\"")),
            "{:?}",
            w.lc_calls()
        );
    }

    #[test_id(tj7snp9)]
    #[test]
    fn an_unreached_outcome_is_refused_for_a_red_the_round_has_already_rerun() {
        let mut w = Fake::new();
        w.files.insert(
            "spec".into(),
            r#"{"batch":"r-9","pass":3,"suite":"unit-tests","repo":"repo","base":"main","output":"o","probes":"spool",
                "members":[{"bead":"sp-a","tip":"aaa"},{"bead":"sp-b","tip":"bbb"}]}"#
                .into(),
        );
        let earlier = lifecycle::mending::UnreachedRerun {
            suite: "unit-tests".into(),
            answer: "red".into(),
            ..Default::default()
        };
        w.files.insert(
            lifecycle::mending::UnreachedRerun::path("spool", "unit-tests"),
            earlier.to_json(),
        );
        let err = finish(
            &w,
            "spec",
            "unreached",
            "sp-a and sp-b change docs",
            None,
            &[],
        )
        .unwrap_err();
        assert!(
            err.contains("already reran unit-tests once") && err.contains("was red"),
            "{err}"
        );
        assert!(!w.lc_calls().iter().any(|c| c.contains("mending event")));
    }

    #[test_id(tzaub5y)]
    #[test]
    fn an_unreached_outcome_is_refused_for_a_merge_conflict() {
        let mut w = Fake::new();
        w.files.insert(
            "spec".into(),
            r#"{"batch":"r-9","pass":0,"suite":"merge:sp-a","repo":"repo","base":"main","output":"o",
                "members":[{"bead":"sp-a","tip":"aaa"},{"bead":"sp-b","tip":"bbb"}],
                "merge":{"bead":"sp-a","onto":"c","onto_label":"sp-b"}}"#
                .into(),
        );
        let err = finish(&w, "spec", "unreached", "sp-a sp-b", None, &[]).unwrap_err();
        assert!(err.contains("merge conflict"), "{err}");
    }

    #[test_id(tk80j1x)]
    #[test]
    fn start_sends_the_configured_deadline_and_a_missing_one_refuses() {
        let mut w = Fake::new();
        start(&w, "spec").unwrap();
        assert_eq!(w.lc_calls(), vec!["lc mending pickup r-9 --pass 3 --suite test-x.sh --deadline-secs 417 --actor mender"]);
        w.deadline = Err("SPIRA_MENDER_DEADLINE_SECS is not a registered config key".into());
        assert!(start(&w, "spec").is_err());

        // Picked up at the session's first line: the second pickup is refused and that is fine.
        let mut w = Fake::new();
        let pickup =
            "mending pickup r-9 --pass 3 --suite test-x.sh --deadline-secs 417 --actor mender";
        w.lc_answers.insert(pickup.into(), (1, "refused".into()));
        for (state, ok) in [("MENDING", true), ("UNSURE", false)] {
            w.lc_answers.insert(
                "mending list --batch r-9".into(),
                (
                    0,
                    format!(r#"[{{"pass":3,"suite":"test-x.sh","state":"{state}"}}]"#),
                ),
            );
            assert_eq!(start(&w, "spec").is_ok(), ok, "{state}");
        }
    }

    #[test_id(tbm6t9h)]
    #[test]
    fn an_outcome_stamps_triage_then_the_diagnosis_then_the_terminal_event() {
        let w = Fake::new();
        finish(
            &w,
            "spec",
            "return",
            "wrong approach at spira/lib.sh:12",
            None,
            &["sp-b"],
        )
        .unwrap();
        let calls: Vec<String> = w
            .lc_calls()
            .into_iter()
            .filter(|c| c.contains("mending event"))
            .collect();
        assert_eq!(calls.len(), 3);
        assert!(
            calls[0].contains("TriageEnded")
                && calls[1].contains("Diagnosis")
                && calls[2].contains("\"Return\"")
                && calls[2].contains("\"members\":[\"sp-b\"]"),
            "{calls:?}"
        );
        assert!(calls
            .iter()
            .all(|c| c.contains("--pass 3 --suite test-x.sh") && c.ends_with("--actor mender")));
    }

    const CLEAN_REVIEW: &str = "Test review of abc: clean (4s)\n- new t-clean (a.rs)\n";
    const BACK_REVIEW: &str = "Test review of abd: send-back (4s)\n- new t-back (a.rs)\nSend-back: a.rs:9 test t-back question 2 — sleeps\n";
    const CUT_REVIEW: &str =
        "Test review of abe: none (9s, cut at its cutoff)\n- new t-cut (a.rs)\n";

    fn reviewed() -> Fake {
        let mut w = Fake::new();
        let notes = format!("{CLEAN_REVIEW}{BACK_REVIEW}{CUT_REVIEW}");
        w.lc_answers.insert(
            "content show sp-a".into(),
            (
                0,
                serde_json::json!([{"id": "sp-a", "notes": notes}]).to_string(),
            ),
        );
        w
    }

    fn caused(w: &Fake, kind: &str, tests: &[&str]) -> Reply {
        let diagnosis = "tests depend on the clock at x/y.rs:9, sp-a and sp-b unreached";
        let members: &[&str] = if kind == "return" { &["sp-a"] } else { &[] };
        let cause = Cause {
            name: Some("test-outside"),
            tests,
        };
        let said = Said {
            checks: None,
            members,
            alone: false,
        };
        finish_caused(w, "spec", kind, diagnosis, &said, &cause)
    }

    fn cause_event(w: &Fake) -> Vec<String> {
        w.lc_calls()
            .into_iter()
            .filter(|c| c.contains("mending event") && c.contains("TestOutside"))
            .collect()
    }

    #[test_id(tzmsvdb)]
    #[test]
    fn a_flaky_outcome_naming_a_test_whose_newest_review_ended_clean_records_passed_and_counts_a_miss(
    ) {
        let w = reviewed();
        caused(&w, "flaky", &["t-clean"]).unwrap();
        let events = cause_event(&w);
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(
            events[0]
                .contains(r#"{"TestOutside":{"tests":[{"test":"t-clean","review":"passed"}]}}"#),
            "{events:?}"
        );
        assert_eq!(
            *w.counts.borrow(),
            vec![("test_review_misses".to_string(), 1)]
        );
    }

    #[test_id(t8nhsen)]
    #[test]
    fn a_return_naming_a_sent_back_test_counts_no_miss_and_an_unreviewed_one_counts_unreviewed() {
        let w = reviewed();
        caused(&w, "return", &["t-back"]).unwrap();
        assert!(cause_event(&w)[0].contains(r#""review":"sent-back""#));
        assert!(w.counts.borrow().is_empty());

        let w = reviewed();
        caused(&w, "return", &["t-cut", "t-nobody"]).unwrap();
        assert!(cause_event(&w)[0].contains(r#""review":"unreviewed""#));
        assert_eq!(
            *w.counts.borrow(),
            vec![("test_review_unreviewed_failures".to_string(), 2)]
        );
    }

    #[test_id(tvbjhv7)]
    #[test]
    fn test_outside_is_recorded_before_the_terminal_event_on_environment_and_unreached() {
        for (kind, event) in [
            ("environment", "\"Environment\""),
            ("unreached", "\"Unreached\""),
        ] {
            let w = reviewed();
            caused(&w, kind, &["t-clean"]).unwrap();
            let calls = w.lc_calls();
            let at = |needle: &str| calls.iter().position(|c| c.contains(needle)).unwrap();
            assert!(at("TestOutside") < at(event), "{kind}: {calls:?}");
        }
    }

    #[test_id(t81e35c)]
    #[test]
    fn test_outside_is_recorded_on_a_mend() {
        let mut w = with_runs(mend_world(), whole_run("h1"));
        w.git_out
            .insert("merge-base --is-ancestor a2 h1".into(), String::new());
        let notes = CLEAN_REVIEW;
        w.lc_answers.insert(
            "content show sp-a".into(),
            (
                0,
                serde_json::json!([{"id": "sp-a", "notes": notes}]).to_string(),
            ),
        );
        let cause = Cause {
            name: Some("test-outside"),
            tests: &["t-clean"],
        };
        let said = Said {
            checks: Some("crate:mender"),
            members: &[],
            alone: false,
        };
        finish_caused(&w, "spec", "mended", "fixed", &said, &cause).unwrap();
        assert_eq!(cause_event(&w).len(), 1);
        assert_eq!(w.counts.borrow().len(), 1);
    }

    #[test_id(twryq5m)]
    #[test]
    fn a_refused_test_outside_outcome_records_and_counts_nothing() {
        let w = reviewed();
        assert!(caused(&w, "unsure", &["t-clean"])
            .unwrap_err()
            .contains("unsure settles no cause"));
        assert!(caused(&w, "flaky", &[]).is_err());
        assert!(cause_event(&w).is_empty() && w.counts.borrow().is_empty());
        assert!(!w.lc_calls().iter().any(|c| c.contains("mending event")));
    }

    #[test_id(tw9vixi)]
    #[test]
    fn the_test_code_reviewer_panel_queries_both_counters_by_name_and_the_rune_names_the_cause() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/gate-tooling.json"
        ))
        .unwrap();
        let panel = dash["panels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == "Test code reviewer")
            .expect("the panel exists");
        let exprs = panel["targets"].to_string();
        assert!(
            exprs.contains(MISSES) && exprs.contains(UNREVIEWED_FAILURES),
            "{exprs}"
        );
        assert!(include_str!("../../spira/runes/mender.md")
            .contains("--cause test-outside --test <id>"));
    }

    #[test_id(t15krdi)]
    #[test]
    fn a_return_naming_no_member_or_a_non_member_is_refused_naming_the_specs_members() {
        let w = Fake::new();
        for members in [&[][..], &["sp-z"][..]] {
            let err = finish(
                &w,
                "spec",
                "return",
                "wrong approach at spira/lib.sh:12",
                None,
                members,
            )
            .unwrap_err();
            assert!(err.contains("sp-a, sp-b"), "{err}");
        }
        assert!(w.lc_calls().iter().all(|c| !c.contains("mending event")));
    }

    fn mend_world() -> Fake {
        let mut w = Fake::new();
        w.lc_answers.insert(
            "mending tips --batch r-9 --beads sp-a,sp-b".into(),
            (0, "{}".into()),
        );
        w.git_out.insert(
            "rev-parse --verify refs/heads/spira/sp-a^{commit}".into(),
            "a2\n".into(),
        );
        w.git_out.insert(
            "rev-parse --verify refs/heads/spira/sp-b^{commit}".into(),
            "bbb\n".into(),
        );
        w.git_out
            .insert("merge-base --is-ancestor aaa a2".into(), String::new());
        w.git_out.insert(
            "diff --numstat --no-renames aaa a2".into(),
            "3\t1\tmender/src/x.rs\n".into(),
        );
        w.git_out.insert(
            "diff --numstat --no-renames main aaa".into(),
            "1\t0\tmender/src/x.rs\n".into(),
        );
        w.git_out.insert(
            "diff --numstat --no-renames main bbb".into(),
            "1\t0\tdocs/a.md\n".into(),
        );
        w.git_out
            .insert("cat-file -e a2:mender/Cargo.toml".into(), String::new());
        w.git_out.insert(
            "show main:spira/mend-fences".into(),
            "# fences\nspira/fence-list\n".into(),
        );
        w
    }

    fn with_runs(mut w: Fake, runs: serde_json::Value) -> Fake {
        let row = serde_json::json!([{"pass": 3, "suite": "test-x.sh", "state": "MENDING", "checked": runs}]);
        w.lc_answers
            .insert("mending list --batch r-9".into(), (0, row.to_string()));
        w
    }

    fn whole_run(head: &str) -> serde_json::Value {
        serde_json::json!([{"crates": ["mender"], "head": head}])
    }

    const MERGE_SPEC: &str = r#"{"batch":"r-9","pass":0,"suite":"merge:sp-a","repo":"repo","base":"main","output":"",
        "members":[{"bead":"sp-a","tip":"aaa"}],
        "merge":{"bead":"sp-a","onto":"ccc","onto_label":"sp-b","onto_beads":["sp-b"],
                 "hunks":[{"path":"src/x.rs","reason":"both edit one body","quoted":"<<<<<<< ours\nmember\n=======\nother\n>>>>>>> theirs"}]}}"#;

    fn merge_world() -> Fake {
        let mut w = Fake::new();
        w.files.insert("spec".into(), MERGE_SPEC.into());
        w.lc_answers.insert(
            "content show sp-a".into(),
            (0, r#"[{"id":"sp-a","description":"MEMBER BODY"}]"#.into()),
        );
        w.lc_answers.insert(
            "content show sp-b".into(),
            (
                0,
                r#"[{"id":"sp-b","description":"OTHER ITEM BODY"}]"#.into(),
            ),
        );
        w.git_out
            .insert("diff ccc...aaa".into(), "+member side".into());
        w.git_out
            .insert("diff aaa...ccc".into(), "+other side".into());
        w
    }

    #[test_id(twaooz1)]
    #[test]
    fn a_merge_pack_prints_the_hunks_both_sides_diffs_and_both_bead_bodies() {
        let text = pack(&merge_world(), "spec").unwrap();
        for want in [
            "src/x.rs (both edit one body)",
            "<<<<<<< ours",
            "+member side",
            "+other side",
            "MEMBER BODY",
            "OTHER ITEM BODY",
            "## Bead sp-b",
        ] {
            assert!(text.contains(want), "{want} missing: {text}");
        }
        assert!(
            !text.contains("Suite output"),
            "a merge conflict has no suite output: {text}"
        );
    }

    #[test_id(tb0p7x2)]
    #[test]
    fn environment_and_flaky_are_refused_for_a_merge_row_and_nothing_is_sent() {
        let w = merge_world();
        for kind in ["environment", "flaky"] {
            let err = finish(&w, "spec", kind, "not mine", None, &[]).unwrap_err();
            assert!(err.contains("merge conflict"), "{kind}: {err}");
        }
        assert!(w.lc_calls().is_empty(), "{:?}", w.lc_calls());
    }

    #[test_id(tcx3w12)]
    #[test]
    fn a_return_of_a_merge_row_names_its_member_without_being_told() {
        let w = merge_world();
        finish(
            &w,
            "spec",
            "return",
            "turns on intent at src/x.rs:9",
            None,
            &[],
        )
        .unwrap();
        assert!(
            w.lc_calls()
                .iter()
                .any(|c| c.contains("\"Return\"") && c.contains("\"members\":[\"sp-a\"]")),
            "{:?}",
            w.lc_calls()
        );
    }

    fn resolving(result: &str) -> Fake {
        let mut w = merge_world();
        w.lc_answers.insert(
            "mending tips --batch r-9 --beads sp-a".into(),
            (0, "{}".into()),
        );
        w.git_out.insert(
            "rev-parse --verify refs/heads/spira/sp-a^{commit}".into(),
            "a2\n".into(),
        );
        w.git_out
            .insert("merge-base --is-ancestor aaa a2".into(), String::new());
        w.git_out
            .insert("rev-parse --verify a2^2".into(), "ccc\n".into());
        w.git_out
            .insert("merge-base aaa ccc".into(), "fff\n".into());
        w.git_out.insert(
            "diff --numstat --no-renames fff aaa".into(),
            "1\t0\tsrc/x.rs\n".into(),
        );
        w.git_out.insert(
            "diff --numstat --no-renames fff ccc".into(),
            "1\t0\tsrc/x.rs\n".into(),
        );
        w.git_out
            .insert("show fff:src/x.rs".into(), "keep\n".into());
        w.git_out
            .insert("show aaa:src/x.rs".into(), "keep\nmember line\n".into());
        w.git_out
            .insert("show ccc:src/x.rs".into(), "keep\nother line\n".into());
        w.git_out.insert("show a2:src/x.rs".into(), result.into());
        for parent in ["aaa", "ccc"] {
            w.git_out.insert(
                format!("diff --numstat --no-renames {parent} a2"),
                "1\t0\tsrc/x.rs\n".into(),
            );
        }
        w.git_out.insert(
            "diff --numstat --no-renames main aaa".into(),
            "1\t0\tsrc/x.rs\n".into(),
        );
        w.git_out
            .insert("show main:spira/mend-fences".into(), String::new());
        w
    }

    #[test_id(tcfxy7g)]
    #[test]
    fn a_merge_resolution_keeping_both_sides_is_mended_and_one_dropping_a_line_returns_the_row_quoting_it(
    ) {
        let ok = resolving("keep\nmember line\nother line\n");
        finish(&ok, "spec", "mended", "merged", Some("crate:mender"), &[]).unwrap();
        assert!(
            ok.lc_calls().iter().any(|c| c.starts_with(
                "lc mending mend r-9 --pass 0 --suite merge:sp-a --members sp-a:aaa:a2"
            )),
            "{:?}",
            ok.lc_calls()
        );
        let lossy = resolving("keep\nother line\n");
        let err = finish(
            &lossy,
            "spec",
            "mended",
            "merged",
            Some("crate:mender"),
            &[],
        )
        .unwrap_err();
        assert!(
            err.contains("drops a line the member added: member line"),
            "{err}"
        );
        let calls = lossy.lc_calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("lc mending mend ")),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c.contains("\"Return\"") && c.contains("member line")),
            "{calls:?}"
        );
    }

    #[test_id(t09rta1)]
    #[test]
    fn a_merge_resolution_holding_the_fork_of_a_file_only_the_other_side_changed_returns_the_row_quoting_it(
    ) {
        let mut w = resolving("keep\n");
        w.git_out
            .insert("diff --numstat --no-renames fff aaa".into(), String::new());
        w.git_out
            .insert("show aaa:src/x.rs".into(), "keep\n".into());
        w.git_out
            .insert("diff --numstat --no-renames aaa a2".into(), String::new());
        let err = finish(&w, "spec", "mended", "merged", Some("crate:mender"), &[]).unwrap_err();
        assert!(
            err.contains("src/x.rs: the resolution drops a line the other side added: other line"),
            "{err}"
        );
        let calls = w.lc_calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("lc mending mend ")),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c.contains("\"Return\"") && c.contains("other line")),
            "{calls:?}"
        );
    }

    #[test_id(t372i35)]
    #[test]
    fn a_merge_answer_that_is_not_a_merge_is_refused_back_with_the_exit_and_nothing_recorded() {
        let mut w = resolving("keep\nmember line\nother line\n");
        w.git_out.remove("rev-parse --verify a2^2");
        let err = finish(&w, "spec", "mended", "merged", Some("crate:mender"), &[]).unwrap_err();
        assert!(
            err.contains("cannot list the merges of aaa..a2: no git answer"),
            "a git failure is not read as no merge: {err}"
        );
        for want in [
            "a2 is not a merge commit",
            "point spira/sp-a at a merge commit on aaa with ccc as second parent",
            "answer `mended` again",
        ] {
            assert!(err.contains(want), "{want} missing: {err}");
        }
        assert!(!err.contains("returned"), "{err}");
        let calls = w.lc_calls();
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("lc mending event") || c.starts_with("lc mending mend ")),
            "nothing is recorded, so the row stays MENDING: {calls:?}"
        );
    }

    #[test_id(td6pjvg)]
    #[test]
    fn a_refused_answer_on_top_of_a_merge_of_the_other_side_names_that_merge() {
        let mut w = resolving("keep\nmember line\nother line\n");
        w.git_out.remove("rev-parse --verify a2^2");
        w.git_out.insert(
            "rev-list --merges --parents aaa..a2".into(),
            "f63 aaa ccc\n".into(),
        );
        let err = finish(&w, "spec", "mended", "merged", Some("crate:mender"), &[]).unwrap_err();
        assert!(
            err.contains("f63 below it merges ccc") && err.contains("a2 is not a merge commit"),
            "{err}"
        );
    }

    #[test_id(tjw7rz9)]
    #[test]
    fn a_merge_resolution_adding_its_own_line_to_a_fence_sends_that_path_as_changed() {
        let mut w = resolving("keep\nmember line\nother line\nown line\n");
        w.git_out
            .insert("show main:spira/mend-fences".into(), "src/x.rs\n".into());
        finish(&w, "spec", "mended", "merged", Some("crate:mender"), &[]).unwrap();
        let calls = w.lc_calls();
        let mend = calls
            .iter()
            .find(|c| c.starts_with("lc mending mend "))
            .expect("mending mend was called");
        assert!(
            mend.contains(r#""changes":[{"path":"src/x.rs","added":1,"deleted":0}]"#),
            "{mend}"
        );
    }

    #[test_id(tzojqr4)]
    #[test]
    fn a_mended_outcome_goes_through_mending_mend_with_the_branch_head_as_the_tip() {
        let mut w = with_runs(mend_world(), whole_run("h1"));
        w.git_out
            .insert("merge-base --is-ancestor a2 h1".into(), String::new());
        finish(&w, "spec", "mended", "fixed", Some("crate:mender"), &[]).unwrap();
        let calls = w.lc_calls();
        assert!(!calls.iter().any(|c| c.contains("Mended")), "{calls:?}");
        let mend = calls
            .iter()
            .find(|c| c.starts_with("lc mending mend "))
            .expect("mending mend was called");
        assert!(
            mend.starts_with(
                "lc mending mend r-9 --pass 3 --suite test-x.sh --members sp-a:aaa:a2 --facts "
            ),
            "{mend}"
        );
        assert!(
            mend.contains(r#""required_checks":["crate:mender"]"#)
                && mend.contains(r#""checked":["crate:mender"]"#),
            "{mend}"
        );
        assert!(
            mend.contains(r#"--fences ["spira/fence-list"] --actor mender"#),
            "{mend}"
        );
    }

    #[test_id(t4v7tox)]
    #[test]
    fn a_mended_outcome_is_refused_for_a_crate_with_no_whole_crate_green_on_the_mended_tips() {
        let cargo = "[package]\nname = \"spira-mender\"\n\n[dependencies]\nname = \"no\"\n";
        let recorded_other_tips = |w: Fake| {
            let mut w = with_runs(w, whole_run("h1"));
            w.git_out
                .insert("show a2:mender/Cargo.toml".into(), cargo.into());
            w
        };
        // No run on record, a run of another crate, and a run on tips other than the mended ones.
        let mut other_crate = with_runs(
            mend_world(),
            serde_json::json!([{"crates": ["queue"], "head": "h1"}]),
        );
        other_crate
            .git_out
            .insert("merge-base --is-ancestor a2 h1".into(), String::new());
        for w in [mend_world(), other_crate, recorded_other_tips(mend_world())] {
            let err = finish(&w, "spec", "mended", "fixed", Some("crate:mender"), &[]).unwrap_err();
            assert!(
                err.contains("mender") && err.contains("--features integration"),
                "{err}"
            );
            assert!(
                !w.lc_calls()
                    .iter()
                    .any(|c| c.starts_with("lc mending mend ")),
                "{err}"
            );
        }
        let w = recorded_other_tips(mend_world());
        let err = finish(&w, "spec", "mended", "fixed", Some("crate:mender"), &[]).unwrap_err();
        assert!(
            err.contains("work test -p spira-mender --features integration"),
            "{err}"
        );
    }

    #[test_id(th5p1ge)]
    #[test]
    fn a_return_keeps_the_checked_fix_of_a_staying_member_unless_it_is_sent_alone() {
        let world = |holds_returned: bool| {
            let mut w = with_runs(mend_world(), whole_run("h1"));
            w.git_out
                .insert("merge-base --is-ancestor a2 h1".into(), String::new());
            if holds_returned {
                w.git_out
                    .insert("merge-base --is-ancestor bbb h1".into(), String::new());
            }
            w
        };
        let send = |w: &Fake, alone: bool| {
            let said = Said {
                checks: None,
                members: &["sp-b"],
                alone,
            };
            let why = "wrong approach at spira/lib.sh:12";
            finish_caused(w, "spec", "return", why, &said, &Cause::default())
        };

        let w = world(false);
        send(&w, false).unwrap();
        let last = w.lc_calls().pop().unwrap();
        assert!(
            last.starts_with("lc mending mend ")
                && last.contains("--members sp-a:aaa:a2 ")
                && last.ends_with("--returns sp-b --diagnosis wrong approach at spira/lib.sh:12"),
            "{last}"
        );

        // The only green run is of a tree still holding the returned member.
        let w = world(true);
        let err = send(&w, false).unwrap_err();
        assert!(
            err.contains("without the returned members") && err.contains("--alone"),
            "{err}"
        );
        assert!(
            !w.lc_calls()
                .iter()
                .any(|c| c.contains("mending event") || c.starts_with("lc mending mend ")),
            "{:?}",
            w.lc_calls()
        );

        send(&w, true).unwrap();
        let last = w.lc_calls().pop().unwrap();
        assert!(
            last.contains("mending event") && last.contains("\"Return\""),
            "{last}"
        );
    }

    #[test_id(tq4z4gi)]
    #[test]
    fn a_mended_outcome_with_no_moved_branch_sends_no_mend() {
        let mut w = mend_world();
        w.git_out.insert(
            "rev-parse --verify refs/heads/spira/sp-a^{commit}".into(),
            "aaa".into(),
        );
        assert!(
            finish(&w, "spec", "mended", "fixed", Some("crate:mender"), &[])
                .unwrap_err()
                .contains("no member branch has moved")
        );
        assert!(!w
            .lc_calls()
            .iter()
            .any(|c| c.starts_with("lc mending mend ")));
    }

    #[test_id(t3nyp1q)]
    #[test]
    fn triage_is_stamped_once_and_not_again_at_the_outcome() {
        let mut w = Fake::new();
        w.lc_answers.insert(
            "mending list --batch r-9".into(),
            (
                0,
                r#"[{"pass":3,"suite":"test-x.sh","triage_ended_at":1700000000}]"#.into(),
            ),
        );
        finish(
            &w,
            "spec",
            "flaky",
            "passes on its own rerun in the history",
            None,
            &[],
        )
        .unwrap();
        let events: Vec<String> = w
            .lc_calls()
            .into_iter()
            .filter(|c| c.contains("mending event"))
            .collect();
        assert_eq!(events.len(), 2);
        assert!(
            !events.iter().any(|c| c.contains("TriageEnded")),
            "{events:?}"
        );
    }

    #[test_id(t377rom)]
    #[test]
    fn every_outcome_is_recorded_when_the_machine_already_holds_the_end_of_triage() {
        for (kind, text, checks, members) in [
            ("mended", "fixed", Some("crate:mender"), &[][..]),
            ("environment", "EAGAIN at output line 2", None, &[]),
            ("flaky", "passes on its own rerun in the history", None, &[]),
            (
                "return",
                "wrong approach at spira/lib.sh:12",
                None,
                &["sp-b"],
            ),
            ("unsure", "ruled out the diffs", None, &[]),
            ("unreached", "sp-a and sp-b reach none of it", None, &[]),
        ] {
            let mut w = with_runs(mend_world(), whole_run("h1"));
            w.git_out
                .insert("merge-base --is-ancestor a2 h1".into(), String::new());
            w.lc_answers.insert(
                r#"mending event r-9 --pass 3 --suite test-x.sh --kind {"TriageEnded":{"at":0}} --actor mender"#.into(),
                (1, r#"refused: IllegalTransition { state: "MENDING", event: "TriageEnded" }"#.into()),
            );
            finish(&w, "spec", kind, text, checks, members)
                .unwrap_or_else(|e| panic!("{kind}: {e}"));
            let last = w.lc_calls().pop().unwrap();
            let sent = match kind {
                "mended" | "return" => {
                    "lc mending mend r-9 --pass 3 --suite test-x.sh --members sp-a:aaa:a2 "
                }
                _ => "lc mending event ",
            };
            assert!(last.starts_with(sent), "{kind}: {last}");
        }
    }

    #[test_id(teoup3e)]
    #[test]
    fn an_already_terminal_row_is_a_no_op_and_sends_no_event() {
        let mut w = Fake::new();
        w.lc_answers.insert(
            "mending list --batch r-9".into(),
            (
                0,
                r#"[{"pass":3,"suite":"test-x.sh","state":"RETURNED","triage_ended_at":1}]"#.into(),
            ),
        );
        let out = finish(
            &w,
            "spec",
            "environment",
            "EAGAIN at output line 2",
            None,
            &[],
        )
        .unwrap();
        assert!(out.contains("no-op") && out.contains("RETURNED"), "{out}");
        assert!(
            !w.lc_calls().iter().any(|c| c.contains("mending event")),
            "{:?}",
            w.lc_calls()
        );
    }

    #[test_id(tnb5r8d)]
    #[test]
    fn a_refused_outcome_sends_nothing() {
        let w = Fake::new();
        assert!(finish(&w, "spec", "return", "no location given", None, &[]).is_err());
        assert!(finish(&w, "spec", "mended", "fixed", None, &[]).is_err());
        assert!(finish(&w, "spec", "fixed", "x", None, &[]).is_err());
        assert!(w.lc_calls().is_empty());
    }

    #[test_id(t6hoiby)]
    #[test]
    fn a_machine_refusal_of_the_terminal_event_is_the_answer() {
        let mut w = Fake::new();
        let kind = r#"{"Environment":{"at":0}}"#;
        w.lc_answers.insert(
            format!("mending event r-9 --pass 3 --suite test-x.sh --kind {kind} --actor mender"),
            (3, "refused: DeadlinePassed".into()),
        );
        let err = finish(
            &w,
            "spec",
            "environment",
            "EAGAIN at output line 2",
            None,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("DeadlinePassed"), "{err}");
    }

    #[test_id(tt7g6fe)]
    #[test]
    fn the_read_verbs_ask_the_machine_for_the_rounds_own_facts() {
        let w = Fake::new();
        failures(&w, "spec").unwrap();
        passes(&w, "spec").unwrap();
        verdicts(&w, "spec").unwrap();
        assert_eq!(
            w.lc_calls(),
            vec![
                "lc mending list --batch r-9",
                "lc history r-9 --machine batch",
                "lc fact list --ids sp-a,sp-b"
            ]
        );
    }

    #[test_id(t6s602l)]
    #[test]
    fn diff_gives_one_members_whole_diff_and_refuses_a_stranger() {
        let w = Fake::new();
        assert_eq!(diff(&w, "spec", "sp-b").unwrap(), "+changed doc");
        assert!(diff(&w, "spec", "sp-zz").is_err());
    }

    #[test_id(t0ozkgy)]
    #[test]
    fn a_malformed_spec_is_refused() {
        let mut w = Fake::new();
        w.files.insert("spec".into(), "{}".into());
        assert!(pack(&w, "spec").unwrap_err().contains("not a failure spec"));
    }
}

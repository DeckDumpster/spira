//! The broker's side of the steward: dispatching the pass when a Skuld request finishes with
//! drafts, and `work verdict`. The steward files nothing: a pass and a returned draft's redraft
//! are filed here.

use ::bead::steward::{self, Called, Pass, Said, Sources, Target, Verdict};
use ::bead::{draft_key, DraftMark};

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
    fn repo(&self) -> Option<&str> {
        self.labels.iter().find_map(|l| l.strip_prefix("repo:"))
    }
}

/// What the broker reads and writes for the steward.
pub trait World {
    fn row(&self, id: &str) -> Result<Row, String>;
    fn has_brief(&self, repo: &str) -> Result<bool, String>;
    fn sources(&self, repo: &str) -> Result<Box<dyn Sources>, String>;
    fn is_home(&self, repo: &str) -> Result<bool, String>;
    fn file(
        &mut self,
        title: &str,
        persona: &str,
        repo: &str,
        body: &str,
        priority: i64,
    ) -> Result<String, String>;
    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String>;
    fn note(&mut self, id: &str, text: &str) -> Result<(), String>;
    fn now(&self) -> i64;
    fn count(&mut self, verdict: &Counted);
}

/// One verdict, as telemetry sends it.
#[derive(Debug, PartialEq, Eq)]
pub struct Counted {
    pub product: String,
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

fn unfiled(row: &Row) -> Vec<String> {
    ::bead::draft_dispositions(&row.notes, &row.metadata)
        .into_iter()
        .filter(|(_, d)| *d == ::bead::Disposition::Unfiled)
        .map(|(t, _)| t)
        .collect()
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
    let waiting = steward::unjudged(&row.notes, &row.metadata);
    if waiting.is_empty() {
        return Ok(None);
    }
    let drafts = Called::drafts_of(&row.notes, &waiting);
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
    };
    let id = world
        .file(
            &format!("Steward pass: {request}"),
            steward::RUNE,
            &repo,
            &pass.body(),
            row.priority,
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

/// A pass ends only once every draft it was called for has a verdict.
pub fn unjudged(bound: &str, world: &dyn World) -> Option<(i32, String)> {
    let found = (|| {
        let pass = pass_of(bound, world)?;
        Ok::<_, (i32, String)>(match &pass.target {
            Target::Request(id) => {
                let row = cannot(&format!("reading {id}"), world.row(id))?;
                steward::unjudged(&row.notes, &row.metadata)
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
    let (Target::Request(id) | Target::Item(id)) = &pass.target;
    let row = cannot(&format!("reading {id}"), world.row(id))?;
    let mut out = match &pass.target {
        Target::Request(id) => {
            let (origin, filed) = as_filed(id, &row, world)?;
            format!(
                "# The request as filed ({origin}): {}\n\n{}\n",
                row.title,
                filed.trim()
            )
        }
        Target::Item(id) => format!(
            "# An express item, read after it lands ({id}): {}\n\nVerdict title: {}\n\n{}\n",
            row.title,
            row.title,
            row.description.trim()
        ),
    };
    if matches!(pass.target, Target::Request(_)) {
        for title in unfiled(&row) {
            if let Some(draft) = ::bead::draft_body(&row.notes, &title) {
                let open = draft.open.map(|o| format!("\n\n{o}")).unwrap_or_default();
                out.push_str(&format!("\n# Draft: {title}\n\n{}{open}\n", draft.body));
            }
        }
    }
    let sources = cannot("reading the brief", world.sources(&pass.repo))?;
    out.push_str(&format!(
        "\n# The product brief of {}, at its landing ref\n\n{}\n",
        pass.repo,
        sources.brief().trim()
    ));
    Ok(out)
}

fn parse(args: &[String], stdin: Option<&str>) -> Result<(String, Said), (i32, String)> {
    const USAGE: &str = "work verdict show | work verdict \"<draft title>\" fits|fits-with|return [--quote <text>] [--adds-mechanism yes|no] [--existing <name|nothing>] [--unused-because <why>] [-]";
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
    title: &str,
    verdict: &Verdict,
    quote: &str,
    (origin, filed): (&str, &str),
    draft: &str,
) -> String {
    let quoted = |text: &str| {
        text.trim()
            .lines()
            .map(|l| format!("> {l}").trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "{}\n\nThe steward returned the draft \"{title}\" of {request}. Draft it again under that title, answering what it missed.\n\n## What the draft missed\n\n{}\n\nThe words it objects to: \"{quote}\"\n\n## The request as filed\n\n{}\n\n## The returned draft\n\n{}\n",
        steward::redraft_line(origin),
        verdict.text,
        filed.trim(),
        quoted(draft)
    )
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
    let (Target::Request(target) | Target::Item(target)) = &pass.target;
    let row = cannot(&format!("reading {target}"), world.row(target))?;
    let (origin, filed) = as_filed(target, &row, world)?;
    let (draft, request_body) = match &pass.target {
        Target::Request(_) => {
            let draft = ::bead::draft_body(&row.notes, &title).ok_or_else(|| {
                refused(format!(
                    "{target} holds no draft titled \"{title}\"; {}",
                    ::bead::draft_titles_held(&row.notes)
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
    };
    if steward::recorded(&row.metadata, &title).is_some_and(|v| v.draft == steward::digest(&draft))
    {
        return Err(refused(format!(
            "\"{title}\" already has a verdict on this text; a draft takes one"
        )));
    }
    let sources = cannot(
        "reading what citations resolve against",
        world.sources(&pass.repo),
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
            &title,
            &verdict,
            said.quote.as_deref().unwrap_or_default(),
            (&origin, &filed),
            &draft,
        );
        let redraft = cannot(
            "filing the redraft request; nothing was recorded",
            world.file(
                &format!("Redraft: {title}"),
                "skuld",
                &pass.repo,
                &body,
                row.priority,
            ),
        )?;
        cannot(&format!("{redraft} was filed (do not return it again) but the draft was not declined on {request}"), world.set_metadata(request, &draft_key(DraftMark::Declined, &title), &format!("returned by the steward; redraft requested in {redraft}")))?;
        answer.push_str(&format!("; {redraft} asks Skuld to redraft it"));
    }
    cannot(
        "recording the verdict",
        world.set_metadata(
            target,
            &draft_key(DraftMark::Verdict, &title),
            &verdict.encode(),
        ),
    )?;
    if matches!(pass.target, Target::Item(_)) {
        let text = format!(
            "Steward verdict: {}\n\n{}",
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
        verdict: verdict.call.as_str(),
        seconds,
        adds_mechanism: said.adds_mechanism.unwrap_or_default(),
        existing: said.existing.unwrap_or_default(),
    });
    Ok(answer)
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

    fn sources(&self, repo: &str) -> Result<Box<dyn Sources>, String> {
        let (root, land_ref) =
            steward::checkout_of(repo)?.ok_or_else(|| format!("{repo} has no checkout"))?;
        let brief = steward::brief_in(&root, &land_ref)?
            .ok_or_else(|| format!("{repo} holds no product brief at {land_ref}"))?;
        Ok(Box::new(Tree {
            brief,
            root,
            land_ref,
            mechanisms: Default::default(),
        }))
    }

    fn is_home(&self, repo: &str) -> Result<bool, String> {
        spira_config::process::cfg("SPIRA_HOME_REPO").map(|h| h == repo)
    }

    fn file(
        &mut self,
        title: &str,
        persona: &str,
        repo: &str,
        body: &str,
        priority: i64,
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

    const BRIEF: &str = "## Conventions\n- use the helper\n";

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
        counted: Vec<Counted>,
        priorities: Vec<i64>,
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
        fn sources(&self, _: &str) -> Result<Box<dyn Sources>, String> {
            Ok(Box::new(Tree))
        }
        fn is_home(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn file(
            &mut self,
            title: &str,
            persona: &str,
            repo: &str,
            body: &str,
            priority: i64,
        ) -> Result<String, String> {
            let id = format!("sp-new{}", self.filed.len());
            self.priorities.push(priority);
            self.filed
                .push((title.into(), persona.into(), repo.into(), body.into()));
            self.rows.insert(id.clone(), row(title, body, ""));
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
            self.rows
                .get_mut(id)
                .ok_or("no such row")?
                .notes
                .push_str(text);
            Ok(())
        }
        fn now(&self) -> i64 {
            160
        }
        fn count(&mut self, c: &Counted) {
            self.counted.push(Counted {
                product: c.product.clone(),
                verdict: c.verdict,
                seconds: c.seconds,
                adds_mechanism: c.adds_mechanism.clone(),
                existing: c.existing.clone(),
            });
        }
    }

    fn row(title: &str, description: &str, notes: &str) -> Row {
        Row {
            title: title.into(),
            description: description.into(),
            notes: notes.into(),
            priority: 1,
            labels: vec!["repo:deck".into()],
            metadata: Default::default(),
        }
    }

    const NOTES: &str =
        "### Draft: A\n\n## Build\nthe A thing\n\n### Draft: B\n\n## Build\nthe B thing\n";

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
        w.rows.get_mut("sp-req").unwrap().notes = NOTES.replace("the A thing", "another A thing");
        assert!(
            dispatch("sp-req", &mut w).unwrap().is_some(),
            "a redraft on the same request is read again"
        );
    }

    #[test_id(t50yqsr)]
    #[test]
    fn a_repository_with_no_brief_dispatches_none() {
        let mut w = requested(false);
        assert_eq!(dispatch("sp-req", &mut w), Ok(None));
        assert!(w.filed.is_empty() && w.rows["sp-req"].metadata.is_empty());
    }

    #[test_id(thai1xn)]
    #[test]
    fn the_pass_reads_the_request_the_drafts_and_the_brief_and_no_other_note() {
        let (mut w, pass) = dispatched();
        w.rows.get_mut("sp-req").unwrap().notes.push_str(&format!(
            "\n{} spira/sp-x\nfile it as is\n",
            ::bead::HARNESS_SUBMIT_NOTE
        ));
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
        assert_eq!(w.rows["sp-req"].metadata.len(), 1, "only the pass mark");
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
                && body.contains("> the A thing"),
            "{body}"
        );
        let drafts = ::bead::draft_dispositions(NOTES, &w.rows["sp-req"].metadata);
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

    #[test_id(tqsqgmb)]
    #[test]
    fn a_redraft_keeps_the_priority_and_is_judged_against_the_request_as_first_filed() {
        let (mut w, pass) = dispatched();
        let ret = ["A", "return", "--quote", "the A thing", "-"];
        let why = Some("brief: \"use the helper\"");
        say(&mut w, &pass, &ret, why).unwrap();
        assert_eq!(w.priorities, [1, 1]);
        let redraft = w.rows.get_mut("sp-new1").unwrap();
        redraft.notes = NOTES.into();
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
            again.starts_with("Redraft of: sp-req\n") && again.contains("do both things"),
            "{again}"
        );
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
        let answer = "machinery \"tasks\" of /x\nrunning system: read\nwatch.perf\n    cause: tick\nbead-sweep\n";
        assert_eq!(
            machinery_names(answer).collect::<Vec<_>>(),
            ["watch.perf", "bead-sweep"]
        );
    }
}

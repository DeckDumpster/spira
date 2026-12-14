//! The broker's side of the steward: `work verdict` on a submitted tip, and what an upkeep
//! pass is shown. No Skuld draft takes a verdict.

use ::bead::steward::{self, Pass, Said, Sources, Target};
use spira_config::fact_kind::FactKind;

mod change;

use crate::{CANNOT_TELL, REFUSED};

pub struct Row {
    pub title: String,
    pub description: String,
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
    fn note(&mut self, id: &str, text: &str) -> Result<(), String>;
    fn now(&self) -> i64;
    fn count(&mut self, verdict: &Counted);
}

pub(crate) const CHANGE_PASS: &str = "change";

/// One verdict, as telemetry sends it.
#[derive(Debug, PartialEq, Eq)]
pub struct Counted {
    pub product: String,
    /// [`CHANGE_PASS`].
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

/// Whether `request`'s source is a GitHub issue the intake trusted ([`drafts::issue`]).
pub(crate) fn issue_sourced(request: &str, world: &dyn World) -> Result<bool, String> {
    let github = |id: &str| world.github_ref(id).map(Option::unwrap_or_default);
    drafts::issue::sourced_by(
        &world.row(request)?.description,
        &github(request)?,
        |origin| Ok((world.row(origin)?.description, github(origin)?)),
    )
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

/// A pass on a tip ends only once that tip has its verdict.
pub fn unjudged(bound: &str, world: &dyn World) -> Option<(i32, String)> {
    let found = (|| {
        let pass = pass_of(bound, world)?;
        match change_of(&pass, world)? {
            Some((id, change)) => change::unjudged(&id, &change, world),
            None => Ok(vec![]),
        }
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

/// A pass with no tip to read: an upkeep, or one filed over a draft or an unbuilt item.
fn no_tip(bound: &str) -> (i32, String) {
    refused(format!(
        "{bound} reads no submitted tip, so it owes no verdict; end it with `work done`"
    ))
}

/// `work verdict show`: the change and the brief it is read against, or what an upkeep reads.
pub fn show(bound: &str, world: &dyn World) -> Result<String, (i32, String)> {
    let pass = pass_of(bound, world)?;
    if let Some((id, change)) = change_of(&pass, world)? {
        return change::show(&id, &pass.repo, &change, world);
    }
    let Target::Upkeep(head) = &pass.target else {
        return Err(no_tip(bound));
    };
    let row = cannot(&format!("reading {bound}"), world.row(bound))?;
    let sources = cannot("reading the brief", world.sources(&pass.repo, None))?;
    Ok(format!(
        "# Upkeep of the brief after a landing, read at {head}\n\n{}\n\n# The brief\n\n{}\n",
        row.description.trim(),
        sources.brief().trim()
    ))
}

fn parse(args: &[String], stdin: Option<&str>) -> Result<(String, Said), (i32, String)> {
    const USAGE: &str = "work verdict show | work verdict \"<item title>\" fits|return [--quote <text>] [--adds-mechanism yes|no] [--existing <name|nothing>] [--unused-because <why>] [-]";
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

/// `work verdict`: records one verdict against the tip the pass reads.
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
    let Some((item, change)) = change_of(&pass, world)? else {
        if let Target::Upkeep(_) = pass.target {
            return Err(refused(format!(
                "{bound} is an upkeep pass: it owes no verdict; note any brief amendment you propose with `work note`, then `work done`"
            )));
        }
        return Err(no_tip(bound));
    };
    change::verdict(&item, &pass, &change, &title, said, world)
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
        })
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
        notes: BTreeMap<String, String>,
        counted: Vec<Counted>,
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
            })
        }
        fn sources(&self, _: &str, _: Option<&str>) -> Result<Box<dyn Sources>, String> {
            Ok(Box::new(Tree))
        }
        fn is_home(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn github_ref(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
            self.notes.entry(id.into()).or_default().push_str(text);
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

    fn row(title: &str, description: &str) -> Row {
        Row {
            title: title.into(),
            description: description.into(),
        }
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
        w.rows.insert("sp-up".into(), row("Upkeep", &body));
        let (_, why) = say(&mut w, "sp-up", &["A", "fits"], None).unwrap_err();
        assert!(why.contains("`work note`"), "{why}");
        assert!(!why.contains("work ask"), "{why}");
    }

    #[test_id(tegphdp)]
    #[test]
    fn a_pass_with_no_submitted_tip_takes_no_verdict_and_ends() {
        for target in [
            Target::Request("sp-req".into()),
            Target::Item("sp-x".into()),
        ] {
            let mut w = Fake::default();
            w.rows.insert("sp-x".into(), row("Hotfix", "## Build\nfix"));
            let pass = Pass {
                target,
                repo: "deck".into(),
                ready: 40,
                change: None,
            };
            w.rows.insert("sp-pass".into(), row("p", &pass.body()));
            for args in [&["show"][..], &["Hotfix", "fits"]] {
                let (code, why) = say(&mut w, "sp-pass", args, None).unwrap_err();
                assert_eq!(code, REFUSED, "{why}");
                assert!(why.contains("work done"), "{why}");
            }
            assert_eq!(unjudged("sp-pass", &w), None);
            assert!(w.facts.is_empty() && w.notes.is_empty() && w.counted.is_empty());
        }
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
            changed: paths.iter().map(|p| p.to_string()).collect(),
            standing: Some(Standing {
                tip: "t1".into(),
                awaits: true,
            }),
            ..Fake::default()
        };
        w.rows
            .insert("sp-x".into(), row("Draw", "## Build\ndraw cards"));
        let pass = Pass {
            target: Target::Item("sp-x".into()),
            repo: "deck".into(),
            ready: 40,
            change: Some(steward::Change {
                tip: "t1".into(),
                base: "b0".into(),
            }),
        };
        w.rows.insert("sp-pass".into(), row("p", &pass.body()));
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
    fn a_change_pass_reads_the_request_the_diff_and_the_brief() {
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
            w.notes["sp-x"].contains("brief: \"use the helper\""),
            "{}",
            w.notes["sp-x"]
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
        assert!(w.notes["sp-x"].contains("Captured: Cards, Decks"));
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
        w.rows.insert("sp-pass".into(), row("p", &filed.body()));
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

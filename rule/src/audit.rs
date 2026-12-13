//! The audit: which tools and verbs does each statute name, which tools, skills and paths does
//! each persona prompt name, which commands do the published texts name, and does the activated
//! release have them. Pure but for [`release_file`] and [`release_ask`], which the caller passes
//! in as the [`Release`] the judgement reads.

use spira_lint::published::{self, Text};
use spira_lint::shipped::Shipped;
use spira_lint::tool_refs;
pub use spira_lint::tool_refs::{extract_refs, ToolRef};
use spira_lint::{LintError, Tree};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tool_refs::{base, listed_plugins, marketplace_path, missing_refs, shim_target, skill_ships};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub slug: String,
    pub missing: Vec<String>,
}

/// [`tool_refs::placeholder_resolver`] over a release on disk.
pub fn placeholder_resolver<'a>(
    root: &'a std::path::Path,
    bins: &'a std::collections::BTreeSet<String>,
) -> impl Fn(&str) -> bool + 'a {
    tool_refs::placeholder_resolver(move |rel: &str| root.join(rel).exists(), bins)
}

type Verbs = Result<BTreeSet<String>, String>;

/// The activated release as one audit run sees it. A compiled tool's verbs are what it states
/// to `--verbs`, never a match over its bytes, and each tool is asked at most once.
pub struct Release<'a> {
    file: &'a dyn Fn(&str) -> Option<String>,
    ask: &'a dyn Fn(&str) -> Result<String, String>,
    asked: RefCell<BTreeMap<String, Verbs>>,
    read: RefCell<BTreeMap<String, Option<Rc<str>>>>,
    unread_marketplace: RefCell<Option<String>>,
}

impl<'a> Release<'a> {
    /// `file` is the text of the release's file of that name or release-relative path; `ask` is what
    /// that tool printed
    /// for `--verbs`, or why it could not be run.
    pub fn new(
        file: &'a dyn Fn(&str) -> Option<String>,
        ask: &'a dyn Fn(&str) -> Result<String, String>,
    ) -> Self {
        Release {
            file,
            ask,
            asked: RefCell::default(),
            read: RefCell::default(),
            unread_marketplace: RefCell::default(),
        }
    }

    /// One line for each thing this run asked and could not read; its refs were not judged.
    pub fn cannot_tell(&self) -> Vec<String> {
        self.asked
            .borrow()
            .iter()
            .filter_map(|(tool, verbs)| {
                verbs.as_ref().err().map(|why| {
                    format!("rule: audit cannot tell which verbs {tool} serves: {why} — its verbs are not judged")
                })
            })
            .chain(self.unread_marketplace.borrow().iter().map(|why| {
                format!("rule: audit cannot tell which skills the release ships: {why} — skills are not judged")
            }))
            .collect()
    }

    /// A tool's file is a whole binary, and every text naming it asks again.
    fn text(&self, name: &str) -> Option<Rc<str>> {
        self.read
            .borrow_mut()
            .entry(name.to_string())
            .or_insert_with(|| (self.file)(name).map(Rc::from))
            .clone()
    }

    /// An unreadable marketplace judges nothing, and [`Release::cannot_tell`] says so.
    fn ships_skill(&self, name: &str) -> bool {
        match listed_plugins((self.file)(&marketplace_path()).as_deref()) {
            Ok(plugins) => skill_ships(name, &plugins, |rel| (self.file)(rel).is_some()),
            Err(why) => {
                *self.unread_marketplace.borrow_mut() = Some(why);
                true
            }
        }
    }

    fn missing(&self, refs: &[ToolRef]) -> Vec<String> {
        refs.iter().filter_map(|r| self.miss(r)).collect()
    }

    fn miss(&self, r: &ToolRef) -> Option<String> {
        let name = base(&r.tool);
        let Some(text) = self.text(name) else {
            return r.script.then(|| r.tool.clone());
        };
        let verb = r.verb.as_ref()?;
        let compiled = if name.ends_with(".sh") {
            shim_target(&text)
        } else {
            Some(name)
        };
        match compiled {
            Some(bin) => {
                let served = self.verbs(bin).map(|v| v.contains(verb));
                (served == Ok(false)).then(|| format!("{} {verb}", r.tool))
            }
            None => missing_refs(std::slice::from_ref(r), &|_| Some(text.to_string())).pop(),
        }
    }

    fn verbs(&self, tool: &str) -> Verbs {
        self.asked
            .borrow_mut()
            .entry(tool.to_string())
            .or_insert_with(|| {
                if self.text(tool).is_none() {
                    return Err("the release has no file of that name".to_string());
                }
                stated((self.ask)(tool)?)
            })
            .clone()
    }
}

/// One verb to a line; anything else is not a statement of verbs, and is never read as one.
fn stated(said: String) -> Verbs {
    let verbs: BTreeSet<String> = said.lines().map(str::to_string).collect();
    let word = |v: &String| !v.is_empty() && !v.contains(char::is_whitespace);
    if verbs.is_empty() || !verbs.iter().all(word) {
        return Err("it states no verbs".to_string());
    }
    Ok(verbs)
}

/// What a persona prompt names that the release does not have, as `runes/<name>:<line>: <token>`.
pub fn prompt_findings(
    name: &str,
    text: &str,
    resolve_path: &dyn Fn(&str) -> bool,
    release: &Release,
) -> Vec<String> {
    tool_refs::prompt_misses_with(
        text,
        resolve_path,
        &|refs| release.missing(refs),
        &|skill| release.ships_skill(skill),
    )
    .into_iter()
    .map(|(line, token)| format!("runes/{name}:{line}: {token}"))
    .collect()
}

/// The texts a release's components publish, and the names it ships.
pub struct Published {
    texts: Vec<Text>,
    names: BTreeSet<String>,
}

/// Every file under `root` but build output and dot-directories; links are not followed.
fn release_files(root: &Path, under: &str, out: &mut Vec<String>) -> Result<(), String> {
    let dir = root.join(under);
    let unread = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in std::fs::read_dir(&dir).map_err(unread)? {
        let entry = entry.map_err(unread)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if under.is_empty() {
            name.clone()
        } else {
            format!("{under}/{name}")
        };
        let kind = entry.file_type().map_err(unread)?;
        if kind.is_file() {
            out.push(path);
        } else if kind.is_dir() && !name.starts_with('.') && name != "target" {
            release_files(root, &path, out)?;
        }
    }
    Ok(())
}

/// The published texts of the release at `root`; refused when it holds no workspace source.
pub fn published_in(root: &Path) -> Result<Published, String> {
    let mut files = Vec::new();
    release_files(root, "", &mut files)?;
    let tree = Tree::from_paths(root, files, Vec::<String>::new());
    let read = || Ok((published::texts(&tree)?, Shipped::of(&tree)?.names()));
    let (texts, names) = read().map_err(|e: LintError| format!("{}: {e}", root.display()))?;
    Ok(Published { texts, names })
}

impl Published {
    /// What the texts name that the release lacks, as `<path>:<line>: <token>`, one finding per
    /// path and token; and how many texts named any.
    fn judge(&self, release: &Release) -> (Vec<String>, Vec<Finding>, usize) {
        let mut misses: BTreeSet<(&str, usize, String)> = BTreeSet::new();
        let mut naming = 0;
        for text in &self.texts {
            let mut any = false;
            for (line, r) in text.refs(&self.names) {
                if let Some(token) = release.miss(&r) {
                    misses.insert((&text.path, line, token));
                    any = true;
                }
            }
            naming += usize::from(any);
        }
        let lines = misses
            .iter()
            .map(|(path, line, token)| format!("{path}:{line}: {token}"))
            .collect();
        let slugs: BTreeSet<(&str, &str)> = misses
            .iter()
            .map(|(path, _, token)| (*path, token.as_str()))
            .collect();
        let findings = slugs
            .into_iter()
            .map(|(path, token)| Finding {
                slug: format!("{path}: {token}"),
                missing: vec![token.to_string()],
            })
            .collect();
        (lines, findings, naming)
    }
}

pub fn audit(memories: &BTreeMap<String, serde_json::Value>, release: &Release) -> Vec<Finding> {
    memories
        .iter()
        .filter(|(k, _)| k.starts_with("law-"))
        .filter_map(|(k, v)| v.as_str().map(|t| (k, t)))
        .filter_map(|(k, t)| {
            let missing = release.missing(&extract_refs(t));
            (!missing.is_empty()).then(|| Finding {
                slug: k.clone(),
                missing,
            })
        })
        .collect()
}

/// One run over the statutes and the prompts against one [`Release`].
pub struct Report {
    pub lines: Vec<String>,
    pub findings: Vec<Finding>,
    /// 2 when a tool could not be asked: a run that left refs unjudged is not a pass.
    pub exit: i32,
}

/// `prompts` is (file name, text); a prompt's finding holds its full `runes/…` lines.
pub fn report(
    memories: &BTreeMap<String, serde_json::Value>,
    prompts: &[(String, String)],
    resolve_path: &dyn Fn(&str) -> bool,
    release: &Release,
) -> Report {
    report_with(memories, prompts, None, resolve_path, release)
}

/// [`report`], with the release's published texts judged after its prompts.
pub fn report_with(
    memories: &BTreeMap<String, serde_json::Value>,
    prompts: &[(String, String)],
    published: Option<&Published>,
    resolve_path: &dyn Fn(&str) -> bool,
    release: &Release,
) -> Report {
    let mut findings = audit(memories, release);
    let mut lines: Vec<String> = findings
        .iter()
        .map(|f| format!("{}: {}", f.slug, f.missing.join(", ")))
        .collect();
    lines.push(format!(
        "{} of {} statutes name something the release does not have",
        findings.len(),
        memories.keys().filter(|k| k.starts_with("law-")).count()
    ));
    let of_prompts: Vec<Finding> = prompts
        .iter()
        .filter_map(|(name, text)| {
            let missing = prompt_findings(name, text, resolve_path, release);
            (!missing.is_empty()).then(|| Finding {
                slug: format!("runes/{name}"),
                missing,
            })
        })
        .collect();
    lines.extend(of_prompts.iter().flat_map(|f| f.missing.clone()));
    lines.push(format!(
        "{} of {} persona prompts name something the release does not have",
        of_prompts.len(),
        prompts.len()
    ));
    findings.extend(of_prompts);
    if let Some(published) = published {
        let (of_texts, filed, naming) = published.judge(release);
        lines.extend(of_texts);
        lines.push(format!(
            "{naming} of {} published texts name something the release does not have",
            published.texts.len()
        ));
        findings.extend(filed);
    }
    let untold = release.cannot_tell();
    let exit = if untold.is_empty() { 0 } else { 2 };
    lines.extend(untold);
    Report {
        lines,
        findings,
        exit,
    }
}

/// Every `*.md` under `<home>/runes`, as (file name, text).
fn read_prompts(home: &str) -> Result<Vec<(String, String)>, String> {
    let dir = Path::new(home).join("runes");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("rule: audit cannot read {}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md"))
        .collect();
    if names.is_empty() {
        return Err(format!(
            "rule: audit found no persona prompts (*.md) in {} — refusing to report them clean",
            dir.display()
        ));
    }
    names.sort();
    names
        .into_iter()
        .map(|n| {
            std::fs::read_to_string(dir.join(&n))
                .map(|text| (n.clone(), text))
                .map_err(|e| format!("rule: audit cannot read {}: {e}", dir.join(&n).display()))
        })
        .collect()
}

/// Everything `rule audit` judges: the statutes in `memories`, and the persona prompts and
/// published texts of the release whose `SPIRA_HOME` is `home`, asked of that release's tools.
pub fn audit_home(
    memories: &BTreeMap<String, serde_json::Value>,
    home: &str,
) -> Result<Report, String> {
    let prompts = read_prompts(home)?;
    let root = Path::new(home)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let published = published_in(&root).map_err(|e| format!("rule: audit: {e}"))?;
    let bins: BTreeSet<String> = std::fs::read_dir(root.join("bin"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let resolve = placeholder_resolver(&root, &bins);
    let file = release_file(home);
    let ask = release_ask(home);
    let release = Release::new(&file, &ask);
    Ok(report_with(
        memories,
        &prompts,
        Some(&published),
        &resolve,
        &release,
    ))
}

pub fn finding_title(f: &Finding) -> String {
    // Only a published text's slug is `<path>: <token>`.
    if f.slug.contains(": ") {
        return format!(
            "Published text names something that does not exist: {}",
            f.slug
        );
    }
    if f.slug.starts_with("runes/") {
        return format!(
            "Persona prompt {} names a tool, skill or path that does not exist: {}",
            f.slug,
            f.missing.join(", ")
        );
    }
    format!(
        "Statute {} names a tool or verb that does not exist: {}",
        f.slug,
        f.missing.join(", ")
    )
}

/// Every tool name the book's statutes name, by the base name the lookup is asked for: what a
/// caller holding the release must read so [`audit`] can be served from memory.
pub fn named_tools(
    memories: &BTreeMap<String, serde_json::Value>,
) -> std::collections::BTreeSet<String> {
    memories
        .iter()
        .filter(|(k, _)| k.starts_with("law-"))
        .filter_map(|(_, v)| v.as_str())
        .flat_map(extract_refs)
        .map(|r| base(&r.tool).to_string())
        .collect()
}

/// Where `audit` finds a release's file: `SPIRA_HOME`, its parent, then the parent's `bin/` and
/// `model-bin/`, the first regular file of that name.
fn release_path(home: &str, name: &str) -> Option<PathBuf> {
    let home = Path::new(home);
    let root = home.parent().map(Path::to_path_buf).unwrap_or_default();
    [
        home.to_path_buf(),
        root.clone(),
        root.join("bin"),
        root.join("model-bin"),
    ]
    .iter()
    .map(|d| d.join(name))
    .find(|p| p.is_file())
}

pub fn release_file(home: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |name| {
        release_path(home, name)
            .map(|p| String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned())
    }
}

/// Runs the release's `<name> --verbs`. The environment is empty, so a tool that does not know
/// the flag finds no config, store or socket to act on.
pub fn release_ask(home: &str) -> impl Fn(&str) -> Result<String, String> + '_ {
    move |name| {
        let path = release_path(home, name).ok_or("the release has no file of that name")?;
        let out = spira_config::bounded::bounded(&path)
            .kill_tree()
            .arg("--verbs")
            .env_clear()
            .current_dir(path.parent().unwrap_or(&path))
            .output()
            .map_err(|e| format!("`--verbs` could not be run: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            Some(spira_config::bounded::EXIT_DEADLINE) => Err(format!(
                "`--verbs` did not answer within {}s",
                spira_config::bounded::CALL_TIMEOUT_SECS
            )),
            _ => Err(format!("`--verbs` failed ({})", out.status)),
        }
    }
}

/// The findings `audit --file` files, in order: a finding whose slug appears in any open title
/// is skipped, and at most `max` are kept; the second value is whether the bound cut the rest.
pub fn to_file<'a>(
    findings: &'a [Finding],
    open_titles: &[String],
    max: usize,
) -> (Vec<&'a Finding>, bool) {
    let fresh: Vec<&Finding> = findings
        .iter()
        .filter(|f| !open_titles.iter().any(|t| t.contains(&f.slug)))
        .collect();
    let bounded = fresh.len() > max;
    (fresh.into_iter().take(max).collect(), bounded)
}

/// The body of the bead filed for a finding titled `title`.
pub fn bead_body(title: &str) -> String {
    if title.starts_with("Published text ") {
        return format!("{title}\n\nA line this component publishes names the above and the activated release has no such script, tool or verb. Build it, or change the line to name what exists.\n");
    }
    if title.starts_with("Persona prompt ") {
        return format!("{title}\n\nThe prompt names the above and the activated release has no such tool, skill or path. Amend the prompt to name what exists.\n");
    }
    format!("{title}\n\nThe statute names the above and the activated release has no such tool or verb. Build it, or amend the statute to name what exists (rule.sh enact with --tool).\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn files(name: &str) -> Option<String> {
        match name {
            "bead.sh" => Some("#   bead.sh file \"<title>\"\n#   bead.sh lint".to_string()),
            "queue" => Some("open-batchstatus".to_string()),
            _ => None,
        }
    }

    fn states(name: &str) -> Result<String, String> {
        match name {
            "queue" => Ok("open-batch\nstatus\n".to_string()),
            _ => Err("not asked".to_string()),
        }
    }

    fn release() -> Release<'static> {
        Release::new(&files, &states)
    }

    #[test_id(tgdcjox)]
    #[test]
    fn a_verb_the_script_names_passes() {
        let r = extract_refs("run bead.sh file \"title\" for it");
        assert!(release().missing(&r).is_empty());
    }

    #[test_id(tki9opp)]
    #[test]
    fn an_unresolved_bare_tool_is_not_ours_to_judge() {
        let r = extract_refs("run `cargo build` first");
        assert!(release().missing(&r).is_empty());
    }

    #[test_id(twosl4r)]
    #[test]
    fn audit_reports_one_finding_per_offending_statute() {
        let m: BTreeMap<String, serde_json::Value> = [
            ("law-bad".to_string(), json!("run bead.sh drop <id>")),
            ("law-good".to_string(), json!("run bead.sh lint")),
            ("note-x".to_string(), json!("run bead.sh drop")),
        ]
        .into();
        let f = audit(&m, &release());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].slug, "law-bad");
    }

    #[test_id(ty0gnv0)]
    #[test]
    fn a_statute_naming_statute_check_is_clean_once_the_release_ships_the_binary() {
        let m: BTreeMap<String, serde_json::Value> = [(
            "law-every-decision-passes-the-statute-check".to_string(),
            json!("Before a decision run `statute-check hook` on it"),
        )]
        .into();
        let file = |n: &str| (n == "statute-check").then(String::new);
        let shipped = |_: &str| Ok("hook\n".to_string());
        assert!(audit(&m, &Release::new(&file, &shipped)).is_empty());
        let other_verb = |_: &str| Ok("check\n".to_string());
        assert_eq!(
            audit(&m, &Release::new(&file, &other_verb)).len(),
            1,
            "positive control: a verb the binary lacks is a finding"
        );
    }

    #[test_id(te46isn)]
    #[test]
    fn a_missing_cockpit_path_is_found_on_its_line() {
        let none = |_: &str| false;
        assert_eq!(
            prompt_findings("x.md", "ok\n{{COCKPIT}}/no-such.sh", &none, &release()),
            vec!["runes/x.md:2: {{COCKPIT}}/no-such.sh".to_string()]
        );
    }

    #[test_id(tk1i8b6)]
    #[test]
    fn a_shipped_bin_behind_spira_home_is_clean() {
        let bins: std::collections::BTreeSet<String> = ["reply".to_string()].into();
        let root = std::path::Path::new("no-such-root");
        let r = placeholder_resolver(root, &bins);
        assert!(
            prompt_findings("x.md", "{{SPIRA_HOME}}/../bin/reply x", &r, &release()).is_empty()
        );
        assert_eq!(
            prompt_findings("x.md", "{{SPIRA_HOME}}/../bin/gone x", &r, &release()).len(),
            1
        );
    }

    #[test_id(t911bgq)]
    #[test]
    fn a_shim_is_judged_by_the_binary_it_execs() {
        let file = |n: &str| match n {
            "t.sh" => Some("exec -a \"$0\" tbin --home x \"$@\"".to_string()),
            "tbin" => Some(String::new()),
            _ => None,
        };
        let ask = |_: &str| Ok("ideas\n".to_string());
        let release = Release::new(&file, &ask);
        assert!(prompt_findings("x.md", "see t.sh ideas", &|_| false, &release).is_empty());
        assert_eq!(
            prompt_findings("x.md", "see t.sh gone", &|_| false, &release).len(),
            1
        );
    }

    #[test_id(tdqarnp)]
    #[test]
    fn prose_after_a_script_name_is_not_a_verb() {
        let r =
            extract_refs("the stamp is read by groom-trigger.sh reads it; bead.sh status works");
        assert_eq!(r[0].verb, None);
        assert_eq!(r[1].verb.as_deref(), Some("status"));
    }

    #[test_id(tj2h7gi)]
    #[test]
    fn a_script_the_release_lacks_is_flagged() {
        let none = |_: &str| false;
        assert_eq!(
            prompt_findings("x.md", "run gone.sh now", &none, &release()),
            vec!["runes/x.md:1: gone.sh".to_string()]
        );
    }

    // covers: UC-safety-fences-37
    #[test_id(ttth8pw)]
    #[test]
    fn a_skill_the_release_does_not_ship_is_flagged_on_its_line() {
        const MARKET: &str = "spira/claude-plugins/.claude-plugin/marketplace.json";
        const SKILL: &str = "spira/claude-plugins/p/skills/x/SKILL.md";
        let judged = |shipped: &[(&str, &str)]| {
            let file = |name: &str| {
                shipped
                    .iter()
                    .find(|(path, _)| *path == name)
                    .map(|(_, text)| text.to_string())
            };
            let release = Release::new(&file, &states);
            let found = prompt_findings("x.md", "ok\nthe `x` skill", &|_| false, &release);
            (found, release.cannot_tell())
        };
        let flagged = vec!["runes/x.md:2: skill x".to_string()];
        let lists_p = r#"{"plugins": [{"name": "p"}]}"#;
        let lists_q = r#"{"plugins": [{"name": "q"}]}"#;
        assert_eq!(judged(&[]).0, flagged);
        assert_eq!(judged(&[(MARKET, lists_q), (SKILL, "x")]).0, flagged);
        assert_eq!(judged(&[(MARKET, lists_p), (SKILL, "x")]), (vec![], vec![]));
        let (found, told) = judged(&[(MARKET, "not json"), (SKILL, "x")]);
        assert!(found.is_empty(), "{found:?}");
        assert!(told.len() == 1 && told[0].contains("skills"), "{told:?}");
    }

    #[test_id(tlz1dbe)]
    #[test]
    fn a_placeholder_rooted_script_is_not_judged_by_base_name() {
        let present = |t: &str| t == "{{COCKPIT}}/tmux-env.sh";
        assert!(
            prompt_findings("x.md", "{{COCKPIT}}/tmux-env.sh", &present, &release()).is_empty()
        );
    }

    const WORK_VERBS: [&str; 5] = [
        "note-on",
        "label-add",
        "landing-pass",
        "file-followup",
        "source-verdict",
    ];
    const FIXTURE_VERBS: [&str; 2] = ["open-batch", "close-batch"];

    /// Literals end to end, as a compiled binary lays them out.
    fn compiled_files(name: &str) -> Option<String> {
        match name {
            "work" => Some(format!("\u{7f}ELF{}", WORK_VERBS.concat())),
            "fixture-tool" => Some(format!("\u{7f}ELF{}", FIXTURE_VERBS.concat())),
            "shim.sh" => Some("exec -a \"$0\" fixture-tool \"$@\"".to_string()),
            _ => None,
        }
    }

    fn compiled_states(name: &str) -> Result<String, String> {
        let verbs: &[&str] = match name {
            "work" => &WORK_VERBS,
            "fixture-tool" => &FIXTURE_VERBS,
            _ => return Err("not asked".to_string()),
        };
        Ok(verbs.iter().map(|v| format!("{v}\n")).collect())
    }

    /// The same refs as a persona prompt and as a statute, judged by one release.
    fn both_paths(refs: &[String], release: &Release) -> (Vec<String>, Vec<String>) {
        let text: String = refs.iter().map(|r| format!("run `{r}` now\n")).collect();
        let m: BTreeMap<String, serde_json::Value> = [("law-x".to_string(), json!(text))].into();
        (
            prompt_findings("x.md", &text, &|_| false, release),
            audit(&m, release)
                .into_iter()
                .flat_map(|f| f.missing)
                .collect(),
        )
    }

    fn refs(tool: &str, verbs: &[&str]) -> Vec<String> {
        verbs.iter().map(|v| format!("{tool} {v}")).collect()
    }

    #[test_id(t7kluil)]
    #[test]
    fn a_verb_a_compiled_tool_states_is_no_finding_on_either_path() {
        let release = Release::new(&compiled_files, &compiled_states);
        let mut all = refs("work", &WORK_VERBS);
        all.extend(refs("fixture-tool", &FIXTURE_VERBS));
        assert_eq!(both_paths(&all, &release), (vec![], vec![]));
        assert!(release.cannot_tell().is_empty());
    }

    #[test_id(tyts5uw)]
    #[test]
    fn a_verb_a_compiled_tool_does_not_state_is_one_finding_on_each_path() {
        let release = Release::new(&compiled_files, &compiled_states);
        let all = [
            "work no-such-verb".to_string(),
            "fixture-tool no-such-verb".to_string(),
        ];
        let (prompt, statute) = both_paths(&all, &release);
        assert_eq!(
            prompt,
            vec![
                "runes/x.md:1: work no-such-verb".to_string(),
                "runes/x.md:2: fixture-tool no-such-verb".to_string(),
            ]
        );
        assert_eq!(statute, all);
    }

    #[test_id(t640zoy)]
    #[test]
    fn a_shim_is_judged_as_the_tool_it_execs_is() {
        let release = Release::new(&compiled_files, &compiled_states);
        let text = "shim.sh open-batch\nshim.sh close-batch\nshim.sh no-such-verb";
        assert_eq!(
            prompt_findings("x.md", text, &|_| false, &release),
            vec!["runes/x.md:3: shim.sh no-such-verb".to_string()]
        );
        let m: BTreeMap<String, serde_json::Value> = [("law-x".to_string(), json!(text))].into();
        assert_eq!(audit(&m, &release)[0].missing, ["shim.sh no-such-verb"]);
    }

    #[test_id(tx4sccm)]
    #[test]
    fn a_tool_that_cannot_state_its_verbs_is_reported_and_not_judged() {
        for (answer, why) in [
            (Err("`--verbs` failed".to_string()), "`--verbs` failed"),
            (Err("did not answer".to_string()), "did not answer"),
            (Ok(String::new()), "it states no verbs"),
            (
                Ok("usage: fixture-tool <verb>\n".to_string()),
                "it states no verbs",
            ),
        ] {
            let ask = |name: &str| match name {
                "fixture-tool" => answer.clone(),
                other => compiled_states(other),
            };
            let release = Release::new(&compiled_files, &ask);
            let all = [
                "fixture-tool open-batch".to_string(),
                "fixture-tool no-such-verb".to_string(),
                "work no-such-verb".to_string(),
            ];
            let (prompt, statute) = both_paths(&all, &release);
            assert_eq!(prompt, ["runes/x.md:3: work no-such-verb"], "{why}");
            assert_eq!(statute, ["work no-such-verb"], "{why}");
            let told = release.cannot_tell();
            assert_eq!(told.len(), 1, "{told:?}");
            assert!(
                told[0].contains("fixture-tool") && told[0].contains(why),
                "{told:?}"
            );
        }
    }

    #[test_id(ttxyulw)]
    #[test]
    fn a_shim_whose_binary_the_release_lacks_cannot_be_told() {
        let file = |name: &str| (name == "shim.sh").then(|| compiled_files(name)).flatten();
        let release = Release::new(&file, &compiled_states);
        assert!(prompt_findings("x.md", "shim.sh open-batch", &|_| false, &release).is_empty());
        assert!(release.cannot_tell()[0].contains("no file of that name"));
    }

    #[test_id(taqvuu3)]
    #[test]
    fn each_tool_is_asked_once_however_many_refs_name_it() {
        let asked = RefCell::new(Vec::new());
        let ask = |name: &str| {
            asked.borrow_mut().push(name.to_string());
            compiled_states(name)
        };
        let release = Release::new(&compiled_files, &ask);
        let mut all = refs("fixture-tool", &FIXTURE_VERBS);
        all.push("shim.sh open-batch".to_string());
        both_paths(&all, &release);
        assert_eq!(*asked.borrow(), ["fixture-tool"]);
    }

    #[test_id(t0m9phw)]
    #[test]
    fn a_run_with_a_tool_it_cannot_ask_says_so_once_and_does_not_pass() {
        let asked = RefCell::new(0);
        let ask = |name: &str| match name {
            "fixture-tool" => {
                *asked.borrow_mut() += 1;
                Err("`--verbs` failed".to_string())
            }
            other => compiled_states(other),
        };
        let text = "run `fixture-tool open-batch` and `work no-such-verb`".to_string();
        let m: BTreeMap<String, serde_json::Value> = [("law-x".to_string(), json!(text))].into();
        let prompts = [("x.md".to_string(), text)];
        let release = Release::new(&compiled_files, &ask);
        let r = report(&m, &prompts, &|_| false, &release);
        assert_eq!(
            r.lines,
            [
                "law-x: work no-such-verb",
                "1 of 1 statutes name something the release does not have",
                "runes/x.md:1: work no-such-verb",
                "1 of 1 persona prompts name something the release does not have",
                "rule: audit cannot tell which verbs fixture-tool serves: `--verbs` failed — its verbs are not judged",
            ]
        );
        assert_eq!((r.findings.len(), r.exit, *asked.borrow()), (2, 2, 1));

        let release = Release::new(&compiled_files, &compiled_states);
        assert_eq!(report(&m, &prompts, &|_| false, &release).exit, 0);
    }

    /// A release on disk whose decider publishes `gone.sh` and whose watcher publishes a `work`
    /// verb, with `extra` added.
    fn published_release(extra: &[(&str, &str)]) -> (testkit::TempDir, Published) {
        let t = testkit::TempDir::new("audit-published");
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"deciders/x\", \"runtime-watchers\", \"work\"]\n",
            ),
            ("deciders/x/Cargo.toml", "[package]\nname = \"x\"\n"),
            (
                "deciders/x/src/lib.rs",
                "pub fn row() -> &'static str {\n    \"fix it: gone.sh run\"\n}\n",
            ),
            (
                "runtime-watchers/Cargo.toml",
                "[package]\nname = \"runtime-watchers\"\n",
            ),
            (
                "runtime-watchers/src/lib.rs",
                "pub const LINE: &str = \"`work nosuch`\";\n",
            ),
            ("work/Cargo.toml", "[package]\nname = \"work\"\n"),
            ("work/src/main.rs", "fn main() {}\n"),
        ];
        for (path, text) in files.iter().chain(extra) {
            let path = t.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let published = published_in(&t).unwrap();
        (t, published)
    }

    fn judged(
        published: &Published,
        file: &dyn Fn(&str) -> Option<String>,
        verbs: Verbs,
    ) -> Report {
        let ask = |_: &str| {
            verbs
                .clone()
                .map(|v| v.iter().map(|v| format!("{v}\n")).collect())
        };
        let release = Release::new(file, &ask);
        report_with(&BTreeMap::new(), &[], Some(published), &|_| false, &release)
    }

    const NONE_OF: [&str; 2] = [
        "0 of 0 statutes name something the release does not have",
        "0 of 0 persona prompts name something the release does not have",
    ];

    // covers: UC-safety-fences-38
    #[test_id(t8aaotl)]
    #[test]
    fn a_command_a_releases_published_text_names_and_the_release_lacks_is_a_finding() {
        let (_t, published) = published_release(&[]);
        let work = |n: &str| (n == "work").then(String::new);
        let r = judged(&published, &work, Ok(["read".to_string()].into()));
        assert_eq!(
            r.lines,
            [
                NONE_OF[0],
                NONE_OF[1],
                "deciders/x/src/lib.rs:2: gone.sh",
                "runtime-watchers/src/lib.rs:1: work nosuch",
                "2 of 2 published texts name something the release does not have",
            ]
        );
        assert_eq!(r.exit, 0);
        let titles: Vec<String> = r.findings.iter().map(finding_title).collect();
        assert_eq!(
            titles[0],
            "Published text names something that does not exist: deciders/x/src/lib.rs: gone.sh"
        );
        assert!(bead_body(&titles[0]).contains("this component publishes"));
        let (filed, _) = to_file(&r.findings, &titles[..1], 5);
        assert_eq!(filed, [&r.findings[1]]);

        let all = |n: &str| matches!(n, "work" | "gone.sh").then(|| "\"run\"".to_string());
        let clean = judged(&published, &all, Ok(["nosuch".to_string()].into()));
        assert_eq!(
            clean.lines,
            [
                NONE_OF[0],
                NONE_OF[1],
                "0 of 2 published texts name something the release does not have",
            ]
        );
        assert!(clean.findings.is_empty());
    }

    // covers: UC-safety-fences-38
    #[test_id(t68wdqz)]
    #[test]
    fn a_published_verb_of_a_tool_that_cannot_be_asked_is_cannot_tell() {
        let (_t, published) = published_release(&[]);
        let work = |n: &str| (n == "work").then(String::new);
        let r = judged(&published, &work, Err("`--verbs` failed".to_string()));
        assert_eq!(r.exit, 2);
        assert_eq!(
            r.lines.last().unwrap(),
            "rule: audit cannot tell which verbs work serves: `--verbs` failed — its verbs are not judged"
        );
        assert!(!r.lines.iter().any(|l| l.ends_with("work nosuch")));
    }

    // covers: UC-safety-fences-38
    #[test_id(tm6qtbf)]
    #[test]
    fn a_release_with_no_workspace_source_is_refused() {
        let t = testkit::TempDir::new("audit-no-source");
        std::fs::write(t.join("readme"), "x").unwrap();
        assert!(published_in(&t).is_err());
    }
}

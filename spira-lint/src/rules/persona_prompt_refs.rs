//! `persona-prompt-refs` — a persona prompt names only tools, verbs, skills and paths the tree
//! ships.
//! A bare tool name is ignored when nothing resolves it (`cargo build`), so one the branch
//! stopped shipping is told apart by comparing the changed members with the base.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::rules::script_callers::normalize_path;
use crate::tool_refs::{
    follow_shim, listed_plugins, marketplace_path, placeholder_resolver, prompt_misses,
    skill_ships, SKILL_TOKEN,
};
use crate::{direct_child, Entry, Finding, LintError, Rule, SyncCell, Tree};

const NAME: &str = "persona-prompt-refs";
const RUNES: &str = "spira/runes";
const ROOT: &str = "Cargo.toml";
const DEPS: &str = "spira/deps.toml";
const ALLOW: &str = "spira-lint/persona-prompt-refs-allow";
const MAIN: &str = "src/main.rs";

#[derive(Default)]
pub struct PersonaPromptRefs {
    checked: SyncCell<Option<usize>>,
}

fn table(path: &str, text: &str) -> Result<toml::Table, LintError> {
    text.parse()
        .map_err(|e| LintError::Refused(format!("{path}: {e}")))
}

fn bins_of(path: &str, manifest: &str, has_main: bool) -> Result<Vec<String>, LintError> {
    spira_config::reach::member_bins(&table(path, manifest)?, has_main)
        .map_err(|e| LintError::Refused(format!("{path} {e}")))
}

/// Every shipped name and compat alias, with the member directory whose source implements it.
fn shipped(tree: &Tree) -> Result<BTreeMap<String, String>, LintError> {
    let text = |p: &str| {
        tree.text_of(p)
            .ok_or_else(|| LintError::Refused(format!("{p}: not in the walk")))
    };
    let members = tree
        .workspace_members(&table(ROOT, &text(ROOT)?)?)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| LintError::Refused(format!("{ROOT} names no workspace members")))?;
    let mut out = BTreeMap::new();
    for dir in members {
        let manifest = format!("{dir}/{ROOT}");
        let has_main = tree.text_of(&format!("{dir}/{MAIN}")).is_some();
        for bin in bins_of(&manifest, &text(&manifest)?, has_main)? {
            out.insert(bin, dir.clone());
        }
    }
    if let Some(deps) = tree.text_of(DEPS) {
        let manifest = spira_config::deps::parse(&deps)
            .map_err(|e| LintError::Refused(format!("{DEPS}: {e}")))?;
        for c in manifest.compat {
            if let Some(dir) = out.get(&c.name).cloned() {
                out.insert(c.alias, dir);
            }
        }
    }
    Ok(out)
}

/// Names the base's members shipped that the tree no longer does: members whose manifest or
/// `main.rs` changed, and members no longer listed. Empty without a base.
fn dropped(tree: &Tree, now: &BTreeMap<String, String>) -> Result<BTreeSet<String>, LintError> {
    let mut out = BTreeSet::new();
    if tree.base.is_none() {
        return Ok(out);
    }
    let base = tree.base_commit()?;
    let refused = |e: String| LintError::Refused(format!("{NAME}: {e}"));
    let nul_list = |args: &[&str]| -> Result<Vec<String>, LintError> {
        Ok(String::from_utf8_lossy(&tree.git(args).map_err(refused)?)
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
    };
    let changed = nul_list(&["diff", "--name-only", "--no-renames", "-z", &base])?;
    let changed: BTreeSet<&str> = changed
        .iter()
        .filter_map(|p| match p.as_str() {
            ROOT => Some(""),
            p => [ROOT, MAIN]
                .iter()
                .find_map(|f| p.strip_suffix(f)?.strip_suffix('/')),
        })
        .collect();
    if changed.is_empty() {
        return Ok(out);
    }
    let paths = nul_list(&["ls-tree", "-r", "--name-only", "-z", &base])?;
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let root = tree
        .show(&base, ROOT)
        .ok_or_else(|| refused(format!("the base has no {ROOT}")))?;
    let files: BTreeSet<&str> = paths.iter().copied().collect();
    let before = spira_config::reach::members_in_paths(&table(ROOT, &root)?, &paths, &|f: &str| {
        files.contains(f)
    })
    .unwrap_or_default();
    let listed: BTreeSet<String> = tree
        .workspace_members(&table(ROOT, &tree.read_text(ROOT))?)
        .unwrap_or_default()
        .into_iter()
        .collect();
    for dir in before {
        if !changed.contains(dir.as_str()) && listed.contains(&dir) {
            continue;
        }
        let manifest = format!("{dir}/{ROOT}");
        let text = tree
            .show(&base, &manifest)
            .ok_or_else(|| refused(format!("the base has no {manifest}")))?;
        let has_main = files.contains(format!("{dir}/{MAIN}").as_str());
        for bin in bins_of(&manifest, &text, has_main)? {
            if !now.contains_key(&bin) {
                out.insert(bin);
            }
        }
    }
    Ok(out)
}

/// A file, or a directory holding one.
fn exists(tree: &Tree, rel: &str) -> bool {
    let path = normalize_path(rel);
    let under = format!("{path}/");
    let at = tree.entries.partition_point(|e| e.path < under);
    tree.entry(&path).is_some_and(|e| tree.content(e).is_some())
        || tree.entries[at..]
            .iter()
            .take_while(|e| e.path.starts_with(&under))
            .any(|e| tree.content(e).is_some())
}

/// The Rust source under `dir/src`, the text a bin's verbs are looked for in.
fn source(tree: &Tree, dir: &str) -> String {
    let under = format!("{dir}/src/");
    let at = tree.entries.partition_point(|e| e.path < under);
    tree.entries[at..]
        .iter()
        .take_while(|e| e.path.starts_with(&under))
        .filter(|e| e.path.ends_with(".rs"))
        .filter_map(|e| tree.content(e))
        .map(String::from_utf8_lossy)
        .collect()
}

impl Rule for PersonaPromptRefs {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn counts_by_key(&self) -> bool {
        true
    }

    fn allowance_key(&self, f: &Finding) -> String {
        f.message
            .strip_prefix(SKILL_TOKEN)
            .unwrap_or_default()
            .to_string()
    }

    /// Only a skill is allowed for: a missing tool, verb or path never is.
    fn counts_as_site(&self, f: &Finding) -> bool {
        f.message.starts_with(SKILL_TOKEN)
    }

    fn applies_to(&self, e: &Entry) -> bool {
        direct_child(&e.path, RUNES).is_some_and(|n| n.ends_with(".md"))
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let prompts: Vec<(&str, String)> = tree
            .entries
            .iter()
            .filter(|e| self.applies_to(e))
            .filter_map(|e| Some((e.path.as_str(), tree.text_of(&e.path)?)))
            .collect();
        if prompts.is_empty() {
            return Err(LintError::Refused(format!(
                "no persona prompts (*.md) under {RUNES} — refusing to report them clean"
            )));
        }
        let shipped = shipped(tree)?;
        let dropped = dropped(tree, &shipped)?;
        let names: BTreeSet<String> = shipped.keys().cloned().collect();
        let sources: RefCell<BTreeMap<&str, String>> = RefCell::default();
        // A shipped bin, else the script of that name under spira/, the root or cockpit/.
        let read = |name: &str| {
            if let Some(dir) = shipped.get(name) {
                let mut sources = sources.borrow_mut();
                return Some(
                    sources
                        .entry(dir)
                        .or_insert_with(|| source(tree, dir))
                        .clone(),
                );
            }
            ["spira/", "", "cockpit/"]
                .iter()
                .find_map(|d| tree.text_of(&format!("{d}{name}")))
        };
        let lookup = |name: &str| {
            read(name)
                .map(|text| follow_shim(&text, &read))
                // Empty text has no verbs, so every `<name> <verb>` is reported.
                .or_else(|| dropped.contains(name).then(String::new))
        };
        let resolve = placeholder_resolver(|rel: &str| exists(tree, rel), &names);
        let plugins = listed_plugins(tree.text_of(&marketplace_path()).as_deref())
            .map_err(LintError::Refused)?;
        let ships = |name: &str| skill_ships(name, &plugins, |rel| tree.text_of(rel).is_some());
        let mut out = Vec::new();
        for (path, text) in &prompts {
            for (line, token) in prompt_misses(text, &resolve, &lookup, &ships) {
                out.push(Finding {
                    rule: NAME,
                    path: path.to_string(),
                    line: Some(line),
                    message: token,
                });
            }
        }
        self.checked.set(Some(prompts.len()));
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|n| (n, "prompts".to_string()))
    }

    fn hint(&self) -> &'static str {
        "A persona prompt names a tool, verb, skill or {{…}} path the tree does not ship: edit the named spira/runes/*.md line to say what exists, or keep what it names."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(PersonaPromptRefs::default())]
}

#[cfg(test)]
mod tests {
    use crate::testutil::TempDir;
    use crate::{all_rules, run, Finding, LintError, Tree};

    const NAME: &str = "persona-prompt-refs";
    const PROMPT: &str = "spira/runes/p.md";

    fn fixture(prompt: &str, extra: &[(&str, &str)]) -> (TempDir, Vec<String>) {
        let t = TempDir::new("prompt-refs");
        let mut files = vec![
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"queue\", \"work\"]\n",
            ),
            ("queue/Cargo.toml", "[package]\nname = \"queue\"\n"),
            ("queue/src/main.rs", "fn main() { \"submit\"; }\n"),
            ("work/Cargo.toml", "[package]\nname = \"work\"\n"),
            ("work/src/main.rs", "fn main() {}\n"),
            (PROMPT, prompt),
        ];
        for (path, text) in extra {
            files.retain(|(p, _)| p != path);
            files.push((path, text));
        }
        for (path, text) in &files {
            t.write(path, text);
        }
        let paths = files.iter().map(|(p, _)| p.to_string()).collect();
        (t, paths)
    }

    fn outcome(t: &TempDir, paths: Vec<String>) -> Result<Vec<Finding>, LintError> {
        let tree = Tree::from_paths(t.path(), paths, Vec::<String>::new());
        run(&tree, &all_rules())
            .into_iter()
            .find(|r| r.rule == NAME)
            .map_or_else(|| Ok(Vec::new()), |r| r.outcome)
    }

    fn found(prompt: &str, extra: &[(&str, &str)]) -> Vec<String> {
        let (t, paths) = fixture(prompt, extra);
        outcome(&t, paths)
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    #[test_id(t1hnqos)]
    #[test]
    fn a_verb_the_bins_source_lacks_is_reported_at_its_line() {
        let prompt = "intro\nrun `queue submit` now\n";
        let gone = [("queue/src/main.rs", "fn main() {}\n")];
        assert_eq!(
            found(prompt, &gone),
            vec!["persona-prompt-refs: spira/runes/p.md:2: queue submit".to_string()]
        );
        assert_eq!(found(prompt, &[]), Vec::<String>::new());
    }

    #[test_id(ty2f02q)]
    #[test]
    fn shipped_paths_resolve_and_each_planted_miss_is_reported_at_its_line() {
        let shipped = [
            (
                "spira/deps.toml",
                "[[compat]]\nname = \"queue\"\nalias = \"queue.sh\"\n",
            ),
            ("work/Cargo.toml", "[package]\nname = \"reply\"\n"),
            ("cockpit/tmux-env.sh", "#!/bin/sh\n"),
            ("spira/capacity.sh", "#!/bin/sh\n"),
        ];
        let clean = "{{SPIRA_HOME}}/../bin/reply x\n{{COCKPIT}}/tmux-env.sh\n{{SPIRA_HOME}}/capacity.sh\nqueue.sh submit\n";
        assert_eq!(found(clean, &shipped), Vec::<String>::new());
        let broken = "ok\n{{COCKPIT}}/no-such.sh\nrun no-such-tool.sh now\n";
        assert_eq!(
            found(broken, &shipped),
            vec![
                "persona-prompt-refs: spira/runes/p.md:2: {{COCKPIT}}/no-such.sh".to_string(),
                "persona-prompt-refs: spira/runes/p.md:3: no-such-tool.sh".to_string(),
            ]
        );
    }

    #[test_id(toidmfm)]
    #[test]
    fn a_shim_is_judged_by_the_binary_it_execs() {
        let shim = [("spira/t.sh", "exec -a \"$0\" queue \"$@\"\n")];
        assert_eq!(found("see t.sh submit\n", &shim), Vec::<String>::new());
        assert_eq!(found("see t.sh gone\n", &shim).len(), 1);
    }

    #[test_id(tb75jn1)]
    #[test]
    fn a_compat_alias_of_a_bin_that_no_longer_ships_does_not_resolve() {
        let alias = [(
            "spira/deps.toml",
            "[[compat]]\nname = \"gone\"\nalias = \"gone.sh\"\n",
        )];
        assert_eq!(found("run gone.sh now\n", &alias).len(), 1);
    }

    const SKILL: &str = "spira/claude-plugins/p/skills/x/SKILL.md";
    const MARKET: &str = "spira/claude-plugins/.claude-plugin/marketplace.json";
    const ALLOW: &str = "spira-lint/persona-prompt-refs-allow";
    const LISTS_P: &str = r#"{"plugins": [{"name": "p", "source": "./p"}]}"#;
    const UNSHIPPED: &str = "persona-prompt-refs: spira/runes/p.md:2: skill x";

    // covers: UC-safety-fences-37
    #[test_id(tn6loic)]
    #[test]
    fn a_skill_ships_only_from_a_plugin_the_marketplace_lists() {
        let prompt = "intro\nuse the `x` skill\n";
        assert_eq!(found(prompt, &[]), [UNSHIPPED]);
        assert_eq!(found("intro\nuse the `x`\n  skill now\n", &[]), [UNSHIPPED]);
        assert!(found("intro\nuse the `x`\n\nskill\n", &[]).is_empty());
        assert_eq!(found(prompt, &[(SKILL, "x\n")]), [UNSHIPPED]);
        let other = r#"{"plugins": [{"name": "q", "source": "./q"}]}"#;
        assert_eq!(
            found(prompt, &[(SKILL, "x\n"), (MARKET, other)]),
            [UNSHIPPED]
        );
        assert_eq!(
            found(prompt, &[(SKILL, "x\n"), (MARKET, LISTS_P)]),
            Vec::<String>::new()
        );
    }

    // covers: UC-safety-fences-37
    #[test_id(tu1euzo)]
    #[test]
    fn a_marketplace_that_cannot_be_read_is_refused() {
        for bad in ["not json", r#"{"name": "spira"}"#] {
            let (t, paths) = fixture("x\n", &[(MARKET, bad)]);
            assert!(
                matches!(outcome(&t, paths), Err(LintError::Refused(_))),
                "{bad}"
            );
        }
    }

    // covers: UC-safety-fences-37
    #[test_id(tcsrj56)]
    #[test]
    fn the_allow_list_holds_exactly_the_unshipped_skills_and_only_skills() {
        let prompt = "intro\nuse the `x` skill\n";
        assert_eq!(found(prompt, &[(ALLOW, "1 x\n")]), Vec::<String>::new());
        for (list, says) in [
            ("2 x\n", "allows 2 sites of x, which now has 1"),
            ("1 x\n1 y\n", "allows 1 sites of y, which now has 0"),
        ] {
            let got = found(prompt, &[(ALLOW, list)]);
            assert!(got.len() == 1 && got[0].contains(says), "{list:?}: {got:?}");
        }
        let tool = "run no-such-tool.sh now\n";
        assert_eq!(found(tool, &[(ALLOW, "1 no-such-tool.sh\n")]).len(), 2);
    }

    #[test_id(tfbyxn6)]
    #[test]
    fn a_tree_with_no_prompt_is_refused() {
        let (t, mut paths) = fixture("x\n", &[]);
        paths.retain(|p| p != PROMPT);
        assert!(matches!(outcome(&t, paths), Err(LintError::Refused(_))));
    }

    /// What is reported when the base shipped `queue` with `submit`, `changed` differs from
    /// it, and the branch left the tree as `extra` over the fixture.
    fn against_base(changed: &'static str, extra: &[(&str, &str)], gone: &str) -> Vec<String> {
        let (t, mut paths) = fixture("run `queue submit`\n", extra);
        paths.retain(|p| p != gone);
        let tree = Tree::from_paths(t.path(), paths, Vec::<String>::new())
            .with_base(Some("main".into()))
            .with_git(Box::new(move |a| {
                let out: &str = match (a[0], a.last().copied()) {
                    ("diff", _) => changed,
                    ("ls-tree", _) => "Cargo.toml\0queue/Cargo.toml\0queue/src/main.rs\0",
                    ("show", Some("B:Cargo.toml")) => "[workspace]\nmembers = [\"queue\"]\n",
                    ("show", _) => "[package]\nname = \"queue\"\n",
                    _ => "B\n",
                };
                Ok(out.as_bytes().to_vec())
            }));
        run(&tree, &all_rules())
            .into_iter()
            .find(|r| r.rule == NAME)
            .map_or_else(|| Ok(Vec::new()), |r| r.outcome)
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    const GONE: &str = "persona-prompt-refs: spira/runes/p.md:1: queue submit";

    #[test_id(t8j7hx4)]
    #[test]
    fn a_bare_tool_the_base_shipped_and_the_branch_renamed_is_reported() {
        let renamed = "[package]\nname = \"queue\"\n[[bin]]\nname = \"q2\"\n";
        let manifest = [("queue/Cargo.toml", renamed)];
        assert_eq!(
            against_base("queue/Cargo.toml\0", &manifest, ""),
            vec![GONE.to_string()]
        );
        assert_eq!(
            against_base("queue/Cargo.toml\0", &[], ""),
            Vec::<String>::new()
        );
    }

    #[test_id(to69i3a)]
    #[test]
    fn a_bare_tool_whose_main_rs_the_branch_deleted_is_reported() {
        assert_eq!(
            against_base("queue/src/main.rs\0", &[], "queue/src/main.rs"),
            vec![GONE.to_string()]
        );
    }

    #[test_id(t154pyk)]
    #[test]
    fn a_bare_tool_whose_crate_left_the_workspace_is_reported() {
        let unlisted = [("Cargo.toml", "[workspace]\nmembers = [\"work\"]\n")];
        assert_eq!(
            against_base("Cargo.toml\0", &unlisted, ""),
            vec![GONE.to_string()]
        );
    }
}

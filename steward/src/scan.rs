//! Each kind read from the code of a checkout, from the file that owns the fact.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::answer::{Answer, Entry, Kind, Running};
use crate::live::Running as Live;

const SKIPPED_DIRS: [&str; 4] = ["target", ".git", "tests", "node_modules"];

struct Source {
    rel: String,
    text: String,
}

/// Every file of `exts` under `root`, test directories and build output left out. A `.rs` file is
/// cut at its test module.
fn sources(root: &Path, exts: &[&str]) -> Result<Vec<Source>, String> {
    let mut found = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let listing = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for path in listing.filter_map(|e| e.ok()).map(|e| e.path()) {
            if path.is_dir() {
                if !SKIPPED_DIRS.contains(&file_name(&path).as_str()) {
                    stack.push(path);
                }
            } else if let Some(text) = source_text(&path, exts) {
                found.push(Source {
                    rel: path
                        .strip_prefix(root)
                        .unwrap_or(&path)
                        .display()
                        .to_string(),
                    text,
                });
            }
        }
    }
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(found)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string()
}

fn source_text(path: &Path, exts: &[&str]) -> Option<String> {
    let name = file_name(path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if !exts.contains(&ext) || name == "tests.rs" || name.ends_with("_tests.rs") {
        return None;
    }
    let mut text = std::fs::read_to_string(path).ok()?;
    if ext == "rs" {
        if let Some(m) = re(r"#\[cfg\(test\)\]\s*(?:pub\s+)?mod\b").find(&text) {
            text.truncate(m.start());
        }
    }
    Some(text)
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a pattern of this file")
}

pub fn tables(root: &Path) -> Result<Vec<Entry>, String> {
    let create =
        re(r#"(?i)CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?[`"]?([A-Za-z_][A-Za-z0-9_]*)[`"]?"#);
    let mut by_name: BTreeMap<String, Entry> = BTreeMap::new();
    for s in sources(root, &["sql", "rs"])? {
        for c in create.captures_iter(&s.text) {
            let name = c[1].to_string();
            by_name
                .entry(name.clone())
                .or_insert_with(|| Entry::new(name))
                .add("declared in", &s.rel);
        }
    }
    Ok(by_name.into_values().collect())
}

/// The text from the `{` at `open` to its match.
fn balanced(text: &str, open: usize) -> Option<&str> {
    let mut depth = 0usize;
    for (i, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&text[open..open + i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

fn strings(text: &str) -> Vec<String> {
    re(r#""([^"]*)""#)
        .captures_iter(text)
        .map(|c| c[1].to_string())
        .collect()
}

fn list_after(block: &str, field: &str) -> Option<String> {
    let at = block.find(field)? + field.len();
    let rest = &block[at..];
    let open = rest.find('[')?;
    let close = rest[open..].find(']')?;
    Some(rest[open + 1..open + close].to_string())
}

/// The names the task rows declare as `NAME` constants, by the module that holds them.
fn task_names(srcs: &[Source]) -> BTreeMap<String, String> {
    let name_const = re(r#"pub const NAME:\s*&str\s*=\s*"([^"]+)""#);
    let mut by_module = BTreeMap::new();
    for s in srcs {
        let Some(c) = name_const.captures(&s.text) else {
            continue;
        };
        let path = Path::new(&s.rel);
        let stem = path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let module = if stem == "mod" {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or_default()
        } else {
            stem
        };
        by_module.insert(module.to_string(), c[1].to_string());
    }
    by_module
}

fn causes_of(block: &str) -> Vec<String> {
    let mut causes = Vec::new();
    if let Some(at) = block.find("reads:") {
        let end = block[at..]
            .find("plane:")
            .map(|p| at + p)
            .unwrap_or(block.len());
        let reads = &block[at..end];
        let wakes = if reads.contains("wakes:") {
            list_after(reads, "wakes:")
        } else if reads.contains("Reads::Only") {
            list_after(reads, "Reads::Only")
        } else {
            None
        };
        for prefix in strings(&wakes.unwrap_or_default()) {
            causes.push(format!("a change under store prefix {prefix}"));
        }
    }
    for kind in
        re(r"ForgeKind::(\w+)").captures_iter(&list_after(block, "forge:").unwrap_or_default())
    {
        causes.push(format!("forge change {}", &kind[1]));
    }
    if let Some(c) = re(r"period:\s*Some\(\s*Period::new\(\s*Duty::(\w+)").captures(block) {
        causes.push(format!("its period ({})", &c[1]));
    }
    let declared = |pattern: &str| {
        re(pattern)
            .captures(block)
            .map(|c| c[1].replace(' ', ""))
            .is_some_and(|v| !v.is_empty() && !v.ends_with("vec![]"))
    };
    if declared(r"(?s)files:\s*(.*?),\s*units:") {
        causes.push("a change to files it reads".to_string());
    }
    if declared(r"(?s)units:\s*(.*?),\s*forge:") {
        causes.push("an installed unit's run".to_string());
    }
    causes
}

/// The name a task row's `name:` expression stands for: a literal, or a `NAME` constant of its module or file.
fn task_name(expr: &str, own_text: &str, names: &BTreeMap<String, String>) -> String {
    let Some((module, _const)) = expr
        .rsplit_once("::")
        .map(|(m, c)| (m.rsplit("::").next().unwrap_or(m), c))
    else {
        let own = re(&format!(
            r#"const {}:\s*&str\s*=\s*"([^"]+)""#,
            regex::escape(expr)
        ));
        return own
            .captures(own_text)
            .map_or_else(|| expr.to_string(), |c| c[1].to_string());
    };
    names
        .get(module)
        .cloned()
        .unwrap_or_else(|| expr.to_string())
}

fn task_rows(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("Task {").filter_map(move |(at, _)| {
        let before = text[..at].trim_end();
        if before.ends_with("struct") || before.ends_with("impl") {
            return None;
        }
        balanced(text, at + "Task ".len())
    })
}

/// The service's own sources, and those of each task group (`tasks-*`) it hosts, named by their crate.
fn task_sources(root: &Path) -> Result<Vec<Source>, String> {
    let mut srcs = sources(&root.join("spira-runtime/src"), &["rs"])?;
    let mut groups: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| file_name(p).starts_with("tasks-") && p.join("src").is_dir())
        .collect();
    groups.sort();
    for group in groups {
        for mut found in sources(&group.join("src"), &["rs"])? {
            found.rel = format!("{}/src/{}", file_name(&group), found.rel);
            srcs.push(found);
        }
    }
    Ok(srcs)
}

pub fn tasks(root: &Path, live: &dyn Live) -> Result<Answer, String> {
    let srcs = task_sources(root)?;
    let names = task_names(&srcs);
    let name_of = re(r#"name:\s*(?:"([^"]+)"|([\w:]+))"#);
    let mut by_name: BTreeMap<String, Entry> = BTreeMap::new();
    for s in &srcs {
        for block in task_rows(&s.text) {
            let Some(c) = name_of.captures(block) else {
                continue;
            };
            let name = c.get(1).map_or_else(
                || task_name(&c[2], &s.text, &names),
                |lit| lit.as_str().to_string(),
            );
            let entry = by_name
                .entry(name.clone())
                .or_insert_with(|| Entry::new(name));
            entry.add("declared in", &s.rel);
            let causes = causes_of(block);
            for cause in if causes.is_empty() {
                vec!["nothing declared".to_string()]
            } else {
                causes
            } {
                entry.add("woken by", cause);
            }
        }
    }
    let running = match live.tasks() {
        Ok(hosted) => {
            for name in hosted {
                by_name
                    .entry(name.clone())
                    .or_insert_with(|| Entry::new(name))
                    .add("seen in", "the running scheduler");
            }
            Running::Answered
        }
        Err(why) => Running::Unreachable(why),
    };
    Ok(Answer {
        kind: Kind::Tasks,
        entries: by_name.into_values().collect(),
        running,
    })
}

/// `{x}` in a format string is any one level, as a topic family writes it.
fn family_of(topic: &str) -> String {
    spira_pub::topics::family(&re(r"\{[^}]*\}").replace_all(topic, "+"))
}

/// Topic names a file's code gives: published directly, or held as a topic constant or binding.
fn topic_literals(text: &str) -> Vec<String> {
    let patterns = [
        r#"\.publish\(\s*(?:spira_pub::)?(?:topics::)?Class::\w+,\s*&?(?:format!\(\s*)?"([^"]+)""#,
        r#"const \w*TOPIC\w*:\s*&str\s*=\s*"([^"]+)""#,
        r#"let topic\s*=\s*&?(?:format!\(\s*)?"([^"]+)""#,
    ];
    patterns
        .iter()
        .flat_map(|p| {
            re(p)
                .captures_iter(text)
                .map(|c| c[1].to_string())
                .collect::<Vec<_>>()
        })
        .filter(|t| t.contains('/'))
        .collect()
}

/// Families the code publishes, each with its publishers, and the filters the code subscribes with.
type Filters = Vec<(String, String)>;

fn code_topics(root: &Path) -> Result<(BTreeMap<String, Entry>, Filters), String> {
    let client = re(r#"Publisher::(?:new|from_config)\(\s*&?(?:format!\(\s*)?"([^"]+)""#);
    let subscribe = re(r#"spira-sub add\s+(?:'([^']+)'|"([^"]+)"|([^\s'"`\\]+))"#);
    let (mut by_family, mut filters) = (BTreeMap::new(), Vec::new());
    for s in sources(root, &["rs", "sh", "rune"])? {
        let clients: Vec<String> = client
            .captures_iter(&s.text)
            .map(|c| c[1].to_string())
            .collect();
        for topic in topic_literals(&s.text) {
            let family = family_of(&topic);
            let entry: &mut Entry = by_family
                .entry(family.clone())
                .or_insert_with(|| Entry::new(family));
            entry.add("declared in", &s.rel);
            for name in if clients.is_empty() {
                vec![format!("{} (no client name in it)", s.rel)]
            } else {
                clients.clone()
            } {
                entry.add("publisher", name);
            }
        }
        for c in subscribe.captures_iter(&s.text) {
            let filter = c
                .get(1)
                .or(c.get(2))
                .or(c.get(3))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            filters.push((format!("{} (code)", s.rel), filter));
        }
    }
    Ok((by_family, filters))
}

pub fn topics(root: &Path, live: &dyn Live) -> Result<Answer, String> {
    let (mut by_family, mut filters) = code_topics(root)?;
    let mut unreachable = None;
    match live.topic_record() {
        Ok(record) => {
            for f in record {
                let entry = by_family
                    .entry(f.family.clone())
                    .or_insert_with(|| Entry::new(f.family));
                entry.add("seen in", "the store's topic record");
                for r in f.resident {
                    entry.add("publisher", format!("{r} (resident)"));
                }
            }
        }
        Err(why) => unreachable = Some(why),
    }
    match live.subscriptions() {
        Ok(held) => filters.extend(
            held.into_iter()
                .map(|(who, filter)| (format!("{who} (running)"), filter)),
        ),
        Err(why) => unreachable = unreachable.or(Some(why)),
    }
    for (family, entry) in by_family.iter_mut() {
        for (who, filter) in &filters {
            if spira_pub::topics::filter_is_well_formed(filter)
                && spira_pub::topics::filter_meets_family(filter, family)
            {
                entry.add("subscriber", format!("{who} on {filter}"));
            }
        }
    }
    let running = unreachable.map_or(Running::Answered, Running::Unreachable);
    Ok(Answer {
        kind: Kind::Topics,
        entries: by_family.into_values().collect(),
        running,
    })
}

fn tools(root: &Path) -> Result<BTreeMap<String, Vec<String>>, String> {
    let package = re(r#"(?m)^name\s*=\s*"([^"]+)""#);
    let mut tools = BTreeMap::new();
    for dir in std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
    {
        let Ok(manifest) = std::fs::read_to_string(dir.join("Cargo.toml")) else {
            continue;
        };
        let mut names: Vec<String> = package
            .captures_iter(&manifest)
            .map(|c| c[1].to_string())
            .collect();
        names.dedup();
        tools.insert(
            dir.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string(),
            names,
        );
    }
    Ok(tools)
}

pub fn verbs(root: &Path) -> Result<Vec<Entry>, String> {
    let mut by_name: BTreeMap<String, Entry> = BTreeMap::new();
    let declared = re(r#"(?:\bverb:\s*|\blane\(\s*)"([a-z][a-z0-9-]*)""#);
    for (dir, names) in tools(root)? {
        let Ok(srcs) = sources(&root.join(&dir).join("src"), &["rs"]) else {
            continue;
        };
        for s in srcs {
            let manual = s.rel.ends_with("help.rs");
            if !manual && !s.text.contains("usage") {
                continue;
            }
            for tool in &names {
                let usage = re(&format!(
                    r#"(?m)^\s*"?(?:usage:\s+)?{}\s+([a-z][a-z0-9-]*)(?:\s|$)"#,
                    regex::escape(tool)
                ));
                let mut verbs: Vec<String> = usage
                    .captures_iter(&s.text)
                    .map(|c| c[1].to_string())
                    .collect();
                if manual {
                    verbs.extend(declared.captures_iter(&s.text).map(|c| c[1].to_string()));
                }
                for verb in verbs {
                    let name = format!("{tool} {verb}");
                    by_name
                        .entry(name.clone())
                        .or_insert_with(|| Entry::new(name))
                        .add("declared in", format!("{dir}/src/{}", s.rel));
                }
            }
        }
    }
    Ok(by_name.into_values().collect())
}

pub fn keys(root: &Path) -> Result<Vec<Entry>, String> {
    let mut all = BTreeMap::new();
    for dir in ["spira/conf.d", "spira/conf.toml.d"] {
        if root.join(dir).is_dir() {
            all.extend(spira_config::registry::load(&root.join(dir))?);
        }
    }
    Ok(all
        .into_values()
        .map(|k| {
            let mut e = Entry::new(&k.name);
            e.add("type", k.ty);
            e.add("group", k.group);
            e.add("doc", k.doc);
            e
        })
        .collect())
}

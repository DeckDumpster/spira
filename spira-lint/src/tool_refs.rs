//! Which tools, verbs, skills and paths a text names, and whether a tree or release has them.
//! Pure: the caller supplies the lookup. `persona-prompt-refs` asks it of the tree, `rule audit` of a release.

use spira_config::claude_channel::RELEASE_MARKETPLACE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRef {
    pub tool: String,
    pub verb: Option<String>,
    /// A bare name (`queue open-batch`) is checked only when it resolves; a script name
    /// (`bead.sh drop`) is checked even when it does not, because naming it is the claim.
    pub script: bool,
}

const EDGE: &[char] = &['`', '\'', '"', '(', ')', ',', ';', ':', '.', '[', ']'];

fn clean(tok: &str) -> &str {
    tok.trim_start_matches(|c| c != '.' && EDGE.contains(&c))
        .trim_end_matches(EDGE)
}

pub(crate) fn is_verb(tok: &str) -> bool {
    let mut c = tok.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase())
        && tok
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !tok.ends_with("ed")
        && !is_third_person(tok)
}

/// `reads`, `exits`, `reopens`: prose after a script name, not a dispatch word (`status` is one).
fn is_third_person(tok: &str) -> bool {
    tok.ends_with('s') && !tok.ends_with("ss") && !tok.ends_with("us") && tok.len() > 3
}

fn is_script(tok: &str) -> bool {
    tok.ends_with(".sh") && tok.len() > 3 && !tok.contains(['<', '>', '*', '{', '}', '$', '|'])
}

pub fn base(tool: &str) -> &str {
    tool.rsplit('/').next().unwrap_or(tool)
}

pub fn extract_refs(text: &str) -> Vec<ToolRef> {
    let mut out: Vec<ToolRef> = Vec::new();
    let mut push = |r: ToolRef| {
        if !out.contains(&r) {
            out.push(r);
        }
    };
    let toks: Vec<&str> = text.split_whitespace().collect();
    for (i, raw) in toks.iter().enumerate() {
        let t = clean(raw);
        if is_script(t) {
            let verb = toks
                .get(i + 1)
                .map(|n| clean(n))
                .filter(|n| is_verb(n) && !n.ends_with(".sh"));
            let verb = verb.filter(|_| !raw.ends_with(['.', ',', ';', ':']));
            push(ToolRef {
                tool: t.to_string(),
                verb: verb.map(str::to_string),
                script: true,
            });
        }
    }
    for (n, span) in text.split('`').enumerate() {
        if n % 2 == 0 {
            continue;
        }
        let w: Vec<&str> = span.split_whitespace().collect();
        if let [tool, verb, ..] = w[..] {
            if is_verb(tool) && is_verb(verb) {
                push(ToolRef {
                    tool: tool.to_string(),
                    verb: Some(verb.to_string()),
                    script: false,
                });
            }
        }
    }
    out
}

/// `lookup(name)` is the content of the named tool in the activated release, `None` if the
/// release has no such file.
pub fn missing_refs(refs: &[ToolRef], lookup: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut out = Vec::new();
    for r in refs {
        let name = base(&r.tool);
        match lookup(name) {
            None if r.script => out.push(r.tool.clone()),
            None => {}
            Some(content) => {
                if let Some(v) = &r.verb {
                    if !names_verb(&content, name, v) {
                        out.push(format!("{} {}", r.tool, v));
                    }
                }
            }
        }
    }
    out
}

/// A verb is implemented where the tool's own text pairs it with the tool's name or quotes
/// it as a dispatch word; a bare mention in prose does not count.
fn names_verb(content: &str, tool: &str, verb: &str) -> bool {
    if !tool.ends_with(".sh") {
        return content
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .any(|w| w == verb);
    }
    content.contains(&format!("{tool} {verb}"))
        || content.contains(&format!("\"{verb}\""))
        || content.contains(&format!("\n    {verb})"))
        || content.contains(&format!("\n  {verb})"))
        || content.contains(&format!("|{verb})"))
        || content.contains(&format!("{verb}|"))
}

/// The names a line cites as skills: a backticked word followed directly by the word `skill`,
/// the one way a prompt names one. `next` is the following line, where a wrapped one puts the word.
pub fn skill_refs<'a>(line: &'a str, next: Option<&str>) -> Vec<&'a str> {
    let spans: Vec<&str> = line.split('`').collect();
    let mut out = Vec::new();
    for i in (1..spans.len().saturating_sub(1)).step_by(2) {
        let (name, after) = (spans[i], spans[i + 1]);
        let wrapped = i + 2 == spans.len() && after.trim().is_empty();
        let word = if wrapped {
            next.map(str::trim_start)
        } else {
            after.strip_prefix(char::is_whitespace).map(str::trim_start)
        };
        let follows = word
            .and_then(|w| w.strip_prefix("skill"))
            .is_some_and(|a| !a.starts_with(|c: char| c.is_alphanumeric() || c == '-'));
        if follows && !name.is_empty() && !name.contains(char::is_whitespace) {
            out.push(name);
        }
    }
    out
}

/// The release-relative manifest of the plugins a release installs.
pub fn marketplace_path() -> String {
    format!("{RELEASE_MARKETPLACE}/.claude-plugin/marketplace.json")
}

/// The plugins the marketplace lists; none when there is no marketplace.
pub fn listed_plugins(marketplace: Option<&str>) -> Result<Vec<String>, String> {
    let Some(text) = marketplace else {
        return Ok(Vec::new());
    };
    let refused = |why: String| format!("{}: {why}", marketplace_path());
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| refused(e.to_string()))?;
    value["plugins"]
        .as_array()
        .ok_or_else(|| refused("no `plugins` list".to_string()))?
        .iter()
        .map(|p| {
            p["name"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| refused("a plugin with no `name`".to_string()))
        })
        .collect()
}

/// A skill ships when a listed plugin holds its `SKILL.md`; `exists` answers for a path
/// relative to the release root.
pub fn skill_ships(name: &str, plugins: &[String], exists: impl Fn(&str) -> bool) -> bool {
    plugins
        .iter()
        .any(|p| exists(&format!("{RELEASE_MARKETPLACE}/{p}/skills/{name}/SKILL.md")))
}

const COCKPIT: &str = "{{COCKPIT}}/";
const SPIRA_HOME: &str = "{{SPIRA_HOME}}/";
const BIN_PREFIX: &str = "../bin/";

fn placeholder_tokens(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for prefix in [COCKPIT, SPIRA_HOME] {
        let mut rest = line;
        while let Some(at) = rest.find(prefix) {
            let tail = &rest[at..];
            let end = tail
                .find(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '|' | ')'))
                .unwrap_or(tail.len());
            out.push(tail[..end].trim_end_matches(['.', ',', ';', ':']));
            rest = &tail[end.max(prefix.len())..];
        }
    }
    out
}

/// Resolves a placeholder-rooted path against a release tree: `{{COCKPIT}}/x` is `cockpit/x`,
/// `{{SPIRA_HOME}}/../bin/x` a shipped bin, `{{SPIRA_HOME}}/x` is `spira/x`. `exists` answers
/// for a path relative to the release root.
pub fn placeholder_resolver<'a>(
    exists: impl Fn(&str) -> bool + 'a,
    bins: &'a std::collections::BTreeSet<String>,
) -> impl Fn(&str) -> bool + 'a {
    move |token: &str| {
        if let Some(rel) = token.strip_prefix(COCKPIT) {
            return exists(&format!("cockpit/{rel}"));
        }
        let Some(rel) = token.strip_prefix(SPIRA_HOME) else {
            return false;
        };
        match rel.strip_prefix(BIN_PREFIX) {
            Some(name) => bins.contains(name),
            None => exists(&format!("spira/{rel}")),
        }
    }
}

pub const SKILL_TOKEN: &str = "skill ";

/// What a persona prompt names that the release does not have, as (1-based line, token).
pub fn prompt_misses(
    text: &str,
    resolve_path: &dyn Fn(&str) -> bool,
    lookup: &dyn Fn(&str) -> Option<String>,
    ships: &dyn Fn(&str) -> bool,
) -> Vec<(usize, String)> {
    prompt_misses_with(
        text,
        resolve_path,
        &|refs| missing_refs(refs, lookup),
        ships,
    )
}

/// [`prompt_misses`] with the caller's own judgement of the tool refs on a line. An unshipped
/// skill is the token `skill <name>`.
pub fn prompt_misses_with(
    text: &str,
    resolve_path: &dyn Fn(&str) -> bool,
    missing: &dyn Fn(&[ToolRef]) -> Vec<String>,
    ships: &dyn Fn(&str) -> bool,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut lines = text.lines().enumerate().peekable();
    while let Some((i, line)) = lines.next() {
        let mut miss: Vec<String> = placeholder_tokens(line)
            .into_iter()
            .filter(|t| !resolve_path(t))
            .map(str::to_string)
            .collect();
        miss.extend(missing(
            &extract_refs(line)
                .into_iter()
                .filter(|r| !r.tool.starts_with("{{"))
                .collect::<Vec<_>>(),
        ));
        miss.extend(
            skill_refs(line, lines.peek().map(|(_, next)| *next))
                .into_iter()
                .filter(|name| !ships(name))
                .map(|name| format!("{SKILL_TOKEN}{name}")),
        );
        out.extend(miss.into_iter().map(|t| (i + 1, t)));
    }
    out
}

/// The binary a shim's `exec -a "$0" <bin>` line names.
pub fn shim_target(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("exec -a \"$0\" "))
        .and_then(|r| r.split_whitespace().next())
}

/// A shim script's verbs live in the binary it execs, so its text is read together with that
/// binary's: `exec -a "$0" <bin>` appends what `lookup(<bin>)` returns.
pub fn follow_shim(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    match shim_target(text).and_then(lookup) {
        Some(bin) => format!("{text}\n{bin}"),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-safety-fences-37
    #[test_id(t5f485g)]
    #[test]
    fn only_a_backticked_name_followed_by_the_word_skill_is_a_skill_reference() {
        assert_eq!(
            skill_refs("use the `x` skill, or the `wiki-lint` skill.", None),
            ["x", "wiki-lint"]
        );
        assert_eq!(skill_refs("the `x`", Some("  skill, then")), ["x"]);
        assert!(skill_refs("the `x`", Some("")).is_empty());
        assert!(skill_refs("the `x`,", Some("skill")).is_empty());
        for not_one in [
            "run `x` now",
            "the `x` skills",
            "the `x` skill-like thing",
            "the `x`, skill",
            "the x skill",
            "`queue submit` skill",
            "python3 {{WIKI_DIR}}/.claude/skills/x/y.py",
            "```skill",
        ] {
            assert!(skill_refs(not_one, None).is_empty(), "{not_one}");
        }
    }
}

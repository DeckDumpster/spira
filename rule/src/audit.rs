//! The statute audit: which tools and verbs does each statute name, and does the activated
//! release have them. Pure — the caller supplies the lookup that reads the release.

use spira_lint::tool_refs;
pub use spira_lint::tool_refs::{extract_refs, follow_shim, missing_refs, ToolRef};
use std::collections::BTreeMap;
use tool_refs::base;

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

/// What a persona prompt names that the release does not have, as `runes/<name>:<line>: <token>`.
pub fn prompt_findings(
    name: &str,
    text: &str,
    resolve_path: &dyn Fn(&str) -> bool,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    tool_refs::prompt_misses(text, resolve_path, lookup)
        .into_iter()
        .map(|(line, token)| format!("runes/{name}:{line}: {token}"))
        .collect()
}

pub fn audit(
    memories: &BTreeMap<String, serde_json::Value>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<Finding> {
    memories
        .iter()
        .filter(|(k, _)| k.starts_with("law-"))
        .filter_map(|(k, v)| v.as_str().map(|t| (k, t)))
        .filter_map(|(k, t)| {
            let missing = missing_refs(&extract_refs(t), lookup);
            (!missing.is_empty()).then(|| Finding {
                slug: k.clone(),
                missing,
            })
        })
        .collect()
}

pub fn finding_title(f: &Finding) -> String {
    if f.slug.starts_with("runes/") {
        return format!(
            "Persona prompt {} names a tool or path that does not exist: {}",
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

/// The activated release as `audit --file` reads it: `SPIRA_HOME`, its parent, then the parent's
/// `bin/` and `model-bin/`, the first regular file of that name.
pub fn release_lookup(home: &str) -> impl Fn(&str) -> Option<String> {
    let home = std::path::Path::new(home);
    let root = home
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let dirs = [
        home.to_path_buf(),
        root.clone(),
        root.join("bin"),
        root.join("model-bin"),
    ];
    let read = move |name: &str| {
        dirs.iter()
            .map(|d| d.join(name))
            .find(|p| p.is_file())
            .map(|p| String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned())
    };
    move |name: &str| read(name).map(|text| follow_shim(&text, &read))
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
    if title.starts_with("Persona prompt ") {
        return format!("{title}\n\nThe prompt names the above and the activated release has no such tool or path. Amend the prompt to name what exists.\n");
    }
    format!("{title}\n\nThe statute names the above and the activated release has no such tool or verb. Build it, or amend the statute to name what exists (rule.sh enact with --tool).\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(name: &str) -> Option<String> {
        match name {
            "bead.sh" => Some("#   bead.sh file \"<title>\"\n#   bead.sh lint".to_string()),
            "queue" => Some("open-batch status".to_string()),
            _ => None,
        }
    }

    #[test_id(tgdcjox)]
    #[test]
    fn a_verb_the_script_names_passes() {
        let r = extract_refs("run bead.sh file \"title\" for it");
        assert!(missing_refs(&r, &release).is_empty());
    }

    #[test_id(tki9opp)]
    #[test]
    fn an_unresolved_bare_tool_is_not_ours_to_judge() {
        let r = extract_refs("run `cargo build` first");
        assert!(missing_refs(&r, &release).is_empty());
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
        let f = audit(&m, &release);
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
        let shipped = |n: &str| {
            (n == "statute-check").then(|| "usage: statute-check hook [opts]".to_string())
        };
        assert!(audit(&m, &shipped).is_empty());
        let other_verb =
            |n: &str| (n == "statute-check").then(|| "usage: statute-check [opts]".to_string());
        assert_eq!(
            audit(&m, &other_verb).len(),
            1,
            "positive control: a verb the binary lacks is a finding"
        );
    }

    #[test_id(te46isn)]
    #[test]
    fn a_missing_cockpit_path_is_found_on_its_line() {
        let none = |_: &str| false;
        assert_eq!(
            prompt_findings("x.md", "ok\n{{COCKPIT}}/no-such.sh", &none, &release),
            vec!["runes/x.md:2: {{COCKPIT}}/no-such.sh".to_string()]
        );
    }

    #[test_id(tk1i8b6)]
    #[test]
    fn a_shipped_bin_behind_spira_home_is_clean() {
        let bins: std::collections::BTreeSet<String> = ["reply".to_string()].into();
        let root = std::path::Path::new("no-such-root");
        let r = placeholder_resolver(root, &bins);
        assert!(prompt_findings("x.md", "{{SPIRA_HOME}}/../bin/reply x", &r, &release).is_empty());
        assert_eq!(
            prompt_findings("x.md", "{{SPIRA_HOME}}/../bin/gone x", &r, &release).len(),
            1
        );
    }

    #[test_id(t911bgq)]
    #[test]
    fn a_shim_is_judged_by_the_binary_it_execs() {
        let shim = |n: &str| match n {
            "t.sh" => Some("exec -a \"$0\" tbin --home x \"$@\"".to_string()),
            "tbin" => Some("\"ideas\" => run".to_string()),
            _ => None,
        };
        let look = |n: &str| shim(n).map(|t| follow_shim(&t, &shim));
        assert!(prompt_findings("x.md", "see t.sh ideas", &|_| false, &look).is_empty());
        assert_eq!(
            prompt_findings("x.md", "see t.sh gone", &|_| false, &look).len(),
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
            prompt_findings("x.md", "run gone.sh now", &none, &release),
            vec!["runes/x.md:1: gone.sh".to_string()]
        );
    }

    #[test_id(tlz1dbe)]
    #[test]
    fn a_placeholder_rooted_script_is_not_judged_by_base_name() {
        let present = |t: &str| t == "{{COCKPIT}}/tmux-env.sh";
        assert!(prompt_findings("x.md", "{{COCKPIT}}/tmux-env.sh", &present, &release).is_empty());
    }
}

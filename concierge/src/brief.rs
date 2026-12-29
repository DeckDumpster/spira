//! The session's system prompt: the persona's text with its places filled in, then the statutes.

use std::path::PathBuf;

use crate::{call, stop, var, Said, Site};

/// The mark of a statute given in full, where the index only names it.
const IN_FULL: &str = "## law-";

fn rune(args: &[&str]) -> Option<String> {
    let mut all = vec!["rune"];
    all.extend_from_slice(args);
    let o = spira_config::bounded::bounded_for("spira-config", "30s")
        .args(all)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output()
        .ok()?;
    let said = String::from_utf8_lossy(&o.stdout).trim_end().to_string();
    (!said.is_empty()).then_some(said)
}

/// `spira-config` has said why on stderr when this refuses.
pub fn persona_model(s: &Site) -> Said<String> {
    rune(&["model", &s.rune]).ok_or_else(|| stop(1, format!("no model for persona {}", s.rune)))
}

fn statutes(s: &Site, release: &str, core: &str) -> Said<String> {
    let prefixes = rune(&["get", &s.rune, "RUNE_MEMORY_PREFIXES", "law-"]);
    let prefixes = prefixes.unwrap_or_else(|| "law-".into());
    let home = s.home.display().to_string();
    let o = spira_config::bounded::bounded_for("rule", "120s")
        .args(["--home", &home, "render-memories", &prefixes, "", core])
        // It names itself in what it renders, and the session outlives this release.
        .env(spira_config::REPO_ENV, release)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output();
    let text = match o {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim_end().to_string(),
        _ => String::new(),
    };
    if !text.is_empty() {
        return Ok(text);
    }
    // No text is a book out of reach or an empty one, which call for opposite repairs.
    let why = match call("spira-lc", &["content", "memories", "--json"], 60) {
        Ok(o) if o.status.success() => format!(
            "the statute book rendered empty — refusing to start without it\n  check: {release}/rule.sh list"
        ),
        Ok(o) => format!(
            "cannot reach the statute book: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => format!("cannot reach the statute book: spira-lc: {e}"),
    };
    Err(stop(1, why))
}

/// Writes the prompt and says where. One that lacks something is refused: a session started on it
/// looks like any other until it breaks a statute it was never given.
pub fn compose(s: &Site) -> Said<PathBuf> {
    let release = s.released()?;
    let md = s.home.join("runes").join(format!("{}.md", s.rune));
    let persona = std::fs::read_to_string(&md)
        .map_err(|_| stop(1, format!("no brief at {}", md.display())))?;
    // The persona's own, and those this installation alone has.
    let core: Vec<String> = [
        rune(&["get", &s.rune, "RUNE_STATUTE_CORE", ""]),
        var("SPIRA_STATUTE_CORE_LOCAL"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let statutes = statutes(s, release, &core.join(","))?;
    let count = statutes.lines().filter(|l| l.starts_with("## ")).count();
    let wiki = match s.wiki {
        true => " It is the brain wiki — read its `CLAUDE.md` first; it governs over anything here that disagrees. Brain carries no copy of the harness.",
        false => "",
    };
    let filled = [
        ("{{CWD}}", s.cwd.clone()),
        ("{{SPIRA_HOME}}", format!("{release}/spira")),
        ("{{COCKPIT}}", var("SPIRA_COCKPIT").unwrap_or_default()),
        ("{{ASK}}", "mail".into()),
        ("{{RULE}}", format!("{release}/rule.sh")),
        ("{{DB}}", var("SPIRA_DB").unwrap_or_default()),
        ("{{STATUTE_COUNT}}", count.to_string()),
        ("{{DEADLINE}}", String::new()),
        ("{{BEAD}}", "bead.sh".into()),
        ("{{WIKI_CLAUSE}}", wiki.into()),
    ]
    .iter()
    .fold(persona, |text, (name, value)| text.replace(name, value));
    let whole = format!("{filled}\n# Memories in force\n\n{statutes}\n");
    if !core.is_empty() && !whole.lines().any(|l| l.starts_with(IN_FULL)) {
        return Err(stop(1, format!(
            "a core statute (RUNE_STATUTE_CORE or SPIRA_STATUTE_CORE_LOCAL) is declared but no statute rendered in full\n  every slug in it was demoted to the index — check them against:\n  {release}/rule.sh list"
        )));
    }
    let left = unfilled(&whole);
    if !left.is_empty() {
        return Err(stop(
            1,
            format!(
                "brief still holds unsubstituted placeholders — refusing to start:\n  {}",
                left.join("\n  ")
            ),
        ));
    }
    let out = s.run.join("concierge-brief.md");
    std::fs::write(&out, whole).map_err(|e| stop(1, format!("{}: {e}", out.display())))?;
    Ok(out)
}

fn unfilled(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .split("{{")
        .skip(1)
        .filter_map(|rest| rest.split_once("}}"))
        .map(|(name, _)| name)
        .filter(|n| n.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
        .map(|n| format!("{{{{{n}}}}}"))
        .collect();
    out.sort();
    out.dedup();
    out
}

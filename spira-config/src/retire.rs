//! `spira-config retire`: the changes the rules require when a config key or a scheduler task
//! goes away. The protocol is written once, in `release/DESIGN.md` ("Retiring a key or a task").

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub const DELTA: &str = "spira/config-delta.toml";
pub const FIXTURE: &str = "spira/testlib/complete.toml";
pub const REGISTRY_DIRS: [&str; 2] = ["spira/conf.d", "spira/conf.toml.d"];
const RETIRED: &str = "spira-config/src/retired_keys.rs";
const RETIRED_CONST: &str = "pub const RETIRED_SPIRA_KEYS";
const TASK_MODES: &str = "spira/conf.d/SPIRA_TASK_MODES";

/// What a retirement changed, and what it leaves to the builder.
#[derive(Debug, Default)]
pub struct Report {
    pub changed: Vec<String>,
    pub left: Vec<String>,
}

impl Report {
    pub fn render(&self) -> String {
        let mut out = String::new();
        for c in &self.changed {
            out.push_str(&format!("changed: {c}\n"));
        }
        for l in &self.left {
            out.push_str(&format!("left to you: {l}\n"));
        }
        out
    }
}

fn read(root: &Path, rel: &str) -> Result<String, String> {
    fs::read_to_string(root.join(rel)).map_err(|e| format!("{rel}: {e}"))
}

fn write(root: &Path, rel: &str, text: &str) -> Result<(), String> {
    fs::write(root.join(rel), text).map_err(|e| format!("{rel}: {e}"))
}

fn fragment_path(bead: &str) -> Result<String, String> {
    if bead.is_empty()
        || bead.starts_with('.')
        || !bead
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!("{bead:?} is not a bead id"));
    }
    Ok(format!("spira/config-delta.d/{bead}.toml"))
}

/// Adds `entry` to `list` in the bead's fragment, refusing one the merged delta already lists.
fn fragment_list(
    root: &Path,
    bead: &str,
    list: &str,
    entry: &str,
) -> Result<(String, String), String> {
    let frag = fragment_path(bead)?;
    let merged = crate::delta::delta_text(&root.join("spira"))?.unwrap_or_default();
    let merged: toml::Value = merged
        .parse()
        .map_err(|e: toml::de::Error| format!("{DELTA}: {e}"))?;
    if merged
        .get(list)
        .and_then(|v| v.as_array())
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(entry)))
    {
        return Err(format!(
            "the config delta already lists {entry} under {list}"
        ));
    }
    let text = fs::read_to_string(root.join(&frag)).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| format!("{frag}: {e}"))?;
    let item = doc
        .entry(list)
        .or_insert(toml_edit::value(toml_edit::Array::new()));
    item.as_array_mut()
        .ok_or_else(|| format!("{frag}: {list} is not a list"))?
        .push(entry);
    Ok((frag, doc.to_string()))
}

fn write_fragment(root: &Path, frag: &str, text: &str) -> Result<(), String> {
    fs::create_dir_all(root.join("spira/config-delta.d"))
        .map_err(|e| format!("spira/config-delta.d: {e}"))?;
    write(root, frag, text)
}

/// The `spira.toml` field a registry directory entry declares; `None` for any other file.
pub fn key_field(file_name: &str) -> Option<String> {
    file_name
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        .then(|| crate::registry::field_of(file_name))
}

/// The registry file under `root` that declares `field`.
fn registry_file(root: &Path, field: &str) -> Option<String> {
    REGISTRY_DIRS.iter().find_map(|d| {
        fs::read_dir(root.join(d)).ok()?.flatten().find_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (key_field(&n).as_deref() == Some(field)).then(|| format!("{d}/{n}"))
        })
    })
}

/// The `[start, close)` of the retired-key list's entries in `text`.
fn retired_span(text: &str) -> Result<(usize, usize), String> {
    let start = text
        .find(RETIRED_CONST)
        .ok_or_else(|| format!("{RETIRED}: no `{RETIRED_CONST}`"))?;
    let close = start
        + text[start..]
            .find("\n];")
            .ok_or_else(|| format!("{RETIRED}: no `];` line closes `{RETIRED_CONST}`"))?
        + 1;
    Ok((start, close))
}

/// The keys the tree's retired list names.
pub fn retired_fields(root: &Path) -> Result<BTreeSet<String>, String> {
    let text = read(root, RETIRED)?;
    let (start, close) = retired_span(&text)?;
    Ok(text[start..close]
        .lines()
        .filter_map(|l| {
            l.trim_start()
                .strip_prefix("RetiredKey { key: \"")?
                .split_once('"')
                .map(|(k, _)| k.to_string())
        })
        .collect())
}

/// Deletes the fixture lines of retired keys the tree no longer registers and `gone` says have left
/// every other reader. The text is cut at the parsed entry's span, so the comments around it stay.
pub fn sweep_fixture(
    root: &Path,
    keep: Option<&str>,
    gone: &dyn Fn(&str) -> Result<bool, String>,
) -> Result<Report, String> {
    let retired = retired_fields(root)?;
    let text = read(root, FIXTURE)?;
    let doc = toml_edit::ImDocument::parse(text.as_str()).map_err(|e| format!("{FIXTURE}: {e}"))?;
    let spira = doc
        .get("spira")
        .and_then(|i| i.as_table())
        .ok_or_else(|| format!("{FIXTURE}: no [spira] table"))?;
    let mut dead = Vec::new();
    let mut rep = Report::default();
    for (field, _) in spira.iter() {
        if !retired.contains(field) || keep == Some(field) || registry_file(root, field).is_some() {
            continue;
        }
        match gone(field) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(e) => {
                rep.left.push(format!("no line swept from {FIXTURE}: {e}; the next retire, or `spira-config retire --sweep`, sweeps once it can be read"));
                return Ok(rep);
            }
        }
        let (key, item) = spira
            .get_key_value(field)
            .ok_or_else(|| format!("{FIXTURE}: {field} vanished"))?;
        let (Some(key), Some(value)) = (key.span(), item.span()) else {
            return Err(format!("{FIXTURE}: {field} has no position"));
        };
        let from = text[..key.start].rfind('\n').map_or(0, |n| n + 1);
        let to = text[value.end..]
            .find('\n')
            .map_or(text.len(), |n| value.end + n + 1);
        dead.push((from, to));
        rep.changed.push(format!("{FIXTURE}: {field} line deleted"));
    }
    if dead.is_empty() {
        return Ok(rep);
    }
    dead.sort_unstable();
    let mut edited = text.clone();
    for (from, to) in dead.into_iter().rev() {
        edited.replace_range(from..to, "");
    }
    write(root, FIXTURE, &edited)?;
    Ok(rep)
}

/// Adds the sweep to a retirement already made, which a failed sweep does not undo.
fn sweep_after(
    rep: &mut Report,
    root: &Path,
    keep: Option<&str>,
    gone: &dyn Fn(&str) -> Result<bool, String>,
) {
    if !root.join(FIXTURE).exists() {
        return;
    }
    match sweep_fixture(root, keep, gone) {
        Ok(swept) => {
            rep.changed.extend(swept.changed);
            rep.left.extend(swept.left);
        }
        Err(e) => rep.left.push(format!("no line swept from {FIXTURE}: {e}")),
    }
}

/// The retired-key list with `field` appended before the `];` that closes it.
fn retired_list(root: &Path, field: &str, bead: &str) -> Result<String, String> {
    let text = read(root, RETIRED)?;
    let (start, close) = retired_span(&text)?;
    if text[start..close].contains(&format!("key: \"{field}\",")) {
        return Err(format!(
            "spira.{field} is already retired: {RETIRED} lists it"
        ));
    }
    Ok(format!(
        "{}    RetiredKey {{ key: \"{field}\", bead: \"{bead}\" }},\n{}",
        &text[..close],
        &text[close..]
    ))
}

/// Retires `spira.<field>`: deletes its registry file, names it in the delta's `removed` and lists it as retired.
pub fn retire_key(
    root: &Path,
    dotted: &str,
    bead: &str,
    gone: &dyn Fn(&str) -> Result<bool, String>,
) -> Result<Report, String> {
    let field = dotted
        .strip_prefix("spira.")
        .filter(|f| !f.is_empty() && !f.contains('.'))
        .ok_or_else(|| format!("{dotted:?} is not a spira.<key> path"))?;
    // The list is judged first: a second retirement is "already retired", not an unknown key.
    let list = retired_list(root, field, bead)?;
    let file = registry_file(root, field).ok_or_else(|| {
        format!(
            "no registry file declares {dotted} under {}",
            REGISTRY_DIRS.join(" or ")
        )
    })?;
    let (frag, text) = fragment_list(root, bead, "removed", dotted)?;
    fs::remove_file(root.join(&file)).map_err(|e| format!("{file}: {e}"))?;
    write_fragment(root, &frag, &text)?;
    write(root, RETIRED, &list)?;

    let mut rep = Report::default();
    rep.changed.push(format!("removed {file}"));
    rep.changed
        .push(format!("{frag}: {dotted} added to removed"));
    rep.changed
        .push(format!("{RETIRED}: {field} added to RETIRED_SPIRA_KEYS"));
    sweep_after(&mut rep, root, Some(field), gone);
    rep.left.push(format!(
        "delete the code that reads {dotted} ({}); `spira-lint` names what still does",
        field.to_ascii_uppercase()
    ));
    Ok(rep)
}

/// Retires scheduler task `name`: drops it from the `SPIRA_TASK_MODES` default and names it in `removed_tasks`.
pub fn retire_task(
    root: &Path,
    name: &str,
    bead: &str,
    gone: &dyn Fn(&str) -> Result<bool, String>,
) -> Result<Report, String> {
    let reg = read(root, TASK_MODES)?;
    let at = reg
        .match_indices(&format!("{name}="))
        .map(|(i, _)| i)
        .find(|&i| i > 0 && matches!(reg.as_bytes()[i - 1], b' ' | b'\n' | b'='))
        .ok_or_else(|| format!("{TASK_MODES} registers no task {name:?}"))?;
    let after = reg[at..]
        .find([' ', '\n', '}'])
        .map_or(reg.len(), |n| at + n);
    let (from, to) = match (reg.as_bytes().get(after), reg.as_bytes()[at - 1]) {
        (Some(b' ' | b'\n'), b'\n') => (at, after + 1),
        (Some(b' '), _) => (at, after + 1),
        (_, b' ') => (at - 1, after),
        _ => (at, after),
    };
    let edited = format!("{}{}", &reg[..from], &reg[to..]);
    let (frag, text) = fragment_list(root, bead, "removed_tasks", name)?;
    write(root, TASK_MODES, &edited)?;
    write_fragment(root, &frag, &text)?;

    let mut rep = Report::default();
    rep.changed
        .push(format!("{TASK_MODES}: {name} dropped from the default"));
    rep.changed
        .push(format!("{frag}: {name} added to removed_tasks"));
    sweep_after(&mut rep, root, None, gone);
    rep.left.push(format!("delete the code that registers task {name:?} with the scheduler, and any unit or test that names it"));
    Ok(rep)
}

//! Typed sections built from line-oriented text: registry values into `[spira]`, repo map
//! rows into `[repo.*]`, and a rune file into `[persona.*]`.
//!
//! Rune files ARE shell, with values built from `${VAR:+text}` expansion over `[spira]` keys.
//! Only the forms those files use are expanded (`${NAME:+repl}` and bare `$NAME`).

use std::collections::BTreeMap;

use crate::registry::{self, RegistryKey};
use crate::{LandMode, Lane, Lease, PersonaSection, RepoSection, SpiraSection};

/// Everything that came from the input but had nowhere to go in the schema: a value of the
/// wrong type, a row with an unknown land mode. Never fatal; returned so a caller can show it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConvertWarnings(pub Vec<String>);

impl ConvertWarnings {
    fn push(&mut self, w: impl Into<String>) {
        self.0.push(w.into());
    }
}

fn parse_int(w: &mut ConvertWarnings, key: &str, val: &str, ty: &str) -> Option<toml::Value> {
    let n = if ty == "u32" {
        val.parse::<u32>().map(i64::from).ok()
    } else {
        val.parse::<u64>().ok().and_then(|n| i64::try_from(n).ok())
    };
    if n.is_none() {
        w.push(format!("spira.{key}: not an integer: {val:?}"));
    }
    n.map(toml::Value::Integer)
}

/// `val` as the value of registry key `rk`, or `None` with a warning when it is not one.
fn conf_value(rk: &RegistryKey, val: &str, warnings: &mut ConvertWarnings) -> Option<toml::Value> {
    let f = rk.field.as_str();
    match rk.ty.as_str() {
        "u32" | "u64" => parse_int(warnings, f, val, &rk.ty),
        "bool" => match val {
            "1" => Some(toml::Value::Boolean(true)),
            "0" => Some(toml::Value::Boolean(false)),
            other => {
                warnings.push(format!("spira.{f}: not 0/1: {other:?}"));
                None
            }
        },
        "list" => Some(toml::Value::Array(
            val.split_whitespace()
                .map(|v| toml::Value::String(v.to_string()))
                .collect(),
        )),
        "onoff" | "czar_stage" => {
            let (words, shown) = if rk.ty == "onoff" {
                (["on", "off"], "on/off")
            } else {
                (["shadow", "act"], "shadow/act")
            };
            if words.contains(&val) {
                Some(toml::Value::String(val.to_string()))
            } else {
                warnings.push(format!("spira.{f}: not {shown}: {val:?}"));
                None
            }
        }
        _ => Some(toml::Value::String(val.to_string())),
    }
}

/// `[spira]` from `KEY -> text` pairs, each typed by the registry. A key the registry does
/// not declare is refused rather than dropped.
pub fn typed_section(
    raw: &BTreeMap<String, String>,
    warnings: &mut ConvertWarnings,
    reg: &registry::Registry,
) -> Result<SpiraSection, Vec<String>> {
    let mut s = SpiraSection::default();
    let mut errors = Vec::new();
    for (key, val) in raw {
        let Some(rk) = reg.get(key) else {
            errors.push(format!(
                "unknown key {key}, refused (a typo, or declare the key in spira/conf.d)"
            ));
            continue;
        };
        if let Some(v) = conf_value(rk, val, warnings) {
            s.0.insert(rk.field.clone(), v);
        }
    }
    if errors.is_empty() {
        Ok(s)
    } else {
        Err(errors)
    }
}

fn is_lane_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == ',' || c == '_' || c == '-')
}

fn expand_lane_mode(token: &str) -> Vec<Lane> {
    use Lane::*;
    match token {
        "consume" => vec![Plan],
        "develop" => vec![Plan, Incident, Spike],
        "self" => vec![Plan, Incident, Spike],
        _ => Vec::new(),
    }
}

fn parse_lane_token(tok: &str) -> Option<Lane> {
    Some(match tok {
        "plan" => Lane::Plan,
        "incident" => Lane::Incident,
        "spike" => Lane::Spike,
        _ => return None,
    })
}

/// One parsed `repo-map` row, before its `lanes` shorthand is expanded.
struct RepoRow {
    name: String,
    path: String,
    land: String,
    base: String,
    format: String,
    // The gate column is not carried (sp-quu2w: the tree under test owns its gate; the
    // column is read from repo-map itself for a repository that never adopted `gate.steps`).
    lanes_raw: String,
}

/// Splits one non-comment `repo-map` line into its columns, using the same "is the last
/// field a lane list or the tail of the gate command" heuristic as `lib.sh`'s `repo_field`:
/// a lanes column is empty or matches `^[A-Za-z][A-Za-z0-9,_-]*$`; anything else (spaces,
/// `$`, `/`, `&&`, a bare `|` from a shell pipe) is gate, however many `|` splits it cost.
fn parse_repo_row(line: &str) -> Option<RepoRow> {
    let fields: Vec<&str> = line.split('|').collect();
    let nf = fields.len();
    if nf < 2 {
        return None;
    }
    let name = fields[0].trim();
    if name.is_empty() {
        return None;
    }
    let lanes_idx = if nf >= 7 {
        let t = fields[nf - 1].trim();
        if t.is_empty() || is_lane_ident(t) {
            Some(nf)
        } else {
            None
        }
    } else {
        None
    };
    let base = if nf >= 6 { fields[3].trim() } else { "" };
    let format = if nf >= 6 {
        fields[4].trim()
    } else if nf == 5 {
        fields[3].trim()
    } else {
        ""
    };
    let lanes_raw = lanes_idx
        .map(|li| fields[li - 1].trim().to_string())
        .unwrap_or_default();
    Some(RepoRow {
        name: name.to_string(),
        path: fields
            .get(1)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        land: fields
            .get(2)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        base: base.to_string(),
        format: format.to_string(),
        lanes_raw,
    })
}

/// Expands one row's raw `lanes` column, refusing an unrecognized mode word or lane label
/// instead of dropping it — the value's own source is where an agent that hallucinated a
/// token gets backpressure, not lib.sh's now-narrowed reading of an already-expanded list
/// (law-fail-closed-at-the-source). Empty means "no restriction": every lane.
fn parse_lanes(
    row_name: &str,
    raw: &str,
    mut skipped: Option<&mut ConvertWarnings>,
) -> Result<Vec<Lane>, String> {
    if raw.is_empty() {
        return Ok(expand_lane_mode("self"));
    }
    let expanded = expand_lane_mode(raw);
    if !expanded.is_empty() {
        return Ok(expanded);
    }
    let mut lanes = Vec::new();
    for (i, tok) in raw.split(',').enumerate() {
        let tok = tok.trim();
        if tok.is_empty() {
            continue;
        }
        match (parse_lane_token(tok), skipped.as_deref_mut()) {
            (Some(l), _) => lanes.push(l),
            (None, Some(w)) => w.push(format!(
                "repo.{row_name}.lanes[{i}]: unknown value {tok:?} (written by a newer release?); ignored until a reader needs it"
            )),
            (None, None) => return Err(format!("repo-map: {row_name}: unknown lane {tok:?}")),
        }
    }
    Ok(lanes)
}

/// Parses `repo-map` text into `[repo.<name>]` tables. `Err` names every row whose `lanes`
/// column held an unrecognized mode word or lane label — collected across all rows, not just
/// the first, so a sweep of a bad map fixes every offender in one pass.
pub fn repo_sections(
    text: &str,
    warnings: &mut ConvertWarnings,
) -> Result<BTreeMap<String, RepoSection>, Vec<String>> {
    sections(text, warnings, false)
}

/// Like [`repo_sections`], but a lane value this release does not know is dropped from its
/// row with a warning, so one row never costs the others (or itself) their place in the map.
pub fn repo_sections_lenient(
    text: &str,
    warnings: &mut ConvertWarnings,
) -> BTreeMap<String, RepoSection> {
    sections(text, warnings, true).unwrap_or_default()
}

fn sections(
    text: &str,
    warnings: &mut ConvertWarnings,
    lenient: bool,
) -> Result<BTreeMap<String, RepoSection>, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut errors = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some(row) = parse_repo_row(line) else {
            continue;
        };
        let mode = match row.land.as_str() {
            "push" => LandMode::Push,
            "pr" => LandMode::Pr,
            "hold" => LandMode::Hold,
            "queue" | "queue.forge" => LandMode::QueueForge,
            "queue.local" => LandMode::QueueLocal,
            other => {
                warnings.push(format!(
                    "repo-map: {}: unknown land mode {other:?}",
                    row.name
                ));
                continue;
            }
        };
        let lanes = match parse_lanes(&row.name, &row.lanes_raw, lenient.then_some(&mut *warnings))
        {
            Ok(lanes) => lanes,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        out.insert(
            row.name.clone(),
            RepoSection {
                path: row.path,
                mode,
                base: if row.base.is_empty() {
                    None
                } else {
                    Some(row.base)
                },
                format: if row.format.is_empty() {
                    None
                } else {
                    Some(row.format)
                },
                lanes,
                forge: None,
                gate_mode: None,
                existing_issues: None,
                check_policy: None,
                gate_owned: None,
                round_executor: None,
            },
        );
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// Expands the small subset of shell parameter expansion the rune files actually use:
/// `${NAME:+repl}` (repl, itself expanded, if NAME is set and non-empty; empty otherwise)
/// and bare `$NAME`. Not a shell interpreter — anything else passes through unexpanded.
fn shell_expand(input: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
            if let Some(close) = chars[i..].iter().position(|&c| c == '}') {
                let inner: String = chars[i + 2..i + close].iter().collect();
                if let Some((name, repl)) = inner.split_once(":+") {
                    let set = vars.get(name).map(|v| !v.is_empty()).unwrap_or(false);
                    if set {
                        out.push_str(&shell_expand(repl, vars));
                    }
                } else {
                    out.push_str(vars.get(inner.as_str()).map(String::as_str).unwrap_or(""));
                }
                i += close + 1;
                continue;
            }
        }
        if chars[i] == '$' {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > i + 1 {
                let name: String = chars[i + 1..j].iter().collect();
                out.push_str(vars.get(name.as_str()).map(String::as_str).unwrap_or(""));
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// The `SPIRA_*_LABEL` defaults `conf.sh` derives when `[spira]` does not set them —
/// needed to resolve a rune's `RUNE_LABELS` expression even when the schema (deliberately
/// narrower than `conf.sh`'s full allowlist) carries only some of the label keys.
fn label_defaults() -> BTreeMap<String, String> {
    [
        // literal-ok: mirrors conf.sh's own derived default (this binary cannot source schema.sh)
        ("SPIRA_ASK_LABEL", "needs-operator"),
        // literal-ok: mirrors conf.sh's own derived default; see above
        ("SPIRA_CI_LABEL", "awaiting-ci"),
        ("SPIRA_SPIKE_LABEL", "spike"),
        ("SPIRA_MENDER_LABEL", "mender-failure"),
        ("SPIRA_PLAN_LABEL", "plan"),
        ("SPIRA_INCIDENT_LABEL", "incident"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// Parses one `runes/*.rune` file's `RUNE_KEY=value` lines into `[persona.<name>]`.
/// `spira_vars` is `[spira]`'s own resolved values (e.g. `SPIRA_SCOPE_LABEL`), consulted by
/// [`shell_expand`] before falling back to [`label_defaults`].
pub fn persona_section(
    text: &str,
    spira: &SpiraSection,
    warnings: &mut ConvertWarnings,
) -> (String, PersonaSection) {
    let mut vars = label_defaults();
    for key in ["SPIRA_SCOPE_LABEL", "SPIRA_ASK_LABEL", "SPIRA_CI_LABEL"] {
        if let Some(v) = crate::said(spira.get_str(key)) {
            vars.insert(key.to_string(), v);
        }
    }

    let mut name = String::new();
    let mut model = String::new();
    let mut tools = Vec::new();
    let mut labels_raw = String::new();
    let mut reactive = false;
    let mut uses = Vec::new();
    let mut single_flight = false;
    let mut lease_minutes = None;
    let mut heartbeat_seconds = None;
    let mut system_prompt = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !key.starts_with("RUNE_") {
            continue;
        }
        let mut val = val.trim().to_string();
        if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
            val = val[1..val.len() - 1].to_string();
        }
        let val = shell_expand(&val, &vars);
        match key {
            "RUNE_NAME" => name = val,
            "RUNE_MODEL" => model = val,
            "RUNE_TOOLS" => {
                tools = val
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            "RUNE_LABELS" => labels_raw = val,
            "RUNE_REACTIVE" => reactive = val == "1",
            "RUNE_SINGLE_FLIGHT" => single_flight = val == "1",
            "RUNE_USES" => uses = val.split_whitespace().map(str::to_string).collect(),
            "RUNE_LEASE_MINUTES" => {
                lease_minutes = val.parse().ok().or_else(|| {
                    warnings.push(format!("rune: RUNE_LEASE_MINUTES not an integer: {val:?}"));
                    None
                })
            }
            "RUNE_HEARTBEAT_SECONDS" => {
                heartbeat_seconds = val.parse().ok().or_else(|| {
                    warnings.push(format!(
                        "rune: RUNE_HEARTBEAT_SECONDS not an integer: {val:?}"
                    ));
                    None
                })
            }
            "RUNE_SYSTEM_PROMPT" => {
                system_prompt = match val.as_str() {
                    "append" => Some(crate::SystemPromptMode::Append),
                    "replace" => Some(crate::SystemPromptMode::Replace),
                    other => {
                        warnings.push(format!(
                            "rune: RUNE_SYSTEM_PROMPT not append/replace: {other:?}"
                        ));
                        None
                    }
                }
            }
            _ => {}
        }
    }

    let labels = labels_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let lease = if lease_minutes.is_some() || heartbeat_seconds.is_some() {
        Some(Lease {
            minutes: lease_minutes,
            heartbeat_seconds,
        })
    } else {
        None
    };

    (
        name,
        PersonaSection {
            model,
            tools,
            labels,
            reactive,
            uses,
            single_flight,
            lease,
            system_prompt,
            escalation_model: None,
            sign_ins: None,
            executor: None,
            launch_policy: Default::default(),
            agent: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(td5yo07)]
    #[test]
    fn a_rune_carries_reactive_uses_and_single_flight_into_its_persona_section() {
        let text =
            "RUNE_MODEL=m\nRUNE_REACTIVE=1\nRUNE_SINGLE_FLIGHT=1\nRUNE_USES=\"build-disk cpu\"\n";
        let (_, p) = persona_section(
            text,
            &SpiraSection::default(),
            &mut ConvertWarnings::default(),
        );
        assert!(p.reactive && p.single_flight, "{p:?}");
        assert_eq!(p.uses, ["build-disk", "cpu"]);
        let (_, plain) = persona_section(
            "RUNE_MODEL=m\n",
            &SpiraSection::default(),
            &mut ConvertWarnings::default(),
        );
        assert!(
            !plain.reactive && !plain.single_flight && plain.uses.is_empty(),
            "{plain:?}"
        );
    }

    fn sections(map: &str) -> Result<BTreeMap<String, RepoSection>, Vec<String>> {
        repo_sections(map, &mut ConvertWarnings::default())
    }

    #[test_id(t0lchjp)]
    #[test]
    fn queue_forge_and_queue_local_land_modes_convert() {
        let mut warnings = ConvertWarnings::default();
        let map = "alpha | /tmp/alpha | queue.forge | origin/main | | |\n\
                   beta  | /tmp/beta  | queue.local | local/main  | | |\n";
        let got = repo_sections(map, &mut warnings).unwrap();
        assert!(
            warnings.0.is_empty(),
            "unexpected warnings: {:?}",
            warnings.0
        );
        assert_eq!(got["alpha"].mode, LandMode::QueueForge);
        assert_eq!(got["alpha"].base.as_deref(), Some("origin/main"));
        assert_eq!(got["beta"].mode, LandMode::QueueLocal);
        assert_eq!(got["beta"].base.as_deref(), Some("local/main"));
    }

    // covers: UC-config-store-preflight-12
    #[test_id(tkbgqhc)]
    #[test]
    fn repo_map_rows_parse_exactly_whatever_the_gate_or_the_lanes_column_hold() {
        let map = "\
alpha | /srv/alpha | push | origin/main | | true | consume
beta  | /srv/beta  | queue | origin/dev | | bash a.sh || bash b.sh | develop
gamma | /srv/gamma | pr | origin/main | | true | plan,spike
delta | /srv/delta | push | origin/main | | true |
eps   | srv/eps   | queue | origin/main | | bash a.sh || bash b.sh
";
        let got = sections(map).unwrap();
        assert_eq!(got["alpha"].lanes, vec![Lane::Plan]);
        assert_eq!(
            got["beta"].lanes,
            vec![Lane::Plan, Lane::Incident, Lane::Spike]
        );
        assert_eq!(got["beta"].base.as_deref(), Some("origin/dev"));
        assert_eq!(got["gamma"].lanes, vec![Lane::Plan, Lane::Spike]);
        assert_eq!(
            got["delta"].lanes.len(),
            3,
            "an empty lanes column admits every lane"
        );
        assert_eq!(
            got["eps"].lanes.len(),
            3,
            "a gate with pipes is not mistaken for a lanes column"
        );
        assert_eq!(got["eps"].path, "srv/eps");
    }

    // covers: UC-config-store-preflight-12
    #[test_id(tlbnpjx)]
    #[test]
    fn the_lanes_parser_rejects_an_unknown_mode_or_lane_naming_every_offending_row() {
        assert!(
            sections("ok | /srv/ok | push | origin/main | | true | develop\n").is_ok(),
            "positive control"
        );
        let errs = sections(
            "alpha | /srv/alpha | push | origin/main | | true | fullaccess\n\
             beta | /srv/beta | push | origin/main | | true | plan,bogus-lane\n\
             ok | /srv/ok | push | origin/main | | true | plan\n",
        )
        .unwrap_err();
        assert_eq!(errs.len(), 2, "{errs:?}");
        assert!(
            errs[0].contains("alpha") && errs[0].contains("fullaccess"),
            "{errs:?}"
        );
        assert!(
            errs[1].contains("beta") && errs[1].contains("bogus-lane"),
            "{errs:?}"
        );
    }
}

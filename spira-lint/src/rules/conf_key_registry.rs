//! `conf-key-registry` — every key `spira/conf.sh` accepts survives spira-config's typed
//! `[spira]` section → `export --sh` unchanged. Contract: DESIGN.md.

use spira_config::bounded::Counted as _;
use std::collections::BTreeMap;
use std::process::Command;

use spira_config::convert::{typed_section, ConvertWarnings};
use spira_config::registry::Registry;
use spira_config::{export_sh, SpiraToml};

use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct ConfKeyRegistry;

const NAME: &str = "conf-key-registry";
pub const CONF_SH: &str = "spira/conf.sh";
const BLOCK_OPEN: &str = "SPIRA_CONF_KEYS=\"\n";

/// conf.sh's `SPIRA_CONF_KEYS` allowlist, first occurrence of each key, in order. `None`
/// when the block is missing or unterminated.
pub fn conf_keys(conf_sh: &str) -> Option<Vec<String>> {
    let start = conf_sh.find(BLOCK_OPEN)?;
    let after = &conf_sh[start + BLOCK_OPEN.len()..];
    let end = after.find("\"\n")?;
    let mut seen = std::collections::BTreeSet::new();
    Some(
        after[..end]
            .split_whitespace()
            .map(str::to_string)
            .filter(|k| seen.insert(k.clone()))
            .collect(),
    )
}

/// When conf.sh no longer carries the literal `SPIRA_CONF_KEYS` block in its own text
/// (sp-g3uwp: it is generated from `spira/conf.d/` — one file per key — rather than
/// hand-maintained inline), regenerate `conf-gen.sh`'s output against the tree under lint
/// and read the keys from there instead. This keeps checking the keys actually in force
/// rather than refusing the moment the literal block this rule used to grep is gone by
/// design; `conf.sh` and this fallback both resolve through the identical generator, so
/// they cannot disagree about which keys exist.
fn conf_keys_via_registry(root: &std::path::Path) -> Option<Vec<String>> {
    let conf_gen = root.join("spira/conf-gen.sh");
    let conf_d = root.join("spira/conf.d");
    if !conf_gen.is_file() || !conf_d.is_dir() {
        return None;
    }
    // batch-job: this runs whatever its caller names, as long as that takes
    let status = Command::new("bash")
        .arg(&conf_gen)
        .current_dir(root)
        .counted()
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    let generated = std::fs::read_to_string(root.join("spira/conf.d.keys.generated.sh")).ok()?;
    conf_keys(&generated)
}

/// Keys the schema types as something other than a bare string: (value written into the
/// typed section, value `export --sh` must give back), read off the registry's TYPE.
/// Any other key is a string field, and the key's own name is written and must come back
/// byte-for-byte.
pub fn typed_cases(reg: &Registry) -> BTreeMap<String, (&'static str, &'static str)> {
    reg.keys
        .values()
        .filter_map(|k| {
            let case = match k.ty.as_str() {
                "u32" => ("7", "7"),
                "u64" => ("700", "700"),
                "bool" => ("1", "true"),
                "onoff" => ("on", "on"),
                "czar_stage" => ("shadow", "shadow"),
                "list" => ("alpha beta", "alpha beta"),
                _ => return None,
            };
            Some((k.name.clone(), case))
        })
        .collect()
}

/// conf.sh's own renaming of an `export --sh` line (`spira_toml_read`): the `SPIRA_` prefix
/// is restored unless the bare key is itself a member of the allowlist.
fn exported_map(sh: &str, keys: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in sh.lines() {
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let prefixed = format!("SPIRA_{key}");
        let key = if keys.iter().any(|k| k == &prefixed) {
            prefixed
        } else {
            key.to_string()
        };
        let val = val
            .strip_prefix('\'')
            .and_then(|v| v.strip_suffix('\''))
            .unwrap_or(val);
        out.insert(key, val.replace("'\\''", "'"));
    }
    out
}

/// Each problem with carrying `keys` through the typed section and export, one message per key.
pub fn round_trip(keys: &[String], reg: &Registry) -> Vec<String> {
    let typed = typed_cases(reg);
    let mut raw = BTreeMap::new();
    let mut expected = BTreeMap::new();
    for key in keys {
        let (conf_val, exported_val) = typed
            .get(key.as_str())
            .copied()
            .unwrap_or((key.as_str(), key.as_str()));
        raw.insert(key.clone(), conf_val.to_string());
        expected.insert(key.clone(), exported_val.to_string());
    }
    let mut warnings = ConvertWarnings::default();
    let section = match typed_section(&raw, &mut warnings, reg) {
        Ok(s) => s,
        Err(errors) => {
            return errors
                .into_iter()
                .map(|e| format!("typing refused: {e}"))
                .collect()
        }
    };
    let doc = SpiraToml {
        spira: Some(section),
        ..Default::default()
    };
    let mut out: Vec<String> = warnings
        .0
        .iter()
        .map(|w| format!("typing warned (the key would be dropped): {w}"))
        .collect();
    let exported = exported_map(&export_sh(&doc), keys);
    for (key, want) in &expected {
        if spira_config::is_secret_shaped(key) {
            continue;
        }
        match exported.get(key) {
            None => out.push(format!(
                "{key}: accepted by conf.sh, dropped by spira-config typing/export"
            )),
            Some(got) if got != want => {
                out.push(format!("{key}: exported as {got:?}, want {want:?}"))
            }
            Some(_) => {}
        }
    }
    out
}

impl Rule for ConfKeyRegistry {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == CONF_SH
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let text = tree.text_of(CONF_SH).ok_or(LintError::EmptyScope)?;
        let refuse = |reason: &str| LintError::BadAllow {
            file: CONF_SH.into(),
            line: 0,
            reason: reason.into(),
        };
        let keys = conf_keys(&text)
            .or_else(|| conf_keys_via_registry(&tree.root))
            .ok_or_else(|| refuse("SPIRA_CONF_KEYS block not found or unterminated, and spira/conf.d/ + conf-gen.sh could not regenerate it"))?;
        // A parser reading the wrong block reports clean over a handful of keys.
        if keys.len() < 200 {
            return Err(refuse(&format!(
                "SPIRA_CONF_KEYS parsed to {} keys, expected over 200 — reading the wrong thing",
                keys.len()
            )));
        }
        let reg = Registry::from_dirs(&tree.root.join("spira")).map_err(|e| refuse(&e))?;
        Ok(round_trip(&keys, &reg)
            .into_iter()
            .map(|message| Finding {
                rule: NAME,
                path: CONF_SH.into(),
                line: None,
                message,
            })
            .collect())
    }

    fn hint(&self) -> &'static str {
        "A key conf.sh accepts must exist in spira-config's schema (spira-config/src), or it is \
dropped silently on the way to the typed config. Add the field there in the same change."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(ConfKeyRegistry)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(ks: &[&str]) -> Vec<String> {
        ks.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(t9mfqq3)]
    #[test]
    fn the_block_is_parsed_once_per_key() {
        let t = "x=1\nSPIRA_CONF_KEYS=\"\n  SPIRA_A SPIRA_B\n  SPIRA_A\n\"\nSPIRA_C=1\n";
        assert_eq!(conf_keys(t).unwrap(), keys(&["SPIRA_A", "SPIRA_B"]));
        assert!(conf_keys("SPIRA_CONF_KEYS=\"a b\"\n").is_none());
    }

    #[test_id(tzgeijc)]
    #[test]
    fn a_short_block_is_a_refusal_not_a_pass() {
        let t = crate::testutil::TempDir::new("ckr");
        t.write(CONF_SH, "SPIRA_CONF_KEYS=\"\nSPIRA_MAX_DWARVES\n\"\n");
        let tree = Tree::from_paths(t.path(), [CONF_SH], std::iter::empty::<&str>());
        assert!(matches!(
            ConfKeyRegistry.check(&tree),
            Err(LintError::BadAllow { .. })
        ));
    }

    #[test_id(txib9pd)]
    #[test]
    fn a_planted_undeclared_key_is_reported_and_a_declared_one_is_not() {
        let reg =
            Registry::from_dirs(&testkit::manifest_dir().parent().unwrap().join("spira")).unwrap();
        assert!(round_trip(&keys(&["SPIRA_MAX_DWARVES"]), &reg).is_empty());
        let found = round_trip(&keys(&["SPIRA_PLANTED_OFFENDER"]), &reg);
        assert!(
            found.len() == 1 && found[0].contains("SPIRA_PLANTED_OFFENDER"),
            "{found:?}"
        );
    }
}

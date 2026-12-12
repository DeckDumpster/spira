//! `_seed_prod_instance` (`systemd/install.sh`, in Rust): on a split dev/prod checkout,
//! write the instance qualifier into the separate `SPIRA_PROD` checkout's own typed config,
//! so every path its own `conf.sh` derives (`SPIRA_DB`, `SPIRA_RUN`, ...) inherits it and its
//! containment fence fires as intended. Always through the real `spira-config` binary
//! (`get`/`set`), never a hand-rolled writer.
//!
//! Names no config filename itself: the path comes from `spira_config::toml_path_at`
//! (config-fence: only spira-config may name the typed config file).

use std::path::Path;

/// `_seed_prod_instance <toml> <instance>`. Returns the message to print on stdout when it
/// wrote something (`install: seeded <toml> with instance = <instance>`), `None` when it was
/// already correct or the write failed (the failure itself already reported on stderr).
pub fn seed_prod_instance(toml: &Path, instance: &str) -> Option<String> {
    seed_prod_instance_with("spira-config", toml, instance)
}

/// [`seed_prod_instance`] with the `spira-config` at `program`.
pub fn seed_prod_instance_with(program: &str, toml: &Path, instance: &str) -> Option<String> {
    let current = spira_config::bounded::bounded(program)
        .args(["get", "spira.instance"])
        .arg(toml)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if current.as_deref() == Some(instance) {
        return None;
    }
    let ok = spira_config::bounded::bounded(program)
        .args(["set", "--by", "install", "spira.instance", instance])
        .arg(toml)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        Some(format!(
            "install: seeded {} with instance = {instance}",
            toml.display()
        ))
    } else {
        None
    }
}

/// The root call site (`systemd/install.sh`'s own comment, preserved): only on a split
/// checkout, when the instance is not `prod` and `SPIRA_PROD`'s parent differs from
/// `SPIRA_HOME`'s parent — a test fixture or a no-split install shares the same parent and
/// is skipped.
pub fn seed_prod_instance_if_split(instance: &str, prod: &str, home: &str) -> Option<String> {
    if instance == "prod" || prod.is_empty() {
        return None;
    }
    let prod_root = Path::new(prod).parent()?;
    let home_root = Path::new(home).parent()?;
    if prod_root == home_root {
        return None;
    }
    seed_prod_instance(&spira_config::toml_path_at(prod_root), instance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tcbwpx8)]
    #[test]
    fn skips_when_instance_is_prod_or_not_split() {
        assert!(seed_prod_instance_if_split("prod", "p/spira", "h/spira").is_none());
        assert!(seed_prod_instance_if_split("test", "", "h/spira").is_none());
        // Same parent (no real split) is skipped too.
        assert!(seed_prod_instance_if_split("test", "h/prod-spira", "h/spira").is_none());
    }
}

//! Every tree file the round machinery (round-vm, batcher-cut) opens by name. The suite corpus
//! is read from the branch's own tree, so a deleted suite is never asked for and is deliberately
//! absent.

pub const CONF_GEN: &str = "spira/conf-gen.sh";
pub const COVERAGE_ROUND: &str = "spira/coverage-round.sh";
pub const PLAN_MATRIX: &str = "spira/plan-matrix.sh";
pub const SANDBOX_RUNNER: &str = "tools/test-sandbox/runner";
pub const FIXTURE: &str = crate::retire::FIXTURE;

pub const TREE_READS: [&str; 5] = [
    CONF_GEN,
    COVERAGE_ROUND,
    PLAN_MATRIX,
    SANDBOX_RUNNER,
    FIXTURE,
];

pub const CONF_REGISTRY: &str = "spira/conf.d/";

/// The keys the `[spira]` table of a fixture config holds.
pub fn fixture_keys(text: &str) -> Result<std::collections::BTreeSet<String>, String> {
    let doc = text
        .parse::<toml::Table>()
        .map_err(|e| e.message().to_string())?;
    Ok(doc
        .get("spira")
        .and_then(|s| s.as_table())
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default())
}

/// The config keys a tip adds and retires: the registry files `--name-status` lists as created
/// or deleted, then the fixture keys it gains or loses.
pub fn key_changes(
    registry_status: &str,
    before: &std::collections::BTreeSet<String>,
    after: &std::collections::BTreeSet<String>,
) -> (Vec<String>, Vec<String>) {
    let (mut added, mut retired) = (Vec::new(), Vec::new());
    for l in registry_status.lines() {
        match l.split_once('\t') {
            Some(("A", f)) => added.push(f.trim_start_matches(CONF_REGISTRY).to_string()),
            Some(("D", f)) => retired.push(f.trim_start_matches(CONF_REGISTRY).to_string()),
            _ => {}
        }
    }
    added.extend(after.difference(before).cloned());
    retired.extend(before.difference(after).cloned());
    (added, retired)
}

/// The config keys `tip` adds and retires since it forked from `base`, reading git through `git`;
/// each read that failed is named in the third part and counts as no change.
pub fn config_key_changes(
    git: &dyn Fn(&[&str]) -> Result<String, String>,
    base: &str,
    tip: &str,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let problems = std::cell::RefCell::new(Vec::new());
    let say = |what: &str, r: Result<String, String>| {
        r.unwrap_or_else(|e| {
            problems.borrow_mut().push(format!("{what} of {tip}: {e}"));
            String::new()
        })
    };
    let status = say(
        "the registry diff",
        git(&[
            "diff",
            "--name-status",
            "--no-renames",
            &format!("{base}...{tip}"),
            "--",
            CONF_REGISTRY,
        ]),
    );
    let fork = git(&["merge-base", base, tip])
        .map(|m| m.trim().to_string())
        .unwrap_or_else(|_| base.to_string());
    let keys = |rev: &str| match fixture_keys(&say(
        "the fixture config",
        git(&["show", &format!("{rev}:{FIXTURE}")]),
    )) {
        Ok(k) => k,
        Err(e) => {
            problems.borrow_mut().push(format!(
                "{FIXTURE} at {rev} does not parse, its keys are not compared: {e}"
            ));
            Default::default()
        }
    };
    let (before, after) = (keys(&fork), keys(tip));
    let (added, retired) = key_changes(&status, &before, &after);
    (added, retired, problems.into_inner())
}

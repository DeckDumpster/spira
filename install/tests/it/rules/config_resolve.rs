use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: "spira-config-resolve-failed",
        group_by: &["component", "operation", "file", "caller", "program", "spira_home", "error"],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../spira-config/src")],
    drill: Some(config_resolve),
};

fn config_resolve(d: &Drill) {
    const UID: &str = "spira-config-resolve-failed";
    let labels = [
        ("component", "spira-config"),
        ("operation", "get"),
        ("file", "h/cfg/prod.toml"),
        ("caller", "spira-loom-prod.service"),
        ("program", "h/rel/bin/spira-config"),
        ("pid", "4242"),
        ("parent_program", "bash"),
        ("spira_home", "h/rel"),
        ("spira_toml", "h/cfg/prod.toml"),
        ("error", "spira-config: expected newline at line 3"),
    ];
    let grouped: Vec<_> = labels
        .iter()
        .copied()
        .filter(|(k, _)| CASE.rules[0].group_by.contains(k))
        .collect();
    let set = d.set();
    set.count(1, "spira_config_resolve_failures", &labels);
    set.fires(UID, &grouped, "sop-toml-gate-basic-string-breaks-config");
    assert_eq!(
        set.summaries(UID),
        ["spira-loom-prod.service (h/rel/bin/spira-config, SPIRA_HOME h/rel) failed to get h/cfg/prod.toml: spira-config: expected newline at line 3"]
    );
    let mut other = labels.to_vec();
    other.push(("active_release", "false"));
    let set = d.set();
    set.count(1, "spira_config_resolve_failures", &other);
    set.quiet(UID, "a build, fence or incoming tree is not the live release");
    let mut live = labels.to_vec();
    live.push(("active_release", "true"));
    let set = d.set();
    set.count(1, "spira_config_resolve_failures", &live);
    set.fires(UID, &grouped, "sop-toml-gate-basic-string-breaks-config");
    let set = d.set();
    set.sample(1200, "spira_config_resolve_failures", 1.0, &labels);
    set.quiet(UID, "an old failure");
}

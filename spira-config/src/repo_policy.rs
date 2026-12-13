//! `spira-config repo policy set|show|list|rm|digest`: the operator's check policy of a repository.

use std::path::Path;

use crate::check_policy::{self, CheckPolicy};
use crate::repo_admin::{declares, layers, registered_table, Targets};

fn path_of(name: &str) -> String {
    format!("repo.{name}.{}", check_policy::FIELD)
}

fn stored(name: &str, t: &Targets) -> Result<Option<CheckPolicy>, String> {
    match &t.toml {
        None => Ok(None),
        Some(spec) => check_policy::read_in(spec, name),
    }
}

/// Replaces the whole policy of `name` with `text`, in one write.
pub fn set(name: &str, home: &str, text: &str, t: &Targets) -> Result<String, String> {
    let (toml, row) = registered_table("policy set", name, t)?;
    if name == home {
        return Err(format!(
            "repo policy set: {name} is the home repository, which is judged by its own gate and corpus"
        ));
    }
    let policy = CheckPolicy::parse(name, text).map_err(|e| format!("repo policy set: {e}"))?;
    if let Some(refusal) = check_policy::refusal(name, &row.land, &policy) {
        return Err(format!("repo policy set: {refusal}"));
    }
    let json = serde_json::to_string(&policy).map_err(|e| e.to_string())?;
    let target = crate::repo_admin::write_layer(toml, "repo", name);
    crate::set_paths_in_file(
        &target,
        &[(&path_of(name), &json)],
        crate::writers::Writer::Operator,
    )?;
    Ok(policy.identity())
}

/// The policy, its identity and each fixture's registered digest.
pub fn show(name: &str, t: &Targets) -> Result<String, String> {
    registered_table("policy show", name, t)?;
    let policy = stored(name, t)?
        .ok_or_else(|| format!("repo policy show: {name} has no check policy registered"))?;
    let mut out = format!("repo: {name}\nidentity: {}\n", policy.identity());
    if !policy.round_check.is_empty() {
        out.push_str(&format!("round identity: {}\n", policy.round_identity()));
    }
    for f in &policy.fixture {
        out.push_str(&format!(
            "fixture {} sha256 {} path {}\n",
            f.name, f.sha256, f.path
        ));
    }
    out.push('\n');
    out.push_str(&policy.to_toml()?);
    Ok(out)
}

/// One line for each repository with a policy: its name and identity.
pub fn list(t: &Targets) -> Result<Vec<String>, String> {
    let Some(spec) = &t.toml else {
        return Ok(vec![]);
    };
    let merged = crate::merge_layers(&spec.to_string_lossy())?;
    let mut out = Vec::new();
    for name in merged
        .get("repo")
        .and_then(|r| r.as_table())
        .map(|r| r.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default()
    {
        if let Some(p) = check_policy::read_in(spec, &name)? {
            out.push(format!("{name} {}", p.identity()));
        }
    }
    Ok(out)
}

/// Removes the policy, leaving the registration.
pub fn rm(name: &str, t: &Targets) -> Result<(), String> {
    let (toml, _) = registered_table("policy rm", name, t)?;
    if stored(name, t)?.is_none() {
        return Err(format!(
            "repo policy rm: {name} has no check policy registered"
        ));
    }
    for layer in layers(toml).iter().filter(|f| declares(f, "repo", name)) {
        crate::unset_paths_in_file(layer, &[&path_of(name)])?;
    }
    Ok(())
}

pub fn digest(path: &Path) -> Result<String, String> {
    check_policy::digest_path(path).map_err(|e| format!("repo policy digest: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: &str = "[[check]]\nname = \"lint\"\nargv = [\"sh\", \"-c\", \"true\"]\nimage = \"img\"\nfixtures = [\"data\"]\n[[fixture]]\nname = \"data\"\npath = \"/data\"\nsha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n";

    struct Box {
        _d: testkit::TempDir,
        toml: std::path::PathBuf,
        t: Targets,
    }

    fn doc(mode: &str) -> Box {
        let d = testkit::TempDir::new("repo-policy");
        let toml = d.path().join("spira.toml");
        std::fs::write(
            &toml,
            format!("[spira]\nid_prefix = \"sp\"\n[repo.r]\npath = \"/srv/r\"\nmode = \"{mode}\"\nlanes = [\"plan\"]\n"),
        )
        .unwrap();
        let t = Targets {
            map: None,
            toml: Some(toml.clone()),
        };
        Box { _d: d, toml, t }
    }

    fn text(b: &Box) -> String {
        std::fs::read_to_string(&b.toml).unwrap()
    }

    #[test_id(to5e5yv)]
    #[test]
    fn set_show_list_and_rm_round_trip_a_policy() {
        let b = doc("push");
        let id = set("r", "home", POLICY, &b.t).unwrap();
        let by = crate::writers::read(&b.toml).unwrap();
        let policy: Vec<_> = by
            .iter()
            .filter(|(k, _)| k.starts_with("repo.r.check_policy."))
            .collect();
        assert!(!policy.is_empty(), "{by:?}");
        assert!(policy
            .iter()
            .all(|(_, w)| **w == crate::writers::Writer::Operator));
        let shown = show("r", &b.t).unwrap();
        assert!(shown.contains(&format!("identity: {id}")), "{shown}");
        assert!(shown.contains("fixture data sha256 0000"), "{shown}");
        assert_eq!(list(&b.t).unwrap(), vec![format!("r {id}")]);
        assert_eq!(
            set("r", "home", POLICY, &b.t).unwrap(),
            id,
            "a replace of the same policy"
        );
        rm("r", &b.t).unwrap();
        assert!(
            list(&b.t).unwrap().is_empty() && !text(&b).contains("check_policy"),
            "{}",
            text(&b)
        );
        assert!(text(&b).contains("[repo.r]"), "the registration stays");
        assert!(show("r", &b.t).unwrap_err().contains("no check policy"));
    }

    #[test_id(tvy4405)]
    #[test]
    fn set_replaces_the_whole_policy_not_a_merge() {
        let b = doc("hold");
        set("r", "home", POLICY, &b.t).unwrap();
        let other = "[[check]]\nname = \"build\"\nargv = [\"make\"]\nimage = \"img\"\n";
        set("r", "home", other, &b.t).unwrap();
        let p = check_policy::read_in(b.toml.as_path(), "r")
            .unwrap()
            .unwrap();
        assert_eq!(p.check_names(), vec!["build".to_string()]);
        assert!(p.fixture.is_empty());
    }

    #[test_id(tf44tu0)]
    #[test]
    fn every_refusal_names_the_field_and_leaves_the_document_unchanged() {
        let b = doc("push");
        let before = text(&b);
        for (bad, field) in [
            (
                POLICY.replace("image = \"img\"", "image = \"img\"\nbogus = 1"),
                "bogus",
            ),
            (
                POLICY.replace("fixtures = [\"data\"]", "fixtures = [\"nope\"]"),
                "check[0].fixtures",
            ),
            (POLICY.replace("[\"sh\", \"-c\", \"true\"]", "[]"), "argv"),
            (POLICY.replace("sha256 = \"0000", "sha256 = \"xx"), "sha256"),
            (String::new(), "check"),
        ] {
            let e = set("r", "home", &bad, &b.t).unwrap_err();
            assert!(
                e.contains("repo.r.check_policy") && e.contains(field),
                "{field}: {e}"
            );
            assert_eq!(text(&b), before, "{field}");
        }
    }

    #[test_id(ton8a1q)]
    #[test]
    fn a_repository_whose_verdict_is_not_what_lands_refuses_a_policy() {
        for mode in ["pr", "queue.forge"] {
            let b = doc(mode);
            let before = text(&b);
            let e = set("r", "home", POLICY, &b.t).unwrap_err();
            assert!(e.contains(mode) && e.contains("repo policy rm r"), "{e}");
            assert_eq!(text(&b), before);
        }
        let b = doc("push");
        let e = set("r", "r", POLICY, &b.t).unwrap_err();
        assert!(e.contains("home repository"), "{e}");
    }

    const ROUND: &str = "[[round_check]]\nname = \"full\"\nargv = [\"make\"]\nimage = \"img\"\n";

    #[test_id(tetfg4c)]
    #[test]
    fn a_queue_local_policy_needs_both_lists_and_a_push_repository_takes_no_round_checks() {
        let b = doc("queue.local");
        let before = text(&b);
        let e = set("r", "home", POLICY, &b.t).unwrap_err();
        assert!(
            e.contains("round_check") && e.contains("queue.local"),
            "{e}"
        );
        let round_only = ROUND.to_string();
        let e = set("r", "home", &round_only, &b.t).unwrap_err();
        assert!(e.contains("repo.r.check_policy.check"), "{e}");
        assert_eq!(text(&b), before);
        let id = set("r", "home", &format!("{POLICY}{ROUND}"), &b.t).unwrap();
        assert!(show("r", &b.t).unwrap().contains(&id));

        let b = doc("push");
        let before = text(&b);
        let e = set("r", "home", &format!("{POLICY}{ROUND}"), &b.t).unwrap_err();
        assert!(e.contains("round_check") && e.contains("push"), "{e}");
        assert_eq!(text(&b), before);
    }

    #[test_id(tw7668u)]
    #[test]
    fn a_mode_change_to_a_refused_mode_is_refused_while_a_policy_stands() {
        let b = doc("push");
        set("r", "home", POLICY, &b.t).unwrap();
        let before = text(&b);
        let e = crate::repo_admin::set("r", "queue", "forge", &b.t).unwrap_err();
        assert!(e.contains("repo policy rm r"), "{e}");
        let e = crate::set_paths_in_file(
            &b.toml,
            &[("repo.r.mode", "pr")],
            crate::writers::Writer::Program,
        )
        .unwrap_err();
        assert!(e.contains("repo policy rm r"), "{e}");
        assert_eq!(text(&b), before);
        rm("r", &b.t).unwrap();
        crate::set_paths_in_file(
            &b.toml,
            &[("repo.r.mode", "pr")],
            crate::writers::Writer::Program,
        )
        .unwrap();
    }

    #[test_id(t77ho7b)]
    #[test]
    fn show_prints_a_text_lands_by_lint_opt_out() {
        let b = doc("queue.local");
        set(
            "r",
            "home",
            &format!("text_lands_by_lint = false\n{POLICY}{ROUND}"),
            &b.t,
        )
        .unwrap();
        let shown = show("r", &b.t).unwrap();
        assert!(shown.contains("text_lands_by_lint = false"), "{shown}");
    }

    #[test_id(tdcbqq6)]
    #[test]
    fn a_policy_that_cannot_be_read_is_an_error_never_an_absent_policy() {
        let b = doc("push");
        let mut broken = text(&b);
        broken.push_str("[repo.r.check_policy]\nsurprise = 1\n");
        std::fs::write(&b.toml, broken).unwrap();
        let e = check_policy::read_in(&b.toml, "r").unwrap_err();
        assert!(
            e.contains("repo.r.check_policy") && e.contains("surprise"),
            "{e}"
        );
        assert!(crate::load(&b.toml).unwrap_err().contains("surprise"));
        assert_eq!(check_policy::read_in(&b.toml, "other").unwrap(), None);
    }

    #[test_id(tp77j8c)]
    #[test]
    fn digest_prints_what_a_fixture_registers() {
        let d = testkit::TempDir::new("repo-policy-digest");
        std::fs::write(d.path().join("f"), "x").unwrap();
        assert_eq!(
            digest(&d.path().join("f")).unwrap(),
            crate::input_hash::sha256_hex(b"x")
        );
        assert!(digest(&d.path().join("missing"))
            .unwrap_err()
            .contains("repo policy digest"));
    }
}

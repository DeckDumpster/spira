//! `spira-config repo own set|show|rm`: the paths a repository's gate owns, registered by the
//! operator.

use crate::gate_owned::{self, FIELD};
use crate::repo_admin::{declares, layers, registered_table, Targets};

fn path_of(name: &str) -> String {
    format!("repo.{name}.{FIELD}")
}

fn stored(name: &str, t: &Targets) -> Result<Vec<String>, String> {
    match &t.toml {
        None => Ok(Vec::new()),
        Some(spec) => gate_owned::read_in(spec, name),
    }
}

/// Replaces the whole list of `name` with `paths`, in one write.
pub fn set(name: &str, paths: &[String], t: &Targets) -> Result<(), String> {
    let (toml, row) = registered_table("own set", name, t)?;
    if paths.is_empty() {
        return Err(format!(
            "repo own set: name at least one path; `spira-config repo own rm {name}` clears the list"
        ));
    }
    if let Some(refusal) = gate_owned::refusal_for_mode(name, &row.land) {
        return Err(format!("repo own set: {refusal}"));
    }
    gate_owned::validate(name, paths).map_err(|e| format!("repo own set: {e}"))?;
    let json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
    let target = crate::repo_admin::write_layer(toml, "repo", name);
    crate::set_paths_in_file(
        &target,
        &[(&path_of(name), &json)],
        crate::writers::Writer::Operator,
    )
}

/// The registered paths, one to a line.
pub fn show(name: &str, t: &Targets) -> Result<String, String> {
    registered_table("own show", name, t)?;
    let paths = stored(name, t)?;
    if paths.is_empty() {
        return Err(format!(
            "repo own show: {name} has no gate-owned paths registered"
        ));
    }
    Ok(paths.join("\n"))
}

/// Clears the list, leaving the registration.
pub fn rm(name: &str, t: &Targets) -> Result<(), String> {
    let (toml, _) = registered_table("own rm", name, t)?;
    if stored(name, t)?.is_empty() {
        return Err(format!(
            "repo own rm: {name} has no gate-owned paths registered"
        ));
    }
    for layer in layers(toml).iter().filter(|f| declares(f, "repo", name)) {
        crate::unset_paths_in_file(layer, &[&path_of(name)])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Box {
        _d: testkit::TempDir,
        toml: std::path::PathBuf,
        t: Targets,
    }

    fn doc(mode: &str) -> Box {
        let d = testkit::TempDir::new("repo-own");
        let toml = d.path().join("spira.toml");
        std::fs::write(
            &toml,
            format!("[spira]\nid_prefix = \"sp\"\n[repo.r]\npath = \"{}\"\nmode = \"{mode}\"\nlanes = [\"plan\"]\n", d.path().join("r").display()),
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

    fn paths(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(trqzfsa)]
    #[test]
    fn set_show_and_rm_round_trip_a_list_and_leave_the_registration() {
        let b = doc("queue.local");
        set("r", &paths(&["ci/checks.toml", "gate/"]), &b.t).unwrap();
        let by = crate::writers::read(&b.toml).unwrap();
        assert_eq!(
            by.get("repo.r.gate_owned"),
            Some(&crate::writers::Writer::Operator)
        );
        assert_eq!(show("r", &b.t).unwrap(), "ci/checks.toml\ngate/");
        set("r", &paths(&["a"]), &b.t).unwrap();
        assert_eq!(show("r", &b.t).unwrap(), "a", "a replace, not a merge");
        rm("r", &b.t).unwrap();
        assert!(
            !text(&b).contains("gate_owned") && text(&b).contains("[repo.r]"),
            "{}",
            text(&b)
        );
        assert!(show("r", &b.t).unwrap_err().contains("no gate-owned paths"));
        assert!(rm("r", &b.t).unwrap_err().contains("no gate-owned paths"));
    }

    #[test_id(ti7vcli)]
    #[test]
    fn each_refusal_names_the_repository_and_leaves_the_document_unchanged() {
        let b = doc("queue.local");
        let before = text(&b);
        let abs = format!("{}abs", std::path::MAIN_SEPARATOR);
        for (bad, named) in [
            (paths(&[&abs]), abs.as_str()),
            (paths(&["a/../b"]), "a/../b"),
            (paths(&["a b"]), "a b"),
            (paths(&["x", "x"]), "\"x\""),
            (paths(&[""]), "\"\""),
        ] {
            let e = set("r", &bad, &b.t).unwrap_err();
            assert!(e.contains("repo.r.gate_owned") && e.contains(named), "{e}");
            assert_eq!(text(&b), before);
        }
        assert!(set("r", &[], &b.t).unwrap_err().contains("repo own rm r"));
        assert_eq!(text(&b), before);
        for mode in ["push", "pr", "queue.forge"] {
            let other = doc(mode);
            let before = text(&other);
            let e = set("r", &paths(&["a"]), &other.t).unwrap_err();
            assert!(e.contains(mode) && e.contains("repo own rm r"), "{e}");
            assert_eq!(text(&other), before);
        }
    }

    #[test_id(t1bn9ep)]
    #[test]
    fn a_mode_change_away_from_queue_local_is_refused_while_a_list_stands() {
        let b = doc("queue.local");
        set("r", &paths(&["a"]), &b.t).unwrap();
        let before = text(&b);
        let e = crate::repo_admin::set("r", "queue", "forge", &b.t).unwrap_err();
        assert!(e.contains("repo own rm r"), "{e}");
        let e = crate::set_paths_in_file(
            &b.toml,
            &[("repo.r.mode", "pr")],
            crate::writers::Writer::Program,
        )
        .unwrap_err();
        assert!(e.contains("repo own rm r"), "{e}");
        assert_eq!(text(&b), before);
        rm("r", &b.t).unwrap();
        crate::set_paths_in_file(
            &b.toml,
            &[("repo.r.mode", "pr")],
            crate::writers::Writer::Program,
        )
        .unwrap();
    }

    #[test_id(tm6ybt3)]
    #[test]
    fn a_list_that_cannot_be_read_is_an_error_never_an_empty_list() {
        let b = doc("queue.local");
        let abs = format!("{}abs", std::path::MAIN_SEPARATOR);
        for bad in [
            "gate_owned = \"ci\"\n".to_string(),
            format!("gate_owned = [\"{abs}\"]\n"),
        ] {
            std::fs::write(&b.toml, format!("{}{bad}", text(&b))).unwrap();
            let e = gate_owned::read_in(&b.toml, "r").unwrap_err();
            assert!(e.contains("repo.r.gate_owned"), "{e}");
            assert!(crate::load(&b.toml).is_err());
            std::fs::write(&b.toml, text(&b).replace(&bad, "")).unwrap();
        }
        assert!(gate_owned::read_in(&b.toml, "other").unwrap().is_empty());
    }
}

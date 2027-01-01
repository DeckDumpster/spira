//! A box's copy of the landing ref, brought up to where its host has it. The box writes it, with
//! its own git: the host writes nothing a link in the box's git directory could send elsewhere.

use spira_store::session_door::Landing;

/// Moves `host.full` and no other ref. What to tell the session, or nothing when there is no move
/// to tell of. `git` runs one git command in the box's tree.
pub fn bring_up(host: &Landing, git: &dyn Fn(&[&str]) -> Result<String, String>) -> Option<String> {
    let still_old = |why: &str| {
        Some(format!(
            "the landing ref {} is at {} on the host; this box's copy is still old: {why}",
            host.name, host.now
        ))
    };
    let current = match git(&["rev-parse", "--verify", "-q", &host.full]) {
        Ok(c) => c.trim().to_string(),
        Err(why) => return still_old(&why),
    };
    if current == host.now {
        return None;
    }
    // A commit the host never gave is the session's own, and may be held nowhere else.
    if !host.given.contains(&current) {
        return match host.given.first() == Some(&host.now) {
            true => None,
            false => still_old("this session moved it itself, so it is left where it is"),
        };
    }
    match git(&["update-ref", "--no-deref", &host.full, &host.now, &current]) {
        Ok(_) => Some(format!(
            "the landing ref {} moved to {}; this box's copy is now at it",
            host.name, host.now
        )),
        Err(why) => still_old(&why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use testkit::{git, TempDir};

    #[test_id(tlr4k8w)]
    #[test]
    fn only_a_ref_still_where_the_host_put_it_is_moved() {
        let d = TempDir::new("box-landing");
        git(d.path(), &["init", "-q", "-b", "main"]);
        let commit = |m: &str| {
            git(d.path(), &["commit", "-q", "--allow-empty", "-m", m]);
            git(d.path(), &["rev-parse", "HEAD"])
        };
        let (base, own, landed) = (commit("base"), commit("own"), commit("landed"));
        let run = |args: &[&str]| Ok(git(d.path(), args));
        let full = "refs/remotes/origin/main";
        let at = || git(d.path(), &["rev-parse", full]);
        let host = |now: &str| Landing {
            name: "origin/main".into(),
            full: full.into(),
            now: now.into(),
            given: vec![base.clone()],
        };
        git(d.path(), &["update-ref", full, &base]);
        assert_eq!(bring_up(&host(&base), &run), None);
        let told = bring_up(&host(&landed), &run).unwrap();
        assert!(
            told.contains("origin/main") && told.contains(&landed),
            "{told}"
        );
        assert_eq!(at(), landed);

        git(d.path(), &["update-ref", full, &own]);
        assert_eq!(bring_up(&host(&base), &run), None);
        let told = bring_up(&host(&landed), &run).unwrap();
        assert!(told.contains("still old: this session moved it"), "{told}");
        assert_eq!(at(), own);

        git(d.path(), &["update-ref", full, &base]);
        let refused = |args: &[&str]| match args[0] {
            "update-ref" => Err("locked".to_string()),
            _ => run(args),
        };
        let told = bring_up(&host(&landed), &refused).unwrap();
        assert!(told.ends_with("still old: locked"), "{told}");
    }
}

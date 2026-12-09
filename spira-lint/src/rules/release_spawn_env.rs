//! `release-spawn-env` — a release binary that spawns `bash` or a `*.sh` script hands the
//! child its own release first on PATH (`spira_config::release_env`), or the script dies
//! reaching `conf.sh` from a bare shell. Contract: DESIGN.md.

use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::lex::rust;
use crate::rust_test::{shape, whole_test_files, Shape};
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct ReleaseSpawnEnv;

const NAME: &str = "release-spawn-env";
const ALLOW_FILE: &str = "spira-lint/release-spawn-env-allow";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

impl Rule for ReleaseSpawnEnv {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn legacy_form(&self) -> Option<crate::allowance::Legacy> {
        Some(crate::allowance::Legacy::Paths)
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs")
            && !e.path.starts_with("testkit/")
            && !e.path.starts_with("target/")
            && !e.path.starts_with("spira-config/src/release_env.rs")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        static SPAWN: OnceLock<Regex> = OnceLock::new();
        let files = crate::scope(tree, self)?;
        let shapes: Vec<(&Entry, Shape)> = files
            .iter()
            .filter_map(|e| tree.content(e).map(|c| (*e, shape(c))))
            .collect();
        let whole = whole_test_files(tree, &shapes);
        let spawn = re(&SPAWN, r#"Command::new\([^)\n]*?(?:"(?:bash|sh)"|\.sh")"#);
        let mut out = Vec::new();
        for (e, s) in &shapes {
            if whole.contains(&e.path)
                || e.path.contains("/tests/")
                || e.path.ends_with("/tests.rs")
            {
                continue;
            }
            let Some(src) = tree.content(e) else { continue };
            let cl = rust::classify(src);
            let text = cl.without_comments();
            if text
                .windows(b"child_path_env".len())
                .any(|w| w == b"child_path_env")
            {
                continue;
            }
            for m in spawn.find_iter(&text) {
                if s.covers(m.start()) {
                    continue;
                }
                out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(cl.line_of(m.start())),
                    message: "spawns bash or a *.sh script without spira_config::release_env::child_path_env — add `.envs(child_path_env_for_process())`".into(),
                });
            }
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "A script spawned from a bare shell reaches conf.sh without spira-config on PATH and dies. \
Route the Command through spira_config::release_env::child_path_env_for_process (own release \
first on PATH, SPIRA_RELEASE set). spira-lint/release-spawn-env-allow only shrinks."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(ReleaseSpawnEnv)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Vec<String> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &ReleaseSpawnEnv)
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    #[test_id(tiu7i3d)]
    #[test]
    fn a_planted_bare_spawn_is_caught_and_the_routed_one_passes() {
        let t = TempDir::new("rse");
        t.write(ALLOW_FILE, "");
        t.write(
            "a/src/main.rs",
            "fn f() { let _ = std::process::Command::new(\"incident.sh\").status(); }\n",
        );
        t.write(
            "b/src/main.rs",
            "fn f() { let _ = Command::new(home.join(\"x.sh\")).status(); }\n",
        );
        t.write(
            "c/src/main.rs",
            "fn f() { Command::new(\"bash\").envs(child_path_env_for_process()).status(); }\n",
        );
        t.write("d/src/main.rs", "fn f() { Command::new(\"git\").status(); }\n// Command::new(\"bash\")\n#[cfg(test)]\nmod t { fn g() { Command::new(\"bash\"); } }\n");
        let got = run(
            &t,
            &[
                "a/src/main.rs",
                "b/src/main.rs",
                "c/src/main.rs",
                "d/src/main.rs",
            ],
        );
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("release-spawn-env: a/src/main.rs:1:"));
        assert!(got[1].starts_with("release-spawn-env: b/src/main.rs:1:"));
    }

    #[test_id(tkxfzdx)]
    #[test]
    fn an_allowed_file_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("releas-move");
        let src = "fn f() { Command::new(\"bash\"); }\n";
        t.write(ALLOW_FILE, "1\n");
        t.write("a/src/main.rs", src);
        assert_eq!(run(&t, &["a/src/main.rs"]), Vec::<String>::new());
        t.remove("a/src/main.rs");
        t.write("b/src/main.rs", src);
        assert_eq!(run(&t, &["b/src/main.rs"]), Vec::<String>::new());
    }

    #[test_id(tgxk9b4)]
    #[test]
    fn a_site_beyond_the_count_is_found_and_a_count_the_sites_no_longer_fill_is_lowered() {
        let t = TempDir::new("releas-count");
        let src = "fn f() { Command::new(\"bash\"); }\n";
        t.write(ALLOW_FILE, "1\n");
        t.write("b/src/main.rs", src);
        t.write("c/src/main.rs", src);
        let got = run(&t, &["b/src/main.rs", "c/src/main.rs"]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter().all(|f| f.ends_with("(1 allowed, 2 found)")),
            "{got:?}"
        );
        t.remove("c/src/main.rs");
        t.write("b/src/main.rs", "fn f() {}\n");
        let got = run(&t, &["b/src/main.rs"]);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("which now has 0 — remove the line"),
            "{got:?}"
        );
    }
}

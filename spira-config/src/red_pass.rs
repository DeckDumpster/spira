//! A red pass's test output, kept in the round's record where no later pass or step re-run of
//! the round replaces it: `<rounds>/<batch>.red-pass/pass-<n>/`, pruned with the round's other
//! entries by [`crate::results_retention`].

use std::fs;
use std::path::{Path, PathBuf};

/// What a red test phase leaves at the top of a pass's results.
pub const FILES: [&str; 6] = [
    "unit.json",
    "unit-tests.out",
    "unit-tests-failures.out",
    "integration.json",
    "integration-tests.out",
    "integration-tests-failures.out",
];

const PHASES: [(&str, &str); 2] = [
    ("unit.json", "unit-tests-failures.out"),
    ("integration.json", "integration-tests-failures.out"),
];

pub fn dir(rounds: &Path, batch: &str) -> PathBuf {
    rounds.join(format!("{batch}.red-pass"))
}

fn phase(dir: &Path, json: &str) -> Option<serde_json::Value> {
    serde_json::from_str(&fs::read_to_string(dir.join(json)).ok()?).ok()
}

fn red_jsons(pass: &Path) -> Vec<&'static str> {
    PHASES
        .iter()
        .map(|(j, _)| *j)
        .filter(|j| phase(pass, j).is_some_and(|v| v["verdict"] == "red"))
        .collect()
}

/// Copies the red test phases' output of `pass` into `to`; `to` when any was copied.
pub fn copy_red(pass: &Path, to: &Path) -> Option<PathBuf> {
    if red_jsons(pass).is_empty() {
        return None;
    }
    fs::create_dir_all(to).ok()?;
    let kept = FILES
        .iter()
        .filter(|f| fs::copy(pass.join(f), to.join(f)).is_ok())
        .count();
    (kept > 0).then(|| to.to_path_buf())
}

fn passes(root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// Adds `pass`'s red output to `root` as a new pass unless an earlier one holds the same, and
/// never touches what `root` holds. `root` when it holds any red output after the call.
pub fn keep(pass: &Path, root: &Path) -> Option<PathBuf> {
    let reds = red_jsons(pass);
    let kept = passes(root);
    let same = |k: &PathBuf| {
        reds.iter().all(
            |j| matches!((fs::read(pass.join(j)), fs::read(k.join(j))), (Ok(a), Ok(b)) if a == b),
        )
    };
    if !reds.is_empty() && !kept.iter().any(same) {
        copy_red(pass, &root.join(format!("pass-{}", kept.len() + 1)))?;
    }
    (!passes(root).is_empty()).then(|| root.to_path_buf())
}

/// The last word of a test name, past any `::` path and `test:` prefix: the id a registry row names.
fn id_of(name: &str) -> &str {
    let last = name.split_whitespace().next_back().unwrap_or("");
    let last = last.rsplit("::").next().unwrap_or(last);
    last.strip_prefix("test:").unwrap_or(last)
}

/// The whole nextest block of `test` (`test:<id>` or a name) from the kept red output under
/// `root`, found by the id in a phase's own `failed` list: its status line and everything under it.
pub fn failing_block(root: &Path, test: &str) -> Option<String> {
    let id = id_of(test);
    let mut dirs = vec![root.to_path_buf()];
    dirs.extend(passes(root));
    dirs.iter().find_map(|d| {
        PHASES.iter().find_map(|(json, out)| {
            let failed = phase(d, json)?["failed"]
                .as_array()?
                .iter()
                .filter_map(|n| n.as_str().map(str::to_string))
                .find(|n| id_of(n) == id)?;
            block_in(&fs::read_to_string(d.join(out)).ok()?, &failed)
        })
    })
}

fn block_in(text: &str, failed: &str) -> Option<String> {
    let mut block: Vec<&str> = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if crate::unit_tier::nextest_status(line) {
            if inside {
                break;
            }
            inside = crate::unit_tier::nextest_red(line)
                .is_some_and(|n| n == failed || id_of(n) == id_of(failed));
        }
        if inside {
            block.push(line);
        }
    }
    (!block.is_empty()).then(|| block.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: &str = "        FAIL [   0.010s] ( 2/4) fx t::bad::t0aaaaa\n  --- STDERR: fx t::bad::t0aaaaa ---\n    thread 't::bad::t0aaaaa' panicked at fx/src/t.rs:9:5:\n    assertion failed: x\n";

    fn red(d: &Path, others: &str) {
        fs::create_dir_all(d).unwrap();
        fs::write(
            d.join("unit.json"),
            r#"{"stage":"unit-tests","verdict":"red","failed":["t::bad::t0aaaaa"]}"#,
        )
        .unwrap();
        fs::write(
            d.join("unit-tests-failures.out"),
            format!(
                "{BLOCK}        FAIL [   0.020s] ( 3/4) fx t::other::t1bbbbb\n    other{others}\n"
            ),
        )
        .unwrap();
    }

    #[test_id(tfg0hee)]
    #[test]
    fn a_status_line_quoted_in_a_failing_tests_output_does_not_end_its_block() {
        let text = format!(
            "{BLOCK}         TIMEOUT [   2.000s] (1/1) tiny t::hangs\n    after the quote\n"
        );
        assert!(block_in(&text, "t::bad::t0aaaaa")
            .unwrap()
            .ends_with("after the quote"));
        assert_eq!(block_in(&text, "t::hangs"), None);
    }

    #[test_id(tge78es)]
    #[test]
    fn a_kept_red_pass_survives_a_green_one_and_names_its_failing_test_block_whole() {
        let d = testkit::TempDir::new("red-pass-keep");
        let (pass, root) = (d.join("pass"), d.join("rounds/b.red-pass"));
        red(&pass, "");
        assert_eq!(keep(&pass, &root), Some(root.clone()));
        assert_eq!(keep(&pass, &root), Some(root.clone()));
        assert_eq!(
            passes(&root).len(),
            1,
            "the same red kept twice is one pass"
        );
        fs::remove_dir_all(&pass).unwrap();
        fs::create_dir_all(&pass).unwrap();
        fs::write(
            pass.join("unit.json"),
            r#"{"stage":"unit-tests","verdict":"green"}"#,
        )
        .unwrap();
        assert_eq!(keep(&pass, &root), Some(root.clone()));
        assert_eq!(
            failing_block(&root, "test:t0aaaaa").unwrap(),
            BLOCK.trim_end()
        );
        assert_eq!(failing_block(&root, "test:t9zzzzz"), None);
    }
}

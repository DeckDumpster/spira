//! What the mender asks the round: which members' paths a failure names, and a rerun of the
//! failing tests without chosen members. Pure: the verbs carry the world and the record.

use std::collections::BTreeSet;

use crate::pack::{Member, Spec};
pub use lifecycle::mending::{ProbeAnswer, ProbeRequest};

/// The members `ids` name and every member stacked on one of them, sorted.
pub fn removal(spec: &Spec, ids: &[&str]) -> Result<Vec<String>, String> {
    if ids.is_empty() {
        return Err("rerun: --without names no member".into());
    }
    let round: Vec<&str> = spec.members.iter().map(|m| m.bead.as_str()).collect();
    if let Some(stranger) = ids.iter().find(|i| !round.contains(i)) {
        return Err(format!(
            "rerun: {stranger} is not a member of {}; its members: {}",
            spec.batch,
            round.join(", ")
        ));
    }
    let mut out: BTreeSet<String> = ids.iter().map(|i| i.to_string()).collect();
    loop {
        let before = out.len();
        for m in &spec.members {
            if m.stack.iter().any(|s| out.contains(s)) {
                out.insert(m.bead.clone());
            }
        }
        if out.len() == before {
            return Ok(out.into_iter().collect());
        }
    }
}

/// The failing tests the suite's output lists, as the batcher reads them.
pub fn failing_tests(output: &str) -> Vec<String> {
    batcher::unitattr::failing_lines(output)
}

/// The packages whose tests `output` lists as failing, sorted.
pub fn red_packages(output: &str) -> Vec<String> {
    use batcher::unitattr::{failing_words, scope_token_ok};
    let named: BTreeSet<String> = failing_tests(output)
        .iter()
        .filter_map(|l| failing_words(l).map(|[_, binary, _]| binary))
        .map(|b| b.split_once("::").map_or(b, |(p, _)| p))
        .filter(|p| scope_token_ok(p) && !p.contains(':'))
        .map(String::from)
        .collect();
    named.into_iter().collect()
}

/// One `work test` run of the tests `output` lists as failing. `None` when it lists none, or one
/// whose package or target cannot be named: the run is never narrower than the red, so a test
/// name a filter cannot carry drops every filter.
pub fn check_command(output: &str) -> Option<String> {
    use batcher::unitattr::{failing_words, scope_token_ok};
    let mut packages = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut every_name = true;
    for line in failing_tests(output) {
        let Some([_, binary, test]) = failing_words(&line) else {
            continue;
        };
        let (package, target) = binary.split_once("::").unwrap_or((binary, ""));
        let (flag, name) = match target.split_once('/') {
            _ if target.is_empty() => ("--lib", ""),
            Some((kind @ ("bin" | "example" | "bench"), name)) => (kind, name),
            _ => ("--test", target),
        };
        if !scope_token_ok(package) || !(name.is_empty() || scope_token_ok(name)) {
            return None;
        }
        packages.insert(format!("-p {package}"));
        targets.insert(match (flag, name) {
            ("--lib", _) => flag.to_string(),
            ("--test", _) => format!("{flag} {name}"),
            _ => format!("--{flag} {name}"),
        });
        if scope_token_ok(&format!("{package}={test}")) {
            names.insert(test.to_string());
        } else {
            every_name = false;
        }
    }
    if packages.is_empty() {
        return None;
    }
    let mut words: Vec<String> = ["work test".to_string()]
        .into_iter()
        .chain(packages)
        .chain(targets)
        .collect();
    if every_name {
        words.push("--".into());
        words.extend(names);
    }
    Some(words.join(" "))
}

/// How a matched path relates to the failure beyond being named by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    OwnFile,
    PanicLocation,
}

impl Mark {
    pub fn label(self) -> &'static str {
        match self {
            Mark::OwnFile => "the failing test's own file",
            Mark::PanicLocation => "panic location",
        }
    }
}

fn panic_locations(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|l| l.split_once("panicked at ").map(|(_, rest)| rest))
        .flat_map(|rest| {
            batcher::pathattr::named_paths(rest.split_whitespace().next().unwrap_or(""))
        })
        .collect()
}

fn is_test_file(path: &str) -> bool {
    path.contains("/tests/") || path.ends_with("/tests.rs")
}

pub fn marks(output: &str, path: &str) -> Vec<Mark> {
    let stem = path
        .rsplit('/')
        .next()
        .and_then(|f| f.strip_suffix(".rs"))
        .unwrap_or("");
    let binaries: Vec<String> = failing_tests(output)
        .iter()
        .filter_map(|l| {
            batcher::unitattr::failing_words(l)
                .map(|[_, bin, _]| bin.rsplit("::").next().unwrap_or(bin).to_string())
        })
        .collect();
    let at_panic = panic_locations(output)
        .iter()
        .any(|p| batcher::pathattr::names(p, path));
    let own = is_test_file(path) && (at_panic || binaries.iter().any(|b| b == stem));
    let mut out = Vec::new();
    if own {
        out.push(Mark::OwnFile);
    }
    if at_panic {
        out.push(Mark::PanicLocation);
    }
    out
}

pub type Matched = Vec<(String, Vec<Mark>)>;

/// Per member the paths of its diff the output names, each with its marks; a member that shares none has an empty list.
pub fn match_members(output: &str, members: &[Member]) -> Vec<(String, Matched)> {
    members
        .iter()
        .map(|m| {
            let hits = batcher::pathattr::named_among(output, &m.files)
                .into_iter()
                .map(|p| (p.clone(), marks(output, p)))
                .collect();
            (m.bead.clone(), hits)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t1y2103)]
    #[test]
    fn a_check_names_each_failing_binarys_target_and_only_the_failing_tests() {
        let red = "FAIL spira-lc work::tests::b\nFAIL rule::bin/rule dir::a\nFAIL rule::code c\n";
        assert_eq!(
            check_command(red).as_deref(),
            Some("work test -p rule -p spira-lc --bin rule --lib --test code -- c dir::a work::tests::b")
        );
    }

    #[test_id(ttk8r5s)]
    #[test]
    fn a_name_no_filter_can_carry_runs_the_whole_targets_and_no_failing_test_composes_nothing() {
        assert_eq!(
            check_command("FAIL rule::code c\nFAIL rule::code odd$(x)\n").as_deref(),
            Some("work test -p rule --test code")
        );
        assert_eq!(check_command("error[E0425]: cannot find value `x`\n"), None);
        assert_eq!(
            check_command("FAIL rule::code c\nFAIL dir:spira-runtime d::e\n"),
            None
        );
    }

    #[test_id(tokpy12)]
    #[test]
    fn a_panic_in_a_crate_relative_file_marks_no_members_file() {
        let path = "spira-runtime/src/lib.rs";
        assert_eq!(marks("thread 'x' panicked at src/lib.rs:7:5:", path), []);
        assert_eq!(
            marks("thread 'x' panicked at spira-runtime/src/lib.rs:7:5:", path),
            [Mark::PanicLocation]
        );
    }
}

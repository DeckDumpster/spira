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

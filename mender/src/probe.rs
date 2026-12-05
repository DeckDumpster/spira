//! What the mender asks the round: which members' paths a failure names, and a rerun of the
//! failing tests without chosen members. Pure: the verbs carry the world and the record.

use std::collections::BTreeSet;

use crate::pack::{Member, Spec};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProbeRequest {
    pub batch: String,
    pub pass: u32,
    pub suite: String,
    /// The failing tests as `<STATUS> <binary> <test>` lines.
    pub tests: Vec<String>,
    /// The members the run leaves out, stacked dependents included, sorted.
    pub without: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProbeAnswer {
    Green { kept: String },
    Red { failed: Vec<String>, kept: String },
    NoVerdict { why: String, kept: String },
}

impl ProbeAnswer {
    pub fn label(&self) -> String {
        match self {
            ProbeAnswer::Green { .. } => "green".into(),
            ProbeAnswer::Red { .. } => "red".into(),
            ProbeAnswer::NoVerdict { why, .. } => format!("no verdict: {why}"),
        }
    }

    pub fn kept(&self) -> &str {
        match self {
            ProbeAnswer::Green { kept } | ProbeAnswer::Red { kept, .. } | ProbeAnswer::NoVerdict { kept, .. } => kept,
        }
    }

    pub fn failed(&self) -> &[String] {
        match self {
            ProbeAnswer::Red { failed, .. } => failed,
            _ => &[],
        }
    }
}

impl ProbeRequest {
    /// Stable across processes: the file a request waits in is named by what it asks.
    pub fn id(&self) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        for byte in format!("{}\n{}\n{}\n{}", self.pass, self.suite, self.tests.join("\n"), self.without.join(",")).bytes() {
            h = (h ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        let suite: String = self.suite.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        format!("{}-{}-{h:016x}", self.pass, suite)
    }
}

/// The members `ids` name and every member stacked on one of them, sorted.
pub fn removal(spec: &Spec, ids: &[&str]) -> Result<Vec<String>, String> {
    if ids.is_empty() {
        return Err("rerun: --without names no member".into());
    }
    let round: Vec<&str> = spec.members.iter().map(|m| m.bead.as_str()).collect();
    if let Some(stranger) = ids.iter().find(|i| !round.contains(i)) {
        return Err(format!("rerun: {stranger} is not a member of {}; its members: {}", spec.batch, round.join(", ")));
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
        .flat_map(|rest| batcher::pathattr::named_paths(rest.split_whitespace().next().unwrap_or("")))
        .collect()
}

fn is_test_file(path: &str) -> bool {
    path.contains("/tests/") || path.ends_with("/tests.rs")
}

pub fn marks(output: &str, path: &str) -> Vec<Mark> {
    let stem = path.rsplit('/').next().and_then(|f| f.strip_suffix(".rs")).unwrap_or("");
    let binaries: Vec<String> = failing_tests(output)
        .iter()
        .filter_map(|l| batcher::unitattr::failing_words(l).map(|[_, bin, _]| bin.rsplit("::").next().unwrap_or(bin).to_string()))
        .collect();
    let at_panic = panic_locations(output).iter().any(|p| path == p || path.ends_with(&format!("/{p}")) || p.ends_with(&format!("/{path}")));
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
            let hits = batcher::pathattr::named_among(output, &m.files).into_iter().map(|p| (p.clone(), marks(output, p))).collect();
            (m.bead.clone(), hits)
        })
        .collect()
}

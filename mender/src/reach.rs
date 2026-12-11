//! Whether each member's change reaches the packages of the failing tests in the build graph:
//! a reading for the pack, never a verdict.

use batcher::unitattr::{PackageGraph, Reach};
use lifecycle::mending::UnreachedRerun;

use crate::pack::tail;
use crate::pack::{Member, Spec};
use crate::verbs::World;

/// The failing packages and each member's reach of them.
type Reading = (Vec<String>, Vec<(String, Reach)>);

fn reading(w: &dyn World, spec: &Spec, members: &[Member]) -> Result<Reading, String> {
    let dir = spec.tree.as_deref().unwrap_or(&spec.repo);
    let meta = w.cargo_metadata(dir)?;
    let graph = PackageGraph::from_metadata(&meta)
        .ok_or_else(|| "cargo metadata of the workspace was not readable".to_string())?;
    let failing = graph.failing_packages(&spec.output);
    let per = members
        .iter()
        .map(|m| (m.bead.clone(), graph.reach(&m.files, &failing)))
        .collect();
    Ok((failing, per))
}

pub fn report(w: &dyn World, spec: &Spec, members: &[Member]) -> String {
    let (failing, per) = match reading(w, spec, members) {
        Ok(r) => r,
        Err(why) => {
            let mut out = format!("failing packages: cannot tell: {why}\n");
            for m in members {
                out.push_str(&format!("- {}: cannot tell: {why}\n", m.bead));
            }
            return out;
        }
    };
    let mut out = format!(
        "failing packages: {}\n",
        if failing.is_empty() {
            "none named by the output".to_string()
        } else {
            failing.join(", ")
        }
    );
    for (bead, reach) in per {
        out.push_str(&match reach {
            Reach::Reaches(via) => format!("- {bead}: reaches, through {}\n", via.join(", ")),
            Reach::NotReach => format!("- {bead}: does not reach\n"),
            Reach::CannotTell(why) => format!("- {bead}: cannot tell: {why}\n"),
        });
    }
    out
}

/// The round's one rerun for unreachability of this red, as the pack and the refusal read it.
pub fn earlier_rerun(w: &dyn World, spec: &Spec) -> Option<UnreachedRerun> {
    let dir = spec.probes.as_deref()?;
    let text = w.read(&UnreachedRerun::path(dir, &spec.suite)).ok()?;
    UnreachedRerun::from_json(&text).ok()
}

pub fn earlier_report(rerun: &UnreachedRerun) -> String {
    format!(
        "The round reran {} once on the same tree after a mender answered unreached; the rerun was {}.\n\nThat mender's reading:\n{}\n\nFirst run (tail):\n```\n{}\n```\n\nRerun (tail):\n```\n{}\n```\n",
        rerun.suite,
        rerun.answer,
        rerun.reading,
        tail(&rerun.first_output, 60),
        tail(&rerun.rerun_output, 60)
    )
}

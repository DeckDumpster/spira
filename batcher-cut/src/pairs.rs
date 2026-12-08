//! The merge verdict of every pair of waiting items whose changes overlap, read from their
//! branches and the lifecycle rows alone: never from an item's text.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use spira_config::rebase_check::{self, Pair};

use batcher::core::Member;

use crate::io::{self, Cause, Env, LeftOut, Repo};

const STATES: &str = "SUBMITTED,CERTIFIED,IN_DELIVERY";
const WAITING: [&str; 3] = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

#[derive(Debug, PartialEq, Clone)]
pub struct PairVerdict {
    pub a: String,
    pub b: String,
    pub state_a: String,
    pub state_b: String,
    pub tip_a: String,
    pub tip_b: String,
    pub base: String,
    pub verdict: Pair,
}

impl PairVerdict {
    pub fn kind(&self) -> &'static str {
        match self.verdict {
            Pair::Disjoint => "disjoint",
            Pair::Merge => "merge",
            Pair::Conflict { .. } => "conflict",
            Pair::Contains { .. } => "contains",
            Pair::Unknown(_) => "unknown",
        }
    }

    pub fn names(&self, bead: &str) -> bool {
        self.a == bead || self.b == bead
    }

    pub fn json(&self) -> Value {
        let (paths, outer, inner, error) = match &self.verdict {
            Pair::Conflict { paths } => (paths.clone(), Value::Null, Value::Null, Value::Null),
            Pair::Contains { outer, inner } => (
                Vec::new(),
                json!(self.owner(outer)),
                json!(self.owner(inner)),
                Value::Null,
            ),
            Pair::Unknown(e) => (Vec::new(), Value::Null, Value::Null, json!(e)),
            _ => (Vec::new(), Value::Null, Value::Null, Value::Null),
        };
        json!({"a": self.a, "b": self.b, "state_a": self.state_a, "state_b": self.state_b, "tip_a": self.tip_a, "tip_b": self.tip_b,
               "base": self.base, "verdict": self.kind(), "paths": paths, "outer": outer, "inner": inner, "error": error})
    }

    fn owner(&self, tip: &str) -> &str {
        if tip == self.tip_a {
            &self.a
        } else {
            &self.b
        }
    }

    pub fn line(&self) -> String {
        let head = format!(
            "{} ({}) {} ({}): {}",
            self.a,
            self.state_a,
            self.b,
            self.state_b,
            self.kind()
        );
        match &self.verdict {
            Pair::Conflict { paths } => format!("{head} {}", paths.join(" ")),
            Pair::Contains { outer, inner } => {
                format!("{head} {} carries {}", self.owner(outer), self.owner(inner))
            }
            Pair::Unknown(e) => format!("{head} {}", e.lines().next().unwrap_or("")),
            _ => head,
        }
    }
}

fn git_in(dir: &Path) -> impl Fn(&[&str]) -> (i32, String) + '_ {
    move |args| match crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(dir)
            .args(args),
    ) {
        Ok(o) => {
            let mut out = String::from_utf8_lossy(&o.stdout).to_string();
            let code = o.status.code().unwrap_or(-1);
            if !(0..=1).contains(&code) {
                out.push_str(&String::from_utf8_lossy(&o.stderr));
            }
            (code, out)
        }
        Err(e) => (-1, e.to_string()),
    }
}

pub fn cache_dir(run: &Path, repo: &str) -> PathBuf {
    run.join("sift").join("pairs").join(repo)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

fn cache_name(base: &str, a: &str, b: &str) -> String {
    format!("{}-{}-{}.json", short(base), short(a), short(b))
}

fn to_json(p: &Pair) -> Option<Value> {
    Some(match p {
        Pair::Disjoint => json!({"kind": "disjoint"}),
        Pair::Merge => json!({"kind": "merge"}),
        Pair::Conflict { paths } => json!({"kind": "conflict", "paths": paths}),
        Pair::Contains { outer, inner } => {
            json!({"kind": "contains", "outer": outer, "inner": inner})
        }
        Pair::Unknown(_) => return None,
    })
}

fn from_json(v: &Value) -> Option<Pair> {
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
    Some(match v.get("kind")?.as_str()? {
        "disjoint" => Pair::Disjoint,
        "merge" => Pair::Merge,
        "conflict" => Pair::Conflict {
            paths: v
                .get("paths")?
                .as_array()?
                .iter()
                .filter_map(|p| p.as_str().map(String::from))
                .collect(),
        },
        "contains" => Pair::Contains {
            outer: text("outer")?,
            inner: text("inner")?,
        },
        _ => return None,
    })
}

/// Every non-disjoint verdict between two of `repo`'s unlanded queued items, in the order of
/// their ids. A verdict is read from `<run>/sift/pairs/<repo>/` when the landing ref and both
/// tips are the ones it was made at; cache files of any other key are removed.
pub fn pairs(env: &Env, repo: &Repo) -> Result<Vec<PairVerdict>, String> {
    Ok(examine(env, repo)?.0)
}

/// The non-disjoint pairs, with how many items were examined and how many pairs judged.
pub fn examine(env: &Env, repo: &Repo) -> Result<(Vec<PairVerdict>, usize, usize), String> {
    let rows: Vec<Value> = serde_json::from_str(&io::lcq(env, &["list", "--state", STATES])?)
        .map_err(|e| format!("spira-lc list: unparsed reply: {e}"))?;
    let branches = io::repo_branch_tips(repo)?;
    let mut items: Vec<(String, String, String)> = rows
        .iter()
        .filter(|r| {
            r.get("repo")
                .and_then(Value::as_str)
                .is_none_or(|n| n == repo.name)
        })
        .filter_map(|r| {
            let id = r.get("bead_id")?.as_str()?.to_string();
            let tip = r.get("tip")?.as_str()?.to_string();
            let state = r.get("state")?.as_str()?.to_string();
            (WAITING.contains(&state.as_str()) && branches.get(&id) == Some(&tip))
                .then_some((id, state, tip))
        })
        .collect();
    items.sort();
    let git = git_in(&repo.path);
    let (code, out) = git(&[
        "rev-parse",
        "--verify",
        &format!("{}^{{commit}}", repo.base),
    ]);
    if code != 0 {
        return Err(format!(
            "{}: cannot resolve the landing ref: {}",
            repo.base,
            out.trim()
        ));
    }
    let base = out.trim().to_string();
    let dir = cache_dir(&env.run, &repo.name);
    let mut keep = BTreeSet::new();
    let mut found = Vec::new();
    for (i, (a, state_a, tip_a)) in items.iter().enumerate() {
        for (b, state_b, tip_b) in &items[i + 1..] {
            let name = cache_name(&base, tip_a, tip_b);
            let cached = std::fs::read_to_string(dir.join(&name))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .and_then(|v: Value| from_json(&v));
            let verdict = cached.unwrap_or_else(|| {
                let v = rebase_check::pair(&git, &base, tip_a, tip_b);
                if let Some(j) = to_json(&v) {
                    let _ = std::fs::create_dir_all(&dir)
                        .and_then(|_| std::fs::write(dir.join(&name), j.to_string()));
                }
                v
            });
            keep.insert(name);
            if verdict != Pair::Disjoint {
                found.push(PairVerdict {
                    a: a.clone(),
                    b: b.clone(),
                    state_a: state_a.clone(),
                    state_b: state_b.clone(),
                    tip_a: tip_a.clone(),
                    tip_b: tip_b.clone(),
                    base: base.clone(),
                    verdict,
                });
            }
        }
    }
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if !keep.contains(e.file_name().to_string_lossy().as_ref()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok((
        found,
        items.len(),
        items.len() * items.len().saturating_sub(1) / 2,
    ))
}

/// The causes that clear with no agent's work, so a conflicting partner is waited for.
fn clears_alone(c: &Cause) -> bool {
    matches!(
        c,
        Cause::NoSift
            | Cause::GateUnjudged { .. }
            | Cause::Uncertified
            | Cause::TipMoved { .. }
            | Cause::Partner { .. }
    )
}

/// What the cut does with the pairs that conflict or contain: a member whose partner waits
/// for a cause that clears alone moves to the left-out set, naming the partner (and so, in turn,
/// its own partners); the others carry their remaining partners in `entangled`. A partner out
/// for any other cause holds nobody. `outside` is every waiting item the pool does not hold.
pub fn entangle(
    pool: Vec<Member>,
    outside: &[LeftOut],
    verdicts: &[PairVerdict],
) -> (Vec<Member>, Vec<LeftOut>) {
    let linked =
        |v: &PairVerdict| matches!(v.verdict, Pair::Conflict { .. } | Pair::Contains { .. });
    let mut pool = pool;
    let mut held: Vec<LeftOut> = Vec::new();
    loop {
        let waiting: Vec<&LeftOut> = outside
            .iter()
            .chain(held.iter())
            .filter(|l| clears_alone(&l.cause))
            .collect();
        let found = pool.iter().find_map(|m| {
            verdicts
                .iter()
                .filter(|v| linked(v) && v.names(&m.id))
                .find_map(|v| {
                    let partner = if v.a == m.id { &v.b } else { &v.a };
                    let out = waiting.iter().find(|l| &l.id == partner)?;
                    Some((m.id.clone(), v, partner.clone(), out.tag()))
                })
        });
        let Some((id, v, partner, partner_cause)) = found else {
            break;
        };
        let at = pool.iter().position(|m| m.id == id).unwrap();
        let m = pool.remove(at);
        let via = match &v.verdict {
            Pair::Conflict { paths } => paths.join(" "),
            Pair::Contains { outer, .. } if *outer == m.tip => "it contains it".to_string(),
            _ => "it is contained by it".to_string(),
        };
        held.push(LeftOut {
            id,
            tip: m.tip,
            cause: Cause::Partner {
                partner,
                partner_cause,
                via,
            },
        });
    }
    let ids: BTreeSet<String> = pool.iter().map(|m| m.id.clone()).collect();
    for m in &mut pool {
        m.entangled = verdicts
            .iter()
            .filter(|v| linked(v) && v.names(&m.id))
            .map(|v| {
                if v.a == m.id {
                    v.b.clone()
                } else {
                    v.a.clone()
                }
            })
            .filter(|p| ids.contains(p))
            .collect();
    }
    (pool, held)
}

/// [`entangle`] for a cut: `certified` is every `(id, tip)` that reached the screen, and the
/// ones `screened` lacks wait on their sift pass. Returns the pool and `left` with the held members added.
pub fn hold_for_partners(
    certified: &[(String, String)],
    screened: Vec<Member>,
    mut left: Vec<LeftOut>,
    verdicts: &[PairVerdict],
) -> (Vec<Member>, Vec<LeftOut>) {
    let unsifted = certified
        .iter()
        .filter(|(id, _)| !screened.iter().any(|m| &m.id == id))
        .map(|(id, tip)| LeftOut {
            id: id.clone(),
            tip: tip.clone(),
            cause: Cause::NoSift,
        });
    let outside: Vec<LeftOut> = left.iter().cloned().chain(unsifted).collect();
    let (screened, held) = entangle(screened, &outside, verdicts);
    left.extend(held);
    (screened, left)
}

/// `(outer, inner)` of every containment between two members of `pool`.
pub fn containments(pool: &[Member], verdicts: &[PairVerdict]) -> Vec<(String, String)> {
    verdicts
        .iter()
        .filter_map(|v| match &v.verdict {
            Pair::Contains { outer, inner } => {
                Some((v.owner(outer).to_string(), v.owner(inner).to_string()))
            }
            _ => None,
        })
        .filter(|(o, i)| pool.iter().any(|m| &m.id == o) && pool.iter().any(|m| &m.id == i))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::judge::bare_member;

    fn conflict(a: &str, b: &str) -> PairVerdict {
        PairVerdict {
            a: a.into(),
            b: b.into(),
            state_a: "CERTIFIED".into(),
            state_b: "CERTIFIED".into(),
            tip_a: format!("t-{a}"),
            tip_b: format!("t-{b}"),
            base: "base".into(),
            verdict: Pair::Conflict {
                paths: vec!["list.rs".into()],
            },
        }
    }

    fn out(id: &str, cause: Cause) -> LeftOut {
        LeftOut {
            id: id.into(),
            tip: format!("t-{id}"),
            cause,
        }
    }

    fn pool() -> Vec<Member> {
        vec![bare_member("sp-a", "t-sp-a")]
    }

    #[test_id(tm3p81k)]
    #[test]
    fn a_member_whose_conflicting_partner_has_no_sift_pass_waits_and_is_noted_naming_it() {
        let (kept, held) = entangle(
            pool(),
            &[out("sp-b", Cause::NoSift)],
            &[conflict("sp-a", "sp-b")],
        );
        assert!(kept.is_empty());
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].tag(), "conflict-partner");
        let mut notes = Vec::new();
        let dir = testkit::TempDir::new("partner-note");
        io::announce_with(dir.path(), "r", &held, &mut |id, text| {
            notes.push((id.to_string(), text.to_string()));
            Ok(())
        });
        assert_eq!(
            notes,
            [("sp-a".to_string(), "batcher r: sp-a left out of the cut: it conflicts with sp-b (list.rs), which is waiting: no-sift — sp-b joining a cut readmits both".to_string())]
        );
    }

    #[test_id(tw2c94h)]
    #[test]
    fn a_partner_left_out_for_a_cause_that_needs_an_agent_holds_nobody() {
        let (kept, held) = entangle(
            pool(),
            &[out("sp-b", Cause::Held(vec!["x".into()]))],
            &[conflict("sp-a", "sp-b")],
        );
        assert_eq!(
            kept.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["sp-a"]
        );
        assert!(held.is_empty() && kept[0].entangled.is_empty());
    }

    #[test_id(tq7r5ze)]
    #[test]
    fn a_forge_member_waits_for_a_conflicting_partner_that_is_not_yet_certified() {
        let (kept, held) = entangle(
            pool(),
            &[out("sp-b", Cause::Uncertified)],
            &[conflict("sp-b", "sp-a")],
        );
        assert!(kept.is_empty());
        assert!(
            matches!(&held[0].cause, Cause::Partner { partner, partner_cause, .. } if partner == "sp-b" && partner_cause == "uncertified")
        );
    }

    #[test_id(ty4h2bn)]
    #[test]
    fn a_cut_leaves_out_a_member_whose_partner_was_not_screened_and_announces_only_the_member() {
        let certified = [
            ("sp-a".to_string(), "t-sp-a".to_string()),
            ("sp-b".to_string(), "t-sp-b".to_string()),
        ];
        let (kept, left) =
            hold_for_partners(&certified, pool(), vec![], &[conflict("sp-a", "sp-b")]);
        assert!(kept.is_empty());
        assert_eq!(
            left.iter()
                .map(|l| (l.id.as_str(), l.tag()))
                .collect::<Vec<_>>(),
            [("sp-a", "conflict-partner".to_string())]
        );
    }

    #[test_id(tn6d0xv)]
    #[test]
    fn a_member_waiting_on_a_partner_holds_its_own_conflicting_partners() {
        let pool = vec![bare_member("sp-a", "t-sp-a"), bare_member("sp-c", "t-sp-c")];
        let (kept, held) = entangle(
            pool,
            &[out("sp-b", Cause::NoSift)],
            &[conflict("sp-a", "sp-b"), conflict("sp-a", "sp-c")],
        );
        assert!(kept.is_empty());
        assert_eq!(held.len(), 2);
    }

    #[test_id(t5y8kq2)]
    #[test]
    fn pool_members_in_conflict_carry_each_other_as_entangled() {
        let pool = vec![bare_member("sp-a", "t-sp-a"), bare_member("sp-c", "t-sp-c")];
        let (kept, held) = entangle(pool, &[], &[conflict("sp-a", "sp-c")]);
        assert!(held.is_empty());
        assert_eq!(
            (kept[0].entangled.clone(), kept[1].entangled.clone()),
            (vec!["sp-c".to_string()], vec!["sp-a".to_string()])
        );
    }
}

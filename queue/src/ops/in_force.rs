//! Whether a member's content blocker changes round machinery the running release lacks: the
//! hand open's and stage's twin of the cut's rule (batcher-cut/DESIGN.md "Left-out beads").

use std::cell::OnceCell;
use std::path::Path;

use spira_pub::unjudged;

use super::{actor, Ctx, World};
use crate::cli::Carried;
use crate::ports::ReleaseManifest;
use crate::records::{one_line, Kv};

/// Why a member is not cleared.
pub(super) enum Held {
    /// The blocker changes an owned path the release lacks.
    Lacks { dep: String },
    /// The blocker's landing proof names a commit the release does not contain.
    LacksAt { dep: String, commit: String },
    /// A blocker's row names no commit to judge: only a claim admits the member. `also` holds
    /// every further such blocker.
    Unjudged {
        dep: String,
        error: String,
        also: Vec<String>,
    },
    /// Something could not be read this time.
    Unread { dep: String, error: String },
}

/// The refusal for a held member, as (skip class, line); `verb` says what did not happen to it.
pub(super) fn refusal(id: &str, held: &Held, verb: &str) -> (&'static str, String) {
    match held {
        Held::Lacks { dep } => ("not-in-force", format!("{id}: blocked by {dep}, which changes the round machinery (`gate.steps` own) the running release lacks — waits for the release carrying {dep}; not {verb}")),
        Held::LacksAt { dep, commit } => ("not-in-force", format!("{id}: blocked by {dep}, landed at {commit}, which the running release lacks — {}; not {verb}", unjudged::wait_exit(commit))),
        Held::Unjudged { dep, error, also } => {
            let exits = std::iter::once(dep)
                .chain(also)
                .map(|d| unjudged::exit(d))
                .collect::<Vec<_>>()
                .join("; and ");
            ("in-force-unread", format!("{id}: whether the release carries {dep} could not be read: {error} — not {verb}; {exits}"))
        }
        Held::Unread { dep, error } => ("in-force-unread", format!("{id}: whether the release carries {dep} could not be read: {error} — not {verb}")),
    }
}

/// What a row that is LANDED offers to judge it by.
enum Landed {
    /// The member's own tip.
    Tip(String),
    /// A commit on the landing ref that its landing proof names.
    Proof(String),
    Nothing(String),
}

/// One open's or stage's judge. `base_sha` is the landing ref, whose `gate.steps` declares what
/// is owned.
pub(super) struct InForce<'a> {
    w: &'a World<'a>,
    c: &'a Ctx,
    path: &'a Path,
    base_sha: &'a str,
    claims: &'a [Carried],
    def: OnceCell<Result<Option<gate::def::Def>, String>>,
    release: OnceCell<Result<ReleaseManifest, String>>,
}

impl<'a> InForce<'a> {
    pub(super) fn new(
        w: &'a World<'a>,
        c: &'a Ctx,
        path: &'a Path,
        base_sha: &'a str,
        claims: &'a [Carried],
    ) -> Self {
        InForce {
            w,
            c,
            path,
            base_sha,
            claims,
            def: OnceCell::new(),
            release: OnceCell::new(),
        }
    }

    /// Clears the condition of each blocker whose row is now judgeable or no longer LANDED.
    pub(super) fn settle_raised(&self) {
        let raised = unjudged::raised(&self.c.s.run, &self.c.r.name);
        if raised.is_empty() {
            return;
        }
        let Ok(rows) = self.w.lc.bead_rows_of(&raised) else {
            return;
        };
        for dep in raised {
            let row = rows.iter().find(|r| r.bead_id == dep);
            let stands = match row.filter(|r| r.state == "LANDED") {
                Some(r) => !matches!(
                    self.landed(&dep, r.tip.as_deref(), r.reason.as_deref()),
                    Ok(Landed::Tip(_) | Landed::Proof(_))
                ),
                None => false,
            };
            if !stands {
                let retain = |topic: &str, value: Option<&serde_json::Value>| {
                    self.w.rounds.retain(&self.c.s.run, topic, value)
                };
                if let Err(e) = unjudged::clear(&retain, &self.c.s.run, &self.c.r.name, &dep) {
                    self.w.err(format!(
                        "queue round: the condition on {dep} was not cleared: {e}"
                    ));
                }
            }
        }
    }

    fn raise(&self, dep: &str) {
        let retain = |topic: &str, value: Option<&serde_json::Value>| {
            self.w.rounds.retain(&self.c.s.run, topic, value)
        };
        let now = self.w.clock.now();
        if let Err(e) = unjudged::raise(&retain, &self.c.s.run, &self.c.r.name, dep, now) {
            self.w.err(format!(
                "queue round: the condition on {dep} was not raised: {e}"
            ));
        }
    }

    /// The claimed blockers the member needed, when nothing holds it: it has no content blocker
    /// that changes an owned path the release lacks. `blockers_in_round` is (id, tip) of each
    /// member that would ride with it or ahead of it.
    pub(super) fn judge(
        &self,
        member_id: &str,
        blockers_in_round: &[(String, String)],
    ) -> Result<Vec<Carried>, Held> {
        if self.c.r.name == self.c.s.home_repo && self.c.s.home_ships_release == Some(false) {
            return Ok(Vec::new());
        }
        let unread = |dep: &str, error: String| Held::Unread {
            dep: dep.to_string(),
            error,
        };
        let def = self.def.get_or_init(|| {
            let Some(text) = self
                .w
                .git
                .read_at(self.path, self.base_sha, gate::def::PATH)?
            else {
                return Ok(None);
            };
            gate::def::parse(&text)
                .map(|d| (!d.own.is_empty()).then_some(d))
                .map_err(|e| format!("{} on the landing ref does not read: {e}", gate::def::PATH))
        });
        let def = match def {
            Ok(None) => return Ok(Vec::new()),
            Ok(Some(d)) => d,
            Err(e) => return Err(unread("its blockers", e.clone())),
        };
        let mut claimed = Vec::new();
        let mut unclaimed: Vec<(String, String)> = Vec::new();
        let mut held = None;
        for dep in self
            .content_blockers(member_id)
            .map_err(|e| unread("its blockers", e))?
        {
            match self.holds(def, &dep, blockers_in_round) {
                Ok(None) => {}
                Ok(Some(Held::Unjudged { dep, error, .. })) => {
                    self.raise(&dep);
                    match self.claims.iter().find(|c| c.dep == dep) {
                        Some(claim) => claimed.push(claim.clone()),
                        None => unclaimed.push((dep, error)),
                    }
                }
                Ok(Some(other)) => {
                    held.get_or_insert(other);
                }
                Err(e) => {
                    held.get_or_insert(unread(&dep, e));
                }
            }
        }
        let mut unclaimed = unclaimed.into_iter();
        if let Some((dep, error)) = unclaimed.next() {
            let also = unclaimed.map(|(d, _)| d).collect();
            return Err(Held::Unjudged { dep, error, also });
        }
        held.map_or(Ok(claimed), Err)
    }

    /// The content store's edges, not only the row's `blocked_by`: that mirror lags, and drops a
    /// blocker once it lands.
    fn content_blockers(&self, id: &str) -> Result<Vec<String>, String> {
        let rows = self.w.bd.show(&[id.to_string()])?;
        let row = rows
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| format!("{id} has no content row"))?;
        Ok(row
            .dependencies
            .into_iter()
            .filter(|d| spira_config::edges::blocks(spira_config::edges::Edge::Dep(&d.kind)))
            .map(|d| d.depends_on_id)
            .collect())
    }

    fn landed(&self, dep: &str, tip: Option<&str>, reason: Option<&str>) -> Result<Landed, String> {
        let tip = tip.unwrap_or_default();
        if lifecycle::bead::is_full_sha(tip) {
            return Ok(Landed::Tip(tip.to_string()));
        }
        if let Some(sha) = reason.and_then(lifecycle::bead::proof_commit) {
            let known = self
                .w
                .git
                .rev_parse(self.path, &format!("{sha}^{{commit}}"))
                .is_some();
            if known && self.w.git.ancestry(self.path, sha, self.base_sha)? {
                return Ok(Landed::Proof(sha.to_string()));
            }
        }
        Ok(Landed::Nothing(format!(
            "its LANDED row for {dep} carries no full-sha tip (`{tip}`) and its reason names no commit on the landing ref (`{}`)",
            one_line(reason.unwrap_or_default())
        )))
    }

    fn holds(
        &self,
        def: &gate::def::Def,
        dep: &str,
        in_round: &[(String, String)],
    ) -> Result<Option<Held>, String> {
        let riding = in_round
            .iter()
            .find(|(id, _)| id == dep)
            .map(|(_, tip)| tip.clone());
        let landed = match riding {
            Some(_) => None,
            None => {
                let rows = self
                    .w
                    .lc
                    .bead_rows_of(&[dep.to_string()])
                    .map_err(|e| format!("its blocker's state could not be read: {e}"))?;
                let row = rows.into_iter().find(|r| {
                    r.bead_id == dep
                        && r.state == "LANDED"
                        && r.repo.as_deref().is_none_or(|n| n == self.c.r.name)
                });
                let Some(row) = row else { return Ok(None) };
                Some(self.landed(dep, row.tip.as_deref(), row.reason.as_deref())?)
            }
        };
        let release = self
            .release
            .get_or_init(|| self.w.env.release_manifest())
            .as_ref()
            .map_err(Clone::clone)?;
        if release.repo != self.c.r.name {
            return Ok(None);
        }
        let paths = match (riding, landed) {
            (Some(tip), _) => self.changed_since_fork(self.base_sha, &tip)?,
            (None, Some(Landed::Tip(sha))) => self.landed_paths(&release.commit, &sha)?,
            (None, Some(Landed::Proof(commit))) => {
                let carried = self.w.git.ancestry(self.path, &commit, &release.commit)?;
                return Ok((!carried).then(|| Held::LacksAt {
                    dep: dep.to_string(),
                    commit,
                }));
            }
            (None, Some(Landed::Nothing(error))) => {
                return Ok(Some(Held::Unjudged {
                    dep: dep.to_string(),
                    error,
                    also: Vec::new(),
                }))
            }
            (None, None) => Vec::new(),
        };
        Ok(paths.iter().any(|p| def.owns(p)).then(|| Held::Lacks {
            dep: dep.to_string(),
        }))
    }

    /// `git diff a...b`.
    fn changed_since_fork(&self, a: &str, b: &str) -> Result<Vec<String>, String> {
        let from = self.w.git.fork_point(self.path, a, b)?;
        self.changed(&from, b)
    }

    fn changed(&self, a: &str, b: &str) -> Result<Vec<String>, String> {
        Ok(self
            .w
            .git
            .numstat(self.path, a, b)?
            .into_iter()
            .map(|(p, ..)| p)
            .collect())
    }

    /// The paths the LANDED change at `sha` touched that the release `commit` lacks: none when
    /// `sha` is off the landing ref or already in `commit`; else its landing merge's diff against
    /// its first parent, or `commit...sha` when no merge took it in.
    fn landed_paths(&self, commit: &str, sha: &str) -> Result<Vec<String>, String> {
        let git = self.w.git;
        if !git.ancestry(self.path, sha, self.base_sha)? || git.ancestry(self.path, sha, commit)? {
            return Ok(Vec::new());
        }
        let log = git.log_range(self.path, &format!("{sha}..{}", self.base_sha))?;
        // Newest first: the last match is the merge that first took `sha` in.
        match log
            .iter()
            .rev()
            .find(|m| m.parents.iter().skip(1).any(|p| p == sha))
        {
            Some(m) => self.changed(&m.parents[0], &m.sha),
            None => self.changed_since_fork(commit, sha),
        }
    }
}

/// Each claim a round was admitted on, on its record: who claimed it, as whom, and why.
pub(super) fn record_claims(w: &World, kv: &mut Kv, by: &str, claims: &[Carried]) {
    for c in claims {
        let key = format!("{CARRIED}{}", c.dep);
        if kv.get(&key).is_none() {
            kv.push(
                &key,
                &format!(
                    "by={by} actor={} evidence={}",
                    actor(w),
                    one_line(&c.evidence)
                ),
            );
        }
    }
}

/// `fields` with the claims a round's record holds, for its event.
pub(super) fn with_claims(
    mut fields: Vec<(&'static str, String)>,
    kv: &Kv,
) -> Vec<(&'static str, String)> {
    let claims: Vec<String> = kv
        .lines
        .iter()
        .filter_map(|(k, v)| Some(format!("{}: {v}", k.strip_prefix(CARRIED)?)))
        .collect();
    if !claims.is_empty() {
        fields.push(("carried", claims.join("; ")));
    }
    fields
}

pub(super) const CARRIED: &str = "carried.";

/// The claims that cleared no member, said so a caller does not believe one was recorded.
pub(super) fn say_unused(w: &World, label: &str, claims: &[Carried], used: &[Carried]) {
    for c in claims.iter().filter(|c| !used.contains(c)) {
        w.err(format!(
            "queue {label}: --carried {} cleared no admitted member — not recorded",
            c.dep
        ));
    }
}

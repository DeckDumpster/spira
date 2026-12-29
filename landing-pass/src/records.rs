//! The pass's own files under $SPIRA_RUN (DESIGN.md §2.4).

use crate::model::{RunRecord, StatusFile};
use crate::ports::Git;
use crate::util::atomic_write;
use spira_config::branch_key::branch_key;
use spira_pub::report::Bus;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// What is asked of a tip against one base commit; each answer is fixed for that pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Question {
    Ancestor,
    Content,
}

impl Question {
    fn word(self) -> &'static str {
        match self {
            Question::Ancestor => "ancestor",
            Question::Content => "content",
        }
    }
    fn parse(word: &str) -> Option<Question> {
        [Question::Ancestor, Question::Content]
            .into_iter()
            .find(|q| q.word() == word)
    }
}

/// One repository's answers against `base`; only those consulted are written back.
#[derive(Debug)]
struct RepoGraph {
    base: String,
    /// (answer, consulted this pass)
    known: BTreeMap<(String, Question), (bool, bool)>,
}

impl RepoGraph {
    /// A missing or unreadable file, or one for another base commit, is empty.
    fn load(file: &Path, base: &str) -> RepoGraph {
        let text = fs::read_to_string(file).unwrap_or_default();
        let mut lines = text.lines();
        let mut known = BTreeMap::new();
        if lines.next() == Some(base) {
            for l in lines {
                let mut f = l.split(' ');
                let (Some(tip), Some(q), Some(a @ ("0" | "1")), None) = (
                    f.next(),
                    f.next().and_then(Question::parse),
                    f.next(),
                    f.next(),
                ) else {
                    continue;
                };
                known.insert((tip.to_string(), q), (a == "1", false));
            }
        }
        RepoGraph {
            base: base.to_string(),
            known,
        }
    }

    fn render(&self) -> String {
        let mut out = format!("{}\n", self.base);
        for ((tip, q), (a, _)) in self.known.iter().filter(|(_, (_, consulted))| *consulted) {
            out.push_str(&format!("{tip} {} {}\n", q.word(), u8::from(*a)));
        }
        out
    }
}

/// The graph answers remembered across passes, one file per repository under
/// `$SPIRA_RUN/landing-graph/`, each loaded once a pass.
#[derive(Debug, Default)]
pub struct Graphs(RefCell<HashMap<String, RepoGraph>>);

/// The repository and base ref a graph question is asked against.
#[derive(Clone, Copy)]
pub struct Against<'a> {
    pub files: &'a Files,
    pub git: &'a dyn Git,
    pub name: &'a str,
    pub path: &'a Path,
    pub base_fq: &'a str,
}

impl Against<'_> {
    fn base_sha(&self) -> Option<String> {
        self.git.rev_parse(self.path, self.base_fq)
    }
}

impl Graphs {
    fn file(files: &Files, name: &str) -> PathBuf {
        files.graph_dir().join(name)
    }

    /// Run `f` on the repository's answers for `base`; a base that moved mid-pass starts empty.
    fn with<T>(&self, at: Against, base: &str, f: impl FnOnce(&mut RepoGraph) -> T) -> T {
        let mut all = self.0.borrow_mut();
        let g = all
            .entry(at.name.to_string())
            .or_insert_with(|| RepoGraph::load(&Graphs::file(at.files, at.name), base));
        if g.base != base {
            *g = RepoGraph {
                base: base.to_string(),
                known: BTreeMap::new(),
            };
        }
        f(g)
    }

    fn get(&self, at: Against, base: &str, tip: &str, q: Question) -> Option<bool> {
        self.with(at, base, |g| {
            g.known
                .get_mut(&(tip.to_string(), q))
                .map(|(a, consulted)| {
                    *consulted = true;
                    *a
                })
        })
    }

    fn put(&self, at: Against, base: &str, tip: &str, q: Question, answer: bool) {
        self.with(at, base, |g| {
            g.known.insert((tip.to_string(), q), (answer, true))
        });
    }

    /// The remembered answer for `tip`, else `ask`'s. It is kept only if git answered and the
    /// base and, per `still`, the thing asked about did not move meanwhile.
    pub fn answer(
        &self,
        at: Against,
        tip: &str,
        q: Question,
        still: impl FnOnce() -> bool,
        ask: impl FnOnce() -> bool,
    ) -> bool {
        let Some(base) = at.base_sha() else {
            return ask();
        };
        if let Some(a) = self.get(at, &base, tip, q) {
            return a;
        }
        let faults = at.git.unanswered();
        let a = ask();
        if at.git.unanswered() == faults && still() && at.base_sha().as_ref() == Some(&base) {
            self.put(at, &base, tip, q, a);
        }
        a
    }

    /// `br`'s content answer, remembered under `tip` only while `br` is still at it.
    pub fn content_on_base(&self, at: Against, br: &str, tip: &str) -> bool {
        let still = || at.git.rev_parse(at.path, br).as_deref() == Some(tip);
        self.answer(at, tip, Question::Content, still, || {
            at.git.content_on_base(at.path, br, at.base_fq)
        })
    }

    /// The branches of `refs` merged into the base: from memory when it answers for every
    /// tip, else from one `merged_spira_refs`.
    pub fn merged(&self, at: Against, refs: &[(String, String)]) -> HashSet<String> {
        if refs.is_empty() {
            return HashSet::new();
        }
        let Some(base) = at.base_sha() else {
            return at.git.merged_spira_refs(at.path, at.base_fq);
        };
        let known: Vec<Option<bool>> = refs
            .iter()
            .map(|(_, tip)| self.get(at, &base, tip, Question::Ancestor))
            .collect();
        if known.iter().all(Option::is_some) {
            return refs
                .iter()
                .zip(known)
                .filter(|(_, a)| *a == Some(true))
                .map(|((br, _), _)| br.clone())
                .collect();
        }
        let faults = at.git.unanswered();
        let merged = at.git.merged_spira_refs(at.path, at.base_fq);
        let now = at.git.spira_refs(at.path);
        if at.git.unanswered() == faults && at.base_sha().as_ref() == Some(&base) {
            for r in refs.iter().filter(|r| now.contains(r)) {
                self.put(at, &base, &r.1, Question::Ancestor, merged.contains(&r.0));
            }
        }
        merged
    }

    /// Write the repository's consulted answers; with none asked this pass, drop its file.
    pub fn write(&self, files: &Files, name: &str) {
        let file = Graphs::file(files, name);
        match self.0.borrow().get(name) {
            Some(g) => drop(atomic_write(&file, &g.render())),
            None => drop(fs::remove_file(file)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredRecord {
    pub branch: String,
    pub repo: String,
    pub count: u32,
    pub since: u64,
    pub last: u64,
}

impl DeferredRecord {
    pub fn render(&self) -> String {
        format!(
            "branch={}\nrepo={}\ncount={}\nsince={}\nlast={}\n",
            self.branch, self.repo, self.count, self.since, self.last
        )
    }

    /// A bare-number file (the pre-record counter) reads as a count with no branch.
    pub fn parse(t: &str) -> Option<DeferredRecord> {
        let mut r = DeferredRecord {
            branch: String::new(),
            repo: String::new(),
            count: 0,
            since: 0,
            last: 0,
        };
        if let Ok(n) = t.trim().parse::<u32>() {
            r.count = n;
            return Some(r);
        }
        for l in t.lines() {
            let (k, v) = l.split_once('=')?;
            match k {
                "branch" => r.branch = v.to_string(),
                "repo" => r.repo = v.to_string(),
                "count" => r.count = v.parse().ok()?,
                "since" => r.since = v.parse().ok()?,
                "last" => r.last = v.parse().ok()?,
                _ => {}
            }
        }
        (r.count > 0).then_some(r)
    }
}

pub struct Files {
    pub run: PathBuf,
    release: String,
}

impl Files {
    pub fn new(run: &Path) -> Files {
        Files::with_release(run, &crate::gateq::release_id())
    }
    pub fn with_release(run: &Path, release: &str) -> Files {
        Files {
            run: run.to_path_buf(),
            release: release.to_string(),
        }
    }
    pub fn graph_dir(&self) -> PathBuf {
        self.run.join("landing-graph")
    }
    /// Remove the graph file of every repository not in `keep`.
    pub fn prune_graphs(&self, keep: &[&str]) {
        let Ok(rd) = fs::read_dir(self.graph_dir()) else {
            return;
        };
        for e in rd.flatten() {
            if !e.file_name().to_str().is_some_and(|n| keep.contains(&n)) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    pub fn status(&self) -> PathBuf {
        self.run.join("landing.status")
    }
    pub fn mailbox(&self) -> PathBuf {
        self.run.join("landing.progress")
    }
    pub fn run_record(&self) -> PathBuf {
        self.run.join("landing.run")
    }
    pub fn containers(&self) -> PathBuf {
        self.run.join("landing.containers")
    }
    pub fn cursor(&self) -> PathBuf {
        self.run.join("landing.cursor")
    }
    pub fn deferred_dir(&self) -> PathBuf {
        self.run.join("landing.deferred")
    }
    pub fn interrupted(&self) -> PathBuf {
        self.run.join("landing.interrupted")
    }
    pub fn lock(&self) -> PathBuf {
        self.run.join("landing.lock")
    }

    /// A PASS clears the machinery-fault counters for this branch.
    pub fn clear_noverdict(&self, bus: &Bus, repo: &str, bead: &str, branch: &str) {
        let _ = fs::remove_file(self.backoff_file(branch));
        let _ = fs::remove_file(self.dead_file(branch));
        let _ = fs::remove_file(self.exhaust_file(branch));
        let to = spira_pub::report::Reporter {
            bus: bus.clone(),
            name: "landing-pass".into(),
        };
        spira_pub::noverdict::clear(&to, &self.run, || Some(repo.to_string()), bead, branch);
    }

    fn exhaust_file(&self, branch: &str) -> PathBuf {
        self.run.join("gate-exhaust").join(branch_key(branch))
    }

    fn backoff_file(&self, branch: &str) -> PathBuf {
        self.run.join("gate-backoff").join(branch_key(branch))
    }

    fn unrounded_file(&self, branch: &str) -> PathBuf {
        self.run.join("unrounded-since").join(branch_key(branch))
    }

    /// Seconds `branch` has been seen in no round: the first sighting is stamped, later ones age from it.
    pub fn unrounded_age(&self, branch: &str, now: u64) -> u64 {
        let file = self.unrounded_file(branch);
        if let Some(at) = fs::read_to_string(&file)
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok())
        {
            return now.saturating_sub(at);
        }
        let _ = fs::create_dir_all(self.run.join("unrounded-since"));
        let _ = atomic_write(&file, &format!("{now}\n"));
        0
    }

    /// `branch` is in a round: the next time it is in none, its wait starts again.
    pub fn clear_unrounded(&self, branch: &str) {
        let _ = fs::remove_file(self.unrounded_file(branch));
    }

    fn ungated_file(&self, repo: &str) -> PathBuf {
        self.run.join("ungated-since").join(branch_key(repo))
    }

    /// The ungated time last pushed for `repo`.
    pub fn last_ungated(&self, repo: &str) -> Option<u64> {
        fs::read_to_string(self.ungated_file(repo))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    pub fn note_ungated(&self, repo: &str, at: u64) {
        let _ = fs::create_dir_all(self.run.join("ungated-since"));
        let _ = atomic_write(&self.ungated_file(repo), &format!("{at}\n"));
    }

    /// Note that the gate could not judge `branch` at `tip` for want of the host's room.
    pub fn back_off(&self, branch: &str, tip: &str, until: u64) {
        let _ = fs::create_dir_all(self.run.join("gate-backoff"));
        let _ = atomic_write(
            &self.backoff_file(branch),
            &format!("{tip}\n{until}\nrelease={}\n", self.release),
        );
    }

    /// A back-off of `tip` that no release activation lifts.
    pub fn hold_tip(&self, branch: &str, tip: &str, until: u64) {
        let _ = fs::create_dir_all(self.run.join("gate-backoff"));
        let _ = atomic_write(
            &self.backoff_file(branch),
            &format!("{tip}\n{until}\nrelease={ANY_RELEASE}\n"),
        );
    }

    fn host_file(&self, branch: &str) -> PathBuf {
        self.run.join("gate-host").join(branch_key(branch))
    }

    /// The last run at `tip` ended as the host's, with `out`.
    pub fn note_host(&self, branch: &str, tip: &str, out: &str) {
        let _ = fs::create_dir_all(self.run.join("gate-host"));
        let _ = atomic_write(&self.host_file(branch), &format!("{tip}\n{out}"));
    }

    pub fn host_output(&self, branch: &str, tip: &str) -> Option<String> {
        let text = fs::read_to_string(self.host_file(branch)).ok()?;
        let (was, out) = text.split_once('\n')?;
        (was == tip).then(|| out.to_string())
    }

    pub fn forget_host(&self, branch: &str) {
        let _ = fs::remove_file(self.host_file(branch));
    }

    /// A back-off that holds `tip` only while the landing ref stays at `base_sha`.
    pub fn hold_for_base(&self, branch: &str, tip: &str, base_sha: &str, until: u64) {
        let _ = fs::create_dir_all(self.run.join("gate-backoff"));
        let _ = atomic_write(
            &self.backoff_file(branch),
            &format!(
                "{tip}\n{until}\nrelease={}\nbase={base_sha}\n",
                self.release
            ),
        );
    }

    fn marked_file(&self, branch: &str) -> PathBuf {
        self.run.join("certifies-nothing").join(branch_key(branch))
    }

    /// The back-off on `branch` at `tip` rests on the row carrying the certifies-nothing mark.
    pub fn note_marked(&self, branch: &str, tip: &str) {
        let _ = fs::create_dir_all(self.run.join("certifies-nothing"));
        let _ = atomic_write(&self.marked_file(branch), &format!("{tip}\n"));
    }

    pub fn marked(&self, branch: &str, tip: &str) -> bool {
        fs::read_to_string(self.marked_file(branch))
            .map(|t| t.trim() == tip)
            .unwrap_or(false)
    }

    pub fn forget_marked(&self, branch: &str) {
        let _ = fs::remove_file(self.marked_file(branch));
    }

    fn pass_refused_file(&self, branch: &str) -> PathBuf {
        self.run.join("pass-refused").join(branch_key(branch))
    }

    /// Record that the lifecycle refused a GatePass for `branch` at `tip`: the same tip is
    /// not offered again.
    pub fn refuse_pass(&self, branch: &str, tip: &str) {
        let _ = fs::create_dir_all(self.run.join("pass-refused"));
        let _ = atomic_write(&self.pass_refused_file(branch), &format!("{tip}\n"));
    }

    pub fn pass_refused(&self, branch: &str, tip: &str) -> bool {
        fs::read_to_string(self.pass_refused_file(branch))
            .map(|t| t.trim() == tip)
            .unwrap_or(false)
    }

    fn content_settled_file(&self, branch: &str) -> PathBuf {
        self.run.join("content-settled").join(branch_key(branch))
    }

    /// Record that `branch` at `tip` was found to add nothing to the base and was answered
    /// for: the same tip is not announced or closed again.
    pub fn settle_content(&self, branch: &str, tip: &str) {
        let _ = fs::create_dir_all(self.run.join("content-settled"));
        let _ = atomic_write(&self.content_settled_file(branch), &format!("{tip}\n"));
    }

    /// The "nothing to land" line was written for `branch` at `tip`; a retried close stays quiet.
    pub fn announce_content(&self, branch: &str, tip: &str) -> bool {
        let f = self.run.join("content-announced").join(branch_key(branch));
        if fs::read_to_string(&f).is_ok_and(|t| t.trim() == tip) {
            return false;
        }
        let _ = fs::create_dir_all(self.run.join("content-announced"));
        let _ = atomic_write(&f, &format!("{tip}\n"));
        true
    }

    pub fn content_settled(&self, branch: &str, tip: &str) -> bool {
        fs::read_to_string(self.content_settled_file(branch))
            .map(|t| t.trim() == tip)
            .unwrap_or(false)
    }

    fn gated_file(&self, branch: &str) -> PathBuf {
        self.run.join("gate-judged").join(branch_key(branch))
    }

    /// Record that a gate verdict on `branch` at `tip` was applied: a round cut later needs no second gate.
    pub fn note_gated(&self, branch: &str, tip: &str) {
        let _ = fs::create_dir_all(self.run.join("gate-judged"));
        let _ = atomic_write(&self.gated_file(branch), &format!("{tip}\n"));
    }

    pub fn gated(&self, branch: &str, tip: &str) -> bool {
        fs::read_to_string(self.gated_file(branch))
            .map(|t| t.trim() == tip)
            .unwrap_or(false)
    }

    /// Forget the unjudged-run record: the tip gets a fresh count.
    pub fn clear_exhaust(&self, branch: &str) {
        let _ = fs::remove_file(self.exhaust_file(branch));
    }

    /// Record an unjudged verdict on this exact tip; the reasons so far, a different tip starting again.
    pub fn note_exhaust(&self, branch: &str, tip: &str, reason: &str) -> Vec<String> {
        let file = self.exhaust_file(branch);
        let text = fs::read_to_string(&file).unwrap_or_default();
        let mut lines = text.lines();
        let mut seen: Vec<String> = match lines.next() {
            Some(was) if was == tip => lines.map(str::to_string).collect(),
            _ => Vec::new(),
        };
        seen.push(reason.to_string());
        let _ = fs::create_dir_all(self.run.join("gate-exhaust"));
        let _ = atomic_write(&file, &format!("{tip}\n{}\n", seen.join("\n")));
        seen
    }

    fn dead_file(&self, branch: &str) -> PathBuf {
        self.run.join("gate-dead").join(branch_key(branch))
    }

    fn dead_seq_file(&self) -> PathBuf {
        self.run.join("gate-dead-seq")
    }

    /// Count a gate that died on `branch`, whatever its tip. The count holds only while no other
    /// branch's gate has died since: a death in between makes the fault the host's, so it restarts at 1.
    pub fn note_dead(&self, branch: &str) -> u32 {
        let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default();
        let seq = read(self.dead_seq_file())
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        let prior = read(self.dead_file(branch));
        let mut l = prior.lines();
        let held = match (
            l.next().and_then(|n| n.parse::<u32>().ok()),
            l.next().and_then(|n| n.parse::<u64>().ok()),
        ) {
            (Some(n), Some(at)) if at == seq => n,
            _ => 0,
        };
        let n = held + 1;
        let _ = fs::create_dir_all(self.run.join("gate-dead"));
        let _ = atomic_write(&self.dead_seq_file(), &format!("{}\n", seq + 1));
        let _ = atomic_write(&self.dead_file(branch), &format!("{n}\n{}\n", seq + 1));
        n
    }

    fn death_file(&self, branch: &str) -> PathBuf {
        self.run.join("gate-dead-evidence").join(branch_key(branch))
    }

    /// Keep what one dead gate left, beside the count [`Files::note_dead`] holds: the first death
    /// of a run of deaths starts the list again.
    pub fn note_death(&self, branch: &str, count: u32, death: &spira_config::gate_death::Death) {
        let file = self.death_file(branch);
        let mut lines: Vec<String> = if count <= 1 {
            Vec::new()
        } else {
            fs::read_to_string(&file)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        };
        lines.push(serde_json::to_string(death).unwrap_or_default());
        let _ = atomic_write(&file, &format!("{}\n", lines.join("\n")));
    }

    pub fn deaths(&self, branch: &str) -> Vec<spira_config::gate_death::Death> {
        fs::read_to_string(self.death_file(branch))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn unjudged_incident_file(&self, repo: &str) -> PathBuf {
        self.run.join("gate-unjudged-incident").join(repo)
    }

    pub fn unjudged_incidents(&self, repo: &str) -> Vec<String> {
        let t = fs::read_to_string(self.unjudged_incident_file(repo)).unwrap_or_default();
        t.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    }

    pub fn note_unjudged_incident(&self, repo: &str, id: &str) {
        let mut ids = self.unjudged_incidents(repo);
        if ids.iter().any(|i| i == id) {
            return;
        }
        ids.push(id.to_string());
        self.write_unjudged_incidents(repo, &ids);
    }

    pub fn forget_unjudged_incident(&self, repo: &str, id: &str) {
        let ids: Vec<String> = self
            .unjudged_incidents(repo)
            .into_iter()
            .filter(|i| i != id)
            .collect();
        if ids.is_empty() {
            let _ = fs::remove_file(self.unjudged_incident_file(repo));
        } else {
            self.write_unjudged_incidents(repo, &ids);
        }
    }

    fn write_unjudged_incidents(&self, repo: &str, ids: &[String]) {
        let _ = fs::create_dir_all(self.run.join("gate-unjudged-incident"));
        let _ = atomic_write(
            &self.unjudged_incident_file(repo),
            &format!("{}\n", ids.join("\n")),
        );
    }

    fn unjudged_branch_file(&self, repo: &str) -> PathBuf {
        self.run.join("gate-unjudged-branch").join(repo)
    }

    pub fn unjudged_branches(&self, repo: &str) -> Vec<String> {
        let t = fs::read_to_string(self.unjudged_branch_file(repo)).unwrap_or_default();
        t.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    }

    pub fn note_unjudged_branch(&self, repo: &str, branch: &str) {
        let mut brs = self.unjudged_branches(repo);
        if brs.iter().any(|b| b == branch) {
            return;
        }
        brs.push(branch.to_string());
        let _ = fs::create_dir_all(self.run.join("gate-unjudged-branch"));
        let _ = atomic_write(
            &self.unjudged_branch_file(repo),
            &format!("{}\n", brs.join("\n")),
        );
    }

    pub fn forget_unjudged_branches(&self, repo: &str) {
        let _ = fs::remove_file(self.unjudged_branch_file(repo));
    }

    /// The gate may judge `branch` again before its backoff ends.
    pub fn clear_backoff(&self, branch: &str) {
        let _ = fs::remove_file(self.backoff_file(branch));
    }

    /// Removes every back-off no reader can honour any more; returns the keys of the rest.
    pub fn expire_backoffs(&self, now: u64) -> Vec<String> {
        let Ok(dir) = fs::read_dir(self.run.join("gate-backoff")) else {
            return Vec::new();
        };
        let mut live = Vec::new();
        for e in dir.flatten() {
            // An unreadable record is not known to be dead: it stays.
            let Ok(text) = fs::read_to_string(e.path()) else {
                continue;
            };
            if parse_backoff(&text).is_some_and(|(_, until)| now < until) {
                live.push(e.file_name().to_string_lossy().into_owned());
            } else {
                drop(fs::remove_file(e.path()));
            }
        }
        live.sort();
        live
    }

    /// A gate reached a verdict for `branch`: its run of dead gates is over.
    pub fn note_gate_judged(&self, branch: &str) {
        let _ = fs::remove_file(self.dead_file(branch));
    }

    pub fn backoff(&self, branch: &str) -> Option<(String, u64)> {
        parse_backoff(&fs::read_to_string(self.backoff_file(branch)).ok()?)
    }

    /// True while `now` is before the `until` that [`Files::back_off`] recorded for this very tip,
    /// and this release wrote it: another release's verdict does not bind this one.
    pub fn backing_off(&self, branch: &str, tip: &str, base_sha: &str, now: u64) -> bool {
        self.unexpired_backoff(branch, tip, now)
            .is_some_and(|t| self.wrote(&t) && held_base(&t).is_none_or(|b| b == base_sha))
    }

    /// Removes a back-off that only its release keeps [`Files::backing_off`] from honouring; true if one was there.
    pub fn take_foreign_backoff(&self, branch: &str, tip: &str, now: u64) -> bool {
        let foreign = self
            .unexpired_backoff(branch, tip, now)
            .is_some_and(|t| !self.wrote(&t));
        if foreign {
            self.clear_backoff(branch);
        }
        foreign
    }

    fn unexpired_backoff(&self, branch: &str, tip: &str, now: u64) -> Option<String> {
        let t = fs::read_to_string(self.backoff_file(branch)).ok()?;
        parse_backoff(&t)
            .is_some_and(|(was, until)| was == tip && now < until)
            .then_some(t)
    }

    fn wrote(&self, backoff: &str) -> bool {
        backoff
            .lines()
            .nth(2)
            .and_then(|l| l.strip_prefix("release="))
            .is_some_and(|r| r == self.release || r == ANY_RELEASE)
    }

    pub fn write_status(&self, st: &StatusFile) {
        let _ = atomic_write(&self.status(), &st.render());
    }

    pub fn write_run(&self, r: &RunRecord) {
        let _ = atomic_write(&self.run_record(), &r.render());
    }

    pub fn read_run(&self) -> Option<RunRecord> {
        fs::read_to_string(self.run_record())
            .ok()
            .map(|t| RunRecord::parse(&t))
    }

    pub fn clear_run(&self) {
        let _ = fs::remove_file(self.run_record());
        let _ = fs::remove_file(self.containers());
    }

    pub fn cursor_repo(&self) -> Option<String> {
        fs::read_to_string(self.cursor())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn set_cursor(&self, repo: &str) {
        let _ = atomic_write(&self.cursor(), &format!("{repo}\n"));
    }

    fn deferred_file(&self, branch: &str) -> PathBuf {
        self.deferred_dir().join(branch.replace('/', "_"))
    }

    /// Bump a branch's deferral record — branch, repo, consecutive count, first and last
    /// epoch, `key=value` per line so a watcher reads it without this crate. Returns the count.
    pub fn bump_deferred(&self, branch: &str, repo: &str, now: u64) -> u32 {
        let f = self.deferred_file(branch);
        let prev = fs::read_to_string(&f)
            .ok()
            .and_then(|t| DeferredRecord::parse(&t));
        let (n, since) = prev.map(|r| (r.count + 1, r.since)).unwrap_or((1, now));
        let rec = DeferredRecord {
            branch: branch.to_string(),
            repo: repo.to_string(),
            count: n,
            since,
            last: now,
        };
        let _ = atomic_write(&f, &rec.render());
        n
    }

    /// Every branch currently carrying a deferral record, oldest first.
    pub fn deferred_records(&self) -> Vec<DeferredRecord> {
        let Ok(rd) = fs::read_dir(self.deferred_dir()) else {
            return Vec::new();
        };
        let mut v: Vec<DeferredRecord> = rd
            .flatten()
            .filter_map(|e| DeferredRecord::parse(&fs::read_to_string(e.path()).ok()?))
            .collect();
        v.sort_by_key(|r| (r.since, r.branch.clone()));
        v
    }

    pub fn clear_deferred(&self, branch: &str) {
        let _ = fs::remove_file(self.deferred_file(branch));
    }

    /// Delete verdict-cache entries older than the gate's TTL, one file at a time (a gate may
    /// be writing the directory). Age is the gate's own `at=` stamp, else the mtime.
    pub fn prune_verdicts(dir: &Path, ttl_secs: u64, now: u64) {
        // Strictly older than N whole minutes.
        let mins = ttl_secs / 60;
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if !md.is_file() {
                continue;
            }
            let stamped = fs::read_to_string(e.path()).ok().and_then(|t| {
                let at = t
                    .lines()
                    .filter_map(|l| l.strip_prefix("at="))
                    .next_back()?;
                at.bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| at.parse::<u64>().ok())
                    .flatten()
            });
            let mtime = || {
                md.modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_secs())
            };
            let Some(at) = stamped.or_else(mtime) else {
                continue;
            };
            let age_min_ceil = now.saturating_sub(at).div_ceil(60);
            if age_min_ceil > mins {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

#[cfg(test)]
mod deferred_tests {
    use super::*;

    #[test_id(t1p0jsb)]
    #[test]
    fn a_deferral_is_a_record_a_watcher_can_read() {
        let d = testkit::TempDir::new("lp-deferred-rec");
        let f = Files::new(d.path());
        assert!(f.deferred_records().is_empty());
        assert_eq!(f.bump_deferred("spira/sp-a", "spira", 100), 1);
        assert_eq!(f.bump_deferred("spira/sp-a", "spira", 160), 2);
        let recs = f.deferred_records();
        assert_eq!(
            recs,
            vec![DeferredRecord {
                branch: "spira/sp-a".into(),
                repo: "spira".into(),
                count: 2,
                since: 100,
                last: 160
            }]
        );
        f.clear_deferred("spira/sp-a");
        assert!(f.deferred_records().is_empty());
    }

    #[test_id(tsn43gv)]
    #[test]
    fn a_legacy_bare_counter_still_counts() {
        let d = testkit::TempDir::new("lp-deferred-legacy");
        let f = Files::new(d.path());
        fs::create_dir_all(f.deferred_dir()).unwrap();
        fs::write(f.deferred_dir().join("spira_sp-a"), "4\n").unwrap();
        assert_eq!(f.bump_deferred("spira/sp-a", "spira", 9), 5);
    }
}

const ANY_RELEASE: &str = "*";

fn held_base(backoff: &str) -> Option<&str> {
    backoff.lines().nth(3)?.strip_prefix("base=")
}

fn parse_backoff(text: &str) -> Option<(String, u64)> {
    let mut l = text.lines();
    Some((l.next()?.to_string(), l.next()?.parse().ok()?))
}

/// Every (tip, until) a [`Files::back_off`] left under `run`; an unparseable file is skipped.
pub fn gate_backoffs(run: &Path) -> Vec<(String, u64)> {
    let Ok(dir) = fs::read_dir(run.join("gate-backoff")) else {
        return vec![];
    };
    dir.flatten()
        .filter_map(|e| parse_backoff(&fs::read_to_string(e.path()).ok()?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ttw9458)]
    #[test]
    fn a_backed_off_tip_waits_out_its_window_and_a_moved_tip_does_not() {
        let d = crate::testutil::tmpdir("backoff");
        let f = Files::new(&d);
        assert!(!f.backing_off("spira/sp-a", "t1", "b0", 100));
        f.back_off("spira/sp-a", "t1", 400);
        assert!(f.backing_off("spira/sp-a", "t1", "b0", 399));
        assert!(!f.backing_off("spira/sp-a", "t1", "b0", 400));
        assert!(!f.backing_off("spira/sp-a", "t2", "b0", 150));
        f.clear_noverdict(&Bus::Off, "spira", "sp-a", "spira/sp-a");
        assert!(!f.backing_off("spira/sp-a", "t1", "b0", 150));
    }

    #[test_id(tbase01)]
    #[test]
    fn a_base_hold_lifts_when_the_base_moves_and_a_record_without_one_ignores_it() {
        let d = crate::testutil::tmpdir("basehold");
        let f = Files::new(&d);
        f.hold_for_base("spira/sp-a", "t1", "b1", 400);
        assert!(f.backing_off("spira/sp-a", "t1", "b1", 100));
        assert!(!f.backing_off("spira/sp-a", "t1", "b2", 100));
        assert!(!f.backing_off("spira/sp-a", "t1", "b1", 400));
        f.back_off("spira/sp-a", "t1", 400);
        assert!(f.backing_off("spira/sp-a", "t1", "b2", 100));
        Files::with_release(&d, "r/a").hold_for_base("spira/sp-a", "t1", "b1", 400);
        assert!(!Files::with_release(&d, "r/b").backing_off("spira/sp-a", "t1", "b1", 100));
    }

    #[test_id(t8o0wpt)]
    #[test]
    fn a_back_off_holds_only_for_the_release_that_wrote_it() {
        let d = crate::testutil::tmpdir("backoff-release");
        let a = Files::with_release(&d, "r/a");
        let b = Files::with_release(&d, "r/b");
        a.back_off("spira/sp-a", "t1", 400);
        assert!(a.backing_off("spira/sp-a", "t1", "b0", 100));
        assert!(!b.backing_off("spira/sp-a", "t1", "b0", 100));
        fs::write(
            d.join("gate-backoff").join(branch_key("spira/sp-a")),
            "t1\n400\n",
        )
        .unwrap();
        assert!(
            !a.backing_off("spira/sp-a", "t1", "b0", 100),
            "a back-off naming no release is nobody's"
        );
    }

    #[test_id(t253qz3)]
    #[test]
    fn the_readers_of_a_back_off_tolerate_the_release_line() {
        let d = crate::testutil::tmpdir("backoff-readers");
        let f = Files::with_release(&d, "r/a");
        assert_eq!(f.backoff("spira/sp-a"), None);
        f.back_off("spira/sp-a", "t1", 400);
        assert_eq!(gate_backoffs(&d), vec![("t1".to_string(), 400)]);
        assert_eq!(f.backoff("spira/sp-a"), Some(("t1".to_string(), 400)));
    }

    #[test_id(tajlzqy)]
    #[test]
    fn gate_backoffs_lists_every_recorded_tip_and_skips_a_garbled_file() {
        let d = crate::testutil::tmpdir("backoffs");
        let f = Files::new(&d);
        assert_eq!(gate_backoffs(&d), vec![]);
        f.back_off("spira/sp-a", "t1", 400);
        f.back_off("spira/sp-b", "t2", 500);
        f.hold_for_base("spira/sp-c", "t3", "b1", 600);
        fs::write(d.join("gate-backoff").join("junk"), "no-until\n").unwrap();
        let mut got = gate_backoffs(&d);
        got.sort();
        assert_eq!(
            got,
            vec![
                ("t1".to_string(), 400),
                ("t2".to_string(), 500),
                ("t3".to_string(), 600)
            ]
        );
    }

    #[test_id(t7v3pmh)]
    #[test]
    fn clearing_a_branch_keeps_the_counters_of_a_branch_that_extends_its_name() {
        let d = crate::testutil::tmpdir("clear-prefix");
        let f = Files::new(&d);
        fs::create_dir_all(d.join("noverdict")).unwrap();
        for n in ["spira-sp-a-conflict", "spira-sp-ab-conflict"] {
            fs::write(d.join("noverdict").join(n), "2").unwrap();
        }
        f.clear_noverdict(&Bus::Off, "spira", "sp-a", "spira/sp-a");
        assert!(!d.join("noverdict/spira-sp-a-conflict").exists());
        assert!(d.join("noverdict/spira-sp-ab-conflict").exists());
    }

    #[test_id(tad0kyp)]
    #[test]
    fn a_verdict_ages_by_the_stamp_the_gate_wrote_not_by_its_mtime() {
        let d = crate::testutil::tmpdir("prune-stamp");
        let now = 1_800_000_000;
        let write = |name: &str, at: u64, mtime: std::time::SystemTime| {
            let p = d.join(name);
            fs::write(
                &p,
                format!("when=w\nat={at}\nby=b\nrepo=r\nbranch=spira/sp-a\nsuites=-\n"),
            )
            .unwrap();
            fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        };
        let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        write("young", now - 60, long_ago);
        write("old", now - 7_200, std::time::SystemTime::now());
        let unstamped = |name: &str, mtime: u64| {
            let p = d.join(name);
            fs::write(&p, "when=w\nat=soon\n").unwrap();
            fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime))
                .unwrap();
        };
        unstamped("unstamped-young", now - 60);
        unstamped("unstamped-old", now - 7_200);
        Files::prune_verdicts(&d, 3_600, now);
        assert!(
            d.join("young").is_file(),
            "a verdict stamped a minute ago was pruned by its mtime"
        );
        assert!(
            !d.join("old").exists(),
            "a verdict stamped two hours ago outlived a one-hour TTL"
        );
        assert!(
            d.join("unstamped-young").is_file(),
            "an entry with no numeric at= is aged by its mtime"
        );
        assert!(
            !d.join("unstamped-old").exists(),
            "an entry with no numeric at= is aged by its mtime"
        );
    }
}

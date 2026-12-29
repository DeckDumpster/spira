//! The git program's `watch.skew` requests: the snapshot of the host's release, git and queue
//! lock, the operator question, the refresh alarm line, and skew's own refresh.

use decider::Decider;
use deciders::watch_skew::ports::World;
use deciders::watch_skew::{Config, Decide, Mode, Question, Snapshot, Verify, ESCALATE, KEYS};
use spira_config::process::cfg;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The values of [`KEYS`] as the host resolves them, or why one cannot be.
pub fn pinned() -> Result<Config, String> {
    let values = decider::Values::of(
        KEYS.iter()
            .map(|k| Ok((*k, cfg(k)?)))
            .collect::<Result<Vec<_>, String>>()?
            .iter()
            .map(|(k, v)| (*k, v.as_str())),
    );
    Decide::configure(&values)
}

/// The host's skew world, under the declared harness home.
fn real() -> Result<skew::real::Real, String> {
    Ok(skew::real::Real::new(
        spira_config::resolve::locate_home_for_process()?,
    ))
}

/// The snapshot from the host's skew world: the same reads `check` and `refresh` make there.
pub fn snapshot(w: &dyn World, cfg: &Config) -> Snapshot {
    let home = w.home_repo();
    let repo = w
        .repo_root(&home)
        .filter(|p| w.is_git_repo(p))
        .unwrap_or_else(|| PathBuf::from(w.env("SPIRA_REPO").ok().flatten().unwrap_or_default()));
    let releases = PathBuf::from(&cfg.releases);
    let current = releases.join("current");
    let linked = w.is_symlink(&current);
    let mode = match (w.repo_land(&home).as_str(), linked) {
        ("queue.local", _) => Mode::Local,
        (_, true) => Mode::Release,
        (_, false) => Mode::Checkout,
    };
    let activated = linked.then(|| w.readlink(&current)).flatten();
    let manifest_commit = match &activated {
        Some(name) => w
            .read_to_string(&releases.join(name).join("MANIFEST"))
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("commit "))
                    .map(|c| c.trim().to_string())
            }),
        None => w.rev_parse(&repo, "HEAD", false),
    };
    let base = if mode == Mode::Local {
        w.landref(Path::new(&home))
    } else {
        w.landref(&repo)
    };
    let tip = base.as_ref().and_then(|b| w.rev_parse(&repo, b, false));
    let head = w.rev_parse(&repo, "HEAD", false);
    let behind = match (&manifest_commit, &tip) {
        (Some(m), Some(t)) if cfg.ships_release && m != t && w.is_ancestor(&repo, m, t) => {
            w.rev_list_count(&repo, &format!("{m}..{t}"))
        }
        _ => None,
    };
    let verify = match (&activated, mode) {
        (Some(name), Mode::Local) => {
            let (ok, out) = w.release_verify_no_pre_activate(name, Some(&releases));
            // The alarm carries only an exit code; its summary sends the reader here.
            if !ok {
                w.run_log_append(
                    skew::REFRESH_ALARM_LOG,
                    &format!(
                        "{} release verify {name} failed: {}",
                        w.now_stamp(),
                        out.trim().replace('\n', " ")
                    ),
                );
            }
            Verify { ok, out }
        }
        _ => Verify {
            ok: true,
            out: String::new(),
        },
    };
    let hotfix_line = w
        .release_status()
        .lines()
        .find(|l| l.starts_with("RUNNING UNLANDED "))
        .map(str::to_string);
    let tag_sidecar = activated
        .as_ref()
        .and_then(|n| w.read_to_string(&releases.join(".tags").join(n)));
    let (mut tags, mut tag_commits) = (vec![], BTreeMap::new());
    if mode == Mode::Release {
        tags = w.tags_matching(&repo, "spira-release-*");
        tags.extend(w.tags_matching(&repo, "spira-[0-9]*.[0-9]*.[0-9]*"));
        let dir = cfg
            .release_repo
            .strip_prefix("file://")
            .unwrap_or(&cfg.release_repo);
        if tags.is_empty() && dir.starts_with('/') {
            tags = w.local_tag_sidecars(Path::new(dir));
        }
        for t in &tags {
            if let Some(c) = w.rev_parse(&repo, &format!("{t}^{{commit}}"), false) {
                tag_commits.insert(t.clone(), c);
            }
        }
    }
    let queue_lock_held = w.queue_lock_held(&home);
    Snapshot {
        repo: repo.display().to_string(),
        mode,
        activated,
        manifest_commit,
        base,
        tip,
        hotfix_line,
        verify,
        queue_lock_held,
        tags,
        tag_sidecar,
        decline_streak: 0,
        stamps: BTreeMap::new(),
        behind,
        tag_commits,
        head,
    }
}

/// `watch.skew.observe`, which the git program runs: the snapshot, from the host.
pub fn observe() -> Result<String, String> {
    let cfg = pinned()?;
    serde_json::to_string(&snapshot(&real()?, &cfg)).map_err(|e| e.to_string())
}

/// `watch.skew.escalate`: the operator question, through the mail library in-process.
pub fn escalate(input: &str) -> Result<String, String> {
    let q: Question = serde_json::from_str(input).map_err(|e| format!("{ESCALATE}: {e}"))?;
    real()?
        .mail_send_question(&q.subject, &q.body, &q.default)
        .map(|_| q.subject)
}

/// `watch.skew.log`: one line to `run/skew-refresh.log`, the refresh alarm log row.
pub fn log(input: &str) -> Result<String, String> {
    real()?.run_log_append(skew::REFRESH_ALARM_LOG, input);
    Ok(skew::REFRESH_ALARM_LOG.into())
}

/// `watch.skew.refresh`, which the git program runs: skew's own refresh of the repo `input` names
/// (fetch, stage-and-swap or release build/verify/activate, then overrides). Under `queue.local`
/// it is never asked.
pub fn refresh(input: &str) -> Result<String, String> {
    match skew::refresh(&real()?, Some(input), false) {
        0 => Ok(format!("refreshed {input}")),
        rc => Err(format!("skew refresh of {input} exited {rc}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t76gxw7)]
    #[test]
    fn an_operator_question_with_unreadable_input_is_refused_before_any_mail_is_sent() {
        let err = escalate("{").unwrap_err();
        assert!(err.starts_with(ESCALATE), "{err}");
    }

    const RELEASE: &str = "r1";
    const LANDREF: &str = "local/main";

    /// A Home repository whose history is `chain` (oldest first), landing ref at its end and
    /// the release in force built from `chain[release_at]`.
    struct History {
        chain: Vec<&'static str>,
        release_at: usize,
        verify_fails: Option<&'static str>,
        logged: std::cell::RefCell<Vec<(String, String)>>,
    }

    impl History {
        fn at(&self, rev: &str) -> Option<usize> {
            self.chain.iter().position(|c| *c == rev)
        }
        fn resolve(&self, rev: &str) -> Option<String> {
            match rev {
                "HEAD" | LANDREF => self.chain.last().map(|c| c.to_string()),
                _ => self.at(rev).map(|i| self.chain[i].to_string()),
            }
        }
    }

    impl World for History {
        fn repo_names(&self) -> Vec<String> {
            unimplemented!("snapshot does not read it")
        }
        fn repo_root(&self, _name: &str) -> Option<PathBuf> {
            Some(PathBuf::from("spira-repo"))
        }
        fn repo_field(&self, _name: &str, _field: &str) -> Option<String> {
            unimplemented!("snapshot does not read it")
        }
        fn same_repo(&self, _a: &Path, _b: &Path) -> bool {
            unimplemented!("snapshot does not read it")
        }
        fn repo_store(&self, _path: &Path) -> Option<PathBuf> {
            unimplemented!("snapshot does not read it")
        }
        fn home_repo(&self) -> String {
            "spira".into()
        }
        fn landref(&self, _repo: &Path) -> Option<String> {
            Some(LANDREF.into())
        }
        fn repo_land(&self, _name: &str) -> String {
            "queue.local".into()
        }
        fn ref_remote(&self, _base: &str, _repo: &Path) -> Option<String> {
            unimplemented!("snapshot does not read it")
        }
        fn ref_branch(&self, _base: &str) -> String {
            unimplemented!("snapshot does not read it")
        }
        fn is_git_repo(&self, _p: &Path) -> bool {
            true
        }
        fn harness_in_ref(&self, _repo: &Path, _ref_: &str) -> Vec<String> {
            unimplemented!("snapshot does not read it")
        }
        fn changed_files(&self, _repo: &Path, _base: &str, _ref_: &str) -> Vec<String> {
            unimplemented!("snapshot does not read it")
        }
        fn tags_matching(&self, _repo: &Path, _pattern: &str) -> Vec<String> {
            vec![]
        }
        fn local_tag_sidecars(&self, _dir: &Path) -> Vec<String> {
            vec![]
        }
        fn rev_parse(&self, _repo: &Path, rev: &str, _peel: bool) -> Option<String> {
            self.resolve(rev)
        }
        fn rev_parse_short(&self, _repo: &Path, _rev: &str) -> Option<String> {
            unimplemented!("snapshot does not read it")
        }
        fn is_ancestor(&self, _repo: &Path, ancestor: &str, descendant: &str) -> bool {
            self.at(ancestor)
                .zip(self.at(descendant))
                .is_some_and(|(a, d)| a <= d)
        }
        fn rev_list_count(&self, _repo: &Path, range: &str) -> Option<u64> {
            range
                .split_once("..")
                .and_then(|(a, d)| Some((self.at(d)? - self.at(a)?) as u64))
        }
        fn current_branch(&self, _repo: &Path) -> String {
            unimplemented!("snapshot does not read it")
        }
        fn dirty_tracked(&self, _repo: &Path) -> String {
            unimplemented!("snapshot does not read it")
        }
        fn stash_push(&self, _repo: &Path, _tag: &str) -> Result<(), String> {
            unimplemented!("snapshot does not read it")
        }
        fn restore_deleted(&self, _repo: &Path) -> Result<(), String> {
            unimplemented!("snapshot does not read it")
        }
        fn fetch(&self, _repo: &Path, _remote: &str) -> bool {
            unimplemented!("snapshot does not read it")
        }
        fn diff_status(
            &self,
            _repo: &Path,
            _range: &str,
        ) -> Vec<deciders::watch_skew::ports::StatusRow> {
            unimplemented!("snapshot does not read it")
        }
        fn show_file(&self, _repo: &Path, _rev: &str, _path: &str) -> Option<Vec<u8>> {
            unimplemented!("snapshot does not read it")
        }
        fn file_mode(&self, _repo: &Path, _rev: &str, _path: &str) -> Option<String> {
            unimplemented!("snapshot does not read it")
        }
        fn reset_mixed(&self, _repo: &Path, _rev: &str) -> bool {
            unimplemented!("snapshot does not read it")
        }
        fn merge_ff_only(&self, _repo: &Path, _rev: &str) -> bool {
            unimplemented!("snapshot does not read it")
        }
        fn release_verify_no_pre_activate(
            &self,
            _name: &str,
            _releases: Option<&Path>,
        ) -> (bool, String) {
            match self.verify_fails {
                Some(why) => (false, why.into()),
                None => (true, String::new()),
            }
        }
        fn release_status(&self) -> String {
            String::new()
        }
        fn release_build_verify_activate(
            &self,
            _sha: &str,
            _repo: &Path,
            _base: &str,
            _releases: &Path,
        ) -> Result<(), String> {
            unimplemented!("snapshot does not read it")
        }
        fn overrides_apply(&self, _repo: &Path) {
            unimplemented!("snapshot does not read it")
        }
        fn gh_release_list(&self, _slug: &str) -> Result<String, String> {
            unimplemented!("snapshot does not read it")
        }
        fn mail_send_question(
            &self,
            _subject: &str,
            _body: &str,
            _default_action: &str,
        ) -> Result<(), String> {
            unimplemented!("snapshot does not read it")
        }
        fn now_stamp(&self) -> String {
            "now".into()
        }
        fn env(&self, _k: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn is_symlink(&self, _p: &Path) -> bool {
            true
        }
        fn readlink(&self, _p: &Path) -> Option<String> {
            Some(RELEASE.into())
        }
        fn exists(&self, _p: &Path) -> bool {
            unimplemented!("snapshot does not read it")
        }
        fn read_to_string(&self, _p: &Path) -> Option<String> {
            Some(format!(
                "release {RELEASE}\nrepo spira\ncommit {}\n",
                self.chain[self.release_at]
            ))
        }
        fn write_staged(
            &self,
            _p: &Path,
            _content: &[u8],
            _executable: bool,
        ) -> Result<(), String> {
            unimplemented!("snapshot does not read it")
        }
        fn remove_file(&self, _p: &Path) {
            unimplemented!("snapshot does not read it")
        }
        fn mkdir_p(&self, _p: &Path) {
            unimplemented!("snapshot does not read it")
        }
        fn queue_lock_held(&self, _repo_name: &str) -> bool {
            false
        }
        fn stamp_read(&self, _key: &str) -> Option<String> {
            unimplemented!("snapshot does not read it")
        }
        fn stamp_write(&self, _key: &str, _val: &str) {
            unimplemented!("snapshot does not read it")
        }
        fn run_log_append(&self, name: &str, line: &str) {
            self.logged.borrow_mut().push((name.into(), line.into()));
        }
        fn index_lock_age_secs(&self, _repo: &Path) -> Option<u64> {
            unimplemented!("snapshot does not read it")
        }
        fn remove_index_lock(&self, _repo: &Path) -> Result<(), String> {
            unimplemented!("snapshot does not read it")
        }
        fn git_running_in(&self, _repo: &Path) -> bool {
            unimplemented!("snapshot does not read it")
        }
        fn out(&self, _s: &str) {
            unimplemented!("snapshot does not read it")
        }
        fn err(&self, _s: &str) {
            unimplemented!("snapshot does not read it")
        }
    }

    fn config(ships_release: bool) -> Config {
        Config {
            releases: "releases".into(),
            release_repo: String::new(),
            gh_intake_repo: String::new(),
            gh: String::new(),
            run: "run".into(),
            queue_dir: "queue".into(),
            ships_release,
        }
    }

    fn behind(ships_release: bool) -> Option<u64> {
        let history = History {
            chain: vec!["c0", "c1", "c2", "c3", "c4"],
            release_at: 1,
            verify_fails: None,
            logged: Default::default(),
        };
        let snap = snapshot(&history, &config(ships_release));
        assert_eq!(snap.manifest_commit.as_deref(), Some("c1"));
        assert_eq!(snap.tip.as_deref(), Some("c4"));
        snap.behind
    }

    #[test_id(tjrwq07)]
    #[test]
    fn a_release_behind_the_landing_ref_is_counted_only_when_the_home_repository_ships_it() {
        assert_eq!(behind(true), Some(3));
        assert_eq!(behind(false), None);
    }

    #[test_id(tq7v3nk)]
    #[test]
    fn a_failed_verify_keeps_the_release_programs_own_text_in_the_alarm_log() {
        let history = History {
            chain: vec!["c0"],
            release_at: 0,
            verify_fails: Some("release r1 FAILS verify:\n  bin/tool: changed\n"),
            logged: Default::default(),
        };
        assert!(!snapshot(&history, &config(true)).verify.ok);
        assert_eq!(
            *history.logged.borrow(),
            [(
                skew::REFRESH_ALARM_LOG.to_string(),
                "now release verify r1 failed: release r1 FAILS verify:   bin/tool: changed".into()
            )]
        );
    }
}

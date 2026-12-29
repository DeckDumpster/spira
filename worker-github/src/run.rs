//! One effect, run whole: the runner each task ran in the scheduler, with the store calls, mail
//! and in-runner refusals it made there.

use crate::api_budget;
use deciders::watch_runtime as runtime_decides;
use deciders::{intake_gh, intake_gh_closeout};

use crate::env::Env;

/// One GitHub API answer of `intake.gh`'s, counted on `spira_gh_api_calls`.
fn count_api_call(caller: &str, status: Option<u16>) {
    api_budget::count(
        caller,
        match status {
            Some(304) => api_budget::CACHED,
            Some(200..=299) => api_budget::FRESH,
            _ => api_budget::FAILED,
        },
    );
}

/// One effect's runner: the environment and the request's input in, the reply out.
pub type Runner = fn(&Env, &str) -> Result<String, String>;

/// Every effect the program runs, by name.
pub const TABLE: &[(&str, Runner)] = &[
    (intake_gh::OBSERVE, |env, input| {
        let http = (env.gh_http)();
        let now_secs = || env.clock.now_ms() / 1000;
        let repos = || Ok(((env.home)()?, (env.held_registry)(intake_gh::NAME)?));
        let by_ref = |r: &str| {
            let lc = spira_store::lc_call::LcClient::socket(&env.lc_socket);
            gh_intake::real::by_ref_on(&lc, r)
        };
        let said = crate::intake_gh::observe(
            &crate::intake_gh::ObservePorts {
                run: &env.run_dir,
                repos: &repos,
                stamp: &env.stamp,
                http: &*http,
                tally: count_api_call,
                now_secs: &now_secs,
                by_ref: &by_ref,
                record: &env.intake_read,
            },
            input,
        );
        env.forge.report_spend();
        said
    }),
    (intake_gh_closeout::DRAIN, |env, input| {
        let p = (env.closeout)(crate::closeout::mail_bin(input))?;
        let deps = gh_intake::closeout::Deps {
            bd: &*p.bd,
            gh: &*p.gh,
            git: &*p.git,
            repo: &*p.repo,
            mail: &*p.mail,
            lc: &*p.lc,
            co: &*p.co,
        };
        crate::closeout::drain(&deps, &env.run_dir, input)
    }),
    (intake_gh_closeout::OBSERVE, |env, _| {
        crate::closeout::observe(&env.run_dir)
    }),
    (intake_gh::FILE_WORK, |env, input| {
        crate::intake_gh::run_file_work(&env.lc_socket, input)
    }),
    (intake_gh::FILE_UNTRUSTED, |env, input| {
        crate::intake_gh::run_file_untrusted(&env.lc_socket, input)
    }),
    (intake_gh::DIGEST, |_, input| {
        crate::intake_gh::run_digest(input)
    }),
    (intake_gh::UNVERIFIABLE, |_, input| {
        crate::intake_gh::run_unverifiable(input)
    }),
    (runtime_decides::OBSERVE, |env, _| {
        crate::watch_runtime::observe(&(env.registry)()?, &*env.proc)
    }),
    (runtime_decides::FILE_BUMP, |env, input| {
        crate::watch_runtime::file_bump(&env.lc_socket, input)
    }),
    (runtime_decides::METRICS, |env, input| {
        crate::watch_runtime::metrics(env.forge.metrics_endpoint.as_deref(), input)
    }),
    (runtime_decides::LOG, |env, input| {
        crate::watch_runtime::log(&env.run_dir, input)
    }),
    (runtime_decides::NIX_CHECK, |env, input| {
        crate::watch_runtime::nix_check(&(env.registry)()?, &*env.proc, &env.run_dir, input)
    }),
    (deciders::deploy_verdict::OBSERVE, |env, input| {
        crate::deploy_verdict::pr_snapshot(&env.world, &env.forge, &crate::env::rev, input)
    }),
];

/// The effect `name` on `input`; an effect the program does not run is refused by name.
pub fn run(env: &Env, name: &str, input: &str) -> Result<String, String> {
    match TABLE.iter().find(|(n, _)| *n == name) {
        Some((_, runner)) => runner(env, input),
        None => Err(format!("{} runs no effect {name:?}", crate::NAME)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use gh_intake::ports::{Bd, Closeouts, Gh, Git, LcBead, Lifecycle, Mail, Pending, Repo};
    use gh_intake::store::KnownRef;
    use runtime::ports::{Clock, Proc, ProcOutput, ProcSpec};

    use super::*;
    use crate::env::ClosePorts;

    pub(crate) type Said = Arc<Mutex<Vec<String>>>;

    const NOW_SECS: u64 = 1_792_540_800;

    struct At;

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            NOW_SECS * 1000
        }
    }

    /// curl answers each upstream table from text; the Python one is down. Every run is told.
    struct Upstream(Said);

    impl Proc for Upstream {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            let url = spec.args.last().cloned().unwrap_or_default();
            self.0.lock().unwrap().push(format!("{} {url}", spec.prog));
            let (code, stdout, stderr) = match url {
                u if u.contains("rust-lang") => (0, "rust table", ""),
                u if u.contains("index.json") => (0, "node index", ""),
                u if u.contains("endoflife") => (22, "", "curl: (22) 503"),
                _ => (0, "node schedule", ""),
            };
            Ok(ProcOutput {
                code: Some(code),
                stdout: stdout.into(),
                stderr: stderr.into(),
            })
        }
    }

    struct Store(Said);

    impl Bd for Store {
        fn by_ref(&self, external_ref: &str) -> Result<Vec<KnownRef>, String> {
            Ok(vec![KnownRef {
                id: "sp-landed".into(),
                ext_ref: external_ref.into(),
                labels: vec![],
            }])
        }
        fn create(&self, _: &str, _: &str, _: &str, _: &str, _: &[u8]) -> Result<String, String> {
            Err("a drain files nothing".into())
        }
        fn note(&self, _: &str, _: &str) -> bool {
            false
        }
        fn close(&self, _: &str, _: &str) -> bool {
            false
        }
        fn show_json(&self, _: &str) -> Option<serde_json::Value> {
            Some(serde_json::json!({ "external_ref": "github:org/app#5", "labels": [] }))
        }
        fn dep_remove(&self, _: &str, _: &str) -> bool {
            false
        }
        fn dep_relate(&self, _: &str, _: &str) -> bool {
            false
        }
    }

    impl Lifecycle for Store {
        fn bead(&self, _: &str) -> Result<Option<LcBead>, String> {
            Ok(Some(LcBead {
                state: "LANDED".into(),
                sha: "0123456789abcdef".into(),
                reason: String::new(),
                updated_at: 1,
                ..LcBead::default()
            }))
        }
    }

    impl Closeouts for Store {
        fn pending(&self) -> Result<Vec<Pending>, String> {
            Ok(vec![Pending {
                bead_id: "sp-landed".into(),
                external_ref: "github:org/app#5".into(),
                outcome_state: "LANDED".into(),
                sha: "0123456789abcdef".into(),
                ask_id: None,
                attempts: 0,
            }])
        }
        fn done(&self, bead: &str) -> bool {
            self.0.lock().unwrap().push(format!("done {bead}"));
            true
        }
        fn asked(&self, _: &str, _: &str) -> bool {
            false
        }
        fn failed(&self, bead: &str) -> bool {
            self.0.lock().unwrap().push(format!("failed {bead}"));
            true
        }
    }

    impl Repo for Store {
        fn root_with_git(&self, _: &str) -> Option<String> {
            None
        }
        fn all_names(&self) -> Vec<String> {
            vec![]
        }
        fn existing_issues(
            &self,
            _: &str,
        ) -> Result<Option<gh_intake::ports::ExistingIssues>, String> {
            Ok(None)
        }
    }

    impl Mail for Store {
        fn send_operator_note(&self, _: &str, _: &[u8]) -> bool {
            false
        }
        fn send_question(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &[u8],
        ) -> Result<String, String> {
            Err("a landed issue asks nothing".into())
        }
    }

    impl Git for Store {
        fn rev_parse_short(&self, _: &Path, _: &str) -> Option<String> {
            Some("0123456".into())
        }
        fn subject_of(&self, _: &Path, _: &str) -> Option<String> {
            Some("fix the thing".into())
        }
    }

    /// GitHub with issue 5 open; every comment and close is told.
    struct Forge(Said);

    impl Gh for Forge {
        fn issue_state(&self, _: &str, _: &str) -> String {
            "OPEN".into()
        }
        fn issue_comment(&self, repo: &str, n: &str, body: &str) -> bool {
            self.0
                .lock()
                .unwrap()
                .push(format!("comment {repo}#{n}: {body}"));
            true
        }
        fn issue_close(&self, repo: &str, n: &str) -> bool {
            self.0.lock().unwrap().push(format!("close {repo}#{n}"));
            true
        }
    }

    /// GitHub with its rate limit spent until `RESET`; every URL asked is told.
    struct Spent(Said);

    const RESET: u64 = NOW_SECS + 600;

    impl gh_intake::ports::Http for Spent {
        fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
            self.0.lock().unwrap().push(format!("GET {url}"));
            Ok(if url.ends_with("/rate_limit") {
                let reset = serde_json::json!({ "resources": { "core": { "reset": RESET } } });
                (200, reset.to_string().into_bytes())
            } else {
                (403, b"API rate limit exceeded".to_vec())
            })
        }
    }

    pub(crate) fn env(run: &Path, said: &Said) -> Env {
        let (proc_said, close_said, http_said) = (said.clone(), said.clone(), said.clone());
        let home = run.to_path_buf();
        Env {
            run_dir: run.to_path_buf(),
            lc_socket: run.join("no-store.sock"),
            clock: Arc::new(At),
            proc: Arc::new(Upstream(proc_said)),
            home: Box::new(move || Ok(home.clone())),
            held_registry: Box::new(|_| {
                Ok(spira_config::repos::Registry::new(
                    Some(""),
                    &Default::default(),
                    Path::new("no-home"),
                ))
            }),
            registry: Box::new(|| {
                Ok(spira_config::repos::Registry::new(
                    Some(""),
                    &Default::default(),
                    Path::new("no-home"),
                ))
            }),
            stamp: |_| String::new(),
            intake_read: Default::default(),
            intake_instance: None,
            gh_http: Box::new(move || Box::new(Spent(http_said.clone()))),
            closeout: Box::new(move |_| {
                Ok(ClosePorts {
                    bd: Box::new(Store(close_said.clone())),
                    gh: Box::new(Forge(close_said.clone())),
                    git: Box::new(Store(close_said.clone())),
                    repo: Box::new(Store(close_said.clone())),
                    mail: Box::new(Store(close_said.clone())),
                    lc: Box::new(Store(close_said.clone())),
                    co: Box::new(Store(close_said.clone())),
                })
            }),
            world: task_kernel::world::World::default(),
            forge: crate::forge::Forge::default(),
        }
    }

    #[test_id(tvsop25)]
    #[test]
    fn a_runtime_observe_reads_each_upstream_table_with_curl_and_carries_a_down_one_as_its_error() {
        let root = testkit::TempDir::new("github-watch-runtime");
        let said: Said = Arc::default();
        let reply = run(&env(root.path(), &said), runtime_decides::OBSERVE, "{}").unwrap();
        let snap: runtime_decides::Snapshot = serde_json::from_str(&reply).unwrap();
        assert!(snap.repos.is_empty());
        assert_eq!(snap.rust, Ok("rust table".into()));
        let node: serde_json::Value = serde_json::from_str(snap.node.as_ref().unwrap()).unwrap();
        assert_eq!(
            (node["schedule"].as_str(), node["index"].as_str()),
            (Some("node schedule"), Some("node index"))
        );
        let python = snap.python.unwrap_err();
        assert!(
            python.starts_with("cannot fetch https://endoflife.date/")
                && python.ends_with("curl exited Some(22): curl: (22) 503"),
            "{python}"
        );
        assert_eq!(
            said.lock()
                .unwrap()
                .iter()
                .filter(|s| s.starts_with("curl "))
                .count(),
            4
        );
    }

    #[test_id(ty3qb45)]
    #[test]
    fn a_drain_comments_the_landing_on_its_issue_closes_it_and_settles_the_row() {
        let root = testkit::TempDir::new("github-closeout");
        let said: Said = Arc::default();
        let input = serde_json::json!({ "SPIRA_SKULD_LABEL": "skuld", "SPIRA_MAIL_BIN": "" });
        let reply = run(
            &env(root.path(), &said),
            intake_gh_closeout::DRAIN,
            &input.to_string(),
        );
        assert_eq!(
            reply,
            Ok("gh-closeout sp-landed: closed github:org/app#5 as 0123456".into())
        );
        let said = said.lock().unwrap().clone();
        let [comment, close, done] = &said[..] else {
            panic!("{said:#?}")
        };
        assert!(
            comment.starts_with("comment org/app#5: ") && comment.contains("fix the thing"),
            "{comment}"
        );
        assert_eq!(
            (close.as_str(), done.as_str()),
            ("close org/app#5", "done sp-landed")
        );
        let unpinned = run(
            &env(root.path(), &Arc::default()),
            intake_gh_closeout::DRAIN,
            "{}",
        );
        assert_eq!(
            unpinned,
            Err("SPIRA_SKULD_LABEL is not in the pinned config — refusing".into())
        );
    }

    #[test_id(t2wnzvz)]
    #[test]
    fn an_issue_observe_of_a_spent_budget_reads_when_it_resets_and_stops_there() {
        let root = testkit::TempDir::new("github-intake");
        let said: Said = Arc::default();
        let input = serde_json::json!({
            "cfg": { "SPIRA_GH_INTAKE_REPO": "org/app", "SPIRA_GH_INTAKE_API": "https://api.test" }
        });
        let reply = run(
            &env(root.path(), &said),
            intake_gh::OBSERVE,
            &input.to_string(),
        )
        .unwrap();
        let snap: intake_gh::Snapshot = serde_json::from_str(&reply).unwrap();
        assert_eq!((snap.now, snap.halted), (NOW_SECS, false));
        assert_eq!(
            snap.targets
                .iter()
                .map(|t| t.slug.as_str())
                .collect::<Vec<_>>(),
            ["org/app"]
        );
        assert_eq!(
            snap.pages.get("org/app"),
            Some(&intake_gh::Pages::RateLimited { reset: RESET })
        );
        assert_eq!(
            *said.lock().unwrap(),
            [
                "GET https://api.test/repos/org/app/issues?state=open&per_page=100&page=1",
                "GET https://api.test/rate_limit"
            ]
        );
        std::fs::write(root.path().join("world.halted"), "").unwrap();
        let halted = run(
            &env(root.path(), &said),
            intake_gh::OBSERVE,
            &input.to_string(),
        )
        .unwrap();
        let halted: intake_gh::Snapshot = serde_json::from_str(&halted).unwrap();
        assert!(halted.halted && halted.targets.is_empty());
        assert_eq!(
            said.lock().unwrap().len(),
            2,
            "a halted world asks GitHub nothing"
        );
    }

    #[test_id(tfzbcwh)]
    #[test]
    fn the_effects_the_declaration_names_are_the_table_and_any_other_is_refused_by_name() {
        let root = testkit::TempDir::new("github-declared");
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let mut named: Vec<&str> = ours.effects.iter().map(String::as_str).collect();
        let mut table: Vec<&str> = TABLE.iter().map(|(n, _)| *n).collect();
        named.sort_unstable();
        table.sort_unstable();
        assert_eq!(named, table);
        let other = run(&env(root.path(), &Arc::default()), "intake.filings.ack", "").unwrap_err();
        assert!(other.contains("runs no effect"), "{other}");
    }
}

//! What `hel.sweep`'s registered observe walks past, and what makes it answer again. This binary
//! sets PATH and installs the process's store view, so it is its own process.

#[macro_use]
extern crate spira_test_id;

#[path = "git_idle_fixture/mod.rs"]
mod fixture;

use std::sync::Arc;

use runtime::host::EffectRunner;

use fixture::*;
use spira_runtime::tasks::c::hel_sweep as sweep;

/// The repositories one chain of observes answers, through the runner the scheduler registers.
fn walk(f: &Fixture) -> Vec<String> {
    let (mut from, mut seen) = (String::new(), Vec::new());
    loop {
        let out = f
            .effects
            .run(
                "k",
                &runtime::EffectSpec::keyed(sweep::OBSERVE, "k", from.clone(), 60_000),
            )
            .expect("observe");
        let s: sweep::Snapshot = serde_json::from_str(&out).unwrap();
        if !s.repo.is_empty() {
            seen.push(s.repo.clone());
        }
        let Some(next) = s.repos.first() else {
            return seen;
        };
        from = next.clone();
    }
}

fn rows(f: &Fixture, rows: &[(&str, &str)]) {
    *f.checkout_rows.lock().unwrap() = rows
        .iter()
        .map(|(i, s)| (i.to_string(), s.to_string()))
        .collect();
}

#[test_id(ts0ddtv)]
#[test]
fn a_repository_is_walked_past_only_while_every_input_stands_and_every_read_of_it_answered() {
    let f = fixture(testkit::env);
    spira_config::process::with_fresh(|| {
    let lc = spira_store::lc_call::LcClient::configured().unwrap();
    let views = store_view::install(Arc::new(store_view::Projection::new(lc, std::time::Duration::from_secs(3600), Arc::new(std::time::Instant::now))));
    views.load().unwrap();
    let _watching = views.hold_watching();
    assert!(views.claim_rev().is_some(), "positive control: the view tells a revision");
    let local = f.local.clone();
    let both = ["spira", "prrepo"];
    let none: [&str; 0] = [];

    assert_eq!(walk(&f), both, "the first walk judges every repository");
    let (asked, started) = (f.requests.lock().unwrap().len(), logged(&f).len());
    assert_eq!(walk(&f), none, "unmoved repositories are walked past");
    assert_eq!(f.requests.lock().unwrap().len(), asked, "a repository walked past asks the store nothing");
    let quiet = logged(&f)[started..].to_vec();
    assert!(quiet.is_empty(), "{}", quiet.join("\n"));

    // A holder that dies writes no file, and still moves what a holder decides.
    let mut holder = std::process::Command::new("cat").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
    std::fs::write(f.effects.world.run_dir.join("hold-sp-held01.pid"), holder.id().to_string()).unwrap();
    assert_eq!(walk(&f), both, "a new holder");
    assert_eq!(walk(&f), none);
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert_eq!(walk(&f), both, "the holder lapsed");
    assert_eq!(walk(&f), none);

    git(&local, &["worktree", "add", "-q", "--detach", f.dir_path().join("elsewhere").to_str().unwrap(), "local/main"], LANDED_S + 10);
    assert_eq!(walk(&f), ["spira"], "a new worktree registration");
    assert_eq!(walk(&f), none);

    // A git read with no answer is not held: the repository is asked until git answers.
    let stub = f.dir_path().join("bin/git");
    let failing = f.dir_path().join("git.fails");
    let script = std::fs::read_to_string(&stub).unwrap();
    let refusing = format!("#!/bin/sh\ncase \"$*\" in *\"{} for-each-ref --merged\"*) [ -e {} ] && exit 128;; esac\n{}", local.display(), failing.display(), script.trim_start_matches("#!/bin/sh\n"));
    testkit::write_exe(&stub, &refusing);
    std::fs::write(&failing, "").unwrap();
    git(&local, &["checkout", "-q", "-b", "spira/sp-gh01", "local/main"], 1);
    std::fs::write(local.join("unlanded"), "work").unwrap();
    git(&local, &["add", "unlanded"], 1);
    commit(&local, "sp-gh01 work", LANDED_S + 20);
    git(&local, &["checkout", "-q", "main"], 1);
    rows(&f, &[("sp-gh01", "READY")]);
    for _ in 0..2 {
        assert_eq!(walk(&f), ["spira"], "git did not answer");
    }
    std::fs::remove_file(&failing).unwrap();
    assert_eq!(walk(&f), ["spira"]);
    assert_eq!(walk(&f), none, "answered, and held from then on");

    // A submitted branch with unlanded work asks the forge, whose `gh` here fails.
    rows(&f, &[("sp-gh01", "SUBMITTED")]);
    // The bead's record: only a bead the store holds is asked about on the forge.
    *f.labelled.lock().unwrap() = Some(("sp-gh01".into(), r#"[{"id":"sp-gh01","labels":[]}]"#.into()));
    // The double's rows move no revision; a commit on the branch moves the key.
    git(&local, &["checkout", "-q", "spira/sp-gh01"], 1);
    commit(&local, "sp-gh01 more", LANDED_S + 30);
    git(&local, &["checkout", "-q", "main"], 1);
    let views_asked = started_gh(&f);
    assert_eq!(walk(&f), ["spira"], "the forge did not answer");
    assert!(started_gh(&f) > views_asked, "positive control: the forge was asked");
    let views_asked = started_gh(&f);
    assert_eq!(walk(&f), none, "a failed forge read is kept until the branch's tip moves");
    assert_eq!(started_gh(&f), views_asked, "the kept failure is not asked again");
    for gh in [f.dir_path().join("bin/gh"), f.release.join("bin/gh")] {
        let _ = std::fs::remove_file(&gh);
        testkit::write_exe(&gh, "#!/bin/sh\necho \"gh $*\" >> \"$(dirname \"$0\")/gh.answered\"\nexit 0\n");
    }
    git(&local, &["checkout", "-q", "spira/sp-gh01"], 1);
    commit(&local, "sp-gh01 again", LANDED_S + 35);
    git(&local, &["checkout", "-q", "main"], 1);
    assert_eq!(walk(&f), ["spira"]);
    assert_eq!(walk(&f), none, "the forge answered no merged pull request");

    // A repository with an act to plan answers its held snapshot: no git and no store read.
    git(&local, &["branch", "spira/sp-done01", "local/main"], LANDED_S + 40);
    rows(&f, &[("sp-gh01", "READY"), ("sp-done01", "LANDED")]);
    assert_eq!(walk(&f), ["spira"]);
    let (asked, started) = (f.requests.lock().unwrap().len(), logged(&f).len());
    assert_eq!(walk(&f), ["spira"], "its act may be held back by the carry, so it is answered");
    assert_eq!(f.requests.lock().unwrap().len(), asked);
    let quiet = logged(&f)[started..].to_vec();
    assert!(quiet.is_empty(), "{}", quiet.join("\n"));
    })
    .unwrap();
}

fn started_gh(f: &Fixture) -> usize {
    started(f, "gh")
}

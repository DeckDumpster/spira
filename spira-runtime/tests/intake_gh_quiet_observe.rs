//! An `intake.gh` observe whose inputs have not moved starts no `git`: the registry and each
//! repository's forge slug are held until the map, the config layers or that repository's git
//! config move. One test: the held answers are process-wide, and the rig edits the environment.

#[macro_use]
extern crate spira_test_id;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;

use serde_json::{json, Value};

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn serve_no_issues() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut seen = vec![0u8; 4096];
                let _ = conn.read(&mut seen);
                let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
            });
        }
    });
    format!("http://{addr}")
}

const INSTEAD_OF: &str = "[url \"https://github.com/\"]\n\tinsteadOf = gh:\n";

#[test_id(tf0d3oi)]
#[test]
fn an_observe_whose_inputs_have_not_moved_starts_no_git_and_a_moved_repository_config_is_read_again_for_that_repository_only(
) {
    let dir = testkit::TempDir::new("intake-gh-quiet-observe");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let text = |p: &Path| p.display().to_string();

    let (alpha, beta) = (dir.join("alpha"), dir.join("beta"));
    for (repo, remote) in [(&alpha, None), (&beta, Some("gh:o/beta.git"))] {
        std::fs::create_dir(repo).unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        if let Some(url) = remote {
            let mut config = std::fs::read_to_string(repo.join(".git/config")).unwrap();
            config.push_str(&format!("{INSTEAD_OF}[remote \"origin\"]\n\turl = {url}\n"));
            std::fs::write(repo.join(".git/config"), config).unwrap();
        }
    }
    let map = dir.join("repos");
    std::fs::write(
        &map,
        format!(
            "alpha|{}|push|main\nbeta|{}|push|main\n",
            alpha.display(),
            beta.display()
        ),
    )
    .unwrap();

    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let (spawned, bin) = (dir.join("git-spawned"), dir.join("bin"));
    std::fs::create_dir(&bin).unwrap();
    testkit::write_exe(
        bin.join("git"),
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\nexec {} \"$@\"\n",
            spawned.display(),
            real_git.display()
        ),
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let release = spira_config::process::fixture_release(dir.path(), true);
    std::fs::create_dir_all(release.join("bin")).unwrap();
    testkit::write_exe(
        release.join("bin").join("broker"),
        "#!/bin/sh\necho token\n",
    );

    let api = serve_no_issues();
    let declared = [
        ("SPIRA_RUN", text(&run)),
        ("SPIRA_REPO_MAP", text(&map)),
        ("SPIRA_HOME_REPO", "alpha".into()),
        ("SPIRA_ID_PREFIX", "sp".into()),
    ];
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &declared
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect::<Vec<_>>(),
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&text(&run))),
        ("SPIRA_RELEASE", Some(&text(&release))),
        ("PATH", Some(&path)),
    ]);

    let mut fx = spira_runtime::Effects::default();
    fx.world.run_dir = run.clone();
    let input =
        json!({ "cfg": { "SPIRA_GH_INTAKE_API": api }, "seen": { "o/alpha": [], "o/beta": [] } })
            .to_string();
    let observe = || -> Value {
        let spec = runtime::event::EffectSpec::keyed("intake.gh.observe", "k", &input, 1_000);
        serde_json::from_str(
            &spira_runtime::tasks::f::intake_gh::run_observe(&fx, "k", &spec)
                .expect("the observe answers"),
        )
        .unwrap()
    };
    let spawned_lines = || {
        std::fs::read_to_string(&spawned)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let slugs = |snap: &Value| -> Vec<String> {
        snap["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["slug"].as_str().unwrap().to_string())
            .collect()
    };

    let first = observe();
    assert_eq!(
        slugs(&first),
        ["o/beta"],
        "the fixture's insteadOf remote resolves to a slug: {first}"
    );
    let asked = spawned_lines();
    eprintln!("first observe's git argv: {asked:#?}");
    assert!(
        !asked.is_empty(),
        "the first observe reached git through the insteadOf fallback"
    );

    let second = observe();
    assert_eq!(slugs(&second), ["o/beta"]);
    assert_eq!(
        spawned_lines(),
        asked,
        "a second observe over unmoved inputs started no git"
    );

    let mut config = std::fs::read_to_string(alpha.join(".git/config")).unwrap();
    config.push_str(&format!(
        "{INSTEAD_OF}[remote \"origin\"]\n\turl = gh:o/alpha.git\n"
    ));
    std::fs::write(alpha.join(".git/config"), config).unwrap();
    let third = observe();
    assert_eq!(
        slugs(&third),
        ["o/alpha", "o/beta"],
        "the appended remote's slug is a target: {third}"
    );
    let new: Vec<String> = spawned_lines().split_off(asked.len());
    eprintln!("third observe's git argv: {new:#?}");
    assert!(!new.is_empty(), "the moved config was read again");
    assert!(
        new.iter()
            .all(|l| l.contains(&text(&alpha)) && !l.contains(&text(&beta))),
        "only alpha was read again: {new:?}"
    );

    let mut config = std::fs::read_to_string(beta.join(".git/config")).unwrap();
    config.push_str("[include]\n\tpath = included\n");
    std::fs::write(beta.join(".git/config"), config).unwrap();
    let before = spawned_lines().len();
    observe();
    observe();
    assert_eq!(spawned_lines().len(), before + 4, "a config that includes another file is read on every pass, as the included file's moves are not watched");
}

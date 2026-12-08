//! A `spira-lc` run under the bounded-subprocess limit is killed while it is still retrying, and
//! has said why by then; one that outlives its retry budget reports it. It spawns the binary because
//! the bound, and the caller's name, are properties of the process.

#[macro_use]
extern crate spira_test_id;

#[test_id(t5n9sri)]
#[test]
fn a_bounded_cli_still_retrying_says_why_before_the_bound_kills_it() {
    let dir = testkit::TempDir::new("spira-lc-overdue");
    let socket = dir.join("no-such.sock").display().to_string();
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_LC_SOCKET", &socket),
            ("SPIRA_LC_RETRY_BUDGET_MS", "60000"),
        ],
    );
    let home = spira_config::resolve::locate_home_for_process()
        .expect("SPIRA_HOME names the harness tree");
    let out = spira_config::bounded::bounded(testkit::bin_exe("spira-lc"))
        .args(["show", "sp-a"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", &home)
        .env("SPIRA_RELEASE", dir.join("release"))
        .env("HOME", dir.join("home"))
        .output()
        .expect("spira-lc runs");
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(124),
        "the bound ended it, still retrying: {said}"
    );
    assert!(
        said.contains("spira-lc: show: not answered after")
            && said.contains("store not running")
            && said.contains(&socket),
        "{said}"
    );
}

#[test_id(twb2rie)]
#[test]
fn a_cli_whose_retry_budget_runs_out_reports_it_naming_its_verb_and_caller() {
    let dir = testkit::TempDir::new("spira-lc-spent");
    let socket = dir.join("no-such.sock").display().to_string();
    let store = spira_otel::fixture::FakeStore::start();
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_LC_SOCKET", &socket),
            ("SPIRA_METRICS_ENDPOINT", store.addr()),
            ("SPIRA_LC_RETRY_BUDGET_MS", "60"),
            ("SPIRA_LC_RETRY_BACKOFF_MS", "10"),
            ("SPIRA_LC_RETRY_BACKOFF_MAX_MS", "20"),
        ],
    );
    let home = spira_config::resolve::locate_home_for_process()
        .expect("SPIRA_HOME names the harness tree");
    let out = spira_config::bounded::bounded(testkit::bin_exe("spira-lc"))
        .args(["show", "sp-a"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", &home)
        .env("SPIRA_RELEASE", dir.join("release"))
        .env("HOME", dir.join("home"))
        .env("SPIRA_CALLER", "fixture-caller")
        .output()
        .expect("spira-lc runs");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let got = spira_otel::query::Store::new(Some(store.addr()))
        .unwrap()
        .export(spira_store::lc_call::BUDGET_SPENT_SERIES, 0)
        .unwrap();
    let [series] = &got[..] else {
        panic!("one spent budget: {got:?}; {out:?}")
    };
    let label = |k: &str| series.labels.get(k).map(String::as_str).unwrap_or("");
    assert_eq!(
        (label("verb"), label("caller")),
        ("show", "fixture-caller"),
        "{series:?}"
    );
    assert!(
        label("attempts").parse::<u32>().unwrap() > 1
            && label("last").contains("store not running"),
        "{series:?}"
    );
    assert!(series.samples[0].1 >= 60.0, "{series:?}");
}

use std::path::Path;
use std::process::Command;
use std::time::Duration;
use testkit::ClearedEnv as _;

use testkit::otlp::Sink;
use testkit::TempDir;

const POINT: &str = "spira_config_resolve_failures";
const BEAD: &str = "sp-testbead";

struct Fixture {
    dir: TempDir,
    production: String,
    other: String,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = TempDir::new(tag);
        let units = dir.path().join("xdg/systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        let production = dir.path().join("prod.toml");
        let other = dir.path().join("other.toml");
        for f in [&production, &other] {
            std::fs::write(f, "spira = [broken\n").unwrap();
        }
        std::fs::write(
            units.join("spira-runtime-prod.service"),
            format!(
                "[Service]\nEnvironment=SPIRA_TOML={}\nExecStart=rel/bin/spira-runtime serve\n",
                production.display()
            ),
        )
        .unwrap();
        Fixture {
            production: production.display().to_string(),
            other: other.display().to_string(),
            dir,
        }
    }

    fn run(&self, sink: &Sink, args: &[&str]) -> (Option<i32>, String) {
        self.run_as(sink, args, Some(BEAD))
    }

    fn run_as(&self, sink: &Sink, args: &[&str], bead: Option<&str>) -> (Option<i32>, String) {
        let root = self.dir.path();
        let mut cmd = Command::new(testkit::bin_exe("spira-config"));
        cmd.env_cleared();
        if let Some(bead) = bead {
            cmd.env(spira_config::resolve_alarm::BEAD_ENV, bead);
        }
        let out = cmd
            .args(args)
            .env("XDG_CONFIG_HOME", root.join("xdg"))
            .env("HOME", root)
            .env("SPIRA_HOME", root)
            .env("SPIRA_REPO", root)
            .env("SPIRA_METRICS_ENDPOINT", &sink.addr)
            .env(spira_otel::metrics::process::DEADLINE_ENV, "30000")
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

fn verbs(file: &str) -> Vec<(&'static str, Vec<String>)> {
    let f = file.to_string();
    vec![
        ("validate", vec!["validate".into(), f.clone()]),
        (
            "get",
            vec!["get".into(), "spira.max_dwarves".into(), f.clone()],
        ),
        ("export", vec!["export".into(), "--sh".into(), f.clone()]),
        ("resolve", vec!["resolve".into(), "--sh-all".into(), f]),
    ]
}

fn own_unit() -> Option<String> {
    // Only Linux has one; elsewhere the caller is never named by its unit.
    let cgroup = std::fs::read_to_string(Path::new(system_paths::PROC_SELF).join("cgroup"))
        .unwrap_or_default();
    spira_config::resolve_alarm::unit_of(&cgroup)
}

fn parent_comm() -> String {
    spira_config::proc_table::name(std::process::id()).unwrap()
}

/// Whether `key`'s attribute on the capture carries `value` (a protobuf key, then its value a few bytes on).
pub(crate) fn labelled(text: &str, key: &str, value: &str) -> bool {
    let marker = format!("{key}\u{12}");
    text.match_indices(&marker).any(|(i, _)| {
        text[i + marker.len()..]
            .find(value)
            .is_some_and(|at| at <= 16)
    })
}

fn pushed(sink: &Sink) -> String {
    sink.expect(&["spira_component_invocations"], Duration::from_secs(30))
}

fn refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

#[test_id(tuws1k1)]
#[test]
fn a_failed_resolve_of_the_production_config_carries_its_file_caller_and_error() {
    let f = Fixture::new("resolve-alarm-prod");
    let production = verbs(&f.production);
    let other = verbs(&f.other);
    for ((verb, args), (_, same_on_other)) in production.iter().zip(&other) {
        let sink = Sink::start();
        let (code, stderr) = f.run(&sink, &refs(args));
        assert_eq!(code, Some(1), "{verb}: {stderr}");
        let first = stderr.lines().next().unwrap();
        let text = sink.expect(&[POINT], Duration::from_secs(30));
        let caller = own_unit().unwrap_or_else(|| BEAD.to_string());
        assert!(labelled(&text, "file", &f.production), "{verb}: {text:?}");
        assert!(labelled(&text, "caller", &caller), "{verb}: {text:?}");
        assert!(labelled(&text, "error", first), "{verb}: {text:?}");
        assert_eq!(text.matches(POINT).count(), 1, "{verb}");
        let root = f.dir.path().display().to_string();
        let program = testkit::bin_exe("spira-config").display().to_string();
        assert!(labelled(&text, "program", &program), "{verb}: {text:?}");
        assert!(labelled(&text, "spira_home", &root), "{verb}: {text:?}");
        assert!(text.contains("pid\u{12}"), "{verb}: {text:?}");
        assert!(labelled(&text, "spira_toml", "<unset>"), "{verb}: {text:?}");
        assert!(text.contains("parent_program"), "{verb}: {text:?}");
        assert!(
            labelled(&text, "active_release", "true"),
            "{verb}: {text:?}"
        );

        let (code_other, stderr_other) = f.run(&Sink::start(), &refs(same_on_other));
        assert_eq!(code, code_other, "{verb}");
        assert_eq!(
            stderr.replace(&f.production, "FILE"),
            stderr_other.replace(&f.other, "FILE"),
            "{verb}: the tee changed what the verb printed"
        );
    }
}

#[test_id(tuws1k4)]
#[test]
fn with_no_unit_and_no_bead_the_caller_is_the_parent_process() {
    if own_unit().is_some() {
        return;
    }
    let f = Fixture::new("resolve-alarm-parent");
    let sink = Sink::start();
    let args = verbs(&f.production).remove(1).1;
    let (code, _) = f.run_as(&sink, &refs(&args), None);
    assert_eq!(code, Some(1));
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert!(labelled(&text, "caller", &parent_comm()), "{text:?}");
}

#[test_id(tuws1k2)]
#[test]
fn a_failed_resolve_of_any_other_config_pushes_no_failure_and_changes_nothing_else() {
    let f = Fixture::new("resolve-alarm-other");
    for (verb, args) in verbs(&f.other) {
        let sink = Sink::start();
        let (code, stderr) = f.run(&sink, &refs(&args));
        assert_eq!(code, Some(1), "{verb}: {stderr}");
        assert!(
            stderr.lines().next().unwrap().contains(&f.other),
            "{verb}: {stderr}"
        );
        let text = pushed(&sink);
        assert!(!text.contains(POINT), "{verb}: {text:?}");
    }
}

#[test_id(tuws1k3)]
#[test]
fn a_run_that_refuses_its_arguments_pushes_no_failure() {
    let f = Fixture::new("resolve-alarm-usage");
    for args in [
        vec!["get"],
        vec!["export"],
        vec!["resolve", "--bad", f.production.as_str()],
        vec!["env-bootstrap"],
    ] {
        let sink = Sink::start();
        let (code, stderr) = f.run(&sink, &args);
        assert_eq!(code, Some(1), "{args:?}: {stderr}");
        assert!(!pushed(&sink).contains(POINT), "{args:?}");
    }
}

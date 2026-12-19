//! `spira-config writer` names who last wrote a key, through the binary a caller runs.

use std::path::PathBuf;
use std::process::{Command, Output};

struct Layer {
    d: testkit::TempDir,
    toml: PathBuf,
}

fn layer(tag: &str) -> Layer {
    let d = testkit::TempDir::new(tag);
    let map = d.path().join("repo-map").display().to_string();
    let toml = spira_config::process::fixture_toml(d.path(), &[("SPIRA_REPO_MAP", &map)]);
    Layer { d, toml }
}

fn run(spec: &str, args: &[&str]) -> Output {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    Command::new(testkit::bin_exe("spira-config"))
        .env_clear()
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML", spec)
        .args(args)
        .output()
        .unwrap()
}

impl Layer {
    fn file(&self) -> &str {
        self.toml.to_str().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = run(self.file(), args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn writer(&self, path: &str) -> String {
        self.ok(&["writer", path]).trim().to_string()
    }

    /// `set` tells a running scheduler after it writes, and prints what it answered.
    fn set(&self, by: &[&str], path: &str, value: &str) {
        let mut args = vec!["set"];
        args.extend_from_slice(by);
        args.extend_from_slice(&[path, value, self.file()]);
        self.ok(&args);
    }
}

#[test_id(tssr1rh)]
#[test]
fn a_set_with_no_by_is_the_operators_write() {
    let l = layer("writer-default");
    assert_eq!(
        l.writer("spira.max_dwarves"),
        "none",
        "control: never written"
    );
    l.set(&[], "spira.max_dwarves", "5");
    assert_eq!(l.writer("spira.max_dwarves"), "operator");
}

#[test_id(tpy6054)]
#[test]
fn a_set_records_the_class_its_by_names_and_the_last_write_wins() {
    let l = layer("writer-by");
    for class in ["program", "install", "operator"] {
        l.set(&["--by", class], "spira.max_dwarves", "5");
        assert_eq!(l.writer("spira.max_dwarves"), class);
    }
    let refused = run(
        l.file(),
        &["set", "--by", "someone", "spira.max_dwarves", "6", l.file()],
    );
    assert!(!refused.status.success(), "an unknown class is refused");
    assert_eq!(l.writer("spira.max_dwarves"), "operator");
}

#[test_id(tekkg5r)]
#[test]
fn an_unset_key_has_no_writer_and_is_not_listed() {
    let l = layer("writer-unset");
    l.set(&[], "spira.max_dwarves", "5");
    l.set(&["--by", "program"], "spira.max_live_dwarves", "2");
    assert_eq!(
        l.ok(&["writer", "--all"]),
        "spira.max_dwarves operator\nspira.max_live_dwarves program\n"
    );
    l.ok(&["unset", "--by", "program", "spira.max_dwarves", l.file()]);
    assert_eq!(l.writer("spira.max_dwarves"), "none");
    assert_eq!(
        l.ok(&["writer", "--all"]),
        "spira.max_live_dwarves program\n"
    );
}

#[test_id(ta2sjc6)]
#[test]
fn a_whole_table_write_records_each_key_and_the_land_alias_names_the_mode() {
    let l = layer("writer-table");
    l.set(
        &[],
        "repo.fixture",
        r#"{"path":"/fixture","mode":"push","base":"local/main"}"#,
    );
    assert_eq!(l.writer("repo.fixture.mode"), "operator");
    l.set(&["--by", "program"], "repo.fixture.land", "pr");
    assert_eq!(l.writer("repo.fixture.mode"), "program");
    assert_eq!(l.writer("repo.fixture.land"), "program");
    assert_eq!(l.writer("repo.fixture.base"), "operator");
}

#[test_id(tezzk73)]
#[test]
fn the_record_survives_another_writers_rewrite_of_the_layer() {
    let l = layer("writer-rewrite");
    l.set(&[], "spira.max_dwarves", "5");
    let text = std::fs::read_to_string(&l.toml).unwrap();
    spira_config::write_atomic(&l.toml, &format!("# rewritten\n{text}")).unwrap();
    assert_eq!(l.writer("spira.max_dwarves"), "operator");
}

#[test_id(t1can7l)]
#[test]
fn a_record_belongs_to_the_layer_whose_value_is_in_force() {
    let base = layer("writer-layers");
    let over = base.d.path().join("override.toml");
    std::fs::write(&over, "[spira]\nmax_dwarves = 9\n").unwrap();
    base.set(&[], "spira.max_dwarves", "5");
    let spec = format!("{}:{}", base.file(), over.display());
    let out = run(&spec, &["writer", "spira.max_dwarves"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "none\n",
        "the override's value was written by nobody recorded"
    );
}

#[test_id(t7z4qzv)]
#[test]
fn an_unreadable_record_is_refused_naming_why_and_the_layer_is_left_alone() {
    let l = layer("writer-unreadable");
    l.set(&[], "spira.max_dwarves", "5");
    let record = spira_config::writers::record_path(&l.toml);
    std::fs::write(&record, "not json").unwrap();
    for args in [&["writer", "spira.max_dwarves"][..], &["writer", "--all"]] {
        let out = run(l.file(), args);
        assert!(!out.status.success(), "{args:?}");
        assert!(out.stdout.is_empty(), "no answer stands in for the failure");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(record.to_str().unwrap()), "{err}");
    }
    let before = std::fs::read_to_string(&l.toml).unwrap();
    let out = run(l.file(), &["set", "spira.max_dwarves", "6", l.file()]);
    assert!(!out.status.success(), "a write cannot record over it");
    assert_eq!(std::fs::read_to_string(&l.toml).unwrap(), before);
}

#[test_id(teh1fxa)]
#[test]
fn a_library_write_naming_the_program_class_reads_back_as_program() {
    let l = layer("writer-library");
    spira_config::set_paths_in_file(
        &l.toml,
        &[("spira.max_dwarves", "5")],
        spira_config::writers::Writer::Program,
    )
    .unwrap();
    assert_eq!(l.writer("spira.max_dwarves"), "program");
    spira_config::unset_paths_in_file(&l.toml, &["spira.max_dwarves"]).unwrap();
    assert_eq!(l.writer("spira.max_dwarves"), "none");
}

#[test_id(t5bw41k)]
#[test]
fn conf_shs_setter_records_the_class_its_caller_names() {
    let l = layer("writer-conf-sh");
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let bin = testkit::bin_exe("spira-config");
    let script = format!(
        ". '{}' && spira_config_set install SPIRA_MAX_DWARVES 5",
        home.join("conf.sh").display()
    );
    let out = Command::new("bash")
        .args(["-c", &script])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", bin.parent().unwrap().display()),
        )
        .env("HOME", l.d.path())
        .env("SPIRA_HOME", &home)
        .env("SPIRA_TOML", l.file())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(l.writer("spira.max_dwarves"), "install");
}

const SECTION_FILE: &str = "# keep me\n[persona.batcher]\nlabels = [\"a\"]\nmodel = \"m\"\ntools = [\"t\"]\n\n[persona.oldone]\nlane = \"x\"\n\n# tail\n";

fn section_layer(tag: &str) -> Layer {
    let l = layer(tag);
    let base = std::fs::read_to_string(&l.toml).unwrap();
    std::fs::write(&l.toml, format!("{base}\n{SECTION_FILE}")).unwrap();
    l
}

#[test_id(tsc2lc1)]
#[test]
fn unsetting_a_section_removes_it_and_its_keys_and_nothing_else() {
    for path in ["persona.batcher", "persona.oldone"] {
        let l = section_layer("writer-section");
        let before = std::fs::read_to_string(&l.toml).unwrap();
        let out = run(l.file(), &["unset", "--by", "operator", path, l.file()]);
        assert!(
            out.status.success(),
            "{path}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let after = std::fs::read_to_string(&l.toml).unwrap();
        assert!(!after.contains(&format!("[{path}]")), "{after}");
        let other = if path == "persona.oldone" {
            "persona.batcher"
        } else {
            "persona.oldone"
        };
        assert!(after.contains(&format!("[{other}]")), "{after}");
        assert!(after.starts_with(base_of(&before)), "{after}");
        assert!(after.contains("# tail"), "{after}");
        let v = run(l.file(), &["validate", l.file()]);
        let err = String::from_utf8_lossy(&v.stderr);
        assert!(!err.contains(&format!("{path}.")), "{err}");
        let records = std::fs::read_to_string(spira_config::writers::record_path(&l.toml))
            .unwrap_or_default();
        assert!(!records.contains(path), "{records}");
    }
}

#[test_id(tsc2lc2)]
#[test]
fn unsetting_an_absent_section_succeeds_and_changes_nothing() {
    let l = layer("writer-section-absent");
    let before = std::fs::read_to_string(&l.toml).unwrap();
    let out = run(l.file(), &["unset", "persona.batcher", l.file()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(&l.toml).unwrap(), before);
}

fn base_of(text: &str) -> &str {
    &text[..text.find("# keep me").unwrap()]
}

#[test_id(tsndig1)]
#[test]
fn unsetting_a_key_the_release_does_not_know_removes_it_and_says_so() {
    for (table, key) in [
        ("persona.czar", "lane"),
        ("spira", "batch_judgement_label"),
        ("repo.fixture", "lane"),
    ] {
        let l = layer("writer-unknown-key");
        let base = std::fs::read_to_string(&l.toml).unwrap();
        let path = format!("{table}.{key}");
        let line = format!("{key} = \"x\" # keep this comment\n");
        let planted = if base.contains(&format!("[{table}]\n")) {
            let head = format!("[{table}]\n");
            assert!(base.contains(&head), "{base}");
            base.replacen(&head, &format!("{head}{line}"), 1)
        } else {
            let path_line = if table.starts_with("repo.") {
                "path = \"/p\"\nmode = \"push\"\n"
            } else {
                ""
            };
            format!("{base}\n[{table}]\n{path_line}{line}")
        };
        std::fs::write(&l.toml, &planted).unwrap();
        let out = run(l.file(), &["unset", "--by", "operator", &path, l.file()]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{path}: {stderr}");
        assert!(!stderr.contains("refusing"), "{path}: {stderr}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(&format!("removed {path}")),
            "{path}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert_eq!(
            std::fs::read_to_string(&l.toml).unwrap(),
            planted.replacen(&line, "", 1)
        );
        let v = run(l.file(), &["validate", l.file()]);
        assert!(!String::from_utf8_lossy(&v.stderr).contains(&path));
    }
}

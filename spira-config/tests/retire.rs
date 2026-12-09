//! `spira-config retire` on a fixture tree: the retirement leaves the three rules that read it satisfied.

#[macro_use]
extern crate spira_test_id;
use std::path::Path;
use std::process::{Command, Output};

const BASE_DELTA: &str =
    "removed_tasks = [\"gone\"]\nremoved = [\"spira.gone\"] # keep\n[spira]\nadded = 1\n";
const KEY: &str = "TYPE=string\nGROUP=g\nDOC=d\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_OLD_KNOB:=x}\"\nSPIRA_CONF_DEFAULT_EOF\n";
const RETIRED: &str = "spira-config/src/retired_keys.rs";
const LIST: &str = "pub const RETIRED_SPIRA_KEYS: &[RetiredKey] = &[\n    RetiredKey { key: \"gone\", bead: \"sp-g\" },\n    RetiredKey { key: \"gone_knob\", bead: \"sp-g\" },\n    RetiredKey { key: \"back_knob\", bead: \"sp-g\" },\n    RetiredKey { key: \"live_knob\", bead: \"sp-g\" },\n    RetiredKey { key: \"cockpit_live\", bead: \"sp-g\" },\n    RetiredKey { key: \"only_toml_back\", bead: \"sp-g\" },\n    RetiredKey { key: \"tree_knob\", bead: \"sp-g\" },\n];\n";
const FIXTURE: &str = "spira/testlib/complete.toml";
const SWEPT_FIXTURE: &str = "[spira]\nold_knob = \"x\"\ngone_knob = \"\"\"\nmany\nlines\"\"\"\n# about kept\nkept = \"x\"\nback_knob = \"x\"\nlive_knob = \"x\"\ncockpit_live = \"x\"\nonly_toml_back = \"x\"\ntree_knob = \"x\"\ntask_modes = \"x\"\nonly_toml = \"x\"\n";
const GONE_LINES: &str = "gone_knob = \"\"\"\nmany\nlines\"\"\"\n";
const TASKS: &str = "TYPE=string\nGROUP=g\nDOC=d\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_TASK_MODES:=alpha=act old.task=act omega=act}\"\nSPIRA_CONF_DEFAULT_EOF\n";

fn tree() -> testkit::TempDir {
    let t = testkit::TempDir::new("retire");
    let w = |rel: &str, body: &str| {
        let p = t.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    w("spira/conf.d/SPIRA_OLD_KNOB", KEY);
    w("spira/conf.d/SPIRA_KEPT", &KEY.replace("OLD_KNOB", "KEPT"));
    w("spira/conf.d/SPIRA_TASK_MODES", TASKS);
    w(
        "spira/conf.toml.d/SPIRA_ONLY_TOML",
        &KEY.replace("OLD_KNOB", "ONLY_TOML"),
    );
    w(FIXTURE, SWEPT_FIXTURE);
    w("spira/config-delta.toml", BASE_DELTA);
    w(RETIRED, LIST);
    testkit::git(t.path(), &["init", "-q", "-b", "main"]);
    testkit::git(t.path(), &["add", "-A"]);
    testkit::git(
        t.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "base",
        ],
    );
    // The landing ref registers keys the tree no longer does.
    testkit::git(t.path(), &["checkout", "-q", "-b", "landing"]);
    w(
        "spira/conf.d/SPIRA_BACK_KNOB",
        &KEY.replace("OLD_KNOB", "BACK_KNOB"),
    );
    w(
        "spira/conf.toml.d/SPIRA_ONLY_TOML_BACK",
        &KEY.replace("OLD_KNOB", "ONLY_TOML_BACK"),
    );
    std::fs::remove_file(t.path().join("spira/conf.d/SPIRA_OLD_KNOB")).unwrap();
    testkit::git(t.path(), &["add", "-A"]);
    testkit::git(
        t.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "landing",
        ],
    );
    testkit::git(t.path(), &["checkout", "-q", "main"]);
    // Registered again here only: neither landed nor released yet.
    w(
        "spira/conf.d/SPIRA_TREE_KNOB",
        &KEY.replace("OLD_KNOB", "TREE_KNOB"),
    );
    testkit::git(t.path(), &["add", "-A"]);
    testkit::git(
        t.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "tree only",
        ],
    );
    t
}

/// The config naming `tree` as the home repo with `landing` as its landing ref, and an active release.
fn world(tree: &Path) -> testkit::TempDir {
    let d = testkit::TempDir::new("retire-world");
    let map = d.path().join("repo-map");
    std::fs::write(
        &map,
        format!(
            "fx | {} | queue.local | landing | fmt |  | plan\n",
            tree.display()
        ),
    )
    .unwrap();
    spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "fx"),
        ],
    );
    let conf = d.path().join("release/spira/conf.d");
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::create_dir_all(d.path().join("release/spira/conf.toml.d")).unwrap();
    for key in ["SPIRA_LIVE_KNOB", "COCKPIT_LIVE"] {
        std::fs::write(conf.join(key), KEY).unwrap();
    }
    d
}

fn in_world(world: &Path, root: &Path, args: &[&str], release: bool) -> Output {
    let mut c = Command::new(testkit::bin_exe("spira-config"));
    c.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SPIRA_TOML", world.join(spira_config::FILE_NAME))
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        );
    if release {
        c.env("SPIRA_RELEASE", world.join("release"));
    }
    c.arg("retire")
        .args(args)
        .arg("--tree")
        .arg(root)
        .output()
        .unwrap()
}

fn said(o: &Output) -> String {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn retire(root: &Path, args: &[&str]) -> Output {
    Command::new(testkit::bin_exe("spira-config"))
        .env_clear()
        .arg("retire")
        .args(args)
        .args(if args.contains(&"--bead") {
            &[][..]
        } else {
            &["--bead", "sp-x"][..]
        })
        .arg("--tree")
        .arg(root)
        .output()
        .unwrap()
}

fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap()
}

#[test_id(t6cix8g)]
#[test]
fn retiring_a_key_removes_its_registry_file_names_it_in_the_delta_and_keeps_the_fixture_line() {
    let t = tree();
    let w = world(t.path());
    let out = in_world(
        w.path(),
        t.path(),
        &["spira.old_knob", "--bead", "sp-x"],
        true,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!t.path().join("spira/conf.d/SPIRA_OLD_KNOB").exists());
    assert!(t.path().join("spira/conf.d/SPIRA_KEPT").exists());
    assert_eq!(
        read(t.path(), "spira/config-delta.toml"),
        BASE_DELTA,
        "the folded file is never edited"
    );
    let delta = spira_config::delta::delta_text(&t.path().join("spira"))
        .unwrap()
        .unwrap();
    assert!(read(t.path(), "spira/config-delta.d/sp-x.toml").contains("spira.old_knob"));
    let (added, removed) = spira_config::parse_config_delta(&delta).unwrap();
    assert!(
        removed.contains(&"spira.old_knob".to_string())
            && removed.contains(&"spira.gone".to_string()),
        "{removed:?}"
    );
    assert_eq!(added, ["spira.added"], "the delta's own additions survive");
    assert!(
        read(t.path(), "spira/testlib/complete.toml").contains("old_knob = \"x\""),
        "the landing ref still requires the line"
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!said.contains("follow-up"), "{said}");
    assert!(
        !said.contains("old_knob = ")
            && !said.contains("complete.toml: old_knob")
            && !said.contains("later branch"),
        "{said}"
    );
    assert!(said.contains("code that reads"), "{said}");
    assert!(
        read(t.path(), RETIRED)
            .contains("    RetiredKey { key: \"old_knob\", bead: \"sp-x\" },\n];"),
        "{}",
        read(t.path(), RETIRED)
    );
    assert!(
        said.contains(&format!("{RETIRED}: old_knob added to RETIRED_SPIRA_KEYS")),
        "{said}"
    );
}

#[test_id(ty0im0z)]
#[test]
fn retiring_a_key_sweeps_only_fixture_lines_no_ref_registers() {
    let t = tree();
    let w = world(t.path());
    let said = said(&in_world(
        w.path(),
        t.path(),
        &["spira.old_knob", "--bead", "sp-x"],
        true,
    ));
    assert_eq!(
        read(t.path(), FIXTURE),
        SWEPT_FIXTURE.replace(GONE_LINES, ""),
        "{said}"
    );
    assert!(
        said.contains(&format!("changed: {FIXTURE}: gone_knob line deleted")),
        "{said}"
    );
    assert_eq!(said.matches("line deleted").count(), 1, "{said}");
}

#[test_id(tuz3fqz)]
#[test]
fn sweep_alone_deletes_only_the_dead_fixture_lines_and_changes_no_other_file() {
    let t = tree();
    let w = world(t.path());
    let said = said(&in_world(w.path(), t.path(), &["--sweep"], true));
    assert_eq!(
        said,
        format!("changed: {FIXTURE}: gone_knob line deleted\n")
    );
    assert_eq!(
        read(t.path(), FIXTURE),
        SWEPT_FIXTURE.replace(GONE_LINES, "")
    );
    assert_eq!(
        testkit::git(
            t.path(),
            &["status", "--porcelain", "--untracked-files=all"]
        )
        .trim(),
        format!("M {FIXTURE}")
    );
}

#[test_id(tvuvx2f)]
#[test]
fn a_comment_above_a_swept_line_survives() {
    let t = tree();
    let w = world(t.path());
    std::fs::write(t.path().join(FIXTURE), "[spira]\n# about gone\ngone_knob = \"x\"\nkept = \"x\"\n# trailing\ngone = \"x\"\n[other]\n").unwrap();
    said(&in_world(w.path(), t.path(), &["--sweep"], true));
    assert_eq!(
        read(t.path(), FIXTURE),
        "[spira]\n# about gone\nkept = \"x\"\n# trailing\n[other]\n"
    );
}

#[test_id(tm8sv38)]
#[test]
fn a_side_that_cannot_be_read_sweeps_nothing_names_it_and_the_retirement_succeeds() {
    let t = tree();
    let w = world(t.path());
    let out = said(&in_world(
        w.path(),
        t.path(),
        &["spira.old_knob", "--bead", "sp-x"],
        false,
    ));
    assert_eq!(read(t.path(), FIXTURE), SWEPT_FIXTURE, "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("left to you:") && l.contains("active release")),
        "{out}"
    );
    assert!(!t.path().join("spira/conf.d/SPIRA_OLD_KNOB").exists());

    let t = tree();
    let w = world(t.path());
    testkit::git(t.path(), &["branch", "-q", "-D", "landing"]);
    let out = said(&in_world(w.path(), t.path(), &["--sweep"], true));
    assert_eq!(read(t.path(), FIXTURE), SWEPT_FIXTURE, "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("left to you:") && l.contains("landing ref")),
        "{out}"
    );
}

#[test_id(taw80px)]
#[test]
fn sweep_takes_no_key_bead_or_task() {
    let t = tree();
    let w = world(t.path());
    for args in [
        &["--sweep", "spira.old_knob"][..],
        &["--sweep", "--bead", "sp-x"][..],
        &["--sweep", "--task"][..],
    ] {
        assert!(
            !in_world(w.path(), t.path(), args, true).status.success(),
            "{args:?}"
        );
    }
    assert_eq!(read(t.path(), FIXTURE), SWEPT_FIXTURE);
}

#[test_id(tap902p)]
#[test]
fn retiring_a_task_sweeps_the_dead_fixture_lines_too() {
    let t = tree();
    let w = world(t.path());
    let said = said(&in_world(
        w.path(),
        t.path(),
        &["--task", "old.task", "--bead", "sp-x"],
        true,
    ));
    assert!(
        said.contains("gone_knob line deleted") && !read(t.path(), FIXTURE).contains("gone_knob"),
        "{said}"
    );
}

#[test_id(t4thx1a)]
#[test]
fn a_tree_without_the_retired_list_is_refused_and_changes_nothing() {
    for body in [
        "// no const here\n",
        "pub const RETIRED_SPIRA_KEYS: &[RetiredKey] = &[];\n",
    ] {
        let t = tree();
        std::fs::write(t.path().join(RETIRED), body).unwrap();
        let out = retire(t.path(), &["spira.old_knob"]);
        assert!(!out.status.success(), "{body:?}");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            said.contains("RETIRED_SPIRA_KEYS") && said.contains(RETIRED),
            "{said}"
        );
        assert!(t.path().join("spira/conf.d/SPIRA_OLD_KNOB").exists());
        assert!(!t.path().join("spira/config-delta.d").exists());
        assert_eq!(read(t.path(), RETIRED), body);
    }
}

#[test_id(tulcyvu)]
#[test]
fn a_key_the_list_already_names_is_refused_as_already_retired() {
    let t = tree();
    std::fs::write(t.path().join(RETIRED), LIST.replace("gone", "old_knob")).unwrap();
    let out = retire(t.path(), &["spira.old_knob"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already retired"));
    assert!(t.path().join("spira/conf.d/SPIRA_OLD_KNOB").exists());
    assert!(!t.path().join("spira/config-delta.d").exists());
}

#[test_id(tu97ajm)]
#[test]
fn a_registry_key_declared_only_in_the_toml_directory_is_retired_too() {
    let t = tree();
    assert!(retire(t.path(), &["spira.only_toml"]).status.success());
    assert!(!t.path().join("spira/conf.toml.d/SPIRA_ONLY_TOML").exists());
}

#[test_id(tfd6uo8)]
#[test]
fn retiring_a_task_drops_it_from_the_default_and_names_it_in_removed_tasks() {
    let t = tree();
    let out = retire(t.path(), &["--task", "old.task"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reg = read(t.path(), "spira/conf.d/SPIRA_TASK_MODES");
    assert!(
        reg.contains("${SPIRA_TASK_MODES:=alpha=act omega=act}"),
        "{reg}"
    );
    assert_eq!(read(t.path(), "spira/config-delta.toml"), BASE_DELTA);
    assert!(
        read(t.path(), "spira/config-delta.d/sp-x.toml").contains("removed_tasks = [\"old.task\"]")
    );
    let delta = spira_config::delta::delta_text(&t.path().join("spira"))
        .unwrap()
        .unwrap();
    assert!(
        delta.contains("\"old.task\"") && delta.contains("\"gone\""),
        "{delta}"
    );
    assert!(spira_config::parse_config_delta(&delta).is_ok());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("registers"),
        "names the code left to the builder"
    );
}

#[test_id(txhlz5r)]
#[test]
fn an_unknown_key_or_task_is_refused_and_changes_nothing() {
    let t = tree();
    for args in [
        &["spira.nope"][..],
        &["--task", "nope"][..],
        &["not.spira.key"][..],
    ] {
        let out = retire(t.path(), args);
        assert!(!out.status.success(), "{args:?}");
    }
    assert!(
        !retire(t.path(), &["spira.old_knob", "--tree"])
            .status
            .success(),
        "--tree needs a value"
    );
    assert_eq!(read(t.path(), "spira/config-delta.toml"), BASE_DELTA);
    assert!(!t.path().join("spira/config-delta.d").exists());
}

#[test_id(t4ys8hm)]
#[test]
fn retiring_a_key_twice_is_refused() {
    let t = tree();
    assert!(retire(t.path(), &["spira.old_knob"]).status.success());
    assert!(!retire(t.path(), &["spira.old_knob"]).status.success());
}

#[test_id(t14as44)]
#[test]
fn retire_without_a_bead_exits_non_zero_and_prints_the_usage() {
    let t = tree();
    let out = Command::new(testkit::bin_exe("spira-config"))
        .env_clear()
        .args(["retire", "spira.old_knob", "--tree"])
        .arg(t.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--bead"));
    assert!(t.path().join("spira/conf.d/SPIRA_OLD_KNOB").exists());
}

#[test_id(tuv7vik)]
#[test]
fn two_branches_each_retiring_a_key_merge_clean_and_the_delta_lists_both() {
    let t = tree();
    std::fs::write(
        t.path().join(".gitattributes"),
        std::fs::read_to_string(
            spira_config::resolve::checkout_root_for_process()
                .unwrap()
                .join(".gitattributes"),
        )
        .unwrap(),
    )
    .unwrap();
    testkit::git(t.path(), &["add", "-A"]);
    let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let commit = |msg: &str| testkit::git(t.path(), &[&id[..], &["commit", "-qm", msg]].concat());
    commit("attrs");
    for (branch, key, bead) in [("a", "spira.old_knob", "sp-a"), ("b", "spira.kept", "sp-b")] {
        testkit::git(t.path(), &["checkout", "-q", "-b", branch, "main"]);
        assert!(retire(t.path(), &[key, "--bead", bead]).status.success());
        testkit::git(t.path(), &["add", "-A"]);
        commit(branch);
    }
    testkit::git(t.path(), &["checkout", "-q", "a"]);
    testkit::git(
        t.path(),
        &[&id[..], &["merge", "-q", "--no-edit", "b"]].concat(),
    );
    let delta = spira_config::delta::delta_text(&t.path().join("spira"))
        .unwrap()
        .unwrap();
    let (_, removed) = spira_config::parse_config_delta(&delta).unwrap();
    assert!(
        removed.contains(&"spira.old_knob".to_string())
            && removed.contains(&"spira.kept".to_string()),
        "{removed:?}"
    );
}

#[test_id(tpockbx)]
#[test]
fn retiring_a_first_middle_and_last_task_of_a_multi_line_list_removes_just_that_line() {
    for (task, left) in [
        ("a=act", "\nb=act\nc=act\n"),
        ("b=act", "\na=act\nc=act\n"),
        ("c=act", "\na=act\nb=act\n"),
    ] {
        let t = tree();
        let list = "\na=act\nb=act\nc=act\n";
        let file = t.path().join("spira/conf.d/SPIRA_TASK_MODES");
        std::fs::write(
            &file,
            TASKS.replace("alpha=act old.task=act omega=act", list),
        )
        .unwrap();
        let out = retire(t.path(), &["--task", task.trim_end_matches("=act")]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let reg = read(t.path(), "spira/conf.d/SPIRA_TASK_MODES");
        assert!(
            reg.contains(&format!("${{SPIRA_TASK_MODES:={left}}}")),
            "{task}: {reg}"
        );
    }
}

#[test_id(tjsr0rv)]
#[test]
fn two_branches_each_adding_a_task_in_the_same_gap_merge_clean_and_both_files_keep_both_tasks_once()
{
    let t = testkit::TempDir::new("retire-add-task");
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let w = |rel: &str, body: &str| {
        let p = t.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    let real = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
    w(".gitattributes", &real(".gitattributes"));
    w(
        "spira/conf.d/SPIRA_TASK_MODES",
        &real("spira/conf.d/SPIRA_TASK_MODES"),
    );
    w(
        "spira/testlib/complete.toml",
        &real("spira/testlib/complete.toml"),
    );
    let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let git = |args: &[&str]| testkit::git(t.path(), &[&id[..], args].concat());
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    for (branch, task) in [("a", "asks.new_a"), ("b", "asks.new_b")] {
        git(&["checkout", "-q", "-b", branch, "main"]);
        for f in [
            "spira/conf.d/SPIRA_TASK_MODES",
            "spira/testlib/complete.toml",
        ] {
            let body = read(t.path(), f).replacen(
                "asks.verify=act\n",
                &format!("{task}=act\nasks.verify=act\n"),
                1,
            );
            w(f, &body);
        }
        let toml = read(t.path(), "spira/testlib/complete.toml").replacen(
            "seed = ",
            &format!("new_{branch} = \"x\"\nseed = "),
            1,
        );
        w("spira/testlib/complete.toml", &toml);
        git(&["commit", "-qam", branch]);
    }
    git(&["checkout", "-q", "a"]);
    git(&["merge", "-q", "--no-edit", "b"]);
    for f in [
        "spira/conf.d/SPIRA_TASK_MODES",
        "spira/testlib/complete.toml",
    ] {
        let body = read(t.path(), f);
        for task in ["asks.new_a=act", "asks.new_b=act"] {
            assert_eq!(body.matches(task).count(), 1, "{f} {task}");
        }
    }
    let doc: toml::Table = read(t.path(), "spira/testlib/complete.toml")
        .parse()
        .expect("the merged fixture parses");
    assert!(
        doc["spira"].as_table().unwrap().contains_key("new_a")
            && doc["spira"].as_table().unwrap().contains_key("new_b")
    );
}

#[test_id(tbv6flj)]
#[test]
fn a_bead_that_is_not_an_id_is_refused_and_writes_nothing() {
    let t = tree();
    for bead in ["../x", "", ".."] {
        assert!(
            !retire(t.path(), &["spira.old_knob", "--bead", bead])
                .status
                .success(),
            "{bead:?}"
        );
    }
    assert!(t.path().join("spira/conf.d/SPIRA_OLD_KNOB").exists());
    assert!(!t.path().join("spira/config-delta.d").exists());
}

#[test_id(t8khefn)]
#[test]
fn a_child_bead_id_names_its_fragment() {
    let t = tree();
    let o = retire(t.path(), &["spira.old_knob", "--bead", "sp-x.1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(t.path().join("spira/config-delta.d/sp-x.1.toml").exists());
}

fn real(rel: &str) -> String {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    std::fs::read_to_string(root.join(rel)).unwrap()
}

/// Panics on the first line of the list that is neither a whole entry nor a comment; returns the entry count.
fn whole_entry_lines(text: &str) -> usize {
    let is_entry = |l: &str| {
        let Some(rest) = l.strip_prefix("RetiredKey { key: \"") else {
            return false;
        };
        let Some((key, rest)) = rest.split_once("\", bead: \"") else {
            return false;
        };
        let Some((bead, tail)) = rest.split_once("\" },") else {
            return false;
        };
        let tail = tail.trim_start();
        !key.contains('"') && !bead.contains('"') && (tail.is_empty() || tail.starts_with("//"))
    };
    let mut lines = text
        .lines()
        .skip_while(|l| !l.starts_with("pub const RETIRED_SPIRA_KEYS"));
    assert!(lines.next().is_some(), "no RETIRED_SPIRA_KEYS");
    let mut entries = 0;
    for line in lines {
        if line == "];" {
            return entries;
        }
        if is_entry(line.trim_start()) {
            entries += 1;
        } else {
            assert!(
                line.trim_start().starts_with("//"),
                "not a whole entry or a comment: {line:?}"
            );
        }
    }
    panic!("no `];` closes the list");
}

#[test_id(tnhn1o3)]
#[test]
fn every_retired_key_in_the_real_list_is_a_whole_line() {
    assert_eq!(
        whole_entry_lines(&real(RETIRED)),
        spira_config::RETIRED_SPIRA_KEYS.len()
    );
}

#[test_id(tqp01eg)]
#[test]
fn the_retire_reader_sees_every_key_of_the_real_list() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let want = spira_config::RETIRED_SPIRA_KEYS
        .iter()
        .map(|k| k.key.to_string())
        .collect();
    assert_eq!(spira_config::retire::retired_fields(&root).unwrap(), want);
}

#[test_id(t15z5yg)]
#[test]
fn two_retirements_of_the_real_list_merge_into_whole_entries() {
    let t = tree();
    std::fs::write(t.path().join(".gitattributes"), real(".gitattributes")).unwrap();
    std::fs::write(t.path().join(RETIRED), real(RETIRED)).unwrap();
    let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let git = |args: &[&str]| testkit::git(t.path(), &[&id[..], args].concat());
    git(&["add", "-A"]);
    git(&["commit", "-qm", "real list"]);
    for (branch, key, bead) in [("a", "old_knob", "sp-a"), ("b", "kept", "sp-b")] {
        git(&["checkout", "-q", "-b", branch, "main"]);
        let out = retire(t.path(), &[&format!("spira.{key}"), "--bead", bead]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // The form a builder commits: what the rustfmt habit accepts.
        let fmt = Command::new("rustfmt")
            .args(["--edition", "2021"])
            .arg(t.path().join(RETIRED))
            .output()
            .unwrap();
        assert!(
            fmt.status.success(),
            "{}",
            String::from_utf8_lossy(&fmt.stderr)
        );
        git(&["add", "-A"]);
        git(&["commit", "-qm", branch]);
    }
    git(&["checkout", "-q", "a"]);
    git(&["merge", "-q", "--no-edit", "b"]);
    let merged = read(t.path(), RETIRED);
    for (key, bead) in [("old_knob", "sp-a"), ("kept", "sp-b")] {
        let entry = format!("\n    RetiredKey {{ key: \"{key}\", bead: \"{bead}\" }},\n");
        assert!(merged.contains(&entry), "{key} is not a whole line");
    }
    assert_eq!(
        whole_entry_lines(&merged),
        spira_config::RETIRED_SPIRA_KEYS.len() + 2
    );
}

//! `dwarf ship-pass` over a run folder and a stand-in bucket (a directory).

use std::path::{Path, PathBuf};
use std::process::Command;

use std::collections::BTreeMap;

use dwarf::ship_pass::{pass, run, scan, Host, Job};
use state_store_sqlite::durability::put::{Dest, Reader, Uploader};
use testkit::TempDir;

const MARK: &str = "### try";
const DONE: &str = concat!(r#"{"type":"result","subtype":"success"}"#, "\n");
const BUSY: &str = concat!(r#"{"type":"system","subtype":"init"}"#, "\n");

fn host(run: &Path, bucket: &Path) -> Host {
    Host {
        run: run.to_path_buf(),
        mark: MARK.into(),
        prefix: "zz".into(),
        old_per_pass: 2,
        remove_per_pass: 1000,
        stop: Default::default(),
        uploader: Uploader {
            dest: Dest::File(bucket.to_path_buf()),
            creds: None,
            deadline: std::time::Duration::from_secs(5),
        },
        size: {
            let reader = Reader(Uploader {
                dest: Dest::File(bucket.to_path_buf()),
                creds: None,
                deadline: std::time::Duration::from_secs(5),
            });
            Box::new(move |key| reader.size(key))
        },
        home_repo: "home-repo".into(),
    }
}

type Rows = Result<BTreeMap<String, Job>, String>;

fn store_with(state: &'static str, labels: &'static str) -> impl Fn(&[String]) -> Rows {
    move |ids| {
        Ok(ids
            .iter()
            .map(|id| {
                let show = format!(
                    r#"{{"bead":{{"bead_id":"{id}","state":"{state}","tip":"abc","persona":"builder","holds":[]}},"delivery":null}}"#
                );
                let content = Some(format!(r#"[{{"id":"{id}","labels":[{labels}]}}]"#));
                (id.clone(), Job { show, content })
            })
            .collect())
    }
}

fn show_of(state: &'static str) -> impl Fn(&[String]) -> Rows {
    store_with(state, r#""plan","repo:a-repo""#)
}

fn write_session(run: &Path, id: &str, attempts: &[(u32, &str)]) {
    let (mut saga, mut log) = (String::new(), String::new());
    for (n, tail) in attempts {
        let mark = format!("{MARK} {n} dwarf=d at=2026-12-17T10:00:00Z kept=0\n");
        saga += &format!("{mark}{}", saga::make::opened());
        log += &format!("{mark}{tail}");
    }
    std::fs::write(run.join(format!("{id}.saga")), saga).unwrap();
    std::fs::write(run.join(format!("{id}.log")), log).unwrap();
}

fn objects(bucket: &Path) -> Vec<String> {
    fn walk(d: &Path, root: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.push(p.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let mut v = vec![];
    walk(bucket, bucket, &mut v);
    v.sort();
    v
}

fn sums(run: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut v: Vec<_> = std::fs::read_dir(run)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| (e.path(), std::fs::read(e.path()).unwrap()))
        .collect();
    v.sort();
    v
}

/// Where a finished item's file went.
fn past(run: &Path, name: &str) -> PathBuf {
    let id = name.split('.').next().unwrap();
    spira_config::history::dir(run).join(id).join(name)
}

fn fixture(name: &str) -> (TempDir, PathBuf, PathBuf) {
    let d = TempDir::new(name);
    let (run, bucket) = (d.join("run"), d.join("bucket"));
    std::fs::create_dir_all(&run).unwrap();
    (d, run, bucket)
}

#[test_id(t7spas1)]
#[test]
fn a_finished_attempt_ships_under_the_three_paths_and_a_running_one_waits_for_a_later_pass() {
    let (_d, run, bucket) = fixture("ship-pass-basic");
    write_session(&run, "zz-a", &[(1, &format!("{BUSY}{DONE}")), (2, BUSY)]);
    let before = sums(&run);
    let mut err = Vec::new();

    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 1);
    let base = "sessions/repo=a-repo/date=2026-12-17/zz-a";
    assert_eq!(
        objects(&bucket),
        [
            format!("{base}/attempt-1.raw.zst"),
            format!("{base}/attempt-1.saga.zst")
        ]
    );
    assert_eq!(sums(&run), before, "local files are as they were");

    let mut log = std::fs::read_to_string(run.join("zz-a.log")).unwrap();
    log += DONE;
    std::fs::write(run.join("zz-a.log"), log).unwrap();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 1);
    assert!(objects(&bucket).contains(&format!("{base}/attempt-2.saga.zst")));

    let shipped = objects(&bucket);
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 0);
    assert_eq!(objects(&bucket), shipped);
    let said = String::from_utf8(err).unwrap();
    let lines: Vec<_> = said
        .lines()
        .filter(|l| !l.contains(": kept ") && !l.contains("raw logs"))
        .collect();
    assert!(
        lines.iter().all(|l| l.starts_with("ship-pass: uploaded ")),
        "{said}"
    );
    assert!(
        lines[0].starts_with("ship-pass: uploaded 2, already there 0, withheld 0, files read "),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains(", bytes read "), "{}", lines[0]);
}

#[test_id(t7spas2)]
#[test]
fn a_file_that_cannot_be_scrubbed_is_reported_by_job_and_attempt_and_not_listed_as_shipped() {
    let (_d, run, bucket) = fixture("ship-pass-scrub");
    write_session(&run, "zz-b", &[(1, &format!("{DONE}{MARK}\n"))]);
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 0);
    let said = String::from_utf8(err).unwrap();
    let line = said.lines().find(|l| l.contains("zz-b attempt-1")).unwrap();
    assert!(
        line.contains("raw.zst") && line.contains("refused"),
        "{said}"
    );
    assert!(
        line.contains("zz-b.log:3: mark line without an attempt number"),
        "{said}"
    );
    assert!(
        said.contains("uploaded 1, already there 0, withheld 1 (refused 1)"),
        "{said}"
    );
    assert!(
        objects(&bucket).iter().all(|o| !o.contains("raw.zst")),
        "{:?}",
        objects(&bucket)
    );
    let list = std::fs::read_to_string(run.join("ship/shipped")).unwrap_or_default();
    assert!(!list.contains("zz-b"), "{list}");
}

#[test_id(t7spasq)]
#[test]
fn non_json_lines_in_a_log_are_dropped_counted_and_both_attempts_ship() {
    let planted = "ghp_0123456789abcdefghij";
    let (_d, run, bucket) = fixture("ship-pass-dropped");
    let noisy = format!("Ignoring 40 rules {planted}\n{DONE}");
    write_session(&run, "zz-n", &[(1, &noisy), (2, DONE)]);
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 2);
    let said = String::from_utf8(err).unwrap();
    assert!(
        said.contains("ship-pass: 1 lines that are not JSON dropped from raw logs"),
        "{said}"
    );
    assert!(
        said.contains("uploaded 4, already there 0, withheld 0"),
        "{said}"
    );
    let base = "sessions/repo=a-repo/date=2026-12-17/zz-n";
    for n in [1, 2] {
        assert!(objects(&bucket).contains(&format!("{base}/attempt-{n}.raw.zst")));
    }
    for o in objects(&bucket) {
        let bytes = std::fs::read(bucket.join(&o)).unwrap();
        let text =
            String::from_utf8_lossy(&zstd::decode_all(&bytes[..]).unwrap_or(bytes)).into_owned();
        assert!(!text.contains(planted) && !text.contains("Ignoring"), "{o}");
    }
}

#[test_id(t7spas3)]
#[test]
fn a_failed_upload_is_shipped_by_the_next_pass_and_a_settled_job_gets_its_record_once() {
    let (d, run, bucket) = fixture("ship-pass-retry");
    write_session(&run, "zz-c", &[(1, DONE)]);
    let blocked = d.join("blocked");
    std::fs::write(&blocked, "a file where the bucket's directory should be").unwrap();
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &blocked), &show_of("LANDED"), &mut err), 0);
    assert!(!err.is_empty());

    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 1);
    assert!(objects(&bucket).iter().all(|o| !o.starts_with("jobs/")));
    assert_eq!(scan(&host(&run, &bucket), &show_of("LANDED"), &mut err), 1);
    let rec = bucket.join("jobs/date=2026-12-17/zz-c.json");
    let first = std::fs::read_to_string(&rec).unwrap();
    assert!(first.contains(r#""state":"LANDED""#), "{first}");
    assert_eq!(scan(&host(&run, &bucket), &show_of("DONE"), &mut err), 0);
    assert_eq!(std::fs::read_to_string(&rec).unwrap(), first);
}

#[test_id(t7spas4)]
#[test]
fn a_wake_that_finds_a_pass_running_ships_nothing_itself_and_leaves_a_mark_for_it() {
    let (_d, run, bucket) = fixture("ship-pass-lock");
    write_session(&run, "zz-d", &[(1, DONE)]);
    std::fs::create_dir_all(run.join("ship")).unwrap();
    let held = std::fs::File::create(run.join("ship/pass.lock")).unwrap();
    // SAFETY: the descriptor is open for the whole test.
    unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&held), libc::LOCK_EX) };
    let mut err = Vec::new();
    assert_eq!(run_pass(&run, &bucket, &mut err), 0);
    assert!(objects(&bucket).is_empty());
    assert!(run.join("ship/wake").exists());
    drop(held);
    assert_eq!(run_pass(&run, &bucket, &mut err), 0);
    assert_eq!(objects(&bucket).len(), 2);
    assert!(!run.join("ship/wake").exists());
}

fn run_pass(run: &Path, bucket: &Path, err: &mut Vec<u8>) -> i32 {
    run_with(&host(run, bucket), &show_of("WORKING"), err)
}

fn run_with(h: &Host, show: &dyn Fn(&[String]) -> Rows, err: &mut Vec<u8>) -> i32 {
    run(h, show, err)
}

#[test_id(t7spas5)]
#[test]
fn with_no_destination_set_a_pass_ships_nothing_and_says_nothing() {
    let (d, run, _bucket) = fixture("ship-pass-off");
    write_session(&run, "zz-e", &[(1, DONE)]);
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_ID_PREFIX", "zz"),
            ("SPIRA_LAKE_URL", ""),
        ],
    );
    let o = Command::new(testkit::bin_exe("dwarf"))
        .env_clear()
        .env("SPIRA_TOML", &toml)
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        )
        .arg("ship-pass")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert!(
        o.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(!run.join("ship").exists());
}

fn old_log(marks: &[(u32, &str)]) -> String {
    use saga_claude::lines::{assistant_text, init, turn_end};
    marks
        .iter()
        .map(|(n, day)| {
            format!(
                "{MARK} {n} dwarf=d at={day}T10:00:00Z kept=0\n{}{}{}",
                init("m"),
                assistant_text("hi"),
                turn_end()
            )
        })
        .collect()
}

fn convert(run: &Path, err: &mut Vec<u8>) -> String {
    let mut out = Vec::new();
    let h = || {
        Ok(dwarf::convert_logs::Host {
            run: run.to_path_buf(),
            mark: MARK.into(),
            prefix: "zz".into(),
        })
    };
    assert_eq!(dwarf::convert_logs::run(&[], h, &mut out, err), 0);
    String::from_utf8(out).unwrap()
}

#[test_id(t7spas6)]
#[test]
fn old_logs_are_converted_once_and_shipped_in_bounded_batches_the_unconvertible_as_trimmed_logs() {
    let (_d, run, bucket) = fixture("ship-pass-old");
    for id in ["zz-o1", "zz-o2", "zz-o3"] {
        let log = old_log(&[(1, "2026-09-15"), (2, "2026-09-16")]);
        std::fs::write(run.join(format!("{id}.log")), log).unwrap();
    }
    let bad = format!("{MARK} 1 dwarf=d at=2026-09-17T10:00:00Z kept=0\n{{\"foo\":1}}\n{MARK} 2 dwarf=d at=2026-09-18T10:00:00Z kept=0\n{DONE}");
    std::fs::write(run.join("zz-bad.log"), bad).unwrap();
    write_session(&run, "zz-new", &[(1, DONE)]);
    let before = sums(&run);
    let mut err = Vec::new();

    let said = convert(&run, &mut err);
    assert!(said.contains("not converted: zz-bad.log"), "{said}");
    assert!(said.contains("converted 3, not converted 1"), "{said}");
    assert!(!run.join("zz-bad.saga").exists());
    let saga = std::fs::read_to_string(run.join("zz-o1.saga")).unwrap();
    assert_eq!(saga.lines().filter(|l| l.starts_with(MARK)).count(), 2);
    let after = sums(&run);
    assert!(before.iter().all(|b| after.contains(b)), "inputs unchanged");
    let once = sums(&run);
    assert!(convert(&run, &mut err).contains("converted 0, not converted 1"));
    assert_eq!(sums(&run), once, "a second run writes nothing");

    let h = host(&run, &bucket);
    let mut passes = 0;
    while scan(&h, &show_of("LANDED"), &mut err) > 0 {
        passes += 1;
        assert!(passes < 10);
        if passes == 1 {
            let got = objects(&bucket);
            let old_jobs = ["zz-o1", "zz-o2", "zz-o3", "zz-bad"]
                .iter()
                .filter(|j| got.iter().any(|o| o.contains(&format!("/{j}/"))))
                .count();
            assert_eq!(old_jobs, 2, "bound is 2 old jobs per pass: {got:?}");
            assert!(got.iter().any(|o| o.contains("/zz-new/")), "{got:?}");
        }
    }
    let got = objects(&bucket);
    let d1 = "sessions/repo=a-repo/date=2026-09-16/zz-o1/attempt-2";
    assert!(got.contains(&format!("{d1}.saga.zst")), "{got:?}");
    assert!(got.contains(&format!("{d1}.raw.zst")), "{got:?}");
    let bad_files: Vec<_> = got.iter().filter(|o| o.contains("/zz-bad/")).collect();
    assert_eq!(bad_files.len(), 2, "{got:?}");
    assert!(bad_files.iter().all(|o| o.ends_with(".raw.zst")));
    assert!(bad_files[0].contains("date=2026-09-17") && bad_files[1].contains("date=2026-09-18"));
    assert_eq!(scan(&h, &show_of("LANDED"), &mut err), 0);
    assert_eq!(objects(&bucket), got);
    for (path, bytes) in before
        .iter()
        .filter(|(p, _)| p.extension().is_some_and(|e| e != "log"))
    {
        let name = path.file_name().unwrap().to_str().unwrap();
        let now = if path.exists() {
            path.clone()
        } else {
            past(&run, name)
        };
        assert_eq!(&std::fs::read(now).unwrap(), bytes, "{name}");
    }
}

#[test_id(t7spas9)]
#[test]
fn an_item_with_no_repo_label_ships_under_the_home_repo() {
    let (_d, run, bucket) = fixture("ship-pass-home");
    write_session(&run, "zz-h", &[(1, DONE)]);
    let h = host(&run, &bucket);
    let mut err = Vec::new();
    assert_eq!(scan(&h, &store_with("WORKING", r#""plan""#), &mut err), 1);
    assert!(objects(&bucket)
        .iter()
        .all(|o| o.starts_with("sessions/repo=home-repo/")));
}

#[test_id(t7spasa)]
#[test]
fn a_pass_whose_every_candidate_is_refused_alike_exits_nonzero_and_one_with_nothing_due_exits_zero()
{
    let (_d, run, bucket) = fixture("ship-pass-refused");
    let mut err = Vec::new();
    assert_eq!(run_pass(&run, &bucket, &mut err), 0);

    write_session(&run, "zz-r1", &[(1, DONE)]);
    write_session(&run, "zz-r2", &[(1, DONE)]);
    let h = host(&run, &bucket);
    let down = |_: &[String]| -> Rows { Err("spira-lc content list exited Some(2)".into()) };
    assert_eq!(run_with(&h, &down, &mut err), 1);
    assert!(objects(&bucket).is_empty());
}

#[test_id(t7spasb)]
#[test]
fn an_attempt_the_scrub_step_has_no_input_for_says_so_and_is_counted() {
    let (_d, run, bucket) = fixture("ship-pass-noinput");
    write_session(&run, "zz-n", &[(1, DONE)]);
    let log = std::fs::read_to_string(run.join("zz-n.log")).unwrap();
    std::fs::write(run.join("zz-n.log"), log.replace("### try 1", "### try 01")).unwrap();
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 0);
    let said = String::from_utf8(err).unwrap();
    let line = said
        .lines()
        .find(|l| l.contains("zz-n attempt-01: raw.zst"))
        .unwrap();
    assert!(
        line.contains("raw.zst") && line.contains("no input"),
        "{said}"
    );
    assert!(said.contains("withheld 2 (no input 2)"), "{said}");
    let list = std::fs::read_to_string(run.join("ship/shipped")).unwrap_or_default();
    assert!(!list.contains("zz-n"), "{list}");
}

#[test_id(t7spasc)]
#[test]
fn a_scrub_step_that_fails_is_named_with_its_error_and_counted_apart_from_a_refusal() {
    let (_d, run, bucket) = fixture("ship-pass-failed");
    write_session(&run, "zz-f", &[(1, DONE)]);
    std::fs::create_dir_all(run.join("ship")).unwrap();
    std::fs::write(run.join("ship/stage"), "a file where the stage should be").unwrap();
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 0);
    let said = String::from_utf8(err).unwrap();
    let line = said
        .lines()
        .find(|l| l.contains("zz-f attempt-1: raw.zst"))
        .unwrap();
    assert!(line.contains("failed") && line.contains("zz-f"), "{said}");
    assert!(said.contains("withheld 2 (failed 2)"), "{said}");
}

#[test_id(t7spasd)]
#[test]
fn a_file_already_in_the_bucket_is_counted_as_already_there_not_uploaded() {
    let (_d, run, bucket) = fixture("ship-pass-there");
    write_session(&run, "zz-t", &[(1, DONE)]);
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 1);
    std::fs::remove_file(run.join("ship/shipped")).unwrap();
    err.clear();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 1);
    let said = String::from_utf8(err).unwrap();
    assert!(
        said.lines()
            .next()
            .is_some_and(|l| l
                .starts_with("ship-pass: uploaded 0, already there 2, withheld 0, files read ")),
        "{said}"
    );
}

const TWO: [(u32, &str); 2] = [(1, DONE), (2, DONE)];

fn kept_said(err: &[u8], file: &str) -> String {
    let said = String::from_utf8(err.to_vec()).unwrap();
    said.lines()
        .find(|l| l.starts_with(&format!("ship-pass: kept {file}")))
        .unwrap_or_else(|| panic!("{file} not kept: {said}"))
        .to_string()
}

fn object_of(bucket: &Path, name: &str) -> PathBuf {
    bucket.join(
        objects(bucket)
            .into_iter()
            .find(|o| o.ends_with(name))
            .unwrap(),
    )
}

#[test_id(t7spase)]
#[test]
fn a_settled_jobs_raw_log_is_removed_once_every_attempt_is_read_back_and_nothing_else_changes() {
    let (_d, run, bucket) = fixture("ship-pass-remove");
    write_session(&run, "zz-a", &TWO);
    write_session(&run, "zz-keep", &TWO);
    let saga = std::fs::read(run.join("zz-a.saga")).unwrap();
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &bucket), &show_of("LANDED"), &mut err), 6);
    assert!(!run.join("zz-a.log").exists());
    assert!(!run.join("zz-a.saga").exists(), "it left the run folder");
    assert_eq!(std::fs::read(past(&run, "zz-a.saga")).unwrap(), saga);
    assert!(dwarf::ship_remove::has_log(&run, "zz-a"));
    let said = String::from_utf8(err.clone()).unwrap();
    let last = said.lines().last().unwrap();
    assert_eq!(last, "ship-pass: raw logs removed 2, kept 0", "{said}");
    assert!(said.find("uploaded").unwrap() < said.find("removed 2").unwrap());

    let (before, bucket_before) = (sums(&run), objects(&bucket));
    err.clear();
    assert_eq!(scan(&host(&run, &bucket), &show_of("LANDED"), &mut err), 0);
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    assert_eq!(sums(&run), before);
    assert_eq!(objects(&bucket), bucket_before);
}

#[test_id(t7spasf)]
#[test]
fn a_raw_log_not_confirmed_in_the_bucket_stays_and_the_pass_says_which_and_why() {
    type Spoil = fn(&Path, &Path, &mut Host);
    let cases: [(&str, &str, Spoil); 8] = [
        ("refused", "refused", |run, _, _| {
            write_session(run, "zz-k", &[(1, &format!("{DONE}{MARK}\n"))]);
        }),
        ("withheld", "withheld", |run, _, _| {
            let log = std::fs::read_to_string(run.join("zz-k.log")).unwrap();
            std::fs::write(run.join("zz-k.log"), log.replace("### try 1", "### try 01")).unwrap();
        }),
        ("not shipped", "not shipped", |_, bucket, h| {
            let blocked = bucket.with_file_name("blocked");
            std::fs::write(&blocked, "").unwrap();
            h.uploader.dest = Dest::File(blocked);
        }),
        ("missing", "missing", |_, bucket, _| {
            std::fs::remove_file(object_of(bucket, "attempt-1.raw.zst")).unwrap();
        }),
        ("size differs", "size differs", |_, bucket, _| {
            let o = object_of(bucket, "attempt-1.raw.zst");
            let mut b = std::fs::read(&o).unwrap();
            b.push(0);
            std::fs::write(o, b).unwrap();
        }),
        ("bucket unreadable", "bucket unreadable", |_, _, h| {
            h.size = Box::new(|_| Err("no lake".into()));
        }),
        ("not settled", "not settled", |_, _, _| {}),
        ("no saga", "no saga", |run, _, _| {
            std::fs::remove_file(run.join("zz-k.saga")).unwrap();
        }),
    ];
    for (name, reason, spoil) in cases {
        let (_d, run, bucket) = fixture(&format!("ship-pass-keep-{}", name.replace(' ', "-")));
        write_session(&run, "zz-k", &[(1, DONE)]);
        let mut err = Vec::new();
        let mut h = host(&run, &bucket);
        let pre_shipped = ["missing", "size differs"].contains(&name);
        if pre_shipped || name == "not settled" {
            assert_eq!(scan(&h, &show_of("WORKING"), &mut err), 1);
            err.clear();
        }
        spoil(&run, &bucket, &mut h);
        let state = if name == "not settled" {
            "WORKING"
        } else {
            "LANDED"
        };
        scan(&h, &show_of(state), &mut err);
        let line = kept_said(&err, "zz-k.log");
        assert!(
            line.contains(&format!("kept zz-k.log: {reason}")),
            "{name}: {line}"
        );
        assert!(run.join("zz-k.log").exists(), "{name}");
        let said = String::from_utf8(err).unwrap();
        assert!(
            said.lines()
                .last()
                .unwrap()
                .starts_with("ship-pass: raw logs removed 0, kept 1 ("),
            "{name}: {said}"
        );
    }
}

#[test_id(t7spasg)]
#[test]
fn a_log_with_one_unconfirmed_attempt_stays_whole() {
    let (_d, run, bucket) = fixture("ship-pass-whole");
    write_session(&run, "zz-w", &TWO);
    let mut err = Vec::new();
    assert_eq!(scan(&host(&run, &bucket), &show_of("WORKING"), &mut err), 2);
    std::fs::remove_file(object_of(&bucket, "attempt-2.raw.zst")).unwrap();
    err.clear();
    scan(&host(&run, &bucket), &show_of("LANDED"), &mut err);
    assert!(run.join("zz-w.log").exists());
    let said = kept_said(&err, "zz-w.log");
    assert!(said.contains("missing"), "{said}");
}

fn count_reads<'a>(
    calls: &'a std::cell::Cell<usize>,
    inner: impl Fn(&[String]) -> Rows + 'a,
) -> impl Fn(&[String]) -> Rows + 'a {
    move |ids| {
        calls.set(calls.get() + 1);
        inner(ids)
    }
}

#[test_id(t7spash)]
#[test]
fn a_pass_with_nothing_new_reads_none_of_the_shipped_jobs_files_and_old_jobs_ship_in_bounded_passes(
) {
    let (_d, run, bucket) = fixture("ship-pass-bound");
    let ship = run.join("ship");
    std::fs::create_dir_all(&ship).unwrap();
    let (mut shipped, mut old) = (String::new(), String::new());
    for i in 0..3000 {
        let id = format!("zz-s{i}");
        write_session(&run, &id, &[(1, DONE)]);
        std::fs::remove_file(run.join(format!("{id}.log"))).unwrap();
        shipped += &format!("session {id}.attempt-1\njob {id}\n");
    }
    for i in 0..7 {
        let id = format!("zz-o{i}");
        write_session(&run, &id, &[(1, DONE)]);
        old += &format!("{id}.attempt-1\n");
    }
    std::fs::write(ship.join("shipped"), shipped).unwrap();
    std::fs::write(ship.join("old"), old).unwrap();
    let h = host(&run, &bucket);
    let calls = std::cell::Cell::new(0);
    let store = count_reads(&calls, show_of("LANDED"));
    let mut err = Vec::new();

    let mut ships = vec![];
    loop {
        let p = pass(&h, &store, &mut err);
        if p.uploaded == 0 {
            break;
        }
        ships.push(p.shipped);
        assert!(ships.len() < 20);
        assert_eq!(calls.get(), ships.len(), "one store read a pass");
    }
    assert_eq!(ships.len(), 4, "2 old jobs a pass: {ships:?}");
    let got = objects(&bucket);
    for i in 0..7 {
        assert!(got.iter().any(|o| o.contains(&format!("zz-o{i}/"))), "{i}");
    }

    let before = calls.get();
    let p = pass(&h, &store, &mut err);
    assert_eq!((p.files_read, p.bytes_read), (0, 0));
    assert!(calls.get() - before <= 1);
}

const SETTLED: [&str; 3] = ["zz-p0000", "zz-p0150", "zz-p0205"];

fn many_logs(run: &Path, n: usize) {
    let mut shipped = String::new();
    for i in 0..n {
        let id = format!("zz-p{i:04}");
        if SETTLED.contains(&id.as_str()) {
            write_session(run, &id, &[(1, DONE)]);
        } else {
            write_session(run, &id, &[(1, BUSY)]);
            shipped += &format!("session {id}.attempt-1\njob {id}\n");
        }
    }
    std::fs::create_dir_all(run.join("ship")).unwrap();
    std::fs::write(run.join("ship/shipped"), shipped).unwrap();
}

fn state_by_id(ids: &[String]) -> Rows {
    let landed = show_of("LANDED")(ids)?;
    let running = show_of("RUNNING")(ids)?;
    Ok(landed
        .into_iter()
        .zip(running)
        .map(|((id, l), (_, r))| {
            let job = if SETTLED.contains(&id.as_str()) { l } else { r };
            (id, job)
        })
        .collect())
}

#[test_id(t7spasi)]
#[test]
fn removal_reads_the_store_a_page_at_a_time_asks_each_job_once_and_removes_every_shipped_log() {
    let (_d, run, bucket) = fixture("ship-pass-pages");
    let n = dwarf::ship_pass::PAGE * 2 + 7;
    many_logs(&run, n);
    let seen = std::cell::RefCell::new(Vec::<Vec<String>>::new());
    let store = |ids: &[String]| {
        seen.borrow_mut().push(ids.to_vec());
        state_by_id(ids)
    };
    let mut err = Vec::new();
    run_with(&host(&run, &bucket), &store, &mut err);
    let said = String::from_utf8(err).unwrap();
    let want = format!(
        "raw logs removed {}, kept {}",
        SETTLED.len(),
        n - SETTLED.len()
    );
    assert!(said.contains(&want), "{said}");
    let seen = seen.into_inner();
    let asked: Vec<&String> = seen.iter().flatten().collect();
    let unique: std::collections::BTreeSet<_> = asked.iter().collect();
    assert_eq!(asked.len(), unique.len(), "a job asked about twice");
    assert_eq!(unique.len(), n);
    assert!(seen.len() >= 3);
    assert!(seen.iter().all(|p| p.len() <= dwarf::ship_pass::PAGE));
    for id in SETTLED {
        assert!(!run.join(format!("{id}.log")).exists(), "{id}");
    }
}

#[test_id(t7spasj)]
#[test]
fn a_page_the_store_cannot_read_keeps_only_its_own_logs_with_the_error() {
    let (_d, run, bucket) = fixture("ship-pass-bad-page");
    let n = dwarf::ship_pass::PAGE * 2;
    many_logs(&run, n);
    let store = |ids: &[String]| {
        if ids.iter().any(|i| i == "zz-p0001") {
            Err("spira-lc list exited Some(2)".to_string())
        } else {
            state_by_id(ids)
        }
    };
    let mut err = Vec::new();
    run_with(&host(&run, &bucket), &store, &mut err);
    let said = String::from_utf8(err).unwrap();
    assert!(!run.join("zz-p0150.log").exists(), "{said}");
    let line = kept_said(said.as_bytes(), "zz-p0001.log");
    assert!(
        line.contains("store unreadable") && line.contains("exited Some(2)"),
        "{line}"
    );
    assert!(said.contains("store unreadable 100"), "{said}");
}

#[test_id(t7spask)]
#[test]
fn a_log_with_no_saga_is_kept_without_asking_the_store_about_it() {
    let (_d, run, bucket) = fixture("ship-pass-nosaga");
    write_session(&run, "zz-n", &[(1, BUSY)]);
    std::fs::remove_file(run.join("zz-n.saga")).unwrap();
    std::fs::create_dir_all(run.join("ship")).unwrap();
    std::fs::write(
        run.join("ship/shipped"),
        "session zz-n.attempt-1\njob zz-n\n",
    )
    .unwrap();
    let asked = std::cell::RefCell::new(Vec::<String>::new());
    let inner = show_of("LANDED");
    let store = |ids: &[String]| {
        asked.borrow_mut().extend(ids.iter().cloned());
        inner(ids)
    };
    let mut err = Vec::new();
    run_with(&host(&run, &bucket), &store, &mut err);
    assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
    let line = kept_said(&err, "zz-n.log");
    assert!(line.contains("no saga"), "{line}");
}

fn removed_listing(run: &Path) -> Vec<String> {
    std::fs::read_to_string(run.join("ship/removed"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

fn kept_ahead(ids: &[String]) -> Rows {
    let landed = show_of("LANDED")(ids)?;
    let running = show_of("RUNNING")(ids)?;
    Ok(landed
        .into_iter()
        .zip(running)
        .map(|((id, l), (_, r))| {
            let job = if id.starts_with("zz-a") { r } else { l };
            (id, job)
        })
        .collect())
}

#[test_id(t7spbd1)]
#[test]
fn a_pass_removes_at_most_its_bound_prints_its_counts_and_kept_logs_ahead_never_stop_the_drain() {
    let (_d, run, bucket) = fixture("ship-pass-bound");
    for i in 0..3 {
        write_session(&run, &format!("zz-a{i}"), &[(1, DONE)]);
    }
    for i in 0..7 {
        write_session(&run, &format!("zz-s{i}"), &[(1, DONE)]);
    }
    let mut h = host(&run, &bucket);
    h.remove_per_pass = 3;
    let mut passes = 0;
    loop {
        let before = removed_listing(&run).len();
        let mut err = Vec::new();
        run_with(&h, &kept_ahead, &mut err);
        let said = String::from_utf8(err).unwrap();
        let n = removed_listing(&run).len() - before;
        assert!(n <= 3, "{said}");
        assert!(
            said.contains(&format!("raw logs removed {n}, kept 3 (not settled 3)")),
            "{said}"
        );
        passes += 1;
        if n == 0 {
            break;
        }
        assert!(passes < 10);
    }
    assert_eq!(passes, 4);
    let listed = removed_listing(&run);
    for i in 0..7 {
        assert!(listed.contains(&format!("zz-s{i}.log")));
        assert!(!run.join(format!("zz-s{i}.log")).exists());
    }
    assert!(run.join("zz-a0.log").exists());
}

#[test_id(t7spbd2)]
#[test]
fn a_pass_signalled_while_removing_stops_prints_the_counts_it_reached_and_lists_what_it_removed() {
    let (_d, run, bucket) = fixture("ship-pass-signal");
    for i in 0..6 {
        write_session(&run, &format!("zz-s{i}"), &[(1, DONE)]);
    }
    let mut h = host(&run, &bucket);
    let reader = Reader(Uploader {
        dest: Dest::File(bucket.clone()),
        creds: None,
        deadline: std::time::Duration::from_secs(5),
    });
    let (stop, calls) = (h.stop.clone(), std::cell::Cell::new(0));
    h.size = Box::new(move |key| {
        calls.set(calls.get() + 1);
        if calls.get() == 3 {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        reader.size(key)
    });
    let mut err = Vec::new();
    run_with(&h, &show_of("LANDED"), &mut err);
    let said = String::from_utf8(err).unwrap();
    let listed = removed_listing(&run);
    assert_eq!(listed.len(), 3, "{said}");
    assert!(said.contains("raw logs removed 3, kept 0"), "{said}");
    for f in &listed {
        assert!(!run.join(f).exists());
    }
}

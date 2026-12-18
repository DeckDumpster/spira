//! `dwarf ship-files` through the binary, on a run folder it is told of by the configuration.

use std::path::Path;
use std::process::{Command, Output};

use testkit::TempDir;

const PLANTED: &str = "ghp_0123456789abcdefghij";

fn ship(d: &TempDir, run: &Path, out: &Path) -> Output {
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_ID_PREFIX", "zz"),
            ("SPIRA_TRACE_MARK", "### try"),
        ],
    );
    Command::new(testkit::bin_exe("dwarf"))
        .env_clear()
        .env("SPIRA_TOML", &toml)
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        )
        .args([
            "ship-files",
            "--bead",
            "zz-x",
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .unwrap()
}

fn unzst(p: &Path) -> String {
    String::from_utf8(zstd::decode_all(std::fs::File::open(p).unwrap()).unwrap()).unwrap()
}

const RAW: &str = concat!(
    r#"{"type":"system","subtype":"init"}"#,
    "\n",
    r#"{"type":"stream_event","event":{}}"#,
    "\n",
    r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"big"}]}}"#,
    "\n",
    r#"{"type":"result","subtype":"success"}"#,
    "\n",
);

#[test_id(t4hq8zx)]
#[test]
fn each_attempt_and_reviewer_yields_a_scrubbed_saga_and_a_trimmed_raw_file_and_inputs_stay_as_they_were(
) {
    let d = TempDir::new("dwarf-ship-files");
    let (run, out) = (d.join("run"), d.join("out"));
    std::fs::create_dir_all(&run).unwrap();
    let saga = |n: u32, t: &str| {
        format!(
            "### try {n}\n{}{}",
            saga::make::opened(),
            saga::make::said(t)
        )
    };
    let log = |n: u32| format!("### try {n} token={PLANTED}\n{RAW}");
    std::fs::write(
        run.join("zz-x.saga"),
        saga(1, "one") + &saga(2, &format!("two {PLANTED}")),
    )
    .unwrap();
    std::fs::write(run.join("zz-x.log"), log(1) + &log(2)).unwrap();
    std::fs::write(run.join("zz-x.review-1.saga"), saga::make::opened()).unwrap();
    std::fs::write(run.join("zz-x.review-1.jsonl"), RAW).unwrap();
    let before = snapshot(&run);

    let o = ship(&d, &run, &out);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(snapshot(&run), before);

    let a2 = unzst(&out.join("zz-x.attempt-2.saga.zst"));
    assert_eq!(a2, saga(2, "two ***"));
    assert_eq!(unzst(&out.join("zz-x.attempt-1.saga.zst")), saga(1, "one"));
    let r2 = unzst(&out.join("zz-x.attempt-2.raw.zst"));
    assert_eq!(
        r2,
        "### try 2 token=***\n{\"type\":\"system\",\"subtype\":\"init\"}\n{\"type\":\"result\",\"subtype\":\"success\"}\n"
    );
    assert_eq!(
        unzst(&out.join("zz-x.review-1.saga.zst")),
        saga::make::opened()
    );
    assert!(unzst(&out.join("zz-x.review-1.raw.zst")).starts_with("{\"type\":\"system\""));
}

#[test_id(t8mw3rc)]
#[test]
fn a_file_that_cannot_be_scrubbed_yields_no_output_and_is_named_while_the_others_still_ship() {
    let d = TempDir::new("dwarf-ship-files-bad");
    let (run, out) = (d.join("run"), d.join("out"));
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("zz-x.saga"), "### try 1\nnot json\n").unwrap();
    std::fs::write(run.join("zz-x.log"), format!("### try 1\n{RAW}")).unwrap();
    let o = ship(&d, &run, &out);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("zz-x.saga:2: not JSON"), "{err}");
    assert!(!out.join("zz-x.attempt-1.saga.zst").exists());
    assert!(out.join("zz-x.attempt-1.raw.zst").exists());
}

#[test_id(tq2n7vd)]
#[test]
fn a_file_that_is_not_utf8_yields_no_output_and_is_named() {
    let d = TempDir::new("dwarf-ship-files-bytes");
    let (run, out) = (d.join("run"), d.join("out"));
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("zz-x.log"), b"### try 1\n\xff\xfe\n").unwrap();
    let o = ship(&d, &run, &out);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("zz-x.log: not UTF-8"), "{err}");
    assert!(!out.join("zz-x.attempt-1.raw.zst").exists());
}

fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().into_string().unwrap(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    v.sort();
    v
}

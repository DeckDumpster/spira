use super::*;

#[test_id(tf76yo2)]
#[test]
fn the_first_start_honours_the_previous_versions_files_once_and_removes_their_directory() {
    let r = rig(false, three_seconds());
    let dir = testkit::TempDir::new("lc-previous");
    let run = dir.join("run");
    let old = run.join("lc-ledger");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(
        old.join("req_2d1"),
        r#"{"code":0,"stdout":"old-answer","stderr":""}"#,
    )
    .unwrap();
    std::fs::write(old.join("req_2d2.begun"), b"").unwrap();
    std::fs::write(old.join("req_2d3.tmp"), b"half").unwrap();

    let (kept, start) = super::super::record::open(Duration::from_secs(60), &run, None).unwrap();
    assert_eq!(start.at_stop, 0);
    assert!(!old.exists(), "the directory is gone afterwards");
    let door = Arc::new(super::Door {
        ledger: super::Ledger::keeping(Duration::from_secs(60), kept),
        work: Arc::clone(&r.door.work),
        deadlines: three_seconds(),
        task_reads: None,
        host: crate::control::served::process(),
    });
    let argv = ["content", "note", "sp-a", "x", "--writer", "bead.sh"];
    assert_eq!(send(&door, &argv, Some("req-1")).1, "old-answer");
    let unknown = send(&door, &argv, Some("req-2"));
    assert_eq!(unknown.0, 2, "{unknown:?}");
    assert!(
        unknown.1.contains("whether the write landed"),
        "{unknown:?}"
    );
    assert!(r.notes.mutations().is_empty(), "neither is applied");
}

#[test_id(tw7e1q4)]
#[test]
fn a_previous_file_older_than_the_ttl_is_not_kept() {
    let dir = testkit::TempDir::new("lc-previous-old");
    let old = dir.join("lc-ledger");
    std::fs::create_dir_all(&old).unwrap();
    let file = old.join("a");
    std::fs::write(&file, r#"{"code":0,"stdout":"x","stderr":""}"#).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(3_600);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    let (kept, _) = super::super::record::open(Duration::from_secs(60), dir.path(), None).unwrap();
    assert_eq!(kept.len(), 0);
}

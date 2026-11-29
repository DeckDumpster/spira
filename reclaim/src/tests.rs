use super::*;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

fn age(p: &Path, secs: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    fs::File::open(p).unwrap().set_modified(t).unwrap();
}

fn tgt(root: &Path, rel: &str, secs: u64) -> PathBuf {
    let d = root.join(rel);
    fs::create_dir_all(&d).unwrap();
    let f = d.join("artifact");
    fs::write(&f, vec![7u8; 8192]).unwrap();
    age(&f, secs);
    age(&d, secs);
    d
}

#[test_id(t1wk95a)]
#[test]
fn the_cache_is_chosen_oldest_first_to_its_cap_and_fresh_tmp_is_never_a_candidate() {
    let t = testkit::TempDir::new("reclaim-g");
    let dir = t.path().join("cache/ab");
    fs::create_dir_all(&dir).unwrap();
    for (n, a) in [("old", 5000u64), ("mid", 3000), ("new", 100)] {
        fs::write(dir.join(n), vec![1u8; 65536]).unwrap();
        age(&dir.join(n), a);
    }
    fs::write(dir.join("up.tmp"), vec![1u8; 65536]).unwrap();
    let files = cache_files(&t.path().join("cache"), now());
    assert!(files.iter().all(|f| f.2 != dir.join("up.tmp")));
    let chosen = trim_selection(&files, 100_000);
    assert_eq!(chosen, [dir.join("old"), dir.join("mid")]);
}

const HOUR: u64 = 3600;

fn tmp_dir(root: &Path, name: &str, secs: u64) -> PathBuf {
    tgt(root, name, secs)
}

fn verdict_of(plan: &[Candidate], d: &Path) -> String {
    let c = plan.iter().find(|c| c.path == d).unwrap_or_else(|| panic!("{d:?} is not a candidate"));
    format!("{:?}", c.verdict)
}

#[test_id(tpq6qfj)]
#[test]
fn tmp_plan_reclaims_an_idle_unheld_dir_and_skips_held_young_socket_and_symlink() {
    let t = testkit::TempDir::new("reclaim-tmp-a");
    let root = t.path().join("tmp");
    fs::create_dir_all(&root).unwrap();
    let idle = tmp_dir(&root, "tmp.idle", 9 * HOUR);
    let held = tmp_dir(&root, "tmp.held", 9 * HOUR);
    let young = tmp_dir(&root, "tmp.young", 60);
    let sock = tmp_dir(&root, "tmp-1000", 9 * HOUR);
    let _l = std::os::unix::net::UnixListener::bind(sock.join("default")).unwrap();
    let link = root.join("tmp.link");
    std::os::unix::fs::symlink(&idle, &link).unwrap();
    fs::write(root.join("plain-file"), vec![1u8; 8192]).unwrap();
    age(&root.join("plain-file"), 9 * HOUR);

    let plan = tmp_plan(&root, own_uid(), now(), 6 * HOUR, &[held.join("artifact")]);
    assert_eq!(verdict_of(&plan, &idle), "Reclaim");
    assert_eq!(verdict_of(&plan, &held), r#"Skip("held by a live process")"#);
    assert!(verdict_of(&plan, &young).starts_with("Skip(\"touched"));
    assert_eq!(verdict_of(&plan, &sock), r#"Skip("holds a socket or fifo")"#);
    assert_eq!(verdict_of(&plan, &link), r#"Skip("symlink")"#);
    assert!(plan.iter().all(|c| c.path != root.join("plain-file")));
}

#[test_id(twe791v)]
#[test]
fn tmp_plan_leaves_a_dir_another_uid_owns() {
    let t = testkit::TempDir::new("reclaim-tmp-uid");
    tmp_dir(t.path(), "tmp.mine", 9 * HOUR);
    assert!(tmp_plan(t.path(), own_uid().wrapping_add(1), now(), 6 * HOUR, &[]).is_empty());
}

#[test_id(t35r0na)]
#[test]
fn an_unreadable_subdirectory_keeps_its_tmp_dir() {
    use std::os::unix::fs::PermissionsExt;
    let t = testkit::TempDir::new("reclaim-tmp-unreadable");
    let d = tmp_dir(t.path(), "tmp.opaque", 9 * HOUR);
    let sub = d.join("sub");
    fs::create_dir(&sub).unwrap();
    let orig = fs::metadata(&sub).unwrap().permissions();
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
    age(&d, 9 * HOUR);
    let plan = tmp_plan(t.path(), own_uid(), now(), 6 * HOUR, &[]);
    fs::set_permissions(&sub, orig).unwrap();
    assert_eq!(verdict_of(&plan, &d), r#"Skip("holds a socket or fifo")"#);
}

fn put(p: &Path, secs: u64) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, b"x").unwrap();
    age(p, secs);
}

/// An object directory holding 3 loose objects and 2 packs, one older than its multi-pack-index.
fn object_dir(objects: &Path) {
    for o in ["00/aa", "00/bb", "ff/cc", "info/not-an-object"] {
        put(&objects.join(o), 0);
    }
    put(&objects.join("pack/pack-old.pack"), 500);
    put(&objects.join("pack/pack-old.idx"), 0);
    put(&objects.join("pack/multi-pack-index"), 300);
    put(&objects.join("pack/pack-new.pack"), 100);
}

#[test_id(t876tjp)]
#[test]
fn git_backlog_counts_loose_objects_and_packs_newer_than_the_index_of_a_plain_or_bare_checkout() {
    let t = testkit::TempDir::new("reclaim-backlog-plain");
    let (plain, bare) = (t.path().join("plain"), t.path().join("bare"));
    object_dir(&plain.join(".git/objects"));
    object_dir(&bare.join("objects"));
    for checkout in [&plain, &bare] {
        assert_eq!(git_backlog(checkout), Ok(Backlog { loose: 3, unindexed_packs: 1 }), "{checkout:?}");
    }
    fs::remove_file(plain.join(".git/objects/pack/multi-pack-index")).unwrap();
    assert_eq!(git_backlog(&plain), Ok(Backlog { loose: 3, unindexed_packs: 2 }), "with no index every pack counts");
}

#[test_id(tjuzn1v)]
#[test]
fn git_backlog_follows_a_linked_worktrees_git_file_to_the_common_object_dir() {
    let t = testkit::TempDir::new("reclaim-backlog-linked");
    object_dir(&t.path().join("main/.git/objects"));
    let admin = t.path().join("main/.git/worktrees/w");
    fs::create_dir_all(&admin).unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    let linked = t.path().join("w");
    fs::create_dir_all(&linked).unwrap();
    for target in [admin.display().to_string(), "../main/.git/worktrees/w".into()] {
        fs::write(linked.join(".git"), format!("gitdir: {target}\n")).unwrap();
        assert_eq!(git_backlog(&linked), Ok(Backlog { loose: 3, unindexed_packs: 1 }), "{target}");
    }
}

#[test_id(tx1cxfy)]
#[test]
fn git_backlog_names_the_path_it_cannot_read() {
    let t = testkit::TempDir::new("reclaim-backlog-missing");
    let missing = t.path().join("nowhere");
    for checkout in [missing.as_path(), t.path()] {
        let err = git_backlog(checkout).unwrap_err();
        assert!(err.contains(&checkout.display().to_string()), "{err}");
    }
    assert!(git_backlog(Path::new("")).is_err(), "an empty path is not the working directory");
    object_dir(&t.path().join("broken/.git/objects"));
    put(&t.path().join("broken/.git/objects/01"), 0);
    let err = git_backlog(&t.path().join("broken")).unwrap_err();
    assert!(err.contains("objects/01"), "{err}");
}

use spira_sim::world::{
    broker_pid_file, broker_socket, control_store, db_root, down, is_world_serve, lc_pid_file, lc_socket, release_source,
    serve_argv, start_broker, ProcessSteps, ReleaseSource, Steps, RELEASE_ENV, TESTENV_ENV,
};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[derive(Default)]
struct Fake {
    releases: AtomicUsize,
    ups: AtomicUsize,
    downs: AtomicUsize,
    lifecycles: AtomicUsize,
    /// lc_serve / lc_stop / broker_stop / db_down, in order.
    calls: Mutex<Vec<String>>,
    serve_fails: bool,
}

impl Steps for Fake {
    fn release(&self, _: &Path, _: &str, cache: &Path) -> Result<PathBuf, String> {
        self.releases.fetch_add(1, Ordering::SeqCst);
        let d = cache.join("rel");
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        Ok(d)
    }
    fn db_up(&self, world: &Path) -> Result<String, String> {
        self.ups.fetch_add(1, Ordering::SeqCst);
        let f = world.join("db/fx");
        std::fs::create_dir_all(&f).map_err(|e| e.to_string())?;
        Ok(f.display().to_string())
    }
    fn lifecycle(&self, _: &Path, fixture: &str, lifecycle: &Path, _: &Path) -> Result<(), String> {
        assert!(Path::new(fixture).is_dir() && lifecycle.ends_with("work/lifecycle"));
        self.lifecycles.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn db_down(&self, _: &str) -> Result<(), String> {
        self.downs.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push("db_down".into());
        Ok(())
    }
    fn config_set(&self, _: &Path, file: &Path, key: &str, value: &str) -> Result<(), String> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).map_err(|e| e.to_string())?;
        writeln!(f, "{key}={value}").map_err(|e| e.to_string())
    }
    fn control_store(&self, _: &Path, world: &Path) -> Result<(), String> {
        // The store is made from the world's complete config, before the serve that opens it.
        let cfg = std::fs::read_to_string(world.join("config/sim.toml")).unwrap();
        assert!(cfg.contains(&format!("spira.lc_store_path={}", control_store(world).display())), "{cfg}");
        std::fs::write(control_store(world), "").unwrap();
        self.calls.lock().unwrap().push("control_store".into());
        Ok(())
    }
    fn lc_serve(&self, world: &Path, fixture: &str) -> Result<(), String> {
        assert!(Path::new(fixture).is_dir());
        // The config the serve reads is complete by the time it starts.
        assert!(std::fs::read_to_string(world.join("config/sim.toml")).unwrap().contains(&format!("spira.lc_socket={}", lc_socket(world).display())));
        std::fs::write(lc_pid_file(world), "424242").unwrap();
        self.calls.lock().unwrap().push("lc_serve".into());
        if self.serve_fails {
            return Err("serve did not answer".into());
        }
        Ok(())
    }
    fn lc_stop(&self, _: &Path, pid: u32) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("lc_stop {pid}"));
        Ok(())
    }
    fn broker_up(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn broker_stop(&self, _: &Path, pid: u32) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("broker_stop {pid}"));
        Ok(())
    }
}

fn clean(_: &str) -> Option<String> {
    None
}

#[test_id(tccw4yw)]
#[test]
fn only_this_worlds_serve_command_line_matches() {
    let w = Path::new("tmp/w1");
    let line = |args: &[&str]| args.iter().flat_map(|a| a.bytes().chain([0])).collect::<Vec<u8>>();
    assert!(is_world_serve(&line(&["tmp/w1/release/bin/spira-lc", "serve", "tmp/w1/lc.sock"]), w));
    assert_eq!(serve_argv(w), vec!["tmp/w1/release/bin/spira-lc", "serve", "tmp/w1/lc.sock"]);
    for other in [
        line(&["tmp/w2/release/bin/spira-lc", "serve", "tmp/w2/lc.sock"]), // another world
        line(&["opt/release/bin/spira-lc", "serve"]),                      // an installed release
        line(&["tmp/w1/release/bin/spira-lc", "serve", "tmp/w1/lc.sock", "x"]),
        line(&["sleep", "30"]),
        Vec::new(), // a zombie's cmdline
    ] {
        assert!(!is_world_serve(&other, w), "{other:?}");
    }
}

#[test_id(tgo3m7n)]
#[test]
fn down_refuses_a_directory_that_is_not_a_world() {
    let t = testkit::TempDir::new("simw");
    let dir = t.join("w");
    std::fs::create_dir_all(&dir).unwrap();
    assert!(down(&dir, &Fake::default()).is_err());
    assert!(dir.exists());
}

#[test_id(tphvno3)]
#[test]
fn down_stops_the_broker_after_the_serve_that_publishes_to_it_and_before_the_database() {
    let t = testkit::TempDir::new("simw");
    let dir = t.join("w");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(spira_sim::world::MARKER), "").unwrap();
    std::fs::write(lc_pid_file(&dir), "11").unwrap();
    std::fs::write(broker_pid_file(&dir), "22").unwrap();
    std::fs::write(dir.join("db.fixture"), "fx").unwrap();
    let steps = Fake::default();
    down(&dir, &steps).unwrap();
    assert_eq!(*steps.calls.lock().unwrap(), ["lc_stop 11", "broker_stop 22", "db_down"]);
}

#[test_id(tf7cvob)]
#[test]
fn the_worlds_real_broker_accepts_once_up_and_down_leaves_no_process_behind() {
    let t = testkit::TempDir::new("simbk");
    let dir = t.join("w");
    let systemd = dir.join("release/systemd");
    std::fs::create_dir_all(&systemd).unwrap();
    std::fs::write(dir.join(spira_sim::world::MARKER), "").unwrap();
    let template = "mosquitto.conf";
    std::fs::copy(testkit::manifest_dir().join("../../systemd").join(template), systemd.join(template)).unwrap();

    // The PATH `mosquitto`, as `testkit::broker`: a round's HOME holds no pinned environment.
    let path = std::env::var_os("PATH").expect("PATH is set");
    let mosquitto = std::env::split_paths(&path).map(|d| d.join("mosquitto")).find(|p| p.is_file()).expect("a mosquitto on PATH");
    start_broker(&dir, mosquitto.to_str().expect("a UTF-8 path")).unwrap();

    let pid: u32 = std::fs::read_to_string(broker_pid_file(&dir)).unwrap().parse().unwrap();
    let socket = broker_socket(&dir);
    let mut held = UnixStream::connect(&socket).unwrap_or_else(|e| panic!("{} does not accept: {e}", socket.display()));
    down(&dir, &ProcessSteps).unwrap();
    assert!(!Path::new(&format!("{}/{pid}", system_paths::PROC)).exists(), "broker pid {pid} outlived the world");
    // `down` removes the socket's directory, so only a connection opened before it can tell.
    held.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap(); // batch-job: bounds a broker that outlived its world
    let end = held.read(&mut [0u8; 1]);
    let hung_up = matches!(&end, Ok(0)) || matches!(&end, Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset);
    assert!(hung_up, "the world's broker still holds the connection: {end:?}");
}

#[test_id(tsgoeo7)]
#[test]
fn down_stops_the_worlds_processes_when_the_world_is_named_by_another_spelling_of_its_path() {
    let t = testkit::TempDir::new("simsp");
    let dir = t.join("w");
    let systemd = dir.join("release/systemd");
    std::fs::create_dir_all(&systemd).unwrap();
    let dir = dir.canonicalize().unwrap();
    std::fs::write(dir.join(spira_sim::world::MARKER), "").unwrap();
    std::fs::copy(testkit::manifest_dir().join("../../systemd/mosquitto.conf"), dir.join("release/systemd/mosquitto.conf")).unwrap();
    let path = std::env::var_os("PATH").expect("PATH is set");
    let mosquitto = std::env::split_paths(&path).map(|d| d.join("mosquitto")).find(|p| p.is_file()).expect("a mosquitto on PATH");
    start_broker(&dir, mosquitto.to_str().expect("a UTF-8 path")).unwrap();
    let pid: u32 = std::fs::read_to_string(broker_pid_file(&dir)).unwrap().parse().unwrap();
    let alias = t.join("alias");
    std::os::unix::fs::symlink(&dir, &alias).unwrap();

    down(&alias, &ProcessSteps).unwrap();

    assert!(!Path::new(&format!("{}/{pid}", system_paths::PROC)).exists(), "broker pid {pid} outlived the world");
    assert!(!dir.exists(), "the world itself is removed, not only the name it was given by");
}

#[test_id(tfkk4p0)]
#[test]
fn down_leaves_alone_a_process_under_the_recorded_runtime_pid_that_is_not_this_worlds_runtime() {
    let t = testkit::TempDir::new("simrt");
    let dir = t.join("w");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(spira_sim::world::MARKER), "").unwrap();
    let other = testkit::ChildGuard::spawn(std::process::Command::new("sleep").arg("60"));
    std::fs::write(spira_sim::world::runtime_pid_file(&dir), other.id().to_string()).unwrap();

    down(&dir, &Fake::default()).unwrap();

    assert!(testkit::alive(other.id()), "down signalled a process that is not the world's runtime");
}

/// A world whose release's `spira-runtime` is the shell `script`.
fn world_with_runtime(t: &testkit::TempDir, script: &str) -> PathBuf {
    let dir = t.join("w");
    std::fs::create_dir_all(dir.join("release/bin")).unwrap();
    std::fs::create_dir_all(dir.join("run")).unwrap();
    testkit::write_exe(dir.join("release/bin/spira-runtime"), script);
    dir
}

#[test_id(tyepjq7)]
#[test]
fn a_runtime_config_that_check_config_rejects_fails_the_start_with_its_stderr() {
    let t = testkit::TempDir::new("simrc");
    let dir = world_with_runtime(&t, "#!/bin/sh\necho \"refusing: planted $1\" >&2\nexit 1\n");

    let e = spira_sim::world::start_runtime(&dir).unwrap_err();

    assert!(e.contains("refusing: planted check-config"), "{e}");
    assert!(!spira_sim::world::runtime_pid_file(&dir).exists(), "nothing was started");
}

#[test_id(t42q55o)]
#[test]
fn a_runtime_that_exits_before_it_is_ready_fails_the_start_with_its_log() {
    let t = testkit::TempDir::new("simre");
    let dir = world_with_runtime(&t, "#!/bin/sh\n[ \"$1\" = check-config ] && exit 0\necho 'unit manager: planted' >&2\nexit 1\n");

    let e = spira_sim::world::start_runtime(&dir).unwrap_err();

    assert!(e.contains("unit manager: planted"), "{e}");
}

/// A directory shaped like `spira-releases/<sha>`.
fn fake_release(t: &testkit::TempDir) -> PathBuf {
    let r = t.join("release-sha");
    std::fs::create_dir_all(r.join("bin")).unwrap();
    std::fs::create_dir_all(r.join("spira")).unwrap();
    for b in ["bin/spira-config", "bin/spira-lc"] {
        std::fs::write(r.join(b), "").unwrap();
    }
    r
}

fn env_of(pairs: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
    move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
}

#[test_id(tx2wnwv)]
#[test]
fn a_set_release_resolves_to_that_directory_and_nothing_else() {
    let t = testkit::TempDir::new("simrel");
    let r = fake_release(&t);
    let env = env_of(vec![(RELEASE_ENV, r.display().to_string())]);
    assert_eq!(release_source(&env).unwrap(), ReleaseSource::Prebuilt(r.canonicalize().unwrap()));
    // Inside testenv a set release is just as good: the refusal is for an unset one.
    let env = env_of(vec![(RELEASE_ENV, r.display().to_string()), (TESTENV_ENV, "1".into())]);
    assert_eq!(release_source(&env).unwrap(), ReleaseSource::Prebuilt(r.canonicalize().unwrap()));
}

#[test_id(tvff3qn)]
#[test]
fn an_unset_release_builds_on_the_host_only() {
    assert_eq!(release_source(&clean).unwrap(), ReleaseSource::Build);
    // An empty value is unset, not a release at "".
    let env = env_of(vec![(RELEASE_ENV, String::new())]);
    assert_eq!(release_source(&env).unwrap(), ReleaseSource::Build);
}

#[test_id(tmzee3u)]
#[test]
fn inside_testenv_an_unset_release_is_refused_and_names_the_variable() {
    for v in [None, Some(String::new())] {
        let mut pairs = vec![(TESTENV_ENV, "1".to_string())];
        if let Some(v) = v {
            pairs.push((RELEASE_ENV, v));
        }
        let e = release_source(&env_of(pairs)).unwrap_err();
        assert!(e.contains(RELEASE_ENV) && e.contains("never builds"), "{e}");
    }
}

#[test_id(tofveif)]
#[test]
fn the_db_root_is_testenvs_tmpfs_root_when_nested_and_the_worlds_own_otherwise() {
    let w = Path::new("w");
    assert_eq!(db_root(w, &clean), PathBuf::from("w/db"));
    assert_eq!(db_root(w, &env_of(vec![("TESTDB_ROOT", String::new())])), PathBuf::from("w/db"));
    assert_eq!(db_root(w, &env_of(vec![("TESTDB_ROOT", "tmp/spira-testdb".into())])), PathBuf::from("tmp/spira-testdb"));
}

#[test_id(ty045gk)]
#[test]
fn a_pilgrim_world_is_marked_beside_its_own_socket_and_a_plain_world_is_not() {
    let t = testkit::TempDir::new("simw");
    let dir = t.join("w");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(spira_sim::world::MARKER), "").unwrap();
    let marker = spira_store::lc_call::pilgrim_world_marker(&spira_sim::world::lc_socket(&dir).display().to_string());
    assert!(!std::path::Path::new(&marker).exists());
    spira_sim::world::make_pilgrim_world(&dir).unwrap();
    assert!(std::path::Path::new(&marker).is_file());
    assert!(marker.starts_with(&dir.display().to_string()), "the marker is inside the world, never beside production's socket");
}

#[test_id(tchrci5)]
#[test]
fn a_worlds_release_is_named_for_a_commit_the_submit_fence_finds_in_its_repository() {
    let t = testkit::TempDir::new("simsha");
    let repo = t.join("repo");
    // The least a world is built from: the complete config base.
    let base = "spira/testlib/complete.toml";
    std::fs::create_dir_all(repo.join(base).parent().unwrap()).unwrap();
    std::fs::copy(testkit::manifest_dir().join("../..").join(base), repo.join(base)).unwrap();
    for args in [&["init", "-q"][..], &["add", "-A"], &["commit", "-q", "-m", "tree"]] {
        spira_sim::world::git(&repo, args).unwrap();
    }
    let dir = t.join("w");
    let env = env_of(vec![(RELEASE_ENV, fake_release(&t).display().to_string())]);
    let steps = Fake::default();
    spira_sim::world::up_repos(&repo, &dir, "HEAD", &env, &steps, &[], &|_| Ok(())).unwrap();
    let dir = dir.canonicalize().unwrap();
    let link = dir.join("release");

    let sha = work::reads::release_commit(&dir.join("work"), link.to_str()).unwrap();

    spira_sim::world::git(&dir.join("work"), &["merge-base", "--is-ancestor", &sha, spira_sim::world::LANDING_BASE]).unwrap();
    down(&dir, &steps).unwrap();
}

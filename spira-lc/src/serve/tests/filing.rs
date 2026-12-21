use super::*;

/// A filing as a crate sends it: refused by the server for a missing build spec, written and
/// given its row with one; a description replacement from the request body is a served verb.
#[test_id(txdywgs)]
#[test]
fn a_work_filing_over_the_door_meets_the_contract_and_is_written_with_its_row() {
    let w = World::new();
    let f = Filing(&w, "sp-new");
    let create = [
        "content",
        "create",
        "T",
        "--labels",
        "builder-lane,repo:spira",
        "--body-file",
        "-",
        "--silent",
    ];
    let ans = served_with(&w, &f, &create, "just an outcome");
    assert_eq!(ans.code, bead::guard::REFUSED, "{ans:?}");
    assert!(
        ans.stderr
            .starts_with("bead: refusing: a bead for builder must name what to build"),
        "{ans:?}"
    );
    assert!(state(&w, "sp-new").is_none(), "nothing was filed");
    let ans = served_with(&w, &f, &create, "## Build\nthe artifact, and where\n");
    assert_eq!((ans.code, ans.stdout.as_str()), (0, "sp-new\n"), "{ans:?}");
    assert_eq!(
        state(&w, "sp-new").map(|r| r.state),
        Some("READY".to_string())
    );
    let ans = served_with(
        &w,
        &f,
        &["content", "update", "sp-new", "--body-file", "-"],
        "a new description",
    );
    assert_eq!(ans.code, 0, "{ans:?}");
}

/// [`Filing`] over a store that fails every mutation, or whose filing policy cannot be read.
struct Faulty<'w> {
    filing: Filing<'w>,
    policy_down: bool,
}

impl crate::composed::Content for Faulty<'_> {
    fn read(&self, args: &[String]) -> Result<String, crate::composed::ReadError> {
        self.filing.read(args)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        self.filing.write(args)
    }
    fn write_stdin(
        &self,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        self.filing.write_stdin(args, stdin)
    }
    fn mutate(
        &self,
        _: &crate::content_write::Mutation,
    ) -> Result<String, crate::content_sql::Failure> {
        Err(crate::content_sql::Failure::Store(
            "the store is down".into(),
        ))
    }
    fn delete(&self, ids: &[String]) -> Result<(), String> {
        self.filing.delete(ids)
    }
    fn ask_label(&self) -> Result<String, String> {
        self.filing.ask_label()
    }
    fn registry(&self) -> spira_config::repos::Registry {
        self.filing.registry()
    }
    fn policy(&self) -> Result<bead::filing::Policy, String> {
        if self.policy_down {
            return Err("no persona directory".into());
        }
        self.filing.policy()
    }
}

const CREATE: [&str; 8] = [
    "content",
    "create",
    "T",
    "--labels",
    "builder-lane,repo:spira",
    "--body-file",
    "-",
    "--silent",
];

#[test_id(tlj6hb4)]
#[test]
fn a_filing_the_store_failed_to_apply_is_cannot_tell_and_gets_no_row() {
    let w = World::new();
    let f = Faulty {
        filing: Filing(&w, "sp-new"),
        policy_down: false,
    };
    let ans = served_with(&w, &f, &CREATE, "## Build\nthe artifact, and where\n");
    assert_eq!(
        (ans.code, ans.stderr.as_str()),
        (spira_store::lc_call::CANNOT_TELL, "the store is down\n"),
        "{ans:?}"
    );
    assert!(state(&w, "sp-new").is_none(), "nothing was filed");
}

#[test_id(trpaqtl)]
#[test]
fn a_filing_whose_policy_cannot_be_read_is_cannot_tell() {
    let w = World::new();
    let f = Faulty {
        filing: Filing(&w, "sp-new"),
        policy_down: true,
    };
    let ans = served_with(&w, &f, &CREATE, "## Build\nthe artifact, and where\n");
    assert_eq!(ans.code, spira_store::lc_call::CANNOT_TELL, "{ans:?}");
    assert!(
        ans.stderr
            .starts_with("spira-lc content: the filing policy cannot be read:"),
        "{ans:?}"
    );
    assert!(state(&w, "sp-new").is_none(), "nothing was filed");
}

/// [`Filing`] over a store whose `show` reads take `stall_ms` of `clock` and are counted, and
/// whose label reads take `label_ms`.
struct Slow<'w> {
    filing: Filing<'w>,
    clock: ports::VirtualClock,
    stall_ms: u64,
    label_ms: u64,
    shown: &'static str,
    shows: std::cell::Cell<usize>,
    registries: std::cell::Cell<usize>,
}

impl<'w> Slow<'w> {
    fn new(w: &'w World, stall_ms: u64) -> Self {
        Slow {
            filing: Filing(w, "sp-new"),
            clock: ports::VirtualClock::new(0),
            stall_ms,
            label_ms: 0,
            shown: "",
            shows: Default::default(),
            registries: Default::default(),
        }
    }
}

impl crate::composed::Content for Slow<'_> {
    fn read(&self, args: &[String]) -> Result<String, crate::composed::ReadError> {
        if args.first().map(String::as_str) == Some("show") {
            self.shows.set(self.shows.get() + 1);
            self.clock.advance(self.stall_ms);
            return Ok(self.shown.to_string());
        }
        self.filing.read(args)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        self.filing.write(args)
    }
    fn write_stdin(
        &self,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        self.filing.write_stdin(args, stdin)
    }
    fn delete(&self, ids: &[String]) -> Result<(), String> {
        self.filing.delete(ids)
    }
    fn ask_label(&self) -> Result<String, String> {
        self.clock.advance(self.label_ms);
        self.filing.ask_label()
    }
    fn incident_label(&self) -> Result<String, String> {
        self.clock.advance(self.label_ms);
        Ok(String::new())
    }
    fn registry(&self) -> spira_config::repos::Registry {
        self.registries.set(self.registries.get() + 1);
        self.filing.registry()
    }
    fn guard_step_deadline(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_millis(20))
    }
    fn guard_clock(&self) -> std::sync::Arc<dyn ports::Clock> {
        std::sync::Arc::new(self.clock.clone())
    }
}

#[test_id(tn6n556)]
#[test]
fn a_guard_step_over_its_deadline_answers_cannot_tell_naming_the_step() {
    let w = World::new();
    let slow = Slow::new(&w, 60);
    let ans = served_with(&w, &slow, &["content", "dep", "add", "sp-a", "sp-b"], "");
    assert_eq!(ans.code, spira_store::lc_call::CANNOT_TELL, "{ans:?}");
    assert_eq!(
        ans.stderr,
        "spira-lc content: cannot tell: show: the step took 60 ms against its bound of 20 ms \
         (SPIRA_LC_REQUEST_DEADLINE_MS)\n",
        "{ans:?}"
    );
    assert_eq!(
        slow.shows.get(),
        1,
        "no step ran after the one that overran"
    );
}

#[test_id(t5dbs0s)]
#[test]
fn one_request_reads_a_beads_show_row_once_for_every_guard_that_wants_it() {
    let w = World::new();
    let slow = Slow::new(&w, 0);
    served_with(&w, &slow, &["content", "dep", "add", "sp-a", "sp-a"], "");
    assert_eq!(slow.shows.get(), 1);
}

#[test_id(tlhdm1e)]
#[test]
fn one_request_reads_the_repo_map_once_however_many_guards_ask_for_it() {
    let w = World::new();
    let slow = Slow::new(&w, 0);
    served_with(&w, &slow, &CREATE, "## Build\nthe artifact, and where\n");
    assert_eq!(slow.registries.get(), 1);
}

#[test_id(tv9v5vh)]
#[test]
fn a_guard_step_the_spent_budget_never_started_says_so_and_how_much_was_spent() {
    let w = World::new();
    let slow = Slow {
        label_ms: 20,
        shown: r#"{"parent":"sp-b"}"#,
        ..Slow::new(&w, 20)
    };
    let ans = served_with(&w, &slow, &["content", "dep", "add", "sp-a", "sp-b"], "");
    assert_eq!(ans.code, spira_store::lc_call::CANNOT_TELL, "{ans:?}");
    assert_eq!(
        ans.stderr,
        "spira-lc content: cannot tell: policy: the step did not start, 80 ms already spent \
         against the request's guard budget of 60 ms (SPIRA_LC_REQUEST_DEADLINE_MS)\n",
        "{ans:?}"
    );
}

/// [`Filing`] whose registry is the one lc-serve answers with, over a fixture installation.
struct Installed<'w> {
    filing: Filing<'w>,
    dir: testkit::TempDir,
    _env: testkit::EnvGuard,
}

impl<'w> Installed<'w> {
    fn new(w: &'w World, tag: &str) -> Self {
        let dir = testkit::TempDir::new(tag);
        let map = spira_config::process::fixture_repo_map(&dir, &["spira"]);
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_REPO_MAP", &map.display().to_string()),
                ("SPIRA_HOME_REPO", "spira"),
            ],
        );
        Installed {
            filing: Filing(w, "sp-new"),
            _env: testkit::env(&[("SPIRA_TOML", toml.to_str())]),
            dir,
        }
    }

    fn create(&self, w: &World, repo: &str) -> crate::callers::Answer {
        let labels = format!("builder-lane,repo:{repo}");
        let mut argv = CREATE;
        argv[4] = &labels;
        served_with(w, self, &argv, SPEC)
    }
}

impl crate::composed::Content for Installed<'_> {
    fn read(&self, args: &[String]) -> Result<String, crate::composed::ReadError> {
        self.filing.read(args)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        self.filing.write(args)
    }
    fn write_stdin(
        &self,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        self.filing.write_stdin(args, stdin)
    }
    fn mutate(
        &self,
        m: &crate::content_write::Mutation,
    ) -> Result<String, crate::content_sql::Failure> {
        self.filing.mutate(m)
    }
    fn delete(&self, ids: &[String]) -> Result<(), String> {
        self.filing.delete(ids)
    }
    fn ask_label(&self) -> Result<String, String> {
        self.filing.ask_label()
    }
    fn registry(&self) -> spira_config::repos::Registry {
        crate::composed::LiveContent::request(crate::control::served::process()).registry()
    }
    fn policy(&self) -> Result<bead::filing::Policy, String> {
        self.filing.policy()
    }
}

#[test_id(t6077yh)]
#[test]
fn two_creates_resolve_the_installations_registry_once() {
    let w = World::new();
    let installed = Installed::new(&w, "lc-held-registry-once");
    for _ in 0..2 {
        let ans = installed.create(&w, "spira");
        assert_eq!(ans.code, 0, "{ans:?}");
    }
    assert_eq!(crate::composed::LiveContent::held_registry().resolves(), 1);
}

#[test_id(tgruae4)]
#[test]
fn a_repo_added_to_the_map_is_admitted_by_the_next_create() {
    let w = World::new();
    let installed = Installed::new(&w, "lc-held-registry-map");
    let ans = installed.create(&w, "newer");
    assert_eq!(ans.code, bead::guard::REFUSED, "{ans:?}");
    spira_config::process::fixture_repo_map(&installed.dir, &["spira", "newer"]);
    let ans = installed.create(&w, "newer");
    assert_eq!(ans.code, 0, "{ans:?}");
}

type Check = std::sync::Arc<dyn Fn(&str) -> Result<bead::filing::CheckRun, String> + Send + Sync>;

/// [`Filing`] whose contract is `check`, remembered in `verdicts` at the landing-ref commit `commit`.
struct Judged<'w> {
    filing: Filing<'w>,
    verdicts: std::sync::Arc<bead::verdicts::Verdicts>,
    check: std::sync::Mutex<Check>,
    commit: std::sync::Arc<std::sync::Mutex<String>>,
    wait: std::time::Duration,
}

impl<'w> Judged<'w> {
    fn new(w: &'w World) -> Self {
        let met: Check = std::sync::Arc::new(|_| {
            Ok(bead::filing::CheckRun {
                code: Some(0),
                ..Default::default()
            })
        });
        Judged {
            filing: Filing(w, "sp-new"),
            verdicts: Default::default(),
            check: std::sync::Mutex::new(met),
            commit: std::sync::Arc::new(std::sync::Mutex::new("c0ffee0000000000".into())),
            wait: REQUEST_WAIT,
        }
    }

    fn waiting(mut self, wait: std::time::Duration) -> Self {
        self.wait = wait;
        self
    }

    fn on(&self, w: &'w World) -> Judged<'w> {
        Judged {
            filing: Filing(w, "sp-new"),
            check: std::sync::Mutex::new(self.check.lock().unwrap().clone()),
            verdicts: self.verdicts.clone(),
            commit: self.commit.clone(),
            wait: self.wait,
        }
    }

    fn checking(
        &self,
        check: impl Fn(&str) -> Result<bead::filing::CheckRun, String> + Send + Sync + 'static,
    ) {
        *self.check.lock().unwrap() = std::sync::Arc::new(check);
    }
}

/// A cap on the wait for a verdict; a check that settles never reaches it.
const REQUEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

impl crate::composed::Content for Judged<'_> {
    fn read(&self, args: &[String]) -> Result<String, crate::composed::ReadError> {
        self.filing.read(args)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        self.filing.write(args)
    }
    fn write_stdin(
        &self,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        self.filing.write_stdin(args, stdin)
    }
    fn mutate(
        &self,
        m: &crate::content_write::Mutation,
    ) -> Result<String, crate::content_sql::Failure> {
        self.filing.mutate(m)
    }
    fn delete(&self, ids: &[String]) -> Result<(), String> {
        self.filing.delete(ids)
    }
    fn ask_label(&self) -> Result<String, String> {
        self.filing.ask_label()
    }
    fn registry(&self) -> spira_config::repos::Registry {
        self.filing.registry()
    }
    fn policy(&self) -> Result<bead::filing::Policy, String> {
        let check = self.check.lock().unwrap().clone();
        let commit = self.commit.clone();
        let contract = bead::filing::Contract::new("home", move |repo| check(repo)).remembering(
            self.verdicts.clone(),
            self.wait,
            move |_| {
                Some(bead::verdicts::ContractState {
                    commit: commit.lock().unwrap().clone(),
                    registration: "r".into(),
                })
            },
        );
        Ok(bead::filing::Policy {
            contract,
            ..self.filing.policy()?
        })
    }
}

const SPEC: &str = "## Build\nthe artifact, and where\n";

fn counted(
    calls: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    run: bead::filing::CheckRun,
) -> impl Fn(&str) -> Result<bead::filing::CheckRun, String> + Send + Sync + 'static {
    let calls = calls.clone();
    move |_| {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(run.clone())
    }
}

fn met() -> bead::filing::CheckRun {
    bead::filing::CheckRun {
        code: Some(0),
        ..Default::default()
    }
}

#[test_id(tjw0ces)]
#[test]
fn a_filing_is_admitted_on_the_last_met_verdict_without_running_the_checker() {
    let w = World::new();
    let j = Judged::new(&w);
    let ans = served_with(&w, &j, &CREATE, SPEC);
    assert_eq!(ans.code, 0, "the fast check files it: {ans:?}");
    let slow = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = slow.clone();
    let (_unsettled_tx, unsettled) = std::sync::mpsc::channel::<()>();
    let unsettled = std::sync::Mutex::new(unsettled);
    j.checking(move |_| {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = unsettled.lock().unwrap().recv();
        Ok(met())
    });
    let w2 = World::new();
    let j2 = j.on(&w2);
    let ans = served_with(&w2, &j2, &CREATE, SPEC);
    assert_eq!((ans.code, ans.stdout.as_str()), (0, "sp-new\n"), "{ans:?}");
    assert_eq!(
        slow.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the slow checker was not called"
    );
}

/// The door as it is served over `world`: [`Judged`] behind the layer that records a filing
/// whose check is unsettled.
fn parking_door(world: &std::sync::Arc<std::sync::Mutex<World>>, j: &Judged) -> crate::serve::Work {
    let world = world.clone();
    let check = j.check.lock().unwrap().clone();
    let (verdicts, commit, wait) = (j.verdicts.clone(), j.commit.clone(), j.wait);
    let work: crate::serve::Work = std::sync::Arc::new(move |req| {
        let w = world.lock().unwrap();
        let j = Judged {
            filing: Filing(&w, "sp-new"),
            verdicts: verdicts.clone(),
            check: std::sync::Mutex::new(check.clone()),
            commit: commit.clone(),
            wait,
        };
        let (mut m, mut b) = (&*w, &*w);
        crate::serve::answer(
            req,
            &mut m,
            &mut b,
            &j,
            &|| Err("no run dir here".to_string()),
            crate::control::served::process().now(),
        )
    });
    crate::serve::parked::parking(work, Default::default())
}

fn request(argv: &[&str], stdin: &str, request_id: Option<&str>) -> crate::serve::Request {
    crate::serve::Request {
        argv: argv.iter().map(|a| a.to_string()).collect(),
        stdin: Some(stdin.to_string()),
        caller: Default::default(),
        task: None,
        request_id: request_id.map(str::to_string),
        because: None,
    }
}

/// What `filing-await` answers once the filing `parked` is made: no filing is sent again.
fn awaited(door: &crate::serve::Work, parked: &crate::callers::Answer) -> crate::callers::Answer {
    assert_eq!(parked.code, spira_store::lc_call::CANNOT_TELL, "{parked:?}");
    let token = spira_store::lc_call::parked_token(&parked.stdout)
        .unwrap_or_else(|| panic!("not recorded: {parked:?}"));
    door(request(&["filing-await", token], "", None))
}

/// A check that answers `run` once the returned sender says so, and how often it started.
fn held_check(
    j: &Judged,
    run: bead::filing::CheckRun,
) -> (
    std::sync::mpsc::Sender<()>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    j.checking(move |_| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        held.lock().unwrap().recv().ok();
        Ok(run.clone())
    });
    (release, calls)
}

#[test_id(tavx3cf)]
#[test]
fn a_filing_that_meets_a_held_check_is_recorded_and_filed_when_the_verdict_settles_met() {
    let seed = World::new();
    let j = Judged::new(&seed).waiting(std::time::Duration::ZERO);
    let (release, calls) = held_check(&j, met());
    let world = std::sync::Arc::new(std::sync::Mutex::new(World::new()));
    let door = parking_door(&world, &j);
    let ans = door(request(&CREATE, SPEC, Some("r-1")));
    assert!(
        state(&world.lock().unwrap(), "sp-new").is_none(),
        "nothing is filed before the verdict: {ans:?}"
    );
    assert!(
        ans.stderr
            .contains("the contract check for spira at c0ffee000000 is still running"),
        "{ans:?}"
    );
    release.send(()).unwrap();
    let filed = awaited(&door, &ans);
    assert_eq!(
        (filed.code, filed.stdout.as_str()),
        (0, "sp-new\n"),
        "{filed:?}"
    );
    assert_eq!(
        state(&world.lock().unwrap(), "sp-new").map(|r| r.state),
        Some("READY".to_string())
    );
    let resent = door(request(&CREATE, SPEC, Some("r-1")));
    assert_eq!(resent.stdout, "sp-new\n", "a resend is not a second bead");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test_id(tzzk1e6)]
#[test]
fn a_recorded_filing_whose_check_ends_in_a_fault_is_refused_with_the_failing_commands_text() {
    let seed = World::new();
    let j = Judged::new(&seed).waiting(std::time::Duration::ZERO);
    let (release, calls) = held_check(
        &j,
        bead::filing::CheckRun {
            code: Some(2),
            stdout: "cannot tell environment: git worktree add: fatal: boom\n".into(),
            stderr: String::new(),
        },
    );
    let world = std::sync::Arc::new(std::sync::Mutex::new(World::new()));
    let door = parking_door(&world, &j);
    let ans = door(request(&CREATE, SPEC, None));
    release.send(()).unwrap();
    let refused = awaited(&door, &ans);
    assert_eq!(refused.code, bead::guard::REFUSED, "{refused:?}");
    assert!(
        refused.stderr.contains("git worktree add: fatal: boom")
            && refused.stderr.contains("--contract-fix"),
        "{refused:?}"
    );
    assert!(state(&world.lock().unwrap(), "sp-new").is_none());
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the fault is not checked again for the filing that waited on it"
    );
}

#[test_id(t2d417v)]
#[test]
fn a_refused_recorded_filing_sent_again_under_its_request_id_is_judged_again() {
    let seed = World::new();
    let j = Judged::new(&seed).waiting(std::time::Duration::ZERO);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    j.checking(move |_| {
        held.lock().unwrap().recv().ok();
        match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => Err("boom".into()),
            _ => Ok(met()),
        }
    });
    let world = std::sync::Arc::new(std::sync::Mutex::new(World::new()));
    let door = parking_door(&world, &j);
    let ans = door(request(&CREATE, SPEC, Some("r-2")));
    release.send(()).unwrap();
    assert_eq!(awaited(&door, &ans).code, bead::guard::REFUSED);
    let again = door(request(&CREATE, SPEC, Some("r-2")));
    release.send(()).unwrap();
    let filed = awaited(&door, &again);
    assert_eq!(
        (filed.code, filed.stdout.as_str()),
        (0, "sp-new\n"),
        "{filed:?}"
    );
}

#[test_id(thps0u3)]
#[test]
fn a_recorded_filing_whose_landing_ref_moved_waits_for_the_new_commits_check() {
    let seed = World::new();
    let j = Judged::new(&seed).waiting(std::time::Duration::ZERO);
    let (release, calls) = held_check(&j, met());
    let world = std::sync::Arc::new(std::sync::Mutex::new(World::new()));
    let door = parking_door(&world, &j);
    let ans = door(request(&CREATE, SPEC, None));
    *j.commit.lock().unwrap() = "deadbeef00000000".into();
    release.send(()).unwrap();
    release.send(()).unwrap();
    let filed = awaited(&door, &ans);
    assert_eq!(
        (filed.code, filed.stdout.as_str()),
        (0, "sp-new\n"),
        "{filed:?}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test_id(tsvrhiv)]
#[test]
fn with_no_service_to_hold_it_a_filing_waits_out_its_check_and_is_filed_once() {
    let w = World::new();
    let j = Judged::new(&w).waiting(std::time::Duration::ZERO);
    let (release, calls) = held_check(&j, met());
    let mut runs = 0;
    let ans = crate::serve::parked::settle_here(&mut || {
        runs += 1;
        let ans = served_with(&w, &j, &CREATE, SPEC);
        release.send(()).ok();
        ans
    });
    assert_eq!((ans.code, ans.stdout.as_str()), (0, "sp-new\n"), "{ans:?}");
    assert_eq!(runs, 2, "refused while unsettled, then filed");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test_id(tbq5m1h)]
#[test]
fn a_met_verdict_is_not_used_once_the_landing_ref_moves() {
    let w = World::new();
    let j = Judged::new(&w);
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    j.checking(counted(&calls, met()));
    assert_eq!(served_with(&w, &j, &CREATE, SPEC).code, 0);
    *j.commit.lock().unwrap() = "deadbeef00000000".into();
    j.checking(counted(
        &calls,
        bead::filing::CheckRun {
            code: Some(1),
            stdout: "not met deploy: .spira/deploy.toml does not exist\n".into(),
            stderr: String::new(),
        },
    ));
    let w2 = World::new();
    let j2 = j.on(&w2);
    let ans = served_with(&w2, &j2, &CREATE, SPEC);
    assert_eq!(ans.code, bead::guard::REFUSED, "{ans:?}");
    assert!(
        ans.stderr
            .contains("not met deploy: .spira/deploy.toml does not exist"),
        "{ans:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the moved ref was checked again"
    );
}

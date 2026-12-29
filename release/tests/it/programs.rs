// The release's programs, started from the release's own files and asked over their sockets: the
// check against fixture programs that each fail one way, and against every real program built
// from this tree.

use std::path::{Path, PathBuf};
use std::time::Duration;

use release::programs::{faults, problems, Limits, HUNG};

/// A Mac inspects a script it has not run before, one at a time across the machine.
const LIMIT: Duration = Duration::from_millis(if cfg!(target_os = "macos") { 4000 } else { 400 });
const LIMITS: Limits = Limits {
    answer: LIMIT,
    exit: LIMIT,
};

/// Reads one message and answers it on the socket, as a program does.
const ANSWERS: &str =
    "read line\necho '{\"id\":1,\"ok\":null,\"err\":\"it publishes no such fact\"}' >&0\n";

fn declare(rel: &Path, program: &str) {
    let dir = rel.join(program);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("program.json"),
        format!("{{\"program\":\"{program}\"}}"),
    )
    .unwrap();
}

fn ship(rel: &Path, program: &str, body: &str) {
    declare(rel, program);
    std::fs::create_dir_all(rel.join("bin")).unwrap();
    testkit::write_exe(rel.join("bin").join(program), &format!("#!/bin/sh\n{body}"));
}

/// Runs a shipped program that exits 3, so a Mac has inspected it before a time limit is on it.
fn run_before(rel: &Path, program: &str) {
    let ran = std::process::Command::new(rel.join("bin").join(program)).status();
    assert_eq!(ran.unwrap().code(), Some(3));
}

fn pid_file(rel: &Path, program: &str) -> PathBuf {
    rel.join(format!("{program}.pid"))
}

/// A program body that records its pid and then runs `rest`.
fn recording(rel: &Path, program: &str, rest: &str) -> String {
    format!("echo $$ > {}\n{rest}", pid_file(rel, program).display())
}

fn none_left(rel: &Path, program: &str) {
    let pid: i32 = std::fs::read_to_string(pid_file(rel, program))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only asks whether the process exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    assert!(!alive, "{program} (pid {pid}) outlived the check");
}

fn one(rel: &Path) -> String {
    let found = problems(rel, &[], LIMITS);
    assert_eq!(found.len(), 1, "{found:?}");
    found.into_iter().next().unwrap()
}

#[test_id(tp1answ)]
#[test]
fn a_release_whose_programs_all_answer_and_exit_when_their_socket_closes_has_no_problem() {
    let rel = testkit::TempDir::new("programs-ok");
    ship(rel.path(), "source-a", ANSWERS);
    ship(rel.path(), "worker-b", ANSWERS);
    assert_eq!(problems(rel.path(), &[], HUNG), Vec::<String>::new());
}

#[test_id(tp2none)]
#[test]
fn a_release_that_declares_no_program_has_no_problem_and_one_whose_declarations_cannot_be_read_is_refused(
) {
    let rel = testkit::TempDir::new("programs-none");
    assert_eq!(problems(rel.path(), &[], LIMITS), Vec::<String>::new());
    declare(rel.path(), "source-a");
    std::fs::write(rel.path().join("source-a/program.json"), "{not json").unwrap();
    let why = one(rel.path());
    assert!(
        why.contains("declarations") && why.contains("program.json"),
        "{why}"
    );
}

#[test_id(tp3miss)]
#[test]
fn a_declared_program_with_no_binary_is_refused_by_name() {
    let rel = testkit::TempDir::new("programs-missing");
    declare(rel.path(), "source-gone");
    let why = one(rel.path());
    assert!(
        why.contains("source-gone") && why.contains("cannot start"),
        "{why}"
    );
}

#[test_id(tp4exit)]
#[test]
fn a_program_that_exits_at_once_is_refused_by_name_with_its_status() {
    let rel = testkit::TempDir::new("programs-exits");
    ship(rel.path(), "source-quits", "exit 3\n");
    let why = one(rel.path());
    assert!(
        why.contains("source-quits") && why.contains("exit status: 3"),
        "{why}"
    );
}

#[test_id(tp5mute)]
#[test]
fn a_program_that_never_answers_is_refused_by_name_and_left_no_process() {
    let rel = testkit::TempDir::new("programs-mute");
    ship(
        rel.path(),
        "worker-mute",
        &recording(rel.path(), "worker-mute", "sleep 30 &\nwait\n"),
    );
    let why = one(rel.path());
    assert!(
        why.contains("worker-mute") && why.contains("no answer"),
        "{why}"
    );
    none_left(rel.path(), "worker-mute");
}

#[test_id(tp6stay)]
#[test]
fn a_program_that_stays_after_its_socket_closes_is_refused_by_name_and_left_no_process() {
    let rel = testkit::TempDir::new("programs-stays");
    ship(
        rel.path(),
        "source-stays",
        &recording(
            rel.path(),
            "source-stays",
            &format!("{ANSWERS}sleep 30 &\nwait\n"),
        ),
    );
    let limits = Limits {
        answer: HUNG.answer,
        exit: LIMITS.exit,
    };
    let found = problems(rel.path(), &[], limits);
    assert_eq!(found.len(), 1, "{found:?}");
    let why = &found[0];
    assert!(
        why.contains("source-stays") && why.contains("after its socket closed"),
        "{why}"
    );
    none_left(rel.path(), "source-stays");
}

#[test_id(tp7many)]
#[test]
fn programs_are_asked_at_the_same_time_each_waiting_for_the_others_to_be_running() {
    let rel = testkit::TempDir::new("programs-parallel");
    let marks = rel.path().join("running");
    std::fs::create_dir_all(&marks).unwrap();
    for n in 0..4 {
        let body = format!(
            "touch {m}/{n}\n# waits-on: every program's marker; cap the program's answer limit\nwhile [ \"$(ls {m} | wc -l)\" -lt 4 ]; do sleep 0.02; done\n{ANSWERS}",
            m = marks.display()
        );
        ship(rel.path(), &format!("worker-{n}"), &body);
    }
    assert_eq!(problems(rel.path(), &[], HUNG), Vec::<String>::new());
}

#[test_id(tp8real)]
#[test]
fn every_program_the_tree_declares_starts_from_a_release_of_its_built_binaries_and_answers() {
    let tree = testkit::manifest_dir().join("..");
    let declared = runtime::programs::declared(&tree).unwrap();
    assert!(declared.len() >= 11, "positive control: {declared:?}");
    let rel = testkit::TempDir::new("programs-real");
    std::fs::create_dir_all(rel.path().join("bin")).unwrap();
    for d in &declared {
        let dir = rel.path().join(&d.program);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(
            tree.join(&d.program)
                .join(runtime::programs::DECLARATION_FILE),
            dir.join(runtime::programs::DECLARATION_FILE),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            testkit::bin_exe(&d.program),
            rel.path().join("bin").join(&d.program),
        )
        .unwrap();
    }
    let toml = spira_config::process::fixture_toml(
        rel.path(),
        &[
            ("SPIRA_RUN", &rel.path().join("run").to_string_lossy()),
            ("SPIRA_METRICS_ENDPOINT", ""),
            (runtime::units::UNITS_KEY, "scripted"),
        ],
    );
    let env = [
        (
            spira_config::process::TOML_ENV.to_string(),
            toml.to_string_lossy().into_owned(),
        ),
        (
            "SPIRA_HOME".to_string(),
            tree.join("spira").to_string_lossy().into_owned(),
        ),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
    ];
    assert_eq!(problems(rel.path(), &env, HUNG), Vec::<String>::new());
}

#[test_id(tp9late)]
#[test]
fn a_program_that_answers_after_the_old_five_second_budget_is_accepted_once_it_answers() {
    let rel = testkit::TempDir::new("programs-late");
    let release = rel.path().join("released");
    let body = recording(
        rel.path(),
        "worker-late",
        &format!(
            "# waits-on: the test's release file; cap the program's answer limit\nwhile [ ! -e {} ]; do sleep 0.05; done\n{ANSWERS}",
            release.display()
        ),
    );
    ship(rel.path(), "worker-late", &body);
    let found = std::thread::scope(|s| {
        let check = s.spawn(|| problems(rel.path(), &[], HUNG));
        testkit::await_file(
            &pid_file(rel.path(), "worker-late"),
            Duration::from_secs(30),
            |p| p.exists().then_some(()),
        );
        let started = std::time::Instant::now(); // clock-safe: stands past the old 5 s answer budget
        while started.elapsed() <= Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50)); // clock-safe: stands past the old 5 s budget, capped at 5 s
        }
        std::fs::write(&release, "").unwrap();
        check.join().unwrap()
    });
    assert_eq!(found, Vec::<String>::new());
}

#[test_id(trrvhl6)]
#[test]
fn a_program_still_running_past_a_limit_is_marked_late_and_one_that_exited_is_not() {
    let rel = testkit::TempDir::new("programs-late-mark");
    ship(rel.path(), "worker-mute", "sleep 30\n");
    ship(rel.path(), "source-quits", "exit 3\n");
    run_before(rel.path(), "source-quits");
    let mut late: Vec<(bool, bool)> = faults(rel.path(), &[], LIMITS)
        .iter()
        .map(|p| (p.why.contains("worker-mute"), p.late))
        .collect();
    late.sort();
    assert_eq!(late, [(false, false), (true, true)]);
}

#[test_id(t9ag3eo)]
#[test]
fn a_release_only_late_programs_failed_exits_verify_as_a_host_fault() {
    let rel = testkit::TempDir::new("programs-late-exit");
    ship(rel.path(), "worker-mute", "sleep 30\n");
    let mut found = release::verify::Findings::default();
    found.add_programs(faults(rel.path(), &[], LIMITS));
    assert_eq!(found.exit(), release::HOST_FAULT_EXIT);
    ship(rel.path(), "source-quits", "exit 3\n");
    run_before(rel.path(), "source-quits");
    found.add_programs(faults(rel.path(), &[], LIMITS));
    assert_eq!(found.exit(), 1);
}

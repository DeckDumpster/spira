use crate::work::{kind, running, Kind, Procs, COMMS};

fn of(line: &str) -> Option<Kind> {
    kind(&line.split(' ').map(String::from).collect::<Vec<_>>())
}

#[test_id(tb6lkn4)]
#[test]
fn compiles_and_image_builds_are_builds() {
    for line in [
        "cargo build -p x",
        "cargo +stable --config a=b clippy",
        "rustc --crate-name x",
        "cc1plus -quiet x.cc",
        "docker build -t x .",
        "docker --context c buildx build .",
        "docker-buildx buildx build .",
        "docker compose -f c.yml build",
        "docker compose up --build -d",
        "docker-compose -f c.yml up --wait --build",
        "podman compose create --build",
        "podman image build .",
        "buildah bud .",
        "gate prebuild spira",
        "clang -c x.c",
        "node n/bin/tsc -p .",
        "node n/bin/next build",
        "esbuild a.ts --bundle",
    ] {
        assert_eq!(of(line), Some(Kind::Build), "{line}");
    }
}

#[test_id(tjirazh)]
#[test]
fn test_runs_in_any_repository_are_tests() {
    for line in [
        "cargo test",
        "cargo-nextest nextest run",
        "v/bin/python3 v/bin/pytest -n 8",
        "python -W error -m pytest -q",
        "node n/bin/npm test",
        "npm run test:unit",
        "node n/jest.js",
        "node n/jest.js -w 4",
        "vitest run",
        "go test ./...",
        "node --test t/a.js",
    ] {
        assert_eq!(of(line), Some(Kind::Test), "{line}");
    }
    assert_eq!(kind(&["npm test".to_string()]), Some(Kind::Test));
}

#[test_id(tghrxb7)]
#[test]
fn a_gate_judging_a_branch_and_a_running_round_are_told_apart() {
    assert_eq!(of("r/bin/gate spira/sp-1 spira"), Some(Kind::Gate));
    assert_eq!(
        of("gate --home h --release-bins spira/sp-1"),
        Some(Kind::Gate)
    );
    for line in [
        "batcher cut spira",
        "round-vm run --repo spira",
        "queue round certify b spira",
        "queue round stage-test spira",
    ] {
        assert_eq!(of(line), Some(Kind::Round), "{line}");
    }
}

#[test_id(ttuaqs1)]
#[test]
fn an_open_session_an_idle_worker_and_a_question_about_work_are_no_work() {
    for line in [
        "claude -p",
        "node n/cli.js",
        "python3 -c import-execnet",
        "python3 server.py",
        "gate-worker",
        "gate status sp-1",
        "gate some-new-verb spira",
        "node n/bin/tsc --watch",
        "esbuild --service=0.19.0 --ping",
        "esbuild a.ts --bundle --watch",
        "esbuild a.ts --serve=8000",
        "node n/bin/vite build --watch",
        "node n/bin/next build -w",
        "node n/bin/webpack build --watch",
        "node n/jest.js --watchAll",
        "node n/bin/vitest watch",
        "node n/bin/vitest -w",
        "node --test --watch t/a.js",
        "docker compose up --build",
        "docker compose up -d",
        "node n/bin/next dev",
        "gate --definition spira",
        "gate test-review-run x",
        "batcher pairs spira",
        "round-vm status --json",
        "queue round status",
        "docker ps",
        "cargo metadata",
        "cargo run",
        "sccache",
    ] {
        assert_eq!(of(line), None, "{line}");
    }
}

#[test_id(t9gy0k7)]
#[test]
fn every_program_that_can_be_work_is_one_the_kernel_marks() {
    for name in [
        "cargo",
        "cargo-nextest",
        "cargo-clippy",
        "rustc",
        "clippy-driver",
        "cc1",
        "cc1plus",
        "clang",
        "clang++",
        "collect2",
        "ld",
        "ld.bfd",
        "ld.gold",
        "ld.lld",
        "lld",
        "mold",
        "go",
        "pytest",
        "py.test",
        "python3",
        "node",
        "npm",
        "pnpm",
        "yarn",
        "tsc",
        "esbuild",
        "next",
        "vite",
        "webpack",
        "jest",
        "vitest",
        "mocha",
        "docker",
        "docker-buildx",
        "docker-compose",
        "podman",
        "buildah",
        "gate",
        "batcher",
        "round-vm",
        "queue",
    ] {
        assert!(COMMS.contains(&name), "{name}");
    }
}

#[derive(Default)]
struct Fake {
    marked: Vec<u32>,
    argv: std::collections::BTreeMap<u32, &'static str>,
}

impl Procs for Fake {
    fn marked(&mut self) -> Option<Vec<u32>> {
        Some(self.marked.clone())
    }
    fn argv(&mut self, pid: u32) -> Option<Vec<String>> {
        self.argv
            .get(&pid)
            .map(|a| a.split(' ').map(String::from).collect())
    }
    fn unmark(&mut self, pid: u32) {
        self.marked.retain(|&p| p != pid);
    }
}

#[test_id(tx9xdxo)]
#[test]
fn work_counts_until_the_last_of_it_ends_and_an_unseen_exit_is_unmarked() {
    let mut f = Fake {
        marked: vec![1, 2],
        argv: [(1, "cargo build"), (2, "cargo build")].into(),
    };
    assert_eq!(running(&mut f), Some([2, 0, 0, 0]));
    f.argv.remove(&1);
    assert_eq!(running(&mut f), Some([1, 0, 0, 0]));
    assert_eq!(f.marked, [2]);
    f.argv.remove(&2);
    assert_eq!(running(&mut f), Some([0; 4]));
}

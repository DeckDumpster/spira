//! What a lint pass costs: with the checks run, and with old work behind the host.

use spira_lint::{all_rules, run, Tree};
use testkit::scaling::{count, shape, Seeded};

// covers: UC-cockpit-observability-55
#[test_id(t4myvw3)]
#[test]
fn a_lint_pass_costs_what_its_checks_do_whatever_the_host_has_behind_it() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("lint-scaling");
        let tree = host.path().join("tree");
        std::fs::create_dir_all(tree.join("src")).unwrap();
        std::fs::write(tree.join("src/a.rs"), "fn main() {}\n").unwrap();
        history.seed_run(&host.path().join("run"));
        history.seed_trees(&tree.join("target"));
        host
    });
    let got = shape("spira-lint", |history, beads| {
        let tree = hosts.at(history).path().join("tree");
        count(|| {
            for _ in 0..beads {
                let tree = Tree::from_paths(&tree, ["src/a.rs"], Vec::<String>::new());
                let _ = run(&tree, &all_rules());
            }
        })
        .1
    });
    assert_eq!(got, Ok(()));
}

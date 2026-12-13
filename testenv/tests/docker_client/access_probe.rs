//! The offline profile's access probe, run by a real shell on real modes.

use spira_test_id::test_id;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};
use testenv::offline;
use testenv::runtime::RunRequest;

fn probe_of(checkout: &std::path::Path, fixture: &std::path::Path) -> Output {
    let req = RunRequest {
        workdir: checkout.display().to_string(),
        ro_mounts: vec![(fixture.into(), fixture.display().to_string())],
        ..Default::default()
    };
    Command::new("sh")
        .args(offline::probe(&req).argv)
        .output()
        .unwrap()
}

#[test_id(t78pnkd)]
#[test]
fn the_probe_passes_on_a_usable_checkout_and_names_what_it_is_refused() {
    let d = testkit::TempDir::new("access-probe");
    let (checkout, fixture) = (d.join("tree"), d.join("data"));
    fs::create_dir_all(checkout.join(".git")).unwrap();
    fs::write(checkout.join(".git/HEAD"), "ref\n").unwrap();
    fs::write(&fixture, "").unwrap();
    let out = probe_of(&checkout, &fixture);
    assert!(out.status.success(), "{out:?}");
    offline::forget_probe(&checkout);
    assert_eq!(fs::read_dir(checkout.join(".git")).unwrap().count(), 1);

    // SAFETY: geteuid cannot fail. Root is refused by no mode, so there is nothing to see.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    for (path, mode) in [
        (&fixture, 0o000),
        (&checkout.join(".git"), 0o500),
        (&checkout, 0o500),
    ] {
        let was = fs::metadata(path).unwrap().permissions();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        let out = probe_of(&checkout, &fixture);
        let said = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(!out.status.success(), "{}", path.display());
        assert!(said.contains("ermission denied"), "{said}");
        fs::set_permissions(path, was).unwrap();
        offline::forget_probe(&checkout);
    }
}

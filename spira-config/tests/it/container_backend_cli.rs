//! `spira-config container-backend` judges the declared backend and endpoint together.

use std::process::Command;

#[test_id(tnrw2h2)]
#[test]
fn the_declared_backend_is_printed_and_an_unusable_pair_is_refused_naming_its_key() {
    let d = testkit::TempDir::new("container-backend-cli");
    let spira = testkit::manifest_dir().join("../spira");
    let run = |backend: &str, host: &str| {
        let toml = d.path().join("spira.toml");
        std::fs::write(
            &toml,
            format!("[spira]\nid_prefix = \"sp\"\ncontainer_backend = \"{backend}\"\ndocker_host = \"{host}\"\n"),
        )
        .unwrap();
        Command::new(testkit::bin_exe("spira-config"))
            .env_clear()
            .env("SPIRA_HOME", &spira)
            .arg("container-backend")
            .arg(&toml)
            .output()
            .unwrap()
    };
    for (backend, host, said) in [
        ("podman", "", "podman\n"),
        (
            "docker",
            "unix:///run/d.sock",
            "docker unix:///run/d.sock\n",
        ),
    ] {
        let out = run(backend, host);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), said);
    }
    for (backend, host, key) in [
        ("docker", "", "SPIRA_DOCKER_HOST"),
        ("docker", "tcp://host:1", "SPIRA_DOCKER_HOST"),
        ("lxc", "", "SPIRA_CONTAINER_BACKEND"),
    ] {
        let out = run(backend, host);
        assert!(!out.status.success(), "{backend} {host}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(key), "{err}");
    }
}

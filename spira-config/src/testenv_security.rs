//! The security arguments of the fixture containers Testenv starts, from
//! `SPIRA_TESTENV_FIXTURE_SECURITY`.

use crate::container_backend::Backend;
use std::path::Path;

pub const SECURITY_KEY: &str = "SPIRA_TESTENV_FIXTURE_SECURITY";
/// The one-element value that asks for Spira's own per-backend set.
pub const BUILTIN: &str = "builtin";

const PODMAN_LIFT_SYSTEM_PATHS: &str = "unmask=/proc/*";
const DOCKER_LIFT_SYSTEM_PATHS: &str = "systempaths=unconfined";

/// The engine options testenv sets itself: a site naming one would take the network profile,
/// the fixture's identity, its mounts or its limits away from testenv.
const OWNED_LONG: &[&str] = &[
    "--network",
    "--net",
    "--name",
    "--cidfile",
    "--volume",
    "--volumes-from",
    "--mount",
    "--label",
    "--label-file",
    "--pids-limit",
    "--cpus",
    "--memory",
];
const OWNED_LONG_PREFIXES: &[&str] = &["--cpu-", "--cpuset-", "--memory-"];
/// Short forms of the above: volume, label, memory, CPU shares.
const OWNED_SHORT: &[char] = &['v', 'l', 'm', 'c'];
/// Short switches that take no value, so an owned one can follow them in one word.
const SHORT_SWITCHES: &[char] = &['d', 'i', 't', 'P', 'q'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixtureSecurity {
    Builtin,
    /// The site's engine argument words, used as written.
    Site(Vec<String>),
}

fn owned(word: &str) -> bool {
    if word.starts_with("--") {
        let option = word.split('=').next().unwrap_or(word);
        return OWNED_LONG.contains(&option)
            || OWNED_LONG_PREFIXES.iter().any(|p| option.starts_with(p));
    }
    word.strip_prefix('-').is_some_and(|cluster| {
        cluster
            .chars()
            .find(|c| !SHORT_SWITCHES.contains(c))
            .is_some_and(|c| OWNED_SHORT.contains(&c))
    })
}

impl FixtureSecurity {
    pub fn parse(words: &[String]) -> Result<FixtureSecurity, String> {
        let refused = |why: String| {
            Err(format!(
                "{SECURITY_KEY} {why}: use [\"{BUILTIN}\"] or the engine's security arguments, one to an element"
            ))
        };
        if words.is_empty() {
            return refused("is empty".into());
        }
        if words.len() == 1 && words[0] == BUILTIN {
            return Ok(FixtureSecurity::Builtin);
        }
        // `up` splices these ahead of the image, so a leading bare word would be run as the image.
        if !words[0].starts_with('-') {
            return refused(format!(
                "starts with {:?}, which is not an option",
                words[0]
            ));
        }
        for word in words {
            if word.is_empty() {
                return refused("holds an empty element".into());
            }
            if word == BUILTIN {
                return refused(format!("mixes {BUILTIN:?} with other arguments"));
            }
            if owned(word) {
                return refused(format!("names {word:?}, an option testenv sets itself"));
            }
        }
        Ok(FixtureSecurity::Site(words.to_vec()))
    }

    /// The value as the config file spells it.
    pub fn words(&self) -> Vec<String> {
        match self {
            FixtureSecurity::Builtin => vec![BUILTIN.to_string()],
            FixtureSecurity::Site(words) => words.clone(),
        }
    }

    /// The capability and confinement arguments a fixture on `backend` starts with.
    pub fn args(&self, backend: &Backend) -> Vec<String> {
        let words: &[&str] = match (self, backend) {
            (FixtureSecurity::Site(words), _) => return words.clone(),
            // Test binaries run under bwrap in the fixture, which the kernel refuses a fresh
            // /proc while any of the engine's masks sits over it; a rootful daemon's AppArmor
            // profile also denies it mount. podman 4.x hands the container the caller's
            // loginuid, which fails pam_loginuid in the user session without AUDIT_CONTROL.
            (FixtureSecurity::Builtin, Backend::Podman) => &[
                "--cap-add",
                "AUDIT_CONTROL",
                "--security-opt",
                PODMAN_LIFT_SYSTEM_PATHS,
                "--security-opt",
                "apparmor=unconfined",
            ],
            // A rootless daemon need not offer AUDIT_CONTROL, and refuses a fixture asking.
            (FixtureSecurity::Builtin, Backend::Docker { .. }) => &[
                "--security-opt",
                DOCKER_LIFT_SYSTEM_PATHS,
                "--security-opt",
                "apparmor=unconfined",
            ],
        };
        words.iter().map(|w| w.to_string()).collect()
    }

    /// The value the config file declares for this process, its elements as written.
    pub fn declared() -> Result<FixtureSecurity, String> {
        let doc = crate::load(Path::new(&crate::process::spec()?))?;
        let words = match &doc.spira {
            Some(spira) => spira.get_list(SECURITY_KEY)?,
            None => None,
        };
        let words = words.ok_or_else(|| {
            format!("{SECURITY_KEY} is not set: testenv refuses to start a fixture without it")
        })?;
        FixtureSecurity::parse(&words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn words(v: &[&str]) -> Vec<String> {
        v.iter().map(|w| w.to_string()).collect()
    }

    #[test_id(tc9ajev)]
    #[test]
    fn builtin_and_a_site_list_parse_and_what_testenv_sets_is_refused_naming_the_key() {
        assert_eq!(
            FixtureSecurity::parse(&words(&["builtin"])),
            Ok(FixtureSecurity::Builtin)
        );
        let site = words(&[
            "--privileged",
            "--security-opt",
            "seccomp=/etc/spira/a b.json",
            "--cap-add",
            "SYS_ADMIN",
        ]);
        assert_eq!(
            FixtureSecurity::parse(&site),
            Ok(FixtureSecurity::Site(site.clone()))
        );
        for bad in [
            &[][..],
            &[""],
            &["privileged"],
            &["default"],
            &["builtin", "--privileged"],
            &["--privileged", "builtin"],
            &["--privileged", ""],
            &["--network", "host"],
            &["--network=host"],
            &["--volume", "/:/host"],
            &["-v/:/host"],
            &["-dv", "/:/host"],
            &["--name", "x"],
            &["--cidfile=x"],
            &["--label", "a=b"],
            &["--pids-limit=0"],
            &["--cpus", "64"],
            &["--memory-swap=-1"],
            &["-m", "1g"],
        ] {
            let e = FixtureSecurity::parse(&words(bad)).unwrap_err();
            assert!(e.contains(SECURITY_KEY), "{bad:?}: {e}");
        }
    }
}

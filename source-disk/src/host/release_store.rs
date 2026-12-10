//! `release-store.read`, for `release-store-check`: how many release trees the store holds.

use std::path::Path;

use deciders::release_store_check::Seen;

use crate::sentinel::Env;

pub const FACT: &str = "release-store.read";

/// The forty-hex directories under `releases`; none when it cannot be read.
pub fn store_count(releases: &Path) -> Option<usize> {
    let rd = std::fs::read_dir(releases).ok()?;
    Some(
        rd.flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.len() == 40
                    && n.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && e.file_type().is_ok_and(|t| t.is_dir())
            })
            .count(),
    )
}

pub fn read(env: &Env) -> Result<String, String> {
    let releases = (env.cfg)("SPIRA_RELEASES")?;
    let count = (!releases.is_empty())
        .then(|| store_count(Path::new(&releases)))
        .flatten();
    super::said(FACT, &Seen { count })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqidea2)]
    #[test]
    fn the_store_counts_its_release_trees_and_nothing_else_and_an_unreadable_one_is_none() {
        let dir = testkit::TempDir::new("source-release-store");
        for name in ["a".repeat(40), "b".repeat(40), "current".into()] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("c".repeat(40)), "").unwrap();
        std::fs::create_dir(dir.path().join("g".repeat(40))).unwrap();
        assert_eq!(store_count(dir.path()), Some(2));
        assert_eq!(store_count(&dir.path().join("absent")), None);
    }
}

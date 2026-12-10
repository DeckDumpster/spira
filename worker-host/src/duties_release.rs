//! `duties.release`: the release the link names, the items its commits name and the asked items
//! its whole history names, read from the disk and git.

use std::collections::BTreeSet;

use deciders::duties::{Active, ReleaseAsk, ReleaseLook, ITEM_WINDOW};

/// What the disk holds of a release.
pub trait Releases {
    fn active(&self) -> Option<Active>;
    /// The item ids the commits of `commit` name, the last [`ITEM_WINDOW`] of them.
    fn items(&self, commit: &str) -> Result<BTreeSet<String>, String>;
    /// Whether any commit of `commit`'s whole history names `item`.
    fn names(&self, commit: &str, item: &str) -> Result<bool, String>;
}

/// Runs git in a directory and answers stdout on exit 0.
pub type GitRead = fn(&std::path::Path, &[&str]) -> Result<Vec<u8>, String>;

pub struct Disk {
    pub releases: std::path::PathBuf,
    pub repo: std::path::PathBuf,
    pub git: GitRead,
}

impl Releases for Disk {
    fn active(&self) -> Option<Active> {
        let link = self.releases.join("current");
        let name = std::fs::read_link(&link)
            .ok()?
            .to_string_lossy()
            .trim_end_matches('/')
            .rsplit('/')
            .next()?
            .to_string();
        let commit = release::manifest::Manifest::load(&link).ok()?.commit;
        Some(Active { name, commit })
    }

    fn items(&self, commit: &str) -> Result<BTreeSet<String>, String> {
        let out = (self.git)(
            &self.repo,
            &["log", &format!("-n{ITEM_WINDOW}"), "--format=%s", commit],
        )?;
        Ok(String::from_utf8_lossy(&out)
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|t| t.contains('-') && !t.starts_with('-'))
            .map(str::to_string)
            .collect())
    }

    fn names(&self, commit: &str, item: &str) -> Result<bool, String> {
        let out = (self.git)(
            &self.repo,
            &[
                "log",
                "-1",
                "--fixed-strings",
                &format!("--grep={item}"),
                "--format=%H",
                commit,
            ],
        )?;
        Ok(!out.is_empty())
    }
}

/// `duties.release` over `rel`.
pub fn release(ask: &ReleaseAsk, rel: &dyn Releases) -> Result<String, String> {
    let mut out = ReleaseLook {
        active: rel.active(),
        ..ReleaseLook::default()
    };
    if let Some(active) = &out.active {
        if ask.window {
            out.items = rel.items(&active.commit)?;
        }
        for item in &ask.named {
            if rel.names(&active.commit, item)? {
                out.named.insert(item.clone());
            }
        }
    }
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Disked {
        active: Option<Active>,
        history: &'static [&'static str],
    }

    impl Releases for Disked {
        fn active(&self) -> Option<Active> {
            self.active.clone()
        }
        fn items(&self, _: &str) -> Result<BTreeSet<String>, String> {
            Ok(self.history.iter().take(1).map(|s| s.to_string()).collect())
        }
        fn names(&self, _: &str, item: &str) -> Result<bool, String> {
            Ok(self.history.contains(&item))
        }
    }

    #[test_id(tz8m3kb)]
    #[test]
    fn the_release_look_reads_the_window_and_the_named_items_only_for_the_active_release_and_when_asked(
    ) {
        let disk = Disked {
            active: Some(Active {
                name: "r".into(),
                commit: "c".into(),
            }),
            history: &["a-1", "b-2"],
        };
        let ask = ReleaseAsk {
            window: true,
            named: vec!["b-2".into(), "z-9".into()],
            ..ReleaseAsk::default()
        };
        let look: ReleaseLook = serde_json::from_str(&release(&ask, &disk).unwrap()).unwrap();
        assert_eq!(look.items, ["a-1".to_string()].into());
        assert_eq!(look.named, ["b-2".to_string()].into());
        let bare: ReleaseLook =
            serde_json::from_str(&release(&ReleaseAsk::default(), &disk).unwrap()).unwrap();
        assert_eq!((bare.items.len(), bare.named.len()), (0, 0));
        let none = Disked {
            active: None,
            history: &["a-1"],
        };
        let look: ReleaseLook = serde_json::from_str(&release(&ask, &none).unwrap()).unwrap();
        assert_eq!(look, ReleaseLook::default());
    }

    #[test_id(tg5v7ya)]
    #[test]
    fn the_commits_subjects_name_items_by_their_hyphenated_tokens_through_the_git_read_it_is_given()
    {
        fn log(_: &std::path::Path, _: &[&str]) -> Result<Vec<u8>, String> {
            Ok(b"sp-abc: fix it (see sp-def)\nno item here\n".to_vec())
        }
        let disk = Disk {
            releases: "r".into(),
            repo: "x".into(),
            git: log,
        };
        assert_eq!(
            disk.items("c").unwrap(),
            ["sp-abc".to_string(), "sp-def".to_string()].into()
        );
    }
}

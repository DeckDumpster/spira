//! The commands the operator types, linked into `~/.local/bin` through `<releases>/current`, so
//! one activation moves them all.

use std::io;
use std::path::{Path, PathBuf};

/// The programs of a release the operator runs by name.
pub const OPERATOR_COMMANDS: [&str; 2] = ["ensure-cockpit", "cockpit-remote"];

#[derive(Debug, PartialEq, Eq)]
pub enum Linked {
    Created,
    Replaced(PathBuf),
    Unchanged,
}

pub fn target(releases: &Path, name: &str) -> PathBuf {
    releases.join("current").join("bin").join(name)
}

/// Links `<home>/.local/bin/<name>` to `<releases>/current/bin/<name>`: creates it, replaces a
/// link that points anywhere else, leaves a correct one alone. A file that is not a link is the
/// operator's and is refused, never overwritten.
pub fn link(home: &Path, releases: &Path, name: &str) -> io::Result<Linked> {
    let dir = home.join(".local").join("bin");
    let path = dir.join(name);
    let want = target(releases, name);
    let was = match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_symlink() => Some(std::fs::read_link(&path)?),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{} is a file, not a link into a release; move it aside",
                    path.display()
                ),
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if was.as_deref() == Some(want.as_path()) {
        return Ok(Linked::Unchanged);
    }
    std::fs::create_dir_all(&dir)?;
    let staged = dir.join(format!(".{name}.new"));
    let _ = std::fs::remove_file(&staged);
    std::os::unix::fs::symlink(&want, &staged)?;
    std::fs::rename(&staged, &path)?;
    Ok(match was {
        Some(old) => Linked::Replaced(old),
        None => Linked::Created,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(releases: &Path, tag: &str, name: &str) {
        let bin = releases.join(tag).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(name), tag).unwrap();
    }

    fn activate(releases: &Path, tag: &str) {
        let current = releases.join("current");
        let _ = std::fs::remove_file(&current);
        std::os::unix::fs::symlink(tag, current).unwrap();
    }

    fn resolves_to(home: &Path, name: &str) -> String {
        std::fs::read_to_string(home.join(".local/bin").join(name)).unwrap()
    }

    // covers: UC-operator-launchers-13
    #[test_id(t3eiwmv)]
    #[test]
    fn the_operator_command_is_linked_through_current_and_follows_an_activation() {
        let dir = testkit::TempDir::new("operator-links");
        let (home, releases) = (dir.join("home"), dir.join("releases"));
        release(&releases, "one", "ensure-cockpit");
        release(&releases, "two", "ensure-cockpit");
        activate(&releases, "one");
        let want = releases.join("current/bin/ensure-cockpit");
        let read = || std::fs::read_link(home.join(".local/bin/ensure-cockpit")).unwrap();

        assert_eq!(
            link(&home, &releases, "ensure-cockpit").unwrap(),
            Linked::Created
        );
        assert_eq!(read(), want);
        assert_eq!(
            link(&home, &releases, "ensure-cockpit").unwrap(),
            Linked::Unchanged
        );

        activate(&releases, "two");
        assert_eq!(
            resolves_to(&home, "ensure-cockpit"),
            "two",
            "an activation moves the command"
        );
        assert_eq!(
            link(&home, &releases, "ensure-cockpit").unwrap(),
            Linked::Unchanged
        );
        assert_eq!(read(), want);
    }

    // covers: UC-operator-launchers-13
    #[test_id(tdggjg7)]
    #[test]
    fn a_link_into_another_directory_is_replaced_and_a_plain_file_is_refused() {
        let dir = testkit::TempDir::new("operator-links-other");
        let (home, releases) = (dir.join("home"), dir.join("releases"));
        release(&releases, "one", "ensure-cockpit");
        activate(&releases, "one");
        let elsewhere = dir.join("elsewhere/bin/ensure-cockpit");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        std::fs::write(&elsewhere, "private copy").unwrap();
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let path = home.join(".local/bin/ensure-cockpit");
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();

        assert_eq!(
            link(&home, &releases, "ensure-cockpit").unwrap(),
            Linked::Replaced(elsewhere.clone())
        );
        assert_eq!(
            std::fs::read_link(&path).unwrap(),
            releases.join("current/bin/ensure-cockpit")
        );
        assert_eq!(
            link(&home, &releases, "ensure-cockpit").unwrap(),
            Linked::Unchanged
        );
        assert_eq!(
            std::fs::read_to_string(&elsewhere).unwrap(),
            "private copy",
            "the old target is untouched"
        );

        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "a hand-made file").unwrap();
        let refused = link(&home, &releases, "ensure-cockpit").unwrap_err();
        assert!(refused.to_string().contains("move it aside"), "{refused}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a hand-made file");
    }
}

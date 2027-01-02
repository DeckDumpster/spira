//! The five things, uploaded when they change. A file is stored once under its SHA-256 and each
//! change adds a manifest under a new name, so nothing is ever overwritten.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use state_store_sqlite::durability::put::{PutNew, Uploader};

use crate::carry::{Collected, Source, Thing, THINGS};

/// Under the destination's prefix, and outside every kind the bucket expires.
pub const FILES: &str = "carried/files";
pub const MANIFESTS: &str = "carried/manifests";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Relative path to SHA-256.
    pub files: BTreeMap<String, String>,
    pub dirs: Vec<String>,
    pub left_out: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    /// The sending machine's home directory, which its paths are written under.
    pub home: String,
    pub things: BTreeMap<Thing, Entry>,
    /// What could not be read, and why.
    pub lacking: BTreeMap<Thing, String>,
}

/// What the destination holds: a hash per line, appended as each file goes up.
const SENT: &str = "sent";
/// The digest of the last manifest it was given.
const LAST: &str = "last";

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn put_once(up: &Uploader, staged: &Path, bytes: &[u8], name: &str) -> Result<(), String> {
    fs::write(staged, bytes).map_err(|e| format!("{}: {e}", staged.display()))?;
    match up.put_new(staged, name) {
        Ok(()) | Err(PutNew::Exists) => Ok(()),
        Err(PutNew::Failed(e)) => Err(format!("{name}: {e}")),
    }
}

/// `state` remembers what this destination holds; `now` names the manifest. Returns what was said.
pub fn ship(
    source: &Source,
    home: &str,
    up: &Uploader,
    state: &Path,
    now: u64,
) -> Result<String, String> {
    ship_with(|thing| source.collect(thing), home, up, state, now)
}

fn ship_with(
    mut collect: impl FnMut(Thing) -> Result<Collected, String>,
    home: &str,
    up: &Uploader,
    state: &Path,
    now: u64,
) -> Result<String, String> {
    fs::create_dir_all(state).map_err(|e| format!("{}: {e}", state.display()))?;
    let held = |name: &str| match fs::read_to_string(state.join(name)) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", state.join(name).display())),
    };
    let mut sent: BTreeSet<String> = held(SENT)?.lines().map(String::from).collect();
    let last = held(LAST)?;
    let mut ledger = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join(SENT))
        .map_err(|e| format!("{}: {e}", state.join(SENT).display()))?;
    let staged = state.join("staged");
    let mut manifest = Manifest {
        home: home.to_string(),
        ..Manifest::default()
    };
    let mut uploaded = 0;
    for thing in THINGS {
        let got = match collect(thing) {
            Ok(got) => got,
            Err(e) => {
                manifest.lacking.insert(thing, e);
                continue;
            }
        };
        let mut entry = Entry {
            dirs: got.dirs,
            left_out: got.left_out,
            ..Entry::default()
        };
        for (rel, content) in got.files {
            let Some(bytes) = content.bytes()? else {
                continue;
            };
            let sum = sha256(&bytes);
            if !sent.contains(&sum) {
                put_once(up, &staged, &bytes, &format!("{FILES}/{sum}"))?;
                writeln!(ledger, "{sum}").map_err(|e| format!("{SENT}: {e}"))?;
                sent.insert(sum.clone());
                uploaded += 1;
            }
            entry.files.insert(rel, sum);
        }
        manifest.things.insert(thing, entry);
    }
    let text = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
    let digest = sha256(&text);
    let mut said = if digest == last {
        "unchanged since the last upload".to_string()
    } else {
        let name = format!("{MANIFESTS}/{now:012}-{}", &digest[..12]);
        put_once(up, &staged, &text, &name)?;
        spira_config::write_atomic(&state.join(LAST), &digest)
            .map_err(|e| format!("{LAST}: {e}"))?;
        format!("uploaded {uploaded} file(s) and manifest {name}")
    };
    let _ = fs::remove_file(&staged);
    // A backup that lacks one of the five is a failed backup.
    if let Some((thing, why)) = manifest.lacking.iter().next() {
        said = format!("{said}, but {} could not be read: {why}", thing.what());
        return Err(said);
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::Duration;

    use spira_config::SpiraToml;
    use state_store_sqlite::durability::put::Dest;

    use crate::arrive::mangle;
    use crate::config;
    use crate::host::Live;

    const SESSION: &str = "11111111-2222-4333-8444-555555555555";

    fn put_file(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    struct Fixture {
        dir: testkit::TempDir,
        doc: SpiraToml,
        review_vanish: PathBuf,
        mail_vanish: PathBuf,
        conv_vanish: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = testkit::TempDir::new(name);
            let home = dir.path().join("home");
            let complete = testkit::manifest_dir().join("../spira/testlib/complete.toml");
            let mut table: toml::Table =
                toml::from_str(&fs::read_to_string(&complete).unwrap()).unwrap();
            let spira = table["spira"].as_table_mut().unwrap();
            let h = home.display().to_string();
            spira.insert("run".into(), format!("{h}/run").into());
            spira.insert("mail".into(), format!("{h}/run/mail").into());
            spira.insert(
                "token_projects".into(),
                format!("{h}/.claude/projects").into(),
            );
            spira.insert("repo_map".into(), format!("{h}/cfg/repos").into());
            let toml_path = home.join("cfg/config.toml");
            put_file(&toml_path, &toml::to_string(&table).unwrap());
            let doc = config::load(&toml_path).unwrap();

            put_file(&home.join("run/cr/001/kept.md"), "review kept");
            let review_vanish = home.join("run/cr/001/vanished.md");
            put_file(&review_vanish, "review vanished");

            put_file(&home.join("run/mail/operator/new/kept"), "mail kept");
            let mail_vanish = home.join("run/mail/operator/new/vanished");
            put_file(&mail_vanish, "mail vanished");

            let cwd = home.join("brain");
            put_file(
                &home.join("run/concierge-session"),
                &format!("{SESSION}\n{}\n", cwd.display()),
            );
            let proj = home
                .join(".claude/projects")
                .join(mangle(&cwd.display().to_string()));
            put_file(&proj.join(format!("{SESSION}.jsonl")), "{\"said\":1}\n");
            put_file(&proj.join(SESSION).join("kept.json"), "{\"kept\":1}\n");
            let conv_vanish = proj.join(SESSION).join("precompact.json");
            put_file(&conv_vanish, "{\"tmp\":1}\n");

            Self {
                dir,
                doc,
                review_vanish,
                mail_vanish,
                conv_vanish,
            }
        }

        fn home(&self) -> String {
            self.dir.path().join("home").display().to_string()
        }

        fn backup(&self) -> PathBuf {
            self.dir.path().join("backup")
        }

        fn state(&self, label: &str) -> PathBuf {
            self.dir.path().join("state").join(label)
        }

        fn uploader(&self) -> Uploader {
            Uploader {
                dest: Dest::File(self.backup()),
                creds: None,
                deadline: Duration::from_secs(60),
            }
        }

        fn source(&self) -> Source<'_> {
            Source {
                doc: &self.doc,
                host: &Live,
            }
        }

        fn latest_manifest(&self) -> Manifest {
            let mut entries: Vec<PathBuf> = fs::read_dir(self.backup().join(MANIFESTS))
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            entries.sort();
            let raw = fs::read(entries.pop().expect("manifest uploaded")).unwrap();
            serde_json::from_slice(&raw).unwrap()
        }
    }

    #[test_id(tuttdyz)]
    #[test]
    fn a_file_deleted_between_listing_and_read_is_omitted_and_the_run_succeeds() {
        let f = Fixture::new("relocate-ship-vanished");
        let source = f.source();
        ship_with(
            |thing| {
                let got = source.collect(thing)?;
                match thing {
                    Thing::Conversation => fs::remove_file(&f.conv_vanish).unwrap(),
                    Thing::Mail => fs::remove_file(&f.mail_vanish).unwrap(),
                    Thing::Reviews => fs::remove_file(&f.review_vanish).unwrap(),
                    _ => {}
                }
                Ok(got)
            },
            &f.home(),
            &f.uploader(),
            &f.state("s1"),
            1,
        )
        .unwrap();

        let manifest = f.latest_manifest();
        assert!(manifest.lacking.is_empty(), "{:?}", manifest.lacking);

        let conv = &manifest.things[&Thing::Conversation].files;
        assert!(conv.contains_key("session"), "{conv:?}");
        assert!(conv.contains_key(&format!("{SESSION}.jsonl")), "{conv:?}");
        assert!(
            conv.contains_key(&format!("{SESSION}/kept.json")),
            "{conv:?}"
        );
        assert!(
            !conv.contains_key(&format!("{SESSION}/precompact.json")),
            "{conv:?}"
        );

        let mail = &manifest.things[&Thing::Mail].files;
        assert!(mail.contains_key("operator/new/kept"), "{mail:?}");
        assert!(!mail.contains_key("operator/new/vanished"), "{mail:?}");

        let reviews = &manifest.things[&Thing::Reviews].files;
        assert!(reviews.contains_key("001/kept.md"), "{reviews:?}");
        assert!(!reviews.contains_key("001/vanished.md"), "{reviews:?}");
    }

    #[test_id(tubo2fi)]
    #[test]
    fn an_unreadable_file_still_fails_the_run_and_names_the_file() {
        let f = Fixture::new("relocate-ship-unreadable");
        let source = f.source();

        for (i, path) in [&f.conv_vanish, &f.mail_vanish, &f.review_vanish]
            .into_iter()
            .enumerate()
        {
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            let err = ship(
                &source,
                &f.home(),
                &f.uploader(),
                &f.state(&format!("perm-{i}")),
                (i + 1) as u64,
            )
            .unwrap_err();
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(
                err.contains(&path.display().to_string()),
                "expected path in error: {err}"
            );
        }

        // A non-permission read error (file replaced by a directory) fails and names the file too.
        for (i, (target, path)) in [
            (Thing::Conversation, &f.conv_vanish),
            (Thing::Mail, &f.mail_vanish),
        ]
        .into_iter()
        .enumerate()
        {
            let err = ship_with(
                |thing| {
                    let got = source.collect(thing)?;
                    if thing == target {
                        fs::remove_file(path).unwrap();
                        fs::create_dir(path).unwrap();
                    }
                    Ok(got)
                },
                &f.home(),
                &f.uploader(),
                &f.state(&format!("dir-{i}")),
                (i + 10) as u64,
            )
            .unwrap_err();
            fs::remove_dir(path).unwrap();
            put_file(path, "restored");
            assert!(
                err.contains(&path.display().to_string()),
                "expected path in error: {err}"
            );
        }
    }
}

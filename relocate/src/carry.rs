//! The five things that travel (Ryan's list; a sixth needs their approval). Where each lives is
//! read from the settings or its owner.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use spira_config::redact::{file_holds_secret, holds_secret};
use spira_config::{concierge_record, SpiraToml};

use crate::config;
use crate::host::Host;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Thing {
    Settings,
    Projects,
    Reviews,
    Mail,
    Conversation,
}

pub const THINGS: [Thing; 5] = [
    Thing::Settings,
    Thing::Projects,
    Thing::Reviews,
    Thing::Mail,
    Thing::Conversation,
];

impl Thing {
    pub fn what(self) -> &'static str {
        match self {
            Thing::Settings => "the settings",
            Thing::Projects => "the project list",
            Thing::Reviews => "the review records",
            Thing::Mail => "the mail",
            Thing::Conversation => "the Concierge's conversation",
        }
    }
}

pub const SETTINGS_FILE: &str = "settings.toml";
pub const PROJECTS_FILE: &str = "projects.json";
pub const SESSION_FILE: &str = "session";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub name: String,
    pub path: String,
    /// The ref its work lands on, and the commit it was at.
    pub base: String,
    pub tip: Option<String>,
    /// Its `[repo.<name>]` and `[publish.<name>]` tables.
    pub section: toml::Value,
    pub publish: Option<toml::Value>,
    /// `(name, url)`, with no user or password in the url.
    pub remotes: Vec<(String, String)>,
}

pub enum Content {
    Bytes(Vec<u8>),
    File(PathBuf),
}

impl Content {
    /// `Ok(None)` when a listed file was removed before it was read.
    pub fn bytes(&self) -> Result<Option<Vec<u8>>, String> {
        match self {
            Content::Bytes(b) => Ok(Some(b.clone())),
            Content::File(p) => match fs::read(p) {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("{}: {e}", p.display())),
            },
        }
    }
}

#[derive(Default)]
pub struct Collected {
    pub files: Vec<(String, Content)>,
    pub dirs: Vec<String>,
    /// What was kept out, or must be supplied by a person: names, never values.
    pub left_out: Vec<String>,
}

pub struct Source<'a> {
    pub doc: &'a SpiraToml,
    pub host: &'a dyn Host,
}

impl Source<'_> {
    pub fn collect(&self, thing: Thing) -> Result<Collected, String> {
        match thing {
            Thing::Settings => self.settings(),
            Thing::Projects => self.projects(),
            Thing::Reviews => {
                let root = cr::record::root(&config::path(self.doc, "run")?);
                let mut got = tree(&root)?;
                keep_out_secrets(&mut got)?;
                Ok(got)
            }
            Thing::Mail => tree(&config::path(self.doc, "mail")?),
            Thing::Conversation => self.conversation(),
        }
    }

    fn settings(&self) -> Result<Collected, String> {
        let mut table = config::table(self.doc)?;
        // The project list carries these.
        table.remove("repo");
        table.remove("publish");
        let mut got = Collected::default();
        strip_secrets("", &mut table, &mut got.left_out);
        for (path, value) in spira_config::leaf_paths(&table) {
            let toml::Value::String(v) = value else {
                continue;
            };
            let names_a_key = path.ends_with("_file") || path.ends_with("_key");
            if names_a_key && Path::new(&v).is_absolute() && Path::new(&v).is_file() {
                got.left_out
                    .push(format!("{path}: the file {v} is not copied; supply it"));
            }
        }
        let text = toml::to_string_pretty(&table).map_err(|e| e.to_string())?;
        got.files
            .push((SETTINGS_FILE.into(), Content::Bytes(text.into_bytes())));
        Ok(got)
    }

    fn projects(&self) -> Result<Collected, String> {
        let doc = config::table(self.doc)?;
        let table_of = |kind: &str, name: &str| doc.get(kind)?.as_table()?.get(name).cloned();
        let map = config::value(self.doc, "repo_map");
        let mut rows = match fs::read_to_string(&map) {
            Ok(text) => spira_config::repos::parse(&text),
            Err(e) if e.kind() == ErrorKind::NotFound || map.is_empty() => Vec::new(),
            Err(e) => return Err(format!("{map}: {e}")),
        };
        for row in spira_config::repos::rows_from_toml(self.doc) {
            if !rows.iter().any(|r| r.name == row.name) {
                rows.push(row);
            }
        }
        let mut got = Collected::default();
        let mut list = Vec::new();
        for row in rows {
            let section = table_of("repo", &row.name).unwrap_or_else(|| {
                let mut t = toml::Table::new();
                t.insert("path".into(), row.path.clone().into());
                t.insert("mode".into(), row.land.clone().into());
                if !row.base.is_empty() {
                    t.insert("base".into(), row.base.clone().into());
                }
                toml::Value::Table(t)
            });
            let dir = PathBuf::from(&row.path);
            let mut remotes = Vec::new();
            let mut tip = None;
            if dir.is_dir() {
                for name in self.host.git(&dir, &["remote"]).out.lines() {
                    let url = self.host.git(&dir, &["remote", "get-url", name]).out;
                    remotes.push((name.to_string(), without_userinfo(url.trim())));
                }
                if !row.base.is_empty() {
                    let at = format!("{}^{{commit}}", row.base);
                    let ran = self.host.git(&dir, &["rev-parse", "--verify", "-q", &at]);
                    tip = (ran.code == 0).then(|| ran.out.trim().to_string());
                }
            } else {
                got.left_out.push(format!(
                    "{}: {} is not there, so its remotes are not known",
                    row.name, row.path
                ));
            }
            list.push(Project {
                publish: table_of("publish", &row.name),
                name: row.name,
                path: row.path,
                base: row.base,
                tip,
                section,
                remotes,
            });
        }
        let text = serde_json::to_vec_pretty(&list).map_err(|e| e.to_string())?;
        got.files.push((PROJECTS_FILE.into(), Content::Bytes(text)));
        Ok(got)
    }

    fn conversation(&self) -> Result<Collected, String> {
        let record = concierge_record::file(&config::path(self.doc, "run")?);
        let text = match fs::read_to_string(&record) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Collected::default()),
            Err(e) => return Err(format!("{}: {e}", record.display())),
        };
        let Some((id, cwd)) = concierge_record::read(&text) else {
            return Ok(Collected::default());
        };
        let projects = config::path(self.doc, "token_projects")?;
        let Some(transcript) = concierge_record::transcript(&projects, id) else {
            // A session that has written nothing yet: there is no conversation to carry.
            return Ok(Collected {
                left_out: vec![format!(
                    "the Concierge's session {id} has no transcript under {}",
                    projects.display()
                )],
                ..Collected::default()
            });
        };
        let dir = transcript.parent().unwrap_or(&projects);
        let folder = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut got = Collected::default();
        let session = serde_json::json!({ "id": id, "cwd": cwd, "folder": folder });
        got.files.push((
            SESSION_FILE.into(),
            Content::Bytes(session.to_string().into_bytes()),
        ));
        got.files
            .push((format!("{id}.jsonl"), Content::File(transcript.clone())));
        let beside = tree(&dir.join(id))?;
        got.files.extend(
            beside
                .files
                .into_iter()
                .map(|(p, c)| (format!("{id}/{p}"), c)),
        );
        Ok(got)
    }
}

/// Every file and directory under `root`, by relative path; an absent root holds nothing.
fn tree(root: &Path) -> Result<Collected, String> {
    fn walk(root: &Path, dir: &Path, got: &mut Collected) -> Result<(), String> {
        let at = |e: std::io::Error| format!("{}: {e}", dir.display());
        let mut entries: Vec<_> = match fs::read_dir(dir) {
            Ok(rd) => rd.collect::<Result<_, _>>().map_err(at)?,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(at(e)),
        };
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel.to_string_lossy().into_owned();
            let kind = match entry.file_type() {
                Ok(k) => k,
                // A message moved between two looks: the next run has it.
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(at(e)),
            };
            if kind.is_dir() {
                got.dirs.push(rel);
                walk(root, &path, got)?;
            } else if kind.is_file() {
                got.files.push((rel, Content::File(path)));
            } else {
                got.left_out.push(format!(
                    "{}: not a file or a directory, not copied",
                    path.display()
                ));
            }
        }
        Ok(())
    }
    let mut got = Collected::default();
    walk(root, root, &mut got)?;
    Ok(got)
}

fn keep_out_secrets(got: &mut Collected) -> Result<(), String> {
    let mut kept = Vec::new();
    for (rel, content) in std::mem::take(&mut got.files) {
        let Some(bytes) = content.bytes()? else {
            continue;
        };
        if file_holds_secret(&bytes) {
            got.left_out
                .push(format!("{rel}: holds a key or a token, not copied"));
        } else {
            kept.push((rel, content));
        }
    }
    got.files = kept;
    Ok(())
}

fn strip_secrets(prefix: &str, table: &mut toml::Table, left_out: &mut Vec<String>) {
    let mut drop = Vec::new();
    for (key, value) in table.iter_mut() {
        let at = match prefix {
            "" => key.clone(),
            p => format!("{p}.{key}"),
        };
        let secret = match value {
            toml::Value::Table(t) => {
                strip_secrets(&at, t, left_out);
                false
            }
            toml::Value::String(s) => holds_secret(key, s),
            toml::Value::Array(a) => a
                .iter()
                .any(|v| v.as_str().is_some_and(|s| holds_secret(key, s))),
            _ => false,
        };
        if secret {
            left_out.push(format!("{at}: holds a credential, not copied; supply it"));
            drop.push(key.clone());
        }
    }
    for key in drop {
        table.remove(&key);
    }
}

/// An http url's `user:password@` removed; an ssh url's user is how the server is addressed.
pub fn without_userinfo(url: &str) -> String {
    for scheme in ["https://", "http://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            let host = rest.find('/').unwrap_or(rest.len());
            let from = rest[..host].rfind('@').map_or(0, |at| at + 1);
            return format!("{scheme}{}", &rest[from..]);
        }
    }
    url.to_string()
}

/// What a manifest says of each thing that was read.
pub type Left = BTreeMap<Thing, Vec<String>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tkh5qlq)]
    #[test]
    fn a_credential_value_is_left_out_and_named_and_a_path_to_one_is_kept() {
        let token = ["ghp", "0123456789012345678901234567"].join("_");
        let mut t: toml::Table = toml::from_str(&format!(
            "[spira]\nbroker_gh_token = \"{token}\"\ngh_app_key = \"~/app.pem\"\nmargin_url = \"http://m\"\n"
        ))
        .unwrap();
        let mut left = Vec::new();
        strip_secrets("", &mut t, &mut left);
        let text = toml::to_string(&t).unwrap();
        assert!(!text.contains(&token), "{text}");
        assert!(
            text.contains("~/app.pem") && text.contains("http://m"),
            "{text}"
        );
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].starts_with("spira.broker_gh_token:"), "{left:?}");
        assert!(!left[0].contains(&token), "{left:?}");
        assert_eq!(without_userinfo("https://u:p@h/r.git"), "https://h/r.git");
        assert_eq!(without_userinfo("git@h:r.git"), "git@h:r.git");
    }

    #[test_id(t9s242r)]
    #[test]
    fn a_review_file_deleted_before_secret_scan_is_skipped_and_an_unreadable_one_fails() {
        use std::os::unix::fs::PermissionsExt;

        let dir = testkit::TempDir::new("relocate-carry-reviews");
        let root = dir.path().join("cr");
        fs::create_dir_all(root.join("001")).unwrap();
        let kept = root.join("001/kept.md");
        let vanished = root.join("001/vanished.md");
        let secret = root.join("001/secret.md");
        let token = ["ghp", "0123456789012345678901234567"].join("_");
        fs::write(&kept, "review text").unwrap();
        fs::write(&vanished, "gone before scan").unwrap();
        fs::write(&secret, format!("token = {token}\n")).unwrap();

        let mut got = tree(&root).unwrap();
        fs::remove_file(&vanished).unwrap();
        keep_out_secrets(&mut got).unwrap();

        let names: Vec<&str> = got.files.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(names, ["001/kept.md"]);
        assert_eq!(got.left_out.len(), 1, "{:?}", got.left_out);
        assert!(
            got.left_out[0].starts_with("001/secret.md:"),
            "{:?}",
            got.left_out
        );

        let empty = tree(&dir.path().join("absent")).unwrap();
        assert!(empty.files.is_empty() && empty.dirs.is_empty());

        let locked = root.join("001/locked.md");
        fs::write(&locked, "cannot read").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let mut got = tree(&root).unwrap();
        let err = keep_out_secrets(&mut got).unwrap_err();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            err.contains(&locked.display().to_string()),
            "expected path in error: {err}"
        );
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use serde_json::Value;
use crate::design_asks::{self, Page};
use crate::world::{frontmatter, Watched};

const WORK_BEAD_HEADER: &str = "X-Spira-Work-Bead: ";

type Stamp = (u64, u64, i64, i64);

type Reader<'a> = dyn Fn(&Path) -> Option<String> + 'a;

struct HeldMail {
    named: Vec<String>,
    text: Option<String>,
}

struct HeldPage {
    status: String,
    writer: String,
    urls: Vec<String>,
}

type FileKey = (u64, u64);

type MailHold = BTreeMap<PathBuf, BTreeMap<FileKey, (Stamp, HeldMail)>>;

type PageHold = BTreeMap<PathBuf, BTreeMap<PathBuf, (Stamp, HeldPage)>>;

/// Per mailbox root, per (device, inode): what the file named when last read.
static MAIL_HOLD: Mutex<MailHold> = Mutex::new(BTreeMap::new());

static PAGE_HOLD: Mutex<PageHold> = Mutex::new(BTreeMap::new());

fn file_stamp(p: &Path) -> Option<(FileKey, Stamp)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(p).ok()?;
    Some((
        (m.dev(), m.ino()),
        (m.ino(), m.len(), m.mtime(), m.mtime_nsec()),
    ))
}

fn artifact_urls(text: &str) -> Vec<String> {
    const PREFIX: &str = "https://claude.ai/artifact/";
    text.match_indices(PREFIX)
        .map(|(i, _)| {
            let tail = &text[i + PREFIX.len()..];
            let id: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            format!("{PREFIX}{id}")
        })
        .filter(|u| u.len() > PREFIX.len())
        .collect()
}

impl Watched<'_> {
    /// Per wanted bead, the mail files naming it as work bead, in mailbox order: every `new/` then
    /// every `cur/`. A file is read only when new or moved by inode, length or mtime ([`MAIL_HOLD`]).
    fn mails_by_bead(
        &self,
        ids: &BTreeSet<String>,
        read: &dyn Fn(&Path) -> Option<String>,
    ) -> BTreeMap<String, Vec<String>> {
        let mut boxes: Vec<PathBuf> = fs::read_dir(&self.mail)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        boxes.sort();
        let mut hold_all = MAIL_HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let hold = hold_all.entry(self.mail.clone()).or_default();
        let mut seen: BTreeSet<FileKey> = BTreeSet::new();
        let mut hits: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for sub in ["new", "cur"] {
            for b in &boxes {
                let mut files: Vec<PathBuf> = fs::read_dir(b.join(sub))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .collect();
                files.sort();
                for f in &files {
                    let Some((key, stamp)) = file_stamp(f) else {
                        continue;
                    };
                    seen.insert(key);
                    if hold.get(&key).is_none_or(|(held, _)| *held != stamp) {
                        match read(f) {
                            Some(text) => {
                                let named: Vec<String> = text
                                    .lines()
                                    .filter_map(|l| l.strip_prefix(WORK_BEAD_HEADER))
                                    .map(str::to_string)
                                    .collect();
                                let text = (!named.is_empty()).then_some(text);
                                hold.insert(key, (stamp, HeldMail { named, text }));
                            }
                            None => {
                                hold.remove(&key);
                                continue;
                            }
                        }
                    }
                    let Some((_, mail)) = hold.get(&key) else {
                        continue;
                    };
                    let Some(text) = &mail.text else { continue };
                    for id in ids.iter().filter(|id| mail.named.contains(id)) {
                        hits.entry(id.clone()).or_default().push(text.clone());
                    }
                }
            }
        }
        hold.retain(|k, _| seen.contains(k));
        hits
    }

    fn read_mail(p: &Path) -> Option<String> {
        fs::read_to_string(p).ok()
    }

    /// The beads the lifecycle holds on an ask, from the socket's `list` (the `list-held` caller verb is the CLI's composition of it).
    pub fn held_asks(&self) -> Result<Vec<String>, String> {
        let out = self.lc_listed(&["list", "--live", "--hold", "ask"])?;
        let rows: Vec<Value> =
            serde_json::from_str(&out).map_err(|e| format!("held asks unparsed: {e}"))?;
        Ok(rows
            .iter()
            .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
            .collect())
    }

    /// Every open ask's JSON, then the mail of every held ask.
    fn asks_text(&self, read: &dyn Fn(&Path) -> Option<String>) -> Result<String, String> {
        let listed = self.open_asks_json()?;
        Ok(self.ask_text_from(listed, self.held_asks()?, read))
    }

    fn ask_text_from(
        &self,
        listed: String,
        held: Vec<String>,
        read: &dyn Fn(&Path) -> Option<String>,
    ) -> String {
        let mails = self.mails_by_bead(&held.iter().cloned().collect(), read);
        let joined = held
            .iter()
            .flat_map(|id| mails.get(id).cloned().unwrap_or_default());
        std::iter::once(listed)
            .chain(joined)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// When the activation now restarting the store is over, from the release records that perform it.
    fn store_restart_ends_at(&self) -> Option<u64> {
        let bound: u64 = spira_config::process::cfg_parse("SPIRA_ACTIVATION_STORE_BOUND").ok()?;
        task_kernel::activation::current_activation(&self.run_dir).map(|a| a.since + bound + 1)
    }

    pub fn design_asks_snapshot(&self) -> Result<String, String> {
        self.design_asks_snapshot_from(&|read| self.asks_text(read), &Self::read_mail)
    }

    fn design_asks_snapshot_from(
        &self,
        asks_text: &dyn Fn(&Reader<'_>) -> Result<String, String>,
        read: &Reader<'_>,
    ) -> Result<String, String> {
        let failed = |why: String| {
            serde_json::to_string(&design_asks::Snapshot {
                failure: Some(why),
                ..Default::default()
            })
            .map_err(|e| e.to_string())
        };
        if self.wiki.as_os_str().is_empty() {
            return failed("SPIRA_WIKI is not set".into());
        }
        let brain = self.wiki.join("wiki/projects");
        if !brain.is_dir() {
            return failed(format!("{} is not a directory", brain.display()));
        }
        let asks = match asks_text(read) {
            Ok(a) => a,
            Err(why) => {
                let ends = self.store_restart_ends_at();
                return serde_json::to_string(&design_asks::Snapshot {
                    failure: Some(format!("the ask store could not be read: {why}")),
                    restart_ends_at: ends,
                    ..Default::default()
                })
                .map_err(|e| e.to_string());
            }
        };
        let mut pages = vec![];
        let mut hold_all = PAGE_HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let hold = hold_all.entry(self.wiki.clone()).or_default();
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        let mut projects: Vec<PathBuf> = fs::read_dir(&brain)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                !p.file_name()
                    .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
            })
            .collect();
        projects.sort();
        for project in projects {
            let mut files: Vec<PathBuf> = fs::read_dir(project.join("designs"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension().is_some_and(|x| x == "md")
                        && !p
                            .file_name()
                            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
                })
                .collect();
            files.sort();
            for f in files {
                let Ok(rel) = f.strip_prefix(&brain) else {
                    continue;
                };
                let Some((_, stamp)) = file_stamp(&f) else {
                    continue;
                };
                if hold.get(&f).is_none_or(|(held, _)| *held != stamp) {
                    let Some(text) = read(&f) else {
                        hold.remove(&f);
                        continue;
                    };
                    let writer = ["bead", "session", "author"]
                        .iter()
                        .map(|k| frontmatter(&text, k))
                        .find(|v| !v.is_empty())
                        .unwrap_or_default();
                    hold.insert(
                        f.clone(),
                        (
                            stamp,
                            HeldPage {
                                status: frontmatter(&text, "status"),
                                writer,
                                urls: artifact_urls(&text),
                            },
                        ),
                    );
                }
                seen.insert(f.clone());
                let Some((_, page)) = hold.get(&f) else {
                    continue;
                };
                pages.push(Page {
                    rel: format!("wiki/projects/{}", rel.display()),
                    status: page.status.clone(),
                    writer: page.writer.clone(),
                    urls: page.urls.clone(),
                });
            }
        }
        hold.retain(|p, _| seen.contains(p));
        serde_json::to_string(&design_asks::Snapshot {
            failure: None,
            restart_ends_at: None,
            asks,
            pages,
        })
        .map_err(|e| e.to_string())
    }
}

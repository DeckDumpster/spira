//! What `design-asks.observe` answers: the wiki's design pages, which draft or in-review page a
//! mail naming a work bead names, and when a restart of the ask store now under way is over.
//! The pages and mail files are read again only when their inode, length or mtime moved.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deciders::design_asks::{Observed, Page, Wanted};

const WORK_BEAD_HEADER: &str = "X-Spira-Work-Bead: ";

type Stamp = (u64, u64, i64, i64);
type FileKey = (u64, u64);

struct HeldMail {
    named: Vec<String>,
    text: Option<String>,
}

struct HeldPage {
    status: String,
    writer: String,
    urls: Vec<String>,
}

type MailHold = BTreeMap<PathBuf, BTreeMap<FileKey, (Stamp, HeldMail)>>;
type PageHold = BTreeMap<PathBuf, BTreeMap<PathBuf, (Stamp, HeldPage)>>;

/// Per mailbox root, per (device, inode): what the file named when last read.
static MAIL_HOLD: Mutex<MailHold> = Mutex::new(BTreeMap::new());
static PAGE_HOLD: Mutex<PageHold> = Mutex::new(BTreeMap::new());

fn file_stamp(p: &Path) -> Option<(FileKey, Stamp)> {
    let m = fs::metadata(p).ok()?;
    Some((
        (m.dev(), m.ino()),
        (m.ino(), m.len(), m.mtime(), m.mtime_nsec()),
    ))
}

fn hidden(p: &Path) -> bool {
    p.file_name()
        .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
}

fn sorted_children(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// A top-level frontmatter value, unquoted; empty when the page has none.
fn frontmatter(text: &str, key: &str) -> String {
    let mut lines = text.split('\n');
    if lines.next() != Some("---") {
        return String::new();
    }
    for l in lines.take_while(|l| *l != "---") {
        if let Some(v) = l.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
            return v
                .trim_start_matches([' ', '\t', '"', '\''])
                .trim_end_matches([' ', '\t', '"', '\'', '\r'])
                .to_string();
        }
    }
    String::new()
}

fn artifact_urls(text: &str) -> Vec<String> {
    const PREFIX: &str = "https://claude.ai/artifact/";
    text.match_indices(PREFIX)
        .map(|(i, _)| {
            let id: String = text[i + PREFIX.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            format!("{PREFIX}{id}")
        })
        .filter(|u| u.len() > PREFIX.len())
        .collect()
}

/// Each mail naming a work bead, with the beads it names, in mailbox order: every `new/` then
/// every `cur/`.
fn bead_mails(mail: &Path) -> Vec<(Vec<String>, String)> {
    let boxes = sorted_children(mail);
    let mut hold_all = MAIL_HOLD.lock().unwrap_or_else(|e| e.into_inner());
    let hold = hold_all.entry(mail.to_path_buf()).or_default();
    let mut seen: BTreeSet<FileKey> = BTreeSet::new();
    let mut found = vec![];
    for sub in ["new", "cur"] {
        for b in &boxes {
            for f in sorted_children(&b.join(sub)) {
                let Some((key, stamp)) = file_stamp(&f) else {
                    continue;
                };
                seen.insert(key);
                if hold.get(&key).is_none_or(|(held, _)| *held != stamp) {
                    let Ok(text) = fs::read_to_string(&f) else {
                        hold.remove(&key);
                        continue;
                    };
                    let named: Vec<String> = text
                        .lines()
                        .filter_map(|l| l.strip_prefix(WORK_BEAD_HEADER))
                        .map(str::to_string)
                        .collect();
                    let text = (!named.is_empty()).then_some(text);
                    hold.insert(key, (stamp, HeldMail { named, text }));
                }
                if let Some((
                    _,
                    HeldMail {
                        named,
                        text: Some(text),
                    },
                )) = hold.get(&key)
                {
                    found.push((named.clone(), text.clone()));
                }
            }
        }
    }
    hold.retain(|k, _| seen.contains(k));
    found
}

fn pages(wiki: &Path, brain: &Path) -> Vec<Page> {
    let mut hold_all = PAGE_HOLD.lock().unwrap_or_else(|e| e.into_inner());
    let hold = hold_all.entry(wiki.to_path_buf()).or_default();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut found = vec![];
    for project in sorted_children(brain).into_iter().filter(|p| !hidden(p)) {
        let designs = sorted_children(&project.join("designs"))
            .into_iter()
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md") && !hidden(p));
        for f in designs {
            let (Ok(rel), Some((_, stamp))) = (f.strip_prefix(brain), file_stamp(&f)) else {
                continue;
            };
            if hold.get(&f).is_none_or(|(held, _)| *held != stamp) {
                let Ok(text) = fs::read_to_string(&f) else {
                    hold.remove(&f);
                    continue;
                };
                let writer = ["bead", "session", "author"]
                    .iter()
                    .map(|k| frontmatter(&text, k))
                    .find(|v| !v.is_empty())
                    .unwrap_or_default();
                let held = HeldPage {
                    status: frontmatter(&text, "status"),
                    writer,
                    urls: artifact_urls(&text),
                };
                hold.insert(f.clone(), (stamp, held));
            }
            seen.insert(f.clone());
            if let Some((_, page)) = hold.get(&f) {
                found.push(Page {
                    rel: format!("wiki/projects/{}", rel.display()),
                    status: page.status.clone(),
                    writer: page.writer.clone(),
                    urls: page.urls.clone(),
                });
            }
        }
    }
    hold.retain(|p, _| seen.contains(p));
    found
}

/// When the activation now restarting the store is over, from the release records that perform it.
fn store_restart_ends_at(run_dir: &Path) -> Option<u64> {
    let bound: u64 = spira_config::process::cfg_parse("SPIRA_ACTIVATION_STORE_BOUND").ok()?;
    task_kernel::activation::current_activation(run_dir).map(|a| a.since + bound + 1)
}

/// The answer to `design-asks.observe` asked with `input`.
pub fn observe(wiki: &Path, mail: &Path, run_dir: &Path, input: &str) -> Result<String, String> {
    let wanted: Wanted = if input.is_empty() {
        Wanted::default()
    } else {
        serde_json::from_str(input).map_err(|e| format!("design-asks.observe input: {e}"))?
    };
    let mut seen = Observed {
        restart_ends_at: store_restart_ends_at(run_dir),
        ..Observed::default()
    };
    let brain = wiki.join("wiki/projects");
    if wiki.as_os_str().is_empty() {
        seen.failure = Some("SPIRA_WIKI is not set".into());
    } else if !brain.is_dir() {
        seen.failure = Some(format!("{} is not a directory", brain.display()));
    } else {
        seen.pages = pages(wiki, &brain);
    }
    if wanted.mail && seen.failure.is_none() {
        for (named, text) in bead_mails(mail) {
            let names: Vec<String> = seen
                .pages
                .iter()
                .filter(|p| matches!(p.status.as_str(), "draft" | "in-review") && p.named_in(&text))
                .map(|p| p.rel.clone())
                .collect();
            for bead in named {
                seen.mailed
                    .entry(bead)
                    .or_default()
                    .extend(names.iter().cloned());
            }
        }
    }
    serde_json::to_string(&seen).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn page(wiki: &Path, project: &str, name: &str, frontmatter: &str) {
        let at = wiki
            .join("wiki/projects")
            .join(project)
            .join("designs")
            .join(name);
        write(&at, &format!("---\n{frontmatter}\n---\nbody\n"));
    }

    fn observed(root: &Path, input: &str) -> Observed {
        let run = root.join("run");
        let said = observe(&root.join("wiki-checkout"), &root.join("mail"), &run, input).unwrap();
        serde_json::from_str(&said).unwrap()
    }

    #[test_id(tnnozeb)]
    #[test]
    fn the_pages_are_listed_by_path_with_status_writer_and_artifact_urls_and_hidden_ones_are_skipped(
    ) {
        let _env = testkit::env_read();
        let root = testkit::TempDir::new("design-pages-list");
        let wiki = root.path().join("wiki-checkout");
        page(
            &wiki,
            "p",
            "one.md",
            "status: draft\nbead: sp-w\nsee: https://claude.ai/artifact/abc_1",
        );
        page(&wiki, "p", "two.md", "status: \"approved\"\nsession: s-9");
        page(&wiki, "p", ".hidden.md", "status: draft");
        page(&wiki, ".dot", "three.md", "status: draft");
        write(
            &wiki.join("wiki/projects/p/notes/four.md"),
            "---\nstatus: draft\n---\n",
        );
        let seen = observed(root.path(), "");
        let listed: Vec<(&str, &str, &str)> = seen
            .pages
            .iter()
            .map(|p| (p.rel.as_str(), p.status.as_str(), p.writer.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("wiki/projects/p/designs/one.md", "draft", "sp-w"),
                ("wiki/projects/p/designs/two.md", "approved", "s-9"),
            ]
        );
        assert_eq!(seen.pages[0].urls, ["https://claude.ai/artifact/abc_1"]);
        assert_eq!(seen.failure, None);
    }

    #[test_id(tl7s21k)]
    #[test]
    fn a_mail_naming_a_work_bead_marks_the_unfinished_pages_it_names_for_that_bead_only_when_asked_for_mail(
    ) {
        let _env = testkit::env_read();
        let root = testkit::TempDir::new("design-pages-mail");
        let wiki = root.path().join("wiki-checkout");
        page(&wiki, "p", "layout.md", "status: in-review");
        page(&wiki, "p", "done.md", "status: approved");
        let mail = root.path().join("mail/box");
        write(
            &mail.join("new/1"),
            "X-Spira-Work-Bead: sp-held\nSubject: s\n\nplease look at layout and done",
        );
        write(&mail.join("cur/2"), "Subject: no header\n\nlayout again");
        let seen = observed(root.path(), "");
        assert_eq!(
            seen.mailed,
            [(
                "sp-held".to_string(),
                vec!["wiki/projects/p/designs/layout.md".to_string()]
            )]
            .into()
        );
        let without = observed(root.path(), r#"{"mail":false}"#);
        assert!(without.mailed.is_empty());
        assert_eq!(without.pages.len(), 2);
    }

    #[test_id(tl0ljkh)]
    #[test]
    fn a_wiki_that_is_unset_or_holds_no_projects_is_a_failure_naming_why() {
        let _env = testkit::env_read();
        let root = testkit::TempDir::new("design-pages-failed");
        let said = observe(Path::new(""), Path::new(""), root.path(), "").unwrap();
        let unset: Observed = serde_json::from_str(&said).unwrap();
        assert_eq!(unset.failure.as_deref(), Some("SPIRA_WIKI is not set"));
        let seen = observed(root.path(), "");
        let why = seen.failure.unwrap();
        assert!(why.ends_with("wiki/projects is not a directory"), "{why}");
        assert!(seen.pages.is_empty());
    }

    #[test_id(tdlqhhf)]
    #[test]
    fn an_input_that_is_not_a_request_is_refused_by_name() {
        let _env = testkit::env_read();
        let root = testkit::TempDir::new("design-pages-refused");
        let why = observe(root.path(), root.path(), root.path(), "[1]").unwrap_err();
        assert!(why.contains("design-asks.observe input"), "{why}");
    }
}

//! Which transcripts are a live session at the keyboard. Three filters, each one because
//! its absence produces a wrong answer rather than a noisy one:
//!
//!   too old     nothing here matters once nobody is still in the conversation; a
//!               transcript untouched for longer than the idle window is history.
//!   the harness's own   a dwarf's unfinished business is its BEAD, not a transcript —
//!               archiving one files a second, worse copy of work the graph already
//!               tracks. The archivist's own session (it runs with its cwd inside
//!               `$SPIRA_RUN` for exactly this reason) is excluded the same way.
//!   empty       a session that has not spoken has nothing to rescue.
//!
//! The exclusion is derived from the runtime directory rather than written out, because
//! the client's project directory is the working directory with every non-alphanumeric
//! character replaced by a hyphen — any path under the runtime directory has that
//! directory's slug as a prefix.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub fn slug(p: &str) -> String {
    p.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn mtime_secs(p: &Path) -> Option<i64> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?;
    Some(t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0))
}

/// Non-empty and written to within `idle_secs` of `now`.
pub fn is_live(transcript: &Path, idle_secs: i64, now: i64) -> bool {
    std::fs::metadata(transcript).map(|m| m.len() > 0).unwrap_or(false) && mtime_secs(transcript).is_some_and(|mt| now - mt <= idle_secs)
}

/// `<projects>/*/*.jsonl` that are non-empty, touched within `idle_secs`, and not under a
/// project directory whose slug matches the runtime directory's own (configured or
/// resolved path). Returns `(session-id, transcript-path)` sorted by path, matching the
/// bash's `sorted(glob.glob(...))`.
pub fn live_transcripts(projects: &Path, run: &Path, idle_secs: i64, now: i64) -> Vec<(String, PathBuf)> {
    let run_disp = run.to_string_lossy().into_owned();
    let run_real = std::fs::canonicalize(run).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| run_disp.clone());
    let ours = [slug(&run_disp), slug(&run_real)];

    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(projects) else { return out };
    let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        let dname = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if ours.iter().any(|o| dname.starts_with(o.as_str())) {
            continue;
        }
        let Ok(rd2) = std::fs::read_dir(&dir) else { continue };
        let mut files: Vec<PathBuf> = rd2.flatten().map(|e| e.path()).filter(|p| p.extension().map(|e| e == "jsonl").unwrap_or(false)).collect();
        files.sort();
        for f in files {
            if !is_live(&f, idle_secs, now) {
                continue;
            }
            let sid = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            out.push((sid, f));
        }
    }
    out
}

/// When the first live transcript stops being live: the least `mtime + idle_secs` among them.
pub fn idle_ends_at(projects: &Path, run: &Path, idle_secs: i64, now: i64) -> Option<i64> {
    live_transcripts(projects, run, idle_secs, now).iter().filter_map(|(_, tp)| mtime_secs(tp)).map(|mt| mt + idle_secs).min()
}

/// The transcript of session `sid`, live or not — the forced `now` path sweeps a session
/// the idle window has already passed over.
pub fn find_transcript(projects: &Path, sid: &str) -> Option<PathBuf> {
    std::fs::read_dir(projects).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).map(|d| d.join(format!("{sid}.jsonl"))).find(|f| f.is_file())
}

/// The most recently written non-empty transcript under `projects` — the "now" mode's
/// no-argument pick, "the one they are sitting in".
pub fn newest_transcript(projects: &Path) -> Option<(String, PathBuf)> {
    let rd = std::fs::read_dir(projects).ok()?;
    let mut best: Option<(PathBuf, std::time::SystemTime)> = None;
    for dir in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let Ok(rd2) = std::fs::read_dir(&dir) else { continue };
        for f in rd2.flatten().map(|e| e.path()).filter(|p| p.extension().map(|e| e == "jsonl").unwrap_or(false)) {
            let Ok(meta) = std::fs::metadata(&f) else { continue };
            if meta.len() == 0 {
                continue;
            }
            let Ok(mt) = meta.modified() else { continue };
            if best.as_ref().map(|(_, bt)| mt > *bt).unwrap_or(true) {
                best = Some((f, mt));
            }
        }
    }
    best.map(|(f, _)| {
        let sid = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        (sid, f)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: &Path, contents: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, contents).unwrap();
    }

    #[test_id(t3stuki)]
    #[test]
    fn excludes_empty_transcripts() {
        let root = testkit::TempDir::new("archivist-live");
        let projects = root.path().join("projects");
        touch(&projects.join("proj-a").join("sess1.jsonl"), "");
        let run = root.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let live = live_transcripts(&projects, &run, 999_999, 1_000_000);
        assert!(live.is_empty());
    }

    #[test_id(tytzmtg)]
    #[test]
    fn is_live_needs_content_and_a_recent_write() {
        let root = testkit::TempDir::new("archivist-live");
        let f = root.join("s.jsonl");
        std::fs::write(&f, "").unwrap();
        let mt = mtime_secs(&f).unwrap();
        assert!(!is_live(&f, 10, mt), "empty is not live");
        std::fs::write(&f, "{}").unwrap();
        let mt = mtime_secs(&f).unwrap();
        assert!(is_live(&f, 10, mt + 5));
        assert!(!is_live(&f, 10, mt + 1000));
        assert!(!is_live(&root.join("absent.jsonl"), 10, mt));
    }

    #[test_id(t06kajf)]
    #[test]
    fn excludes_transcripts_older_than_idle() {
        let root = testkit::TempDir::new("archivist-live");
        let projects = root.path().join("projects");
        let f = projects.join("proj-a").join("sess1.jsonl");
        touch(&f, "hello");
        let mt = mtime_secs(&f).unwrap();
        let run = root.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let live = live_transcripts(&projects, &run, 10, mt + 1000);
        assert!(live.is_empty(), "a transcript 1000s stale with a 10s idle window must be excluded");
    }

    #[test_id(topx8ee)]
    #[test]
    fn includes_a_fresh_nonempty_transcript() {
        let root = testkit::TempDir::new("archivist-live");
        let projects = root.path().join("projects");
        let f = projects.join("proj-a").join("sess1.jsonl");
        touch(&f, "hello");
        let mt = mtime_secs(&f).unwrap();
        let run = root.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let live = live_transcripts(&projects, &run, 10_000, mt);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].0, "sess1");
    }

    #[test_id(t9jx3gm)]
    #[test]
    fn excludes_the_harness_own_project_directory() {
        let root = testkit::TempDir::new("archivist-live");
        let run = root.path().join("run-dir");
        std::fs::create_dir_all(&run).unwrap();
        let run_slug = slug(&run.to_string_lossy());
        let projects = root.path().join("projects");
        let ours_dir = projects.join(format!("{run_slug}-cwd"));
        touch(&ours_dir.join("sess-ours.jsonl"), "hello");
        touch(&projects.join("other-proj").join("sess-theirs.jsonl"), "hello");
        let now = mtime_secs(&projects.join("other-proj").join("sess-theirs.jsonl")).unwrap();
        let live = live_transcripts(&projects, &run, 10_000, now);
        let sids: Vec<&str> = live.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(sids, vec!["sess-theirs"]);
    }

    #[test_id(tamghw1)]
    #[test]
    fn newest_transcript_picks_the_most_recently_modified() {
        let root = testkit::TempDir::new("archivist-newest");
        let projects = root.path().join("projects");
        touch(&projects.join("p").join("old.jsonl"), "x");
        let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::open(projects.join("p").join("old.jsonl")).unwrap().set_modified(aged).unwrap();
        touch(&projects.join("p").join("new.jsonl"), "y");
        let (sid, _) = newest_transcript(&projects).unwrap();
        assert_eq!(sid, "new");
    }

    #[test_id(tttpsr9)]
    #[test]
    fn newest_transcript_skips_empty_files() {
        let root = testkit::TempDir::new("archivist-newest");
        let projects = root.path().join("projects");
        touch(&projects.join("p").join("empty.jsonl"), "");
        touch(&projects.join("p").join("real.jsonl"), "x");
        let (sid, _) = newest_transcript(&projects).unwrap();
        assert_eq!(sid, "real");
    }

    #[test_id(t13pwv0)]
    #[test]
    fn the_first_live_transcript_stops_being_live_at_its_write_plus_the_idle_window() {
        let root = testkit::TempDir::new("archivist-idle");
        let projects = root.path().join("projects");
        let (older, newer) = (projects.join("p").join("a.jsonl"), projects.join("p").join("b.jsonl"));
        touch(&older, "{}");
        touch(&newer, "{}");
        let at = |f: &Path, secs: u64| std::fs::File::options().write(true).open(f).unwrap().set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
        at(&older, 1_000);
        at(&newer, 1_500);
        let run = root.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        assert_eq!(idle_ends_at(&projects, &run, 600, 1_200), Some(1_600), "both are live and the older goes first");
        assert_eq!(idle_ends_at(&projects, &run, 600, 1_700), Some(2_100), "the older has gone idle already");
        assert_eq!(idle_ends_at(&projects, &run, 600, 3_000), None, "none is live, so none is ending");
    }
}

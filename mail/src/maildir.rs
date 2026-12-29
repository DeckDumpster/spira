//! Maildir mechanics: the directory layout (`tmp/`, `new/`, `cur/`), atomic delivery
//! (mute-aware, sp-9hwim), message-id minting, and the unread/flag rules `list`, `count`,
//! `done` and `tidy` all share. Every function here does one filesystem
//! operation; the commands in `cmds.rs` compose them.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::env::Env;

/// `_mailbox_valid`: a mailbox name must be non-empty and not look like an option that
/// landed in the mailbox slot by a caller's typo (`mail.sh list --unread` silently creating
/// and reporting on a mailbox literally named "--unread").
pub fn mailbox_valid(mailbox: &str) -> Result<(), String> {
    if mailbox.is_empty() {
        return Err("mailbox required".to_string());
    }
    if mailbox.starts_with('-') {
        return Err(format!(
            "{mailbox}: looks like an option in the mailbox slot, not a mailbox name — refusing"
        ));
    }
    Ok(())
}

pub fn mail_dir(env: &Env, mailbox: &str) -> PathBuf {
    env.mail_root.join(mailbox)
}

/// `_mailbox_exists`: a read verb must never create the mailbox it reads — reporting zero
/// mail from a mailbox that does not exist would be indistinguishable from a real empty
/// inbox. Only `send` and the explicit `ensure` command create one (via [`mail_ensure`]).
pub fn mailbox_exists(dir: &Path) -> bool {
    dir.join("new").is_dir() && dir.join("cur").is_dir()
}

/// `_reply_mailbox`'s own directory check: just the mailbox directory's existence, not the
/// full `new/`+`cur/` [`mailbox_exists`] contract (mail.sh: `[ -d "$(_mail_dir "$localpart")" ]`).
pub fn mail_dir_exists_dir(mail_root: &Path, mailbox: &str) -> bool {
    mail_root.join(mailbox).is_dir()
}

pub fn mail_ensure(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir.join("tmp"))?;
    fs::create_dir_all(dir.join("new"))?;
    fs::create_dir_all(dir.join("cur"))?;
    Ok(())
}

/// `<secs>.<counter-salted-nanos>.<pid>` — unique per process and per call; the exact shape
/// of mail.sh's own `$(date +%s).$RANDOM.$$` is not load-bearing, only that two calls (even
/// concurrent, even in the same process) never collide (G-11).
pub fn mint_msgid() -> String {
    // The process-wide atomic counter is what actually guarantees uniqueness (even two
    // calls in the same process within the same clock tick); the nanosecond component only
    // spreads the middle field the way `$RANDOM` did, it is not load-bearing.
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}.{}.{}", now.as_secs(), n, std::process::id())
}

/// The filename a message with Message-ID `msgid` is delivered under, so that an id is found by
/// name: the local part of an `@spira` id this program minted, else a digest of any other id.
pub fn name_of_id(msgid: &str) -> String {
    let id = msgid.trim().trim_start_matches('<').trim_end_matches('>');
    match id.strip_suffix("@spira") {
        Some(local)
            if !local.trim_matches('.').is_empty()
                && local
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) =>
        {
            local.to_string()
        }
        _ => {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(id.as_bytes());
            let hex: String = digest.iter().take(20).map(|b| format!("{b:02x}")).collect();
            format!("h{hex}")
        }
    }
}

/// The message named `name` in `dir/<sub>`, with or without a flag suffix (any set of the
/// maildir flags, in sorted order): a lookup of at most 33 paths, never a listing.
pub fn find_named(dir: &Path, sub: &str, name: &str) -> Option<PathBuf> {
    let flags = ['D', 'F', 'R', 'S', 'T'];
    let plain = dir.join(sub).join(name);
    if plain.is_file() {
        return Some(plain);
    }
    (0u32..32).find_map(|set| {
        let picked: String = flags
            .iter()
            .enumerate()
            .filter(|(i, _)| set & (1 << i) != 0)
            .map(|(_, f)| *f)
            .collect();
        let path = dir.join(sub).join(format!("{name}:2,{picked}"));
        path.is_file().then_some(path)
    })
}

#[cfg(test)]
thread_local! {
    static OPENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Message files this thread has read through [`read_text`].
#[cfg(test)]
pub fn opened() -> usize {
    OPENED.with(|c| c.get())
}

/// The one way a mail verb reads a message's text, so a test can count the files opened.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    #[cfg(test)]
    OPENED.with(|c| c.set(c.get() + 1));
    fs::read_to_string(path)
}

/// Moves a written message out of `tmp/` into the mailbox proper. Muted
/// (`SPIRA_MAIL_MUTE=1/true`, sp-9hwim, design runtime-is-a-release #5) delivers straight
/// into `cur/` already flagged Seen — the message is recorded (a reader listing `cur/`
/// still finds it) but wakes nobody. Unmuted is unchanged: `new/`.
pub fn mail_deliver(dir: &Path, msgid: &str, mute: bool) -> std::io::Result<PathBuf> {
    let from = dir.join("tmp").join(msgid);
    if fs::read(&from)?.iter().all(u8::is_ascii_whitespace) {
        let _ = fs::remove_file(&from);
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "refusing to deliver an empty message",
        ));
    }
    let to = if mute {
        dir.join("cur").join(format!("{msgid}:2,S"))
    } else {
        dir.join("new").join(msgid)
    };
    fs::rename(&from, &to)?;
    Ok(to)
}

/// The single unread rule, shared by every reader: anything in `new/`, and anything in `cur/`
/// whose flags after `:2,` hold no Seen flag `S` (an IMAP sync files an unopened message so).
pub fn is_unread(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if s.contains("/new/") {
        return true;
    }
    let base = path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    match base.split_once(":2,") {
        Some((_, flags)) => !flags.contains('S'),
        None => true,
    }
}

/// A mailbox's unread messages, `new/` then `cur/`, each sorted by filename.
pub fn unread_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v = sorted_entries(&dir.join("new"));
    v.extend(sorted_entries(&dir.join("cur")));
    v.retain(|p| is_unread(p));
    v
}

pub fn mtime_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Adds `flag` to a Maildir filename's flag suffix (alphabetically sorted, mail.sh's own
/// `fold -w1 | sort | tr -d '\n'`), or `None` if the flag is already set — no rename needed.
/// Shared by `done` and `sendmail`'s `mark_replied`, both of which only ever add `R`.
pub fn add_flag(filename: &str, flag: char) -> Option<String> {
    match filename.split_once(":2,") {
        Some((base, flags)) => {
            if flags.contains(flag) {
                None
            } else {
                let mut chars: Vec<char> = flags.chars().collect();
                chars.push(flag);
                chars.sort_unstable();
                let flags: String = chars.into_iter().collect();
                Some(format!("{base}:2,{flags}"))
            }
        }
        None => Some(format!("{filename}:2,{flag}")),
    }
}

/// Moves `path` into `cur/` carrying the maildir `S` flag, so `is_unread`, `count` and
/// `tidy` agree it was read. Returns the new path.
pub fn mark_seen(dir: &Path, path: &Path) -> Result<PathBuf, String> {
    let Some(name) = path.file_name().and_then(|f| f.to_str()) else {
        return Ok(path.to_path_buf());
    };
    let new_name = add_flag(name, 'S').unwrap_or_else(|| name.to_string());
    let dest = dir.join("cur").join(new_name);
    if dest == path {
        return Ok(dest);
    }
    fs::rename(path, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// The message `msgid` where it now lies: `new/<id>`, `cur/<id>` or `cur/<id>:2,*`.
pub fn find_message(dir: &Path, msgid: &str) -> Option<PathBuf> {
    [dir.join("new").join(msgid), dir.join("cur").join(msgid)]
        .into_iter()
        .find(|c| c.is_file())
        .or_else(|| find_in_cur(dir, msgid))
}

fn find_in_cur(dir: &Path, msgid: &str) -> Option<PathBuf> {
    let prefix = format!("{msgid}:");
    sorted_entries(&dir.join("cur")).into_iter().find(|p| {
        p.file_name()
            .is_some_and(|f| f.to_string_lossy().starts_with(&prefix))
    })
}

/// [`mark_seen`] on the message `msgid`; `None` when the mailbox does not hold it.
pub fn mark_seen_by_id(dir: &Path, id: &str) -> Result<Option<PathBuf>, String> {
    find_message(dir, id)
        .map(|path| mark_seen(dir, &path))
        .transpose()
}

/// The mailboxes registered in `readers` (`SPIRA_MAIL_READERS`: `<mailbox>=<wake command>`, one
/// per line, `#` comments), each with its trimmed command, in the order given; the first line
/// for a mailbox wins.
pub fn reader_entries(readers: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for line in readers
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let Some((mailbox, command)) = line.split_once('=') else {
            continue;
        };
        let mailbox = mailbox.trim();
        if !mailbox.is_empty() && !out.iter().any(|(m, _)| m == mailbox) {
            out.push((mailbox.to_string(), command.trim().to_string()));
        }
    }
    out
}

/// The names of [`reader_entries`].
pub fn reader_mailboxes(readers: &str) -> Vec<String> {
    reader_entries(readers)
        .into_iter()
        .map(|(mailbox, _)| mailbox)
        .collect()
}

/// The mailboxes `readers` names, each with its directory under `mail_root`.
pub fn mailboxes(readers: &str, mail_root: &Path) -> Vec<(String, PathBuf)> {
    reader_mailboxes(readers)
        .into_iter()
        .map(|m| (m.clone(), mail_root.join(m)))
        .collect()
}

/// Directory entries, sorted by filename — the ordering a bash glob (`for f in "$d"/*`)
/// produces, which `list`/`read`/`tidy`'s dedup all rely on implicitly.
pub fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t8zxju4)]
    #[test]
    fn mailbox_valid_rejects_empty_and_option_looking_names() {
        assert!(mailbox_valid("operator").is_ok());
        assert!(mailbox_valid("").is_err());
        assert!(mailbox_valid("--unread").is_err());
    }

    #[test_id(t5pnl1d)]
    #[test]
    fn ensure_creates_all_three_maildir_subdirs() {
        let d = testkit::TempDir::new("mail-ensure");
        let dir = d.path().join("operator");
        mail_ensure(&dir).unwrap();
        assert!(dir.join("tmp").is_dir());
        assert!(dir.join("new").is_dir());
        assert!(dir.join("cur").is_dir());
        assert!(mailbox_exists(&dir));
    }

    #[test_id(tavsi9y)]
    #[test]
    fn mailbox_exists_is_false_until_ensured() {
        let d = testkit::TempDir::new("mail-exists");
        assert!(!mailbox_exists(&d.path().join("nope")));
    }

    #[test_id(t5d08kl)]
    #[test]
    fn deliver_lands_in_new_when_unmuted_and_cur_seen_when_muted() {
        let d = testkit::TempDir::new("mail-deliver");
        let dir = d.path().join("box");
        mail_ensure(&dir).unwrap();
        fs::write(dir.join("tmp/one"), "msg").unwrap();
        let dest = mail_deliver(&dir, "one", false).unwrap();
        assert!(dest.starts_with(dir.join("new")));
        assert!(dest.is_file());

        fs::write(dir.join("tmp/two"), "msg").unwrap();
        let dest2 = mail_deliver(&dir, "two", true).unwrap();
        assert_eq!(dest2.file_name().unwrap().to_str().unwrap(), "two:2,S");
        assert!(dest2.starts_with(dir.join("cur")));
    }

    #[test_id(txn1w2y)]
    #[test]
    fn deliver_refuses_an_empty_message_and_leaves_nothing_in_the_mailbox() {
        let d = testkit::TempDir::new("mail-deliver-empty");
        let dir = d.path().join("box");
        mail_ensure(&dir).unwrap();
        for (id, body) in [("e0", ""), ("e1", "\n \n")] {
            fs::write(dir.join("tmp").join(id), body).unwrap();
            for mute in [false, true] {
                assert!(mail_deliver(&dir, id, mute).is_err(), "{id} mute={mute}");
            }
            assert!(!dir.join("tmp").join(id).exists());
        }
        assert!(sorted_entries(&dir.join("new")).is_empty());
        assert!(sorted_entries(&dir.join("cur")).is_empty());
    }

    #[test_id(tmgaoyt)]
    #[test]
    fn mint_msgid_is_unique_across_many_calls() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            assert!(seen.insert(mint_msgid()));
        }
    }

    #[test_id(t86gql7)]
    #[test]
    fn is_unread_rules() {
        assert!(is_unread(Path::new("m/box/new/123")));
        assert!(is_unread(Path::new("m/box/cur/123"))); // no flags at all
        assert!(is_unread(Path::new("m/box/cur/123:2,R"))); // R but no S
        assert!(!is_unread(Path::new("m/box/cur/123:2,S")));
        assert!(!is_unread(Path::new("m/box/cur/123:2,RS")));
    }

    #[test_id(t6b8zvv)]
    #[test]
    fn mark_seen_by_id_files_the_message_wherever_it_lies() {
        let d = testkit::TempDir::new("mail-seen-by-id");
        for (at, want) in [
            ("new/m", "cur/m:2,S"),
            ("cur/m", "cur/m:2,S"),
            ("cur/m:2,R", "cur/m:2,RS"),
            ("cur/m:2,S", "cur/m:2,S"),
        ] {
            let dir = d.path().join(at.replace('/', "-"));
            mail_ensure(&dir).unwrap();
            fs::write(dir.join(at), "msg").unwrap();
            assert_eq!(mark_seen_by_id(&dir, "m"), Ok(Some(dir.join(want))), "{at}");
            assert!(dir.join(want).is_file(), "{at}");
            assert_eq!(dir.join(at).exists(), at == want, "{at}");
        }
    }

    #[test_id(t4r58wx)]
    #[test]
    fn mark_seen_by_id_answers_none_for_a_message_the_mailbox_does_not_hold() {
        let d = testkit::TempDir::new("mail-seen-missing");
        let dir = d.path().join("box");
        mail_ensure(&dir).unwrap();
        fs::write(dir.join("new/other"), "msg").unwrap();
        fs::write(dir.join("new/m"), "msg").unwrap();
        assert!(
            matches!(mark_seen_by_id(&dir, "m"), Ok(Some(_))),
            "positive control"
        );
        assert_eq!(mark_seen_by_id(&dir, "gone"), Ok(None));
        assert!(dir.join("new/other").is_file());
    }

    #[test_id(t9983yl)]
    #[test]
    fn reader_mailboxes_are_the_registered_names_in_order_once_each() {
        assert_eq!(
            reader_mailboxes(
                "# readers\nconcierge=\n\nops = wake ops\nconcierge=again\nbroken\n =blank\n"
            ),
            ["concierge", "ops"]
        );
    }

    #[test_id(ty2o0gm)]
    #[test]
    fn reader_entries_pair_each_registered_name_with_its_trimmed_command() {
        let v = "# readers\nconcierge=echo wake\nbroken\nops = wake ops\nconcierge=again\nquiet=\n";
        let entries = reader_entries(v);
        assert_eq!(
            entries,
            [
                ("concierge", "echo wake"),
                ("ops", "wake ops"),
                ("quiet", "")
            ]
            .map(|(m, c)| (m.to_string(), c.to_string()))
        );
        assert_eq!(
            entries.into_iter().map(|(m, _)| m).collect::<Vec<_>>(),
            reader_mailboxes(v)
        );
    }

    #[test_id(txpr0qy)]
    #[test]
    fn add_flag_sorts_and_is_idempotent() {
        assert_eq!(add_flag("123", 'R').unwrap(), "123:2,R");
        assert_eq!(add_flag("123:2,S", 'R').unwrap(), "123:2,RS");
        assert_eq!(add_flag("123:2,R", 'R'), None);
        assert_eq!(add_flag("123:2,RS", 'R'), None);
    }
}

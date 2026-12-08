//! A repository's refs read from its ref files, starting no process. What this cannot tell it
//! says so ([`Ref::Unknown`], [`Ref::Object`], `None`) and the caller asks git.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// What reading a ref without git came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ref {
    Sha(String),
    /// No loose or packed ref by any spelling git would try.
    Absent,
    /// A loose ref naming an object that may be an annotated tag: peel it before trusting it.
    Object(String),
    /// Not tellable this way (a revision expression, an unreadable layout): ask git.
    Unknown,
}

/// A checkout's git directory, and the common one its refs live in (a linked worktree's is its parent's).
pub fn git_dirs(repo: &Path) -> Option<(PathBuf, PathBuf)> {
    let dotgit = repo.join(".git");
    let gitdir = if dotgit.is_file() {
        let text = fs::read_to_string(&dotgit).ok()?;
        let target = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
        if target.is_absolute() {
            target
        } else {
            repo.join(target)
        }
    } else {
        dotgit
    };
    let common = match fs::read_to_string(gitdir.join("commondir")) {
        Ok(rel) => {
            let rel = PathBuf::from(rel.trim());
            if rel.is_absolute() {
                rel
            } else {
                gitdir.join(rel)
            }
        }
        Err(_) => gitdir.clone(),
    };
    Some((gitdir, common))
}

/// `path` with each `..` taken against the component before it, so one directory has one spelling.
fn lexical(path: &Path) -> PathBuf {
    path.components().fold(PathBuf::new(), |mut p, c| {
        match c {
            std::path::Component::ParentDir if p.file_name().is_some() => {
                p.pop();
            }
            c => p.push(c),
        }
        p
    })
}

/// The directories whose entries are renamed over when `refname` moves: the loose ref's parent
/// under the common dir, and the common dir itself for `packed-refs`. A name outside `refs/` is
/// read as a branch or a remote-tracking ref, as [`read_ref`] spells it. The parent may not exist yet,
/// and a linked worktree's `commondir` is resolved lexically so every spelling of one directory is one path.
pub fn ref_watch_paths(root: &Path, refname: &str) -> Vec<PathBuf> {
    let Some((_, common)) = git_dirs(root) else {
        return vec![];
    };
    let common = lexical(&common);
    let spellings = if refname.starts_with("refs/") {
        vec![refname.to_string()]
    } else {
        vec![
            format!("refs/heads/{refname}"),
            format!("refs/remotes/{refname}"),
        ]
    };
    let mut paths: Vec<PathBuf> = spellings
        .iter()
        .filter_map(|r| common.join(r).parent().map(Path::to_path_buf))
        .collect();
    paths.push(common);
    paths.dedup();
    paths
}

/// Every directory a ref of `repo` can be written under: the git dir (`HEAD`), the common dir
/// (`packed-refs`) and each directory under `refs/`. What [`refs_digest`] reads, as paths to watch.
pub fn all_ref_watch_paths(repo: &Path) -> Vec<PathBuf> {
    let Some((gitdir, common)) = git_dirs(repo) else {
        return vec![];
    };
    let mut out = vec![gitdir, common.clone()];
    let mut todo = vec![common.join("refs")];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        todo.extend(
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.path()),
        );
        out.push(dir);
    }
    out.sort();
    out.dedup();
    out
}

pub fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What `name` names in the checkout at `repo`; `Unknown` when its layout is not one this reads.
pub fn read_ref_in(repo: &Path, name: &str) -> Ref {
    git_dirs(repo)
        .filter(|(_, common)| common.join("refs").is_dir())
        .map_or(Ref::Unknown, |(_, common)| read_ref(&common, name))
}

/// The commit a ref names, from its loose file or `packed-refs` (the peeled line when a tag has one).
/// A symbolic ref is followed; a loose tag is an `Object`, since the file may name a tag object.
pub fn read_ref(common: &Path, name: &str) -> Ref {
    read_ref_at(common, name, 0)
}

const SYMREF_DEPTH: usize = 5;

fn read_ref_at(common: &Path, name: &str, depth: usize) -> Ref {
    let packed = fs::read_to_string(common.join("packed-refs")).unwrap_or_default();
    let spellings = [
        format!("refs/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
        format!("refs/tags/{name}"),
    ];
    for candidate in spellings.iter().chain(std::iter::once(&name.to_string())) {
        if candidate.starts_with("refs/") {
            if let Ok(text) = fs::read_to_string(common.join(candidate)) {
                let sha = text.trim();
                if let Some(target) = sha.strip_prefix("ref:") {
                    return if depth < SYMREF_DEPTH {
                        read_ref_at(common, target.trim(), depth + 1)
                    } else {
                        Ref::Unknown
                    };
                }
                return match (is_sha(sha), candidate.starts_with("refs/tags/")) {
                    (true, false) => Ref::Sha(sha.to_string()),
                    (true, true) => Ref::Object(sha.to_string()),
                    _ => Ref::Unknown,
                };
            }
        }
        let mut lines = packed.lines().peekable();
        while let Some(l) = lines.next() {
            if let Some((sha, _)) = l
                .split_once(' ')
                .filter(|(sha, r)| r == candidate && is_sha(sha))
            {
                let peeled = lines
                    .peek()
                    .and_then(|n| n.strip_prefix('^'))
                    .filter(|p| is_sha(p));
                return Ref::Sha(peeled.unwrap_or(sha).to_string());
            }
        }
    }
    if name.starts_with("refs/")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
    {
        return Ref::Unknown;
    }
    Ref::Absent
}

/// The branches under `prefix` (a `refs/heads/` path such as `refs/heads/spira/`) as `(name
/// under refs/heads/, sha)` in name order, a loose ref over a packed one. `None` when the
/// prefix or the layout is not one this reads, or any ref under it is not a plain sha: git
/// answers then, so a symbolic ref or a half-written file is never guessed at.
pub fn branch_tips(repo: &Path, prefix: &str) -> Option<Vec<(String, String)>> {
    tips_under(repo, "refs/heads/", prefix)
}

/// Whether any branch is named under `<namespace><under>` (`refs/remotes/origin/` and `spira/`);
/// `None` as [`branch_tips`].
pub fn has_branch_under(repo: &Path, namespace: &str, under: &str) -> Option<bool> {
    Some(!tips_under(repo, namespace, &format!("{namespace}{under}"))?.is_empty())
}

fn tips_under(repo: &Path, namespace: &str, prefix: &str) -> Option<Vec<(String, String)>> {
    let under = prefix.strip_prefix(namespace)?;
    let (_, common) = git_dirs(repo)?;
    if !common.join("refs").is_dir() {
        return None;
    }
    let ns_dir = namespace.trim_end_matches('/');
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(packed) = fs::read_to_string(common.join("packed-refs")) {
        for l in packed.lines().filter(|l| !l.starts_with(['#', '^'])) {
            if let Some((sha, name)) = l
                .split_once(' ')
                .and_then(|(sha, r)| Some((sha, r.strip_prefix(namespace)?)))
                .filter(|(_, n)| n.starts_with(under))
            {
                is_sha(sha).then(|| out.insert(name.to_string(), sha.to_string()))?;
            }
        }
    }
    let (dir, rest) = under.rsplit_once('/').map_or(("", under), |(d, r)| (d, r));
    let dir_path = if dir.is_empty() {
        common.join(ns_dir)
    } else {
        common.join(ns_dir).join(dir)
    };
    let stem = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    walk(&dir_path, &stem, &format!("{stem}{rest}"), &mut out)?;
    Some(out.into_iter().collect())
}

/// The `refs/heads/spira/*` tips by bead id (the name without `spira/`); `None` as [`branch_tips`].
pub fn spira_tips(repo: &Path) -> Option<BTreeMap<String, String>> {
    Some(
        branch_tips(repo, "refs/heads/spira/")?
            .into_iter()
            .filter_map(|(name, sha)| Some((name.strip_prefix("spira/")?.to_string(), sha)))
            .collect(),
    )
}

/// The commit `HEAD` names in the checkout at `repo`, symbolic or detached; `None` when the files do not say.
pub fn head_sha(repo: &Path) -> Option<String> {
    let (gitdir, common) = git_dirs(repo)?;
    let head = fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref:") {
        Some(target) => match read_ref(&common, target.trim()) {
            Ref::Sha(sha) => Some(sha),
            _ => None,
        },
        None => is_sha(head).then(|| head.to_string()),
    }
}

/// The branch checked out at `repo`, or `HEAD` when detached; `None` when the files do not say.
pub fn head_branch(repo: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dirs(repo)?.0.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => Some(branch.to_string()),
        None if is_sha(head) => Some("HEAD".into()),
        None => None,
    }
}

/// The commit a ref names when the ref files say so outright; `None` when git must be asked.
pub fn sha_of(repo: &Path, name: &str) -> Option<String> {
    match read_ref_in(repo, name) {
        Ref::Sha(sha) => Some(sha),
        _ => None,
    }
}

/// The stamps of the config files [`remotes`] reads, moved by any write to either.
pub fn config_stamp(repo: &Path) -> Option<String> {
    let (gitdir, common) = git_dirs(repo)?;
    let of = |p: PathBuf| match fs::metadata(&p) {
        Ok(m) => {
            let (s, _) = Stamp::of(&m);
            Some(format!("{}:{}:{:?}:{:?}", s.ino, s.len, s.mtime, s.ctime))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("-".into()),
        Err(_) => None,
    };
    Some(format!(
        "{}|{}",
        of(common.join("config"))?,
        of(gitdir.join("config.worktree"))?
    ))
}

/// The `[remote "…"]` names in the common dir's `config` and, under `extensions.worktreeConfig`,
/// in this checkout's own `config.worktree` (which may be missing); `None` when either cannot be
/// read or pulls in another by `include`, which this does not follow: git answers then.
pub fn remotes(repo: &Path) -> Option<Vec<String>> {
    let (gitdir, common) = git_dirs(repo)?;
    let shared = fs::read_to_string(common.join("config")).ok()?;
    let mut names = remote_sections(&shared)?;
    if shared.to_ascii_lowercase().contains("worktreeconfig") {
        match fs::read_to_string(gitdir.join("config.worktree")) {
            Ok(own) => names.extend(remote_sections(&own)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    names.sort();
    names.dedup();
    Some(names)
}

fn remote_sections(config: &str) -> Option<Vec<String>> {
    let mut names = vec![];
    for line in config.lines().map(str::trim).filter(|l| l.starts_with('[')) {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("[include") || lower.starts_with("[remote.") {
            return None;
        }
        if lower.starts_with("[remote ") {
            if line.contains('\\') {
                return None;
            }
            let start = line.find('"')? + 1;
            let end = line.rfind('"').filter(|e| *e >= start)?;
            names.push(line[start..end].to_string());
        }
    }
    Some(names)
}

/// `owner/name` of a GitHub remote URL (scp-style, `https://` or `ssh://`), `.git` dropped.
pub fn github_slug(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = [
        "git@github.com:",
        "https://github.com/",
        "http://github.com/",
        "ssh://git@github.com/",
        "git://github.com/",
    ]
    .iter()
    .find_map(|p| url.strip_prefix(p))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || owner.is_empty() || name.is_empty() {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

/// The GitHub slug of the checkout's `origin`, else of its first remote: from the ref files,
/// and from git where they cannot say.
pub fn forge_slug_of_checkout(repo: &Path) -> Option<String> {
    fn preferred<'a>(mut names: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
        names
            .clone()
            .find(|r| *r == "origin")
            .or_else(|| names.next())
    }
    if let Some(names) = remotes(repo) {
        let remote = preferred(names.iter().map(String::as_str))?;
        if let Some(url) = remote_url(repo, remote) {
            return github_slug(&url);
        }
    }
    let ask = |args: &[&str]| {
        let out = crate::bounded::bounded_for("git", "5")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    };
    let names = ask(&["remote"])?;
    let remote = preferred(names.lines())?;
    github_slug(&ask(&["remote", "get-url", remote])?)
}

/// The remote's `url` from the common dir's `config`; `None` when the file cannot be read, the
/// remote has no `url` there, or `include`, `insteadOf` or a per-worktree config could change what git answers.
pub fn remote_url(repo: &Path, remote: &str) -> Option<String> {
    let (_, common) = git_dirs(repo)?;
    let text = fs::read_to_string(common.join("config")).ok()?;
    let lower = text.to_ascii_lowercase();
    if lower.contains("worktreeconfig")
        || lower.contains("insteadof")
        || lower
            .lines()
            .map(str::trim)
            .any(|l| l.starts_with("[include"))
    {
        return None;
    }
    let header = format!("[remote \"{remote}\"]");
    let mut inside = false;
    let mut url = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line.eq_ignore_ascii_case(&header) || line == header;
            continue;
        }
        if inside {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case("url") {
                    if url.is_some() || v.contains(['\\', '"']) {
                        return None;
                    }
                    url = Some(v.trim().to_string());
                }
            }
        }
    }
    url.filter(|u| !u.is_empty())
}

/// Seconds a write stays recent: two writes inside one coarse kernel timestamp leave the same mtime.
const RACY_SECS: u64 = 2;

/// A path's identity and write times; `None` fields never compare equal across a write git makes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    ino: u64,
    len: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Stamp {
    /// The stamp, and whether the write it dates is old enough that a later one must move it.
    fn of(m: &fs::Metadata) -> (Stamp, bool) {
        use std::os::unix::fs::MetadataExt;
        let settled = m.modified().is_ok_and(|t| {
            t <= std::time::SystemTime::now() - std::time::Duration::from_secs(RACY_SECS)
        });
        (
            Stamp {
                ino: m.ino(),
                len: m.len(),
                mtime: (m.mtime(), m.mtime_nsec()),
                ctime: (m.ctime(), m.ctime_nsec()),
            },
            settled,
        )
    }
}

type Listing = std::sync::Arc<Vec<(std::ffi::OsString, fs::FileType)>>;

/// `dir`'s entries in name order, opening it only when `m`, its metadata, moved since a settled
/// listing: an unmoved directory costs the caller's one stat.
fn listing(dir: &Path, m: &fs::Metadata) -> std::io::Result<Listing> {
    static HELD: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, (Stamp, Listing)>>,
    > = std::sync::OnceLock::new();
    let held = HELD.get_or_init(Default::default);
    let (stamp, settled) = Stamp::of(m);
    if let Some((_, l)) = held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(dir)
        .filter(|(s, _)| *s == stamp)
    {
        return Ok(l.clone());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?
        .map(|e| e.and_then(|e| Ok((e.file_name(), e.file_type()?))))
        .collect::<Result<_, _>>()?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let l: Listing = std::sync::Arc::new(entries);
    let mut held = held.lock().unwrap_or_else(|e| e.into_inner());
    match settled {
        true => held.insert(dir.to_path_buf(), (stamp, l.clone())),
        false => held.remove(dir),
    };
    Ok(l)
}

/// A digest of every ref the checkout has: the metadata of `packed-refs`, `HEAD` and each directory
/// under `refs/`, and each entry's name. What changed within [`RACY_SECS`] is also read, so an
/// untouched checkout opens neither a ref file nor a ref directory. It moves when git moves any ref, and may move
/// once more as a recent write settles; `None` when what must be read cannot be.
pub fn refs_digest(repo: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    use std::io::ErrorKind::NotFound;
    use std::os::unix::fs::MetadataExt;
    let settled = std::time::SystemTime::now() - std::time::Duration::from_secs(RACY_SECS);
    let (gitdir, common) = git_dirs(repo)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    fn content(file: &Path, h: &mut impl Hasher) -> Option<()> {
        match fs::read(file) {
            Ok(b) => b.hash(h),
            Err(e) if e.kind() == NotFound => 0u8.hash(h),
            Err(_) => return None,
        }
        Some(())
    }
    for file in [common.join("packed-refs"), gitdir.join("HEAD")] {
        match fs::metadata(&file) {
            // git replaces both by rename, so the inode moves even when length and mtime do not.
            Ok(m) => {
                (m.ino(), m.len(), m.mtime(), m.mtime_nsec()).hash(&mut h);
                if m.modified().ok()? > settled {
                    content(&file, &mut h)?;
                }
            }
            Err(e) if e.kind() == NotFound => 0u8.hash(&mut h),
            Err(_) => return None,
        }
    }
    fn loose(
        root: &Path,
        dir: &Path,
        settled: std::time::SystemTime,
        h: &mut std::collections::hash_map::DefaultHasher,
    ) -> Option<()> {
        // Stat before listing: a write landing in between moves the next digest.
        let m = fs::metadata(dir).ok()?;
        (dir.strip_prefix(root).ok()?, m.mtime(), m.mtime_nsec()).hash(h);
        let recent = m.modified().ok()? > settled;
        for (name, kind) in listing(dir, &m).ok()?.iter() {
            name.hash(h);
            let path = dir.join(name);
            if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
                loose(root, &path, settled, h)?;
            } else if recent || kind.is_symlink() {
                // A symlink's target can change without touching this directory.
                content(&path, h)?;
            }
        }
        Some(())
    }
    let refs = common.join("refs");
    loose(&refs, &refs, settled, &mut h)?;
    Some(h.finish())
}

/// The registration files read so far, by common dir then path, each under the stamp it was read at.
type Registrations =
    std::collections::HashMap<PathBuf, std::collections::HashMap<PathBuf, (Stamp, Vec<u8>)>>;

/// A digest of every worktree registration: each name under `worktrees/` in the common dir with its
/// `gitdir`, `HEAD` and `locked` files, by content. A file is opened only when its stamp moved since
/// a settled read, so unmoved registrations cost stats alone. `None` when any of it cannot be read.
pub fn registrations_digest(repo: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    use std::io::ErrorKind::NotFound;
    static HELD: std::sync::OnceLock<std::sync::Mutex<Registrations>> = std::sync::OnceLock::new();
    let held = HELD.get_or_init(Default::default);
    let dir = git_dirs(repo)?.1.join("worktrees");
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let entries = match fs::metadata(&dir) {
        Ok(m) => listing(&dir, &m).ok()?,
        Err(e) if e.kind() == NotFound => Default::default(),
        Err(_) => return None,
    };
    let before = held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&dir)
        .cloned()
        .unwrap_or_default();
    let mut now = std::collections::HashMap::new();
    for (name, _) in entries.iter() {
        name.hash(&mut h);
        for file in ["gitdir", "HEAD", "locked"] {
            let path = dir.join(name).join(file);
            let (stamp, settled) = match fs::metadata(&path) {
                Ok(m) => Stamp::of(&m),
                Err(e) if e.kind() == NotFound => {
                    None::<Vec<u8>>.hash(&mut h);
                    continue;
                }
                Err(_) => return None,
            };
            if let Some((_, bytes)) = before.get(&path).filter(|(s, _)| *s == stamp) {
                Some(bytes).hash(&mut h);
                now.insert(path, (stamp, bytes.clone()));
                continue;
            }
            match fs::read(&path) {
                Ok(bytes) => {
                    Some(&bytes).hash(&mut h);
                    if settled {
                        now.insert(path, (stamp, bytes));
                    }
                }
                Err(e) if e.kind() == NotFound => None::<Vec<u8>>.hash(&mut h),
                Err(_) => return None,
            }
        }
    }
    held.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(dir, now);
    Some(h.finish())
}

/// The checkout whose refs and registrations a linked worktree at `path` shares; `path` itself
/// when its common dir is not a `.git` directory.
pub fn owning_checkout(path: &Path) -> PathBuf {
    let owner = git_dirs(path)
        .map(|(_, common)| lexical(&common))
        .filter(|c| c.file_name().is_some_and(|n| n == ".git"));
    owner
        .and_then(|c| c.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
}

/// A digest of what every ref says: `packed-refs`, `HEAD` and each ref file under `refs/`, by name
/// and content. A fetch that moves nothing still rewrites directory mtimes, which [`refs_digest`]
/// sees and this does not. The files are read only when [`refs_digest`] has moved.
pub fn ref_values_digest(repo: &Path) -> Option<u64> {
    let moved = refs_digest(repo)?.to_string();
    held(repo, "ref values", &moved, || {
        read_ref_values(repo).ok_or_else(String::new)
    })
    .ok()
}

fn read_ref_values(repo: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let (gitdir, common) = git_dirs(repo)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for file in [common.join("packed-refs"), gitdir.join("HEAD")] {
        match fs::read(&file) {
            Ok(b) => Some(b).hash(&mut h),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None::<Vec<u8>>.hash(&mut h),
            Err(_) => return None,
        }
    }
    fn loose(dir: &Path, h: &mut std::collections::hash_map::DefaultHasher) -> Option<()> {
        let mut entries: Vec<_> = fs::read_dir(dir).ok()?.collect::<Result<_, _>>().ok()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries
            .iter()
            .filter(|e| !e.file_name().to_string_lossy().ends_with(".lock"))
        {
            if e.path().is_dir() {
                // An empty directory names no ref.
                loose(&e.path(), h)?;
            } else {
                e.path().hash(h);
                fs::read(e.path()).ok()?.hash(h);
            }
        }
        Some(())
    }
    loose(&common.join("refs"), &mut h)?;
    Some(h.finish())
}

/// What git's repository-wide reads (refs, ancestry, `worktree list`) depend on:
/// [`ref_values_digest`] and [`registrations_digest`].
pub fn repository_key(repo: &Path) -> Option<String> {
    Some(format!(
        "{:x}:{:x}",
        ref_values_digest(repo)?,
        registrations_digest(repo)?
    ))
}

/// A digest of what `git status` reads: every ref, the index's and `info/exclude`'s size and mtime, and the
/// path, size and mtime of every file outside `.git`. `None` when any of it cannot be read.
pub fn worktree_digest(repo: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    use std::time::UNIX_EPOCH;
    let (gitdir, common) = git_dirs(repo)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    refs_digest(repo)?.hash(&mut h);
    let stamp = |p: &Path, h: &mut std::collections::hash_map::DefaultHasher| -> Option<()> {
        match fs::symlink_metadata(p) {
            Ok(m) => (
                m.len(),
                std::os::unix::fs::PermissionsExt::mode(&m.permissions()),
                m.modified()
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()?
                    .as_nanos(),
            )
                .hash(h),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0u8.hash(h),
            Err(_) => return None,
        }
        Some(())
    };
    stamp(&gitdir.join("index"), &mut h)?;
    stamp(&common.join("info/exclude"), &mut h)?;
    fn walk(
        dir: &Path,
        h: &mut std::collections::hash_map::DefaultHasher,
        stamp: &dyn Fn(&Path, &mut std::collections::hash_map::DefaultHasher) -> Option<()>,
    ) -> Option<()> {
        let mut entries: Vec<_> = fs::read_dir(dir).ok()?.collect::<Result<_, _>>().ok()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries.iter().filter(|e| e.file_name() != ".git") {
            e.file_name().hash(h);
            stamp(&e.path(), h)?;
            if e.file_type().ok()?.is_dir() {
                walk(&e.path(), h, stamp)?;
            }
        }
        Some(())
    }
    walk(repo, &mut h, &stamp)?;
    Some(h.finish())
}

/// The commit both refs name when the ref files say they name the same one: nothing separates
/// them, so there is nothing to fetch against or measure.
pub fn same_tip(repo: &Path, a: &str, b: &str) -> Option<String> {
    let tip = |name: &str| {
        if name == "HEAD" {
            head_sha(repo)
        } else {
            sha_of(repo, name)
        }
    };
    let (a, b) = (tip(a)?, tip(b)?);
    (a == b).then_some(a)
}

type Held = (String, Box<dyn std::any::Any + Send>);

fn holds() -> &'static std::sync::Mutex<std::collections::HashMap<(PathBuf, String), Held>> {
    static HOLDS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(PathBuf, String), Held>>,
    > = std::sync::OnceLock::new();
    HOLDS.get_or_init(Default::default)
}

/// The answer to `question` about `repo`, held process-wide under `key`, the shas it depends on:
/// `read` runs only when `key` differs from the one held, and a failed read is not held. One entry
/// per (repo, question), so a moved key replaces the entry.
pub fn held<T: Clone + Send + 'static>(
    repo: &Path,
    question: &str,
    key: &str,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let id = (repo.to_path_buf(), question.to_string());
    let hit = holds()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .filter(|(k, _)| k == key)
        .and_then(|(_, v)| v.downcast_ref::<T>().cloned());
    if let Some(v) = hit {
        return Ok(v);
    }
    let v = read()?;
    holds()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, (key.to_string(), Box::new(v.clone())));
    Ok(v)
}

pub const REGISTRY_FILE: &str = "test-registry.sqlite";

fn file_stamp(path: &Path, empty_is_absent: bool) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    match fs::metadata(path) {
        Ok(m) if empty_is_absent && m.len() == 0 => Some("-".into()),
        Ok(m) => Some(format!("{}.{}:{}", m.mtime(), m.mtime_nsec(), m.len())),
        Err(e) if empty_is_absent && e.kind() == std::io::ErrorKind::NotFound => Some("-".into()),
        Err(_) => None,
    }
}

fn registry_key(file: &Path) -> Option<String> {
    let mut wal = file.as_os_str().to_os_string();
    wal.push("-wal");
    Some(format!(
        "{}|{}",
        file_stamp(file, false)?,
        file_stamp(Path::new(&wal), true)?
    ))
}

/// The answer to `question` about the test registry's rows, held while the (mtime, length) of its
/// file and `-wal` are unchanged; an empty or missing `-wal` is one state. A file that cannot be
/// located or stat'd is asked each time.
pub fn held_registry<T: Clone + Send + 'static>(
    question: &str,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let file = match crate::process::cfg("SPIRA_TEST_REGISTRY_PATH") {
        Ok(p) if !p.trim().is_empty() => Some(PathBuf::from(p)),
        Ok(_) => crate::resolve::run_dir_for_process()
            .ok()
            .map(|d| d.join(REGISTRY_FILE)),
        Err(_) => None,
    };
    match file
        .as_deref()
        .and_then(|f| registry_key(f).map(|k| (f, k)))
    {
        Some((f, key)) => held(f, question, &key, read),
        None => read(),
    }
}

fn walk(dir: &Path, stem: &str, want: &str, out: &mut BTreeMap<String, String>) -> Option<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    for e in entries {
        let e = e.ok()?;
        let name = format!("{stem}{}", e.file_name().to_str()?);
        if name.ends_with(".lock")
            || !(name.starts_with(want) || want.starts_with(&format!("{name}/")))
        {
            continue;
        }
        if e.path().is_dir() {
            walk(&e.path(), &format!("{name}/"), want, out)?;
        } else if name.starts_with(want) {
            let text = fs::read_to_string(e.path()).ok()?;
            is_sha(text.trim()).then(|| out.insert(name, text.trim().to_string()))?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    #[test_id(takk0tz)]
    #[test]
    fn a_registration_changed_after_it_settled_moves_the_repository_key() {
        let d = testkit::TempDir::new("registrations-settled");
        let common = d.path().join(".git");
        let a = common.join("worktrees/a");
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        fs::create_dir_all(&a).unwrap();
        fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(a.join("gitdir"), "x/a/.git\n").unwrap();
        fs::write(a.join("HEAD"), sha('a')).unwrap();
        // Read twice once settled, so the second answer comes from what was cached.
        let settled = || {
            testkit::settle_git_refs(d.path());
            let key = repository_key(d.path()).unwrap();
            assert_eq!(repository_key(d.path()).unwrap(), key);
            key
        };
        let mut before = settled();
        let mut moves = |what: &str, change: &dyn Fn()| {
            change();
            assert_ne!(repository_key(d.path()).unwrap(), before, "{what}");
            before = settled();
        };
        moves("HEAD renamed over", &|| {
            fs::write(a.join("HEAD.lock"), sha('b')).unwrap();
            fs::rename(a.join("HEAD.lock"), a.join("HEAD")).unwrap();
        });
        moves("gitdir rewritten in place", &|| {
            fs::write(a.join("gitdir"), "y/a/.git\n").unwrap()
        });
        moves("locked made", &|| fs::write(a.join("locked"), "").unwrap());
        moves("locked removed", &|| {
            fs::remove_file(a.join("locked")).unwrap()
        });
        moves("a registration added", &|| {
            fs::create_dir(common.join("worktrees/b")).unwrap();
            fs::write(common.join("worktrees/b/HEAD"), sha('c')).unwrap();
        });
        moves("a registration removed", &|| {
            fs::remove_dir_all(common.join("worktrees/b")).unwrap()
        });
    }

    #[test_id(tdi8uq7)]
    #[test]
    fn the_repository_key_moves_with_a_ref_or_a_registration_and_not_with_a_directory_rewritten_unchanged(
    ) {
        let d = testkit::TempDir::new("refs-key");
        let heads = d.join(".git/refs/heads");
        fs::create_dir_all(&heads).unwrap();
        fs::write(d.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(heads.join("main"), format!("{}\n", sha('1'))).unwrap();
        let first = repository_key(d.path()).unwrap();
        let mtimes = refs_digest(d.path()).unwrap();
        fs::write(heads.join("main.lock"), "").unwrap();
        fs::remove_file(heads.join("main.lock")).unwrap();
        fs::File::open(&heads)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(7))
            .unwrap();
        assert_ne!(
            refs_digest(d.path()).unwrap(),
            mtimes,
            "the cheap digest sees the rewrite"
        );
        assert_eq!(repository_key(d.path()).unwrap(), first);
        // git replaces a ref by rename, which is what moves the directory.
        fs::write(d.join("next"), format!("{}\n", sha('2'))).unwrap();
        fs::rename(d.join("next"), heads.join("main")).unwrap();
        let moved = repository_key(d.path()).unwrap();
        assert_ne!(moved, first);
        let registration = d.join(".git/worktrees/w");
        fs::create_dir_all(&registration).unwrap();
        fs::write(registration.join("HEAD"), format!("{}\n", sha('2'))).unwrap();
        assert_ne!(repository_key(d.path()).unwrap(), moved);
    }

    #[test_id(tmxzvci)]
    #[test]
    fn branch_tips_read_loose_and_packed_refs_and_through_a_worktrees_gitdir() {
        let d = testkit::TempDir::new("refs-tips");
        let common = d.join("main/.git");
        fs::create_dir_all(common.join("refs/heads/spira")).unwrap();
        fs::create_dir_all(common.join("refs/heads/other")).unwrap();
        fs::write(
            common.join("refs/heads/spira/sp-loose"),
            format!("{}\n", sha('1')),
        )
        .unwrap();
        fs::write(
            common.join("refs/heads/spira/sp-both"),
            format!("{}\n", sha('2')),
        )
        .unwrap();
        fs::write(common.join("refs/heads/spira/sp-stale.lock"), "").unwrap();
        fs::write(
            common.join("refs/heads/other/sp-not-ours"),
            format!("{}\n", sha('3')),
        )
        .unwrap();
        fs::write(common.join("packed-refs"), format!("# pack-refs\n{} refs/heads/spira/sp-packed\n^{}\n{} refs/heads/spira/sp-both\n{} refs/heads/main\n", sha('4'), sha('5'), sha('6'), sha('7'))).unwrap();
        let want = vec![
            ("spira/sp-both".to_string(), sha('2')),
            ("spira/sp-loose".to_string(), sha('1')),
            ("spira/sp-packed".to_string(), sha('4')),
        ];
        assert_eq!(
            branch_tips(&d.join("main"), "refs/heads/spira/"),
            Some(want.clone())
        );

        let wt_git = common.join("worktrees/w");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::create_dir_all(d.join("wt")).unwrap();
        fs::write(d.join("wt/.git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        assert_eq!(
            branch_tips(&d.join("wt"), "refs/heads/spira/"),
            Some(want),
            "a linked worktree reads the common refs"
        );
        assert_eq!(
            branch_tips(&d.join("absent"), "refs/heads/spira/"),
            None,
            "no checkout is not an empty one"
        );
        assert_eq!(
            branch_tips(&d.join("main"), "spira/"),
            None,
            "only a refs/heads/ prefix is read"
        );
    }

    #[test_id(tb1clfm)]
    #[test]
    fn a_ref_that_is_not_a_plain_sha_under_the_prefix_leaves_the_answer_to_git() {
        let d = testkit::TempDir::new("refs-tips-odd");
        let common = d.join(".git");
        fs::create_dir_all(common.join("refs/heads/spira")).unwrap();
        fs::write(
            common.join("refs/heads/spira/sp-a"),
            format!("{}\n", sha('1')),
        )
        .unwrap();
        assert!(branch_tips(d.path(), "refs/heads/spira/").is_some());
        fs::write(
            common.join("refs/heads/spira/sp-sym"),
            "ref: refs/heads/main\n",
        )
        .unwrap();
        assert_eq!(branch_tips(d.path(), "refs/heads/spira/"), None);
        assert_eq!(
            branch_tips(d.path(), "refs/heads/other/"),
            Some(vec![]),
            "a symbolic ref outside the prefix is not read"
        );
    }

    #[test_id(tnw9ydo)]
    #[test]
    fn a_tip_rewritten_between_two_reads_is_seen_on_the_second() {
        let d = testkit::TempDir::new("refs-rewrite");
        let common = d.join(".git");
        fs::create_dir_all(common.join("refs/heads/spira")).unwrap();
        let f = common.join("refs/heads/spira/sp-a");
        fs::write(&f, format!("{}\n", sha('1'))).unwrap();
        assert_eq!(
            branch_tips(d.path(), "refs/heads/spira/").unwrap()[0].1,
            sha('1')
        );
        assert_eq!(read_ref_in(d.path(), "spira/sp-a"), Ref::Sha(sha('1')));
        fs::write(&f, format!("{}\n", sha('2'))).unwrap();
        assert_eq!(
            branch_tips(d.path(), "refs/heads/spira/").unwrap()[0].1,
            sha('2')
        );
        assert_eq!(read_ref_in(d.path(), "spira/sp-a"), Ref::Sha(sha('2')));
    }

    #[test_id(twl7wmn)]
    #[test]
    fn a_prefix_without_a_closing_slash_or_with_nested_directories_matches_by_name() {
        let d = testkit::TempDir::new("refs-tips-prefix");
        let common = d.join(".git");
        fs::create_dir_all(common.join("refs/heads/a/b")).unwrap();
        fs::create_dir_all(common.join("refs/heads/a/c")).unwrap();
        fs::write(common.join("refs/heads/a/b/x"), format!("{}\n", sha('1'))).unwrap();
        fs::write(common.join("refs/heads/a/c/y"), format!("{}\n", sha('2'))).unwrap();
        fs::write(common.join("refs/heads/a/bz"), format!("{}\n", sha('3'))).unwrap();
        fs::write(
            common.join("packed-refs"),
            format!("{} refs/heads/a/b/p\n", sha('4')),
        )
        .unwrap();
        let names = |p: &str| {
            branch_tips(d.path(), p)
                .unwrap()
                .into_iter()
                .map(|(n, _)| n)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("refs/heads/a/b/"), ["a/b/p", "a/b/x"]);
        assert_eq!(
            names("refs/heads/a/b"),
            ["a/b/p", "a/b/x", "a/bz"],
            "a prefix is by name, not by directory"
        );
        assert_eq!(names("refs/heads/"), ["a/b/p", "a/b/x", "a/bz", "a/c/y"]);
    }

    #[test_id(tc6clhu)]
    #[test]
    fn a_ref_is_its_loose_file_else_its_packed_line_and_a_loose_tag_is_not_trusted() {
        let d = testkit::TempDir::new("host-refs");
        let git = d.join(".git");
        fs::create_dir_all(git.join("refs/heads/local")).unwrap();
        fs::create_dir_all(git.join("refs/tags")).unwrap();
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        fs::write(git.join("refs/heads/local/main"), format!("{a}\n")).unwrap();
        fs::write(git.join("refs/tags/loose"), format!("{b}\n")).unwrap();
        fs::write(
            git.join("packed-refs"),
            format!("# pack-refs\n{b} refs/heads/packed\n{a} refs/tags/r-1\n^{c}\n"),
        )
        .unwrap();
        let sha = |n: &str| read_ref_in(d.path(), n);
        assert_eq!(sha("local/main"), Ref::Sha(a.clone()));
        assert_eq!(sha("refs/heads/local/main"), Ref::Sha(a));
        assert_eq!(sha("packed"), Ref::Sha(b.clone()));
        assert_eq!(
            sha("r-1"),
            Ref::Sha(c),
            "a packed tag answers with the commit it peels to"
        );
        assert_eq!(
            sha("loose"),
            Ref::Object(b),
            "a loose tag may be the tag object, so it is peeled before it is trusted"
        );
        assert_eq!(
            sha("nonesuch"),
            Ref::Absent,
            "no spelling git would try names it"
        );
        assert_eq!(
            sha("HEAD~1"),
            Ref::Unknown,
            "a revision expression is git's to read"
        );
        assert_eq!(read_ref_in(&d.join("elsewhere"), "x"), Ref::Unknown);
    }

    #[test_id(tvvo0lj)]
    #[test]
    fn a_loose_tag_is_an_object_to_peel_and_a_symbolic_ref_is_followed() {
        let d = testkit::TempDir::new("host-symref");
        let git = d.join(".git");
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::create_dir_all(git.join("refs/remotes/origin")).unwrap();
        fs::create_dir_all(git.join("refs/tags")).unwrap();
        let a = "a".repeat(40);
        fs::write(git.join("refs/heads/main"), format!("{a}\n")).unwrap();
        fs::write(
            git.join("refs/remotes/origin/HEAD"),
            "ref: refs/heads/main\n",
        )
        .unwrap();
        fs::write(git.join("refs/heads/loop"), "ref: refs/heads/loop\n").unwrap();
        fs::write(git.join("refs/tags/loose"), format!("{a}\n")).unwrap();
        assert_eq!(read_ref(&git, "origin/HEAD"), Ref::Sha(a.clone()));
        assert_eq!(read_ref(&git, "loose"), Ref::Object(a));
        assert_eq!(
            read_ref(&git, "loop"),
            Ref::Unknown,
            "a symbolic cycle is git's to name"
        );
    }

    #[test_id(tom6h2s)]
    #[test]
    fn remotes_are_the_configs_remote_sections_and_an_include_leaves_it_to_git() {
        let d = testkit::TempDir::new("refs-remotes");
        let git = d.join(".git");
        fs::create_dir_all(&git).unwrap();
        assert_eq!(remotes(d.path()), None, "no config file is git's to answer");
        fs::write(
            git.join("config"),
            "[core]\n\tbare = false\n[branch \"main\"]\n\tremote = origin\n",
        )
        .unwrap();
        assert_eq!(remotes(d.path()), Some(vec![]));
        fs::write(
            git.join("config"),
            "[remote \"origin\"]\n\turl = x\n[core]\n[remote \"up stream\"]\n\turl = y\n",
        )
        .unwrap();
        assert_eq!(
            remotes(d.path()),
            Some(vec!["origin".to_string(), "up stream".to_string()])
        );
        fs::write(
            git.join("config"),
            "[remote \"origin\"]\n[include]\n\tpath = more\n",
        )
        .unwrap();
        assert_eq!(remotes(d.path()), None);
        fs::write(
            git.join("config"),
            "[extensions]\n\tworktreeConfig = true\n[remote \"origin\"]\n",
        )
        .unwrap();
        assert_eq!(remotes(d.path()), Some(vec!["origin".to_string()]));
    }

    #[test_id(tx1vbow)]
    #[test]
    fn a_per_worktree_config_adds_its_remotes_to_the_shared_ones_only_under_the_extension() {
        let d = testkit::TempDir::new("refs-remotes-worktree");
        let git = d.join("main/.git");
        fs::create_dir_all(&git).unwrap();
        let main = d.join("main");
        let names = |n: &[&str]| Some(n.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let extended = "[extensions]\n\tworktreeConfig = true\n[remote \"origin\"]\n";
        fs::write(git.join("config"), extended).unwrap();
        fs::write(git.join("config.worktree"), "[core]\n\thooksPath = x\n").unwrap();
        assert_eq!(remotes(&main), names(&["origin"]));
        fs::write(
            git.join("config.worktree"),
            "[remote \"wt\"]\n[remote \"origin\"]\n[remote \"a\"]\n",
        )
        .unwrap();
        assert_eq!(remotes(&main), names(&["a", "origin", "wt"]));
        fs::write(git.join("config.worktree"), "[include]\n\tpath = more\n").unwrap();
        assert_eq!(remotes(&main), None);

        let wt_git = git.join("worktrees/w");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::create_dir_all(d.join("wt")).unwrap();
        fs::write(d.join("wt/.git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        fs::write(wt_git.join("config.worktree"), "[remote \"linked\"]\n").unwrap();
        assert_eq!(
            remotes(&d.join("wt")),
            names(&["linked", "origin"]),
            "a linked worktree reads its own config.worktree"
        );

        fs::write(git.join("config"), "[remote \"origin\"]\n").unwrap();
        assert_eq!(
            remotes(&main),
            names(&["origin"]),
            "without the extension config.worktree is not read"
        );

        fs::write(git.join("config"), extended).unwrap();
        fs::remove_file(git.join("config.worktree")).unwrap();
        fs::create_dir(git.join("config.worktree")).unwrap();
        assert_eq!(
            remotes(&main),
            None,
            "a config.worktree that cannot be read is git's to answer"
        );
    }

    #[test_id(t6qv35m)]
    #[test]
    fn a_held_answer_re_reads_on_a_moved_key_and_holds_no_failure() {
        let d = testkit::TempDir::new("refs-held");
        let reads = std::cell::Cell::new(0);
        let read = |v: u32| {
            reads.set(reads.get() + 1);
            Ok::<u32, String>(v)
        };
        assert_eq!(held(d.path(), "q", "k1", || read(1)), Ok(1));
        assert_eq!(
            held(d.path(), "q", "k1", || read(2)),
            Ok(1),
            "the same key is not read again"
        );
        assert_eq!(reads.get(), 1);
        assert_eq!(
            held(d.path(), "q", "k2", || read(3)),
            Ok(3),
            "a moved key reads again"
        );
        assert_eq!(
            held(d.path(), "q", "k1", || read(4)),
            Ok(4),
            "a moved key replaces the entry"
        );
        assert_eq!(
            held(d.path(), "q", "k9", || Err::<u32, _>("boom".to_string())),
            Err("boom".to_string())
        );
        assert_eq!(
            held(d.path(), "q", "k9", || read(5)),
            Ok(5),
            "a failure is not held"
        );
        assert_eq!(
            held(d.path(), "other", "k9", || read(6)),
            Ok(6),
            "each question has its own entry"
        );
    }

    #[test_id(tge54wr)]
    #[test]
    fn head_sha_reads_a_branch_a_packed_ref_a_detached_head_and_a_linked_worktree() {
        let d = testkit::TempDir::new("head-sha");
        let git = d.join("main/.git");
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/work\n").unwrap();
        fs::write(git.join("refs/heads/work"), format!("{}\n", sha('1'))).unwrap();
        assert_eq!(head_sha(&d.join("main")), Some(sha('1')), "a branch");
        fs::remove_file(git.join("refs/heads/work")).unwrap();
        fs::write(
            git.join("packed-refs"),
            format!("# pack-refs\n{} refs/heads/work\n", sha('2')),
        )
        .unwrap();
        assert_eq!(head_sha(&d.join("main")), Some(sha('2')), "a packed branch");
        fs::write(git.join("HEAD"), format!("{}\n", sha('3'))).unwrap();
        assert_eq!(head_sha(&d.join("main")), Some(sha('3')), "a detached head");

        let wt_git = git.join("worktrees/w");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/work\n").unwrap();
        fs::create_dir_all(d.join("wt")).unwrap();
        fs::write(d.join("wt/.git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        assert_eq!(
            head_sha(&d.join("wt")),
            Some(sha('2')),
            "a linked worktree reads its own HEAD against the common refs"
        );
        assert_eq!(head_sha(&d.join("absent")), None);
        fs::write(git.join("HEAD"), "ref: refs/heads/missing\n").unwrap();
        assert_eq!(
            head_sha(&d.join("main")),
            None,
            "an unborn branch is not a sha"
        );
    }

    #[test_id(tofl2cb)]
    #[test]
    fn a_remote_url_is_read_from_its_section_and_a_rewrite_leaves_it_to_git() {
        let d = testkit::TempDir::new("refs-remote-url");
        let git = d.join(".git");
        fs::create_dir_all(&git).unwrap();
        assert_eq!(
            remote_url(d.path(), "origin"),
            None,
            "no config is git's to answer"
        );
        fs::write(
            git.join("config"),
            "[remote \"up\"]\n\turl = u\n[remote \"origin\"]\n\turl = git@h:o/r.git\n\tfetch = x\n",
        )
        .unwrap();
        assert_eq!(remote_url(d.path(), "origin"), Some("git@h:o/r.git".into()));
        assert_eq!(remote_url(d.path(), "none"), None);
        fs::write(
            git.join("config"),
            "[url \"x\"]\n\tinsteadOf = y\n[remote \"origin\"]\n\turl = y\n",
        )
        .unwrap();
        assert_eq!(remote_url(d.path(), "origin"), None);
        fs::write(
            git.join("config"),
            "[include]\n\tpath = m\n[remote \"origin\"]\n\turl = y\n",
        )
        .unwrap();
        assert_eq!(remote_url(d.path(), "origin"), None);
    }

    #[test_id(tb7dsxv)]
    #[test]
    fn the_refs_digest_moves_with_a_loose_ref_a_packed_ref_and_head_and_with_nothing_else() {
        let d = testkit::TempDir::new("refs-digest");
        let git = d.join(".git");
        fs::create_dir_all(git.join("refs/heads/spira")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("refs/heads/main"), format!("{}\n", sha('1'))).unwrap();
        let at = || refs_digest(d.path()).unwrap();
        let base = at();
        assert_eq!(at(), base, "the same refs digest the same");
        fs::write(git.join("COMMIT_EDITMSG"), "x").unwrap();
        assert_eq!(at(), base, "a file outside the refs is not a ref");
        fs::write(git.join("refs/heads/spira/sp-a"), format!("{}\n", sha('2'))).unwrap();
        let loose = at();
        assert_ne!(loose, base, "a new branch");
        fs::write(git.join("refs/heads/spira/sp-a"), format!("{}\n", sha('3'))).unwrap();
        assert_ne!(at(), loose, "a moved branch");
        let moved = at();
        fs::write(
            git.join("packed-refs"),
            format!("{} refs/heads/x\n", sha('4')),
        )
        .unwrap();
        assert_ne!(at(), moved, "a packed ref");
        let packed = at();
        fs::write(git.join("HEAD"), "ref: refs/heads/other\n").unwrap();
        assert_ne!(at(), packed, "HEAD");
        assert_eq!(refs_digest(&d.join("absent")), None);
    }

    fn set_mtime(path: &Path, to: std::time::SystemTime) {
        fs::File::open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(to))
            .unwrap();
    }

    fn mtime(path: &Path) -> std::time::SystemTime {
        fs::metadata(path).unwrap().modified().unwrap()
    }

    fn age(path: &Path, to: std::time::SystemTime) {
        if path.is_dir() {
            for e in fs::read_dir(path).unwrap() {
                age(&e.unwrap().path(), to);
            }
        }
        set_mtime(path, to);
    }

    fn aged_refs(name: &str) -> (testkit::TempDir, PathBuf) {
        let d = testkit::TempDir::new(name);
        let git = d.join(".git");
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::create_dir_all(git.join("refs/remotes/origin")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            git.join("packed-refs"),
            format!("{} refs/heads/x\n", sha('9')),
        )
        .unwrap();
        fs::write(git.join("refs/heads/main"), format!("{}\n", sha('1'))).unwrap();
        fs::write(
            git.join("refs/remotes/origin/main"),
            format!("{}\n", sha('2')),
        )
        .unwrap();
        age(
            &git,
            std::time::SystemTime::now() - std::time::Duration::from_secs(10),
        );
        (d, git)
    }

    /// As git writes a ref: the lock file, renamed onto it.
    fn update_ref(file: &Path, to: char) {
        let lock = file.with_extension("lock");
        fs::write(&lock, format!("{}\n", sha(to))).unwrap();
        fs::rename(lock, file).unwrap();
    }

    #[test_id(t9z5ep2)]
    #[test]
    fn the_refs_digest_reads_no_file_that_has_not_been_touched_lately() {
        let (d, git) = aged_refs("refs-digest-unread");
        let base = refs_digest(d.path()).unwrap();
        let overwrite_unseen = |file: &Path, content: String| {
            let dir = file.parent().unwrap();
            let (file_was, dir_was) = (mtime(file), mtime(dir));
            fs::write(file, content).unwrap();
            set_mtime(file, file_was);
            set_mtime(dir, dir_was);
        };
        overwrite_unseen(
            &git.join("refs/remotes/origin/main"),
            format!("{}\n", sha('3')),
        );
        assert_eq!(
            refs_digest(d.path()),
            Some(base),
            "a loose ref file was read"
        );
        overwrite_unseen(
            &git.join("packed-refs"),
            format!("{} refs/heads/x\n", sha('4')),
        );
        assert_eq!(refs_digest(d.path()), Some(base), "packed-refs was read");
        overwrite_unseen(&git.join("HEAD"), "ref: refs/heads/mein\n".into());
        assert_eq!(refs_digest(d.path()), Some(base), "HEAD was read");
    }

    #[test_id(ty9wznw)]
    #[test]
    fn the_refs_digest_moves_when_git_updates_or_deletes_a_ref_even_within_one_timestamp() {
        let (d, git) = aged_refs("refs-digest-git");
        let at = || refs_digest(d.path()).unwrap();
        let file = git.join("refs/remotes/origin/main");
        let dir = file.parent().unwrap();
        let base = at();
        assert_eq!(at(), base);
        update_ref(&file, '3');
        let once = at();
        assert_ne!(once, base, "an update by rename");
        let stamp = mtime(dir);
        update_ref(&file, '4');
        set_mtime(dir, stamp);
        assert_ne!(
            at(),
            once,
            "a second update under the same directory timestamp"
        );

        age(
            &git,
            std::time::SystemTime::now() - std::time::Duration::from_secs(10),
        );
        let settled = at();
        fs::remove_file(git.join("refs/heads/main")).unwrap();
        assert_ne!(at(), settled, "a deleted ref");
    }

    #[test_id(taa7eve)]
    #[test]
    fn a_recent_packed_refs_or_head_is_told_apart_by_its_content() {
        let (d, git) = aged_refs("refs-digest-recent-files");
        for name in ["packed-refs", "HEAD"] {
            let file = git.join(name);
            fs::write(&file, "aaaa").unwrap();
            let (first, stamp) = (refs_digest(d.path()).unwrap(), mtime(&file));
            fs::write(&file, "bbbb").unwrap();
            set_mtime(&file, stamp);
            assert_ne!(refs_digest(d.path()), Some(first), "{name}");
        }
    }

    #[test_id(t51jebj)]
    #[test]
    fn a_symlink_under_refs_is_followed_since_its_target_moves_without_its_directory() {
        let (d, git) = aged_refs("refs-digest-symlink");
        let (file, dir) = (d.join("outside-ref"), d.join("outside-dir"));
        fs::write(&file, format!("{}\n", sha('1'))).unwrap();
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&file, git.join("refs/heads/linked")).unwrap();
        std::os::unix::fs::symlink(&dir, git.join("refs/linked-dir")).unwrap();
        age(
            &git.join("refs/heads"),
            std::time::SystemTime::now() - std::time::Duration::from_secs(10),
        );
        let at = || refs_digest(d.path()).unwrap();
        let base = at();
        fs::write(&file, format!("{}\n", sha('2'))).unwrap();
        let moved = at();
        assert_ne!(moved, base, "a linked ref file");
        fs::write(dir.join("new"), format!("{}\n", sha('3'))).unwrap();
        assert_ne!(at(), moved, "a linked directory");
    }

    #[test_id(t76b1f4)]
    #[test]
    fn two_refs_have_a_same_tip_only_when_both_are_read_and_equal() {
        let d = testkit::TempDir::new("refs-same-tip");
        let git = d.join(".git");
        fs::create_dir_all(git.join("refs/heads/local")).unwrap();
        fs::create_dir_all(git.join("refs/remotes/origin")).unwrap();
        fs::write(git.join("refs/heads/local/main"), format!("{}\n", sha('1'))).unwrap();
        fs::write(
            git.join("refs/remotes/origin/main"),
            format!("{}\n", sha('1')),
        )
        .unwrap();
        assert_eq!(
            same_tip(d.path(), "local/main", "refs/remotes/origin/main"),
            Some(sha('1'))
        );
        fs::write(
            git.join("refs/remotes/origin/main"),
            format!("{}\n", sha('2')),
        )
        .unwrap();
        assert_eq!(
            same_tip(d.path(), "local/main", "refs/remotes/origin/main"),
            None
        );
        assert_eq!(
            same_tip(d.path(), "local/main", "refs/remotes/origin/gone"),
            None
        );
    }

    #[test_id(tyuatar)]
    #[test]
    fn the_worktree_digest_moves_with_a_new_file_an_edit_the_index_and_the_exclude_file() {
        let d = testkit::TempDir::new("refs-worktree-digest");
        let git = d.join(".git");
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::create_dir_all(git.join("info")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(d.join("a.md"), "one").unwrap();
        let at = || worktree_digest(d.path()).unwrap();
        let base = at();
        assert_eq!(at(), base);
        fs::write(git.join("COMMIT_EDITMSG"), "x").unwrap();
        assert_eq!(at(), base, "the git directory's other files are not read");
        fs::write(d.join("b.md"), "new").unwrap();
        let added = at();
        assert_ne!(added, base, "a new untracked file");
        fs::write(d.join("a.md"), "three").unwrap();
        let edited = at();
        assert_ne!(edited, added, "an edited file");
        let mode = fs::metadata(d.join("a.md")).unwrap().permissions();
        let mut exec = mode.clone();
        std::os::unix::fs::PermissionsExt::set_mode(&mut exec, 0o755);
        fs::set_permissions(d.join("a.md"), exec).unwrap();
        let chmodded = at();
        assert_ne!(chmodded, edited, "a changed executable bit");
        fs::set_permissions(d.join("a.md"), mode).unwrap();
        fs::write(git.join("index"), "i").unwrap();
        let indexed = at();
        assert_ne!(indexed, chmodded, "the index");
        fs::write(git.join("info/exclude"), "b.md\n").unwrap();
        assert_ne!(at(), indexed, "the exclude file");
        assert_eq!(worktree_digest(&d.join("absent")), None);
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn fingerprint(paths: &[PathBuf]) -> Vec<(PathBuf, String, u64)> {
        use std::os::unix::fs::MetadataExt;
        let mut seen = vec![];
        for dir in paths {
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                seen.push((
                    dir.clone(),
                    e.file_name().to_string_lossy().into_owned(),
                    e.metadata().map(|m| m.ino()).unwrap_or(0),
                ));
            }
        }
        seen.sort();
        seen
    }

    #[test_id(t1oj6p0)]
    #[test]
    fn a_ref_update_and_a_pack_refs_each_move_an_entry_in_the_ref_watch_paths_and_a_linked_worktree_names_the_common_dir(
    ) {
        let d = testkit::TempDir::new("refs-watch");
        let repo = d.join("main");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&repo, &["update-ref", "refs/heads/local/main", "HEAD"]);
        let paths = ref_watch_paths(&repo, "refs/heads/local/main");
        assert_eq!(
            paths,
            vec![repo.join(".git/refs/heads/local"), repo.join(".git")]
        );
        let before = fingerprint(&paths);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        git(&repo, &["update-ref", "refs/heads/local/main", "HEAD"]);
        let updated = fingerprint(&paths);
        assert_ne!(
            updated, before,
            "a ref update must move an entry inside the watch paths"
        );
        git(&repo, &["pack-refs", "--all"]);
        assert_ne!(
            fingerprint(&paths),
            updated,
            "pack-refs must move an entry inside the watch paths"
        );
        assert_eq!(
            fingerprint(&paths[..1]).len(),
            0,
            "pack-refs pruned the loose ref: only the common dir still tells"
        );
        let linked = d.join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                linked.to_str().unwrap(),
                "-b",
                "other",
            ],
        );
        assert!(ref_watch_paths(&linked, "refs/heads/local/main").contains(&repo.join(".git")));
        assert_eq!(ref_watch_paths(&linked, "refs/heads/local/main"), paths);
        assert_eq!(
            ref_watch_paths(&linked, "local/main")[0],
            repo.join(".git/refs/heads/local")
        );
    }
}

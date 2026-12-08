//! What a branch changed against a landing ref, read from the repository's object files with no
//! process: lc-serve starts none, and a git binary is how this answer used to be had.
//! Anything this reader does not understand is an `Err` that says so; it never guesses.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

type Sha = [u8; 20];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Commit,
    Tree,
    Blob,
    Tag,
}

fn hex(sha: &Sha) -> String {
    sha.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Result<Sha, String> {
    let bad = || format!("{s:?} is not an object name");
    if s.len() != 40 {
        return Err(bad());
    }
    let mut out = [0u8; 20];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(s.get(2 * i..2 * i + 2).ok_or_else(bad)?, 16).map_err(|_| bad())?;
    }
    Ok(out)
}

struct Pack {
    idx: File,
    pack: File,
    count: u64,
    fanout: [u32; 256],
}

impl Pack {
    fn open(idx_path: &Path) -> Result<Pack, String> {
        let io = |e: std::io::Error| format!("{}: {e}", idx_path.display());
        let idx = File::open(idx_path).map_err(io)?;
        let mut head = [0u8; 8 + 1024];
        idx.read_exact_at(&mut head, 0).map_err(io)?;
        if head[..8] != [0xff, b't', b'O', b'c', 0, 0, 0, 2] {
            return Err(format!(
                "{} is not a version 2 pack index",
                idx_path.display()
            ));
        }
        let mut fanout = [0u32; 256];
        for (i, f) in fanout.iter_mut().enumerate() {
            *f = u32::from_be_bytes(head[8 + 4 * i..12 + 4 * i].try_into().unwrap());
        }
        let pack = File::open(idx_path.with_extension("pack")).map_err(io)?;
        Ok(Pack {
            idx,
            pack,
            count: fanout[255] as u64,
            fanout,
        })
    }

    fn offset_of(&self, sha: &Sha) -> Result<Option<u64>, String> {
        let io = |e: std::io::Error| format!("pack index: {e}");
        let first = sha[0] as usize;
        let (mut lo, mut hi) = (
            if first == 0 {
                0
            } else {
                self.fanout[first - 1] as u64
            },
            self.fanout[first] as u64,
        );
        while lo < hi {
            let mid = (lo + hi) / 2;
            let mut name = [0u8; 20];
            self.idx
                .read_exact_at(&mut name, 1032 + mid * 20)
                .map_err(io)?;
            match name.cmp(sha) {
                std::cmp::Ordering::Equal => {
                    let mut small = [0u8; 4];
                    self.idx
                        .read_exact_at(&mut small, 1032 + self.count * 24 + mid * 4)
                        .map_err(io)?;
                    let small = u32::from_be_bytes(small);
                    if small & 0x8000_0000 == 0 {
                        return Ok(Some(small as u64));
                    }
                    let mut large = [0u8; 8];
                    self.idx
                        .read_exact_at(
                            &mut large,
                            1032 + self.count * 28 + (small & 0x7fff_ffff) as u64 * 8,
                        )
                        .map_err(io)?;
                    return Ok(Some(u64::from_be_bytes(large)));
                }
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Ok(None)
    }
}

pub(crate) struct Odb {
    objects: Vec<PathBuf>,
    packs: Vec<Pack>,
}

const DELTA_DEPTH: usize = 4096;

/// Commits the walk to a merge base may read before the row says it is too far from the landing ref to tell.
const WALK_LIMIT: usize = 5_000;

impl Odb {
    pub(crate) fn open(repo: &Path) -> Result<Odb, String> {
        let (_, common) = spira_config::git_refs::git_dirs(repo)
            .ok_or_else(|| format!("{} is not a git checkout this can read", repo.display()))?;
        let mut objects = vec![common.join("objects")];
        let mut at = 0;
        while at < objects.len() && objects.len() < 8 {
            let alternates =
                std::fs::read_to_string(objects[at].join("info/alternates")).unwrap_or_default();
            for line in alternates
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                let path = objects[at].join(line);
                if !objects.contains(&path) {
                    objects.push(path);
                }
            }
            at += 1;
        }
        let mut packs = Vec::new();
        for dir in &objects {
            let Ok(entries) = std::fs::read_dir(dir.join("pack")) else {
                continue;
            };
            let mut idxs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "idx"))
                .collect();
            idxs.sort();
            for idx in idxs {
                packs.push(Pack::open(&idx)?);
            }
        }
        Ok(Odb { objects, packs })
    }

    fn read(&self, sha: &Sha) -> Result<(Kind, Vec<u8>), String> {
        let name = hex(sha);
        for dir in &self.objects {
            match std::fs::read(dir.join(&name[..2]).join(&name[2..])) {
                Ok(raw) => return loose(&raw, &name),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("object {name}: {e}")),
            }
        }
        for pack in &self.packs {
            if let Some(offset) = pack.offset_of(sha)? {
                return self
                    .read_packed(pack, offset, 0)
                    .map_err(|e| format!("object {name}: {e}"));
            }
        }
        Err(format!("object {name} is not in the repository"))
    }

    fn read_packed(
        &self,
        pack: &Pack,
        offset: u64,
        depth: usize,
    ) -> Result<(Kind, Vec<u8>), String> {
        if depth > DELTA_DEPTH {
            return Err("a delta chain deeper than any git writes".into());
        }
        let io = |e: std::io::Error| format!("pack: {e}");
        let mut head = [0u8; 32];
        let got = read_up_to(&pack.pack, &mut head, offset).map_err(io)?;
        let head = &head[..got];
        let mut at = 0;
        let mut next = || -> Result<u8, String> {
            let b = *head.get(at).ok_or("a pack entry cut short")?;
            at += 1;
            Ok(b)
        };
        let first = next()?;
        let (code, mut size, mut shift) = (first >> 4 & 7, (first & 0x0f) as u64, 4);
        let mut more = first & 0x80 != 0;
        while more {
            let b = next()?;
            size |= ((b & 0x7f) as u64) << shift;
            shift += 7;
            more = b & 0x80 != 0;
        }
        match code {
            1..=4 => {
                let kind = [Kind::Commit, Kind::Tree, Kind::Blob, Kind::Tag][code as usize - 1];
                Ok((kind, inflate_at(&pack.pack, offset + at as u64, size)?))
            }
            6 => {
                let mut b = next()?;
                let mut back = (b & 0x7f) as u64;
                while b & 0x80 != 0 {
                    b = next()?;
                    back = ((back + 1) << 7) | (b & 0x7f) as u64;
                }
                let base_at = offset
                    .checked_sub(back)
                    .ok_or("an offset delta pointing before the pack")?;
                let (kind, base) = self.read_packed(pack, base_at, depth + 1)?;
                Ok((
                    kind,
                    apply_delta(&base, &inflate_at(&pack.pack, offset + at as u64, size)?)?,
                ))
            }
            7 => {
                let mut base = [0u8; 20];
                for byte in &mut base {
                    *byte = next()?;
                }
                let (kind, base) = self.read(&base)?;
                Ok((
                    kind,
                    apply_delta(&base, &inflate_at(&pack.pack, offset + at as u64, size)?)?,
                ))
            }
            other => Err(format!("a pack entry of type {other}")),
        }
    }

    fn commit(&self, sha: &Sha) -> Result<Commit, String> {
        let (kind, body) = self.read(sha)?;
        if kind != Kind::Commit {
            return Err(format!("{} is a {kind:?}, not a commit", hex(sha)));
        }
        let text = String::from_utf8_lossy(&body);
        let (mut tree, mut parents, mut time) = (None, Vec::new(), 0i64);
        for line in text.lines().take_while(|l| !l.is_empty()) {
            if let Some(t) = line.strip_prefix("tree ") {
                tree = Some(unhex(t)?);
            } else if let Some(p) = line.strip_prefix("parent ") {
                parents.push(unhex(p)?);
            } else if let Some(c) = line.strip_prefix("committer ") {
                time = c
                    .rsplit(' ')
                    .nth(1)
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0);
            }
        }
        Ok(Commit {
            tree: tree.ok_or_else(|| format!("commit {} names no tree", hex(sha)))?,
            parents,
            time,
        })
    }

    fn tree(&self, sha: &Sha) -> Result<Vec<Entry>, String> {
        let (kind, body) = self.read(sha)?;
        if kind != Kind::Tree {
            return Err(format!("{} is a {kind:?}, not a tree", hex(sha)));
        }
        let (mut entries, mut at) = (Vec::new(), 0);
        while at < body.len() {
            let space = body[at..]
                .iter()
                .position(|b| *b == b' ')
                .ok_or("a tree entry with no mode")?
                + at;
            let nul = body[space..]
                .iter()
                .position(|b| *b == 0)
                .ok_or("a tree entry with no name")?
                + space;
            let sha = body
                .get(nul + 1..nul + 21)
                .ok_or("a tree entry cut short")?;
            entries.push(Entry {
                dir: &body[at..space] == b"40000",
                mode: body[at..space].to_vec(),
                name: body[space + 1..nul].to_vec(),
                sha: sha.try_into().unwrap(),
            });
            at = nul + 21;
        }
        Ok(entries)
    }

    /// The first merge base of two commits, git's own walk: newest commit first, until every
    /// commit still queued is already known to be below a common ancestor.
    fn merge_base(&self, a: &Sha, b: &Sha, walk_limit: usize) -> Result<Option<Sha>, String> {
        const P1: u8 = 1;
        const P2: u8 = 2;
        const STALE: u8 = 4;
        const RESULT: u8 = 8;
        if a == b {
            return Ok(Some(*a));
        }
        let mut seen: HashMap<Sha, (u8, Commit)> = HashMap::new();
        let mut queue: BinaryHeap<(i64, Reverse<u64>, Sha)> = BinaryHeap::new();
        let mut order = 0u64;
        for (sha, flag) in [(a, P1), (b, P2)] {
            let commit = self.commit(sha)?;
            queue.push((commit.time, Reverse(order), *sha));
            order += 1;
            seen.insert(*sha, (flag, commit));
        }
        let mut found: Vec<Sha> = Vec::new();
        while queue.iter().any(|(_, _, s)| seen[s].0 & STALE == 0) {
            let Some((_, _, sha)) = queue.pop() else {
                break;
            };
            if seen.len() > walk_limit {
                return Err(format!(
                    "more than {walk_limit} commits lie between it and the landing ref"
                ));
            }
            let (mut flags, parents) = {
                let (f, c) = &seen[&sha];
                (*f & (P1 | P2 | STALE), c.parents.clone())
            };
            if flags == P1 | P2 {
                let entry = seen.get_mut(&sha).unwrap();
                if entry.0 & RESULT == 0 {
                    entry.0 |= RESULT;
                    found.push(sha);
                }
                flags |= STALE;
            }
            for parent in parents {
                if let Some((f, _)) = seen.get_mut(&parent) {
                    if *f & flags == flags {
                        continue;
                    }
                    *f |= flags;
                } else {
                    let commit = self.commit(&parent)?;
                    seen.insert(parent, (flags, commit));
                }
                let time = seen[&parent].1.time;
                queue.push((time, Reverse(order), parent));
                order += 1;
            }
        }
        Ok(found.into_iter().find(|s| seen[s].0 & STALE == 0))
    }

    fn all_files(&self, tree: &Sha, prefix: &str, out: &mut Vec<String>) -> Result<(), String> {
        for e in self.tree(tree)? {
            let path = format!("{prefix}{}", String::from_utf8_lossy(&e.name));
            if e.dir {
                self.all_files(&e.sha, &format!("{path}/"), out)?;
            } else {
                out.push(path);
            }
        }
        Ok(())
    }

    fn diff_trees(
        &self,
        base: &Sha,
        tip: &Sha,
        prefix: &str,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        if base == tip {
            return Ok(());
        }
        let (old, new) = (self.tree(base)?, self.tree(tip)?);
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            let order = match (old.get(i), new.get(j)) {
                (Some(o), Some(n)) => o.key().cmp(&n.key()),
                (Some(_), None) => std::cmp::Ordering::Less,
                _ => std::cmp::Ordering::Greater,
            };
            let path = |e: &Entry| format!("{prefix}{}", String::from_utf8_lossy(&e.name));
            match order {
                std::cmp::Ordering::Equal => {
                    let (o, n) = (&old[i], &new[j]);
                    if o.dir {
                        self.diff_trees(&o.sha, &n.sha, &format!("{}/", path(o)), out)?;
                    } else if o.sha != n.sha || o.mode != n.mode {
                        out.push(path(o));
                    }
                    (i, j) = (i + 1, j + 1);
                }
                std::cmp::Ordering::Less => {
                    let o = &old[i];
                    if o.dir {
                        self.all_files(&o.sha, &format!("{}/", path(o)), out)?;
                    } else {
                        out.push(path(o));
                    }
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    let n = &new[j];
                    if n.dir {
                        self.all_files(&n.sha, &format!("{}/", path(n)), out)?;
                    } else {
                        out.push(path(n));
                    }
                    j += 1;
                }
            }
        }
        Ok(())
    }

    /// `git diff --name-only --no-renames <land>...<tip>`: the paths `tip` changed since it left `land`.
    pub(crate) fn changed_since_fork(&self, land: &str, tip: &str) -> Result<Vec<String>, String> {
        let (land, tip) = (unhex(land)?, unhex(tip)?);
        let base = self
            .merge_base(&land, &tip, WALK_LIMIT)?
            .ok_or("the branch shares no history with the landing ref")?;
        let mut out = Vec::new();
        self.diff_trees(
            &self.commit(&base)?.tree,
            &self.commit(&tip)?.tree,
            "",
            &mut out,
        )?;
        Ok(out)
    }
}

#[derive(Clone)]
struct Commit {
    tree: Sha,
    parents: Vec<Sha>,
    time: i64,
}

struct Entry {
    dir: bool,
    mode: Vec<u8>,
    name: Vec<u8>,
    sha: Sha,
}

impl Entry {
    fn key(&self) -> Vec<u8> {
        let mut k = self.name.clone();
        if self.dir {
            k.push(b'/');
        }
        k
    }
}

fn read_up_to(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match file.read_at(&mut buf[got..], offset + got as u64)? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

/// The zlib stream at `offset`, which inflates to `size` bytes; the compressed length is not
/// recorded, so it reads what the worst case of that size needs.
fn inflate_at(file: &File, offset: u64, size: u64) -> Result<Vec<u8>, String> {
    let want = size
        .checked_add(size / 8 + 64)
        .filter(|w| *w <= 1 << 31)
        .ok_or("an object too large to read")?;
    let mut buf = vec![0u8; want as usize];
    let got = read_up_to(file, &mut buf, offset).map_err(|e| format!("pack: {e}"))?;
    inflate(&buf[..got], size)
}

fn inflate(compressed: &[u8], size: u64) -> Result<Vec<u8>, String> {
    let out = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(compressed, size as usize)
        .map_err(|e| format!("a corrupt zlib stream: {:?}", e.status))?;
    if out.len() as u64 != size {
        return Err(format!(
            "an object of {} bytes where its header says {size}",
            out.len()
        ));
    }
    Ok(out)
}

fn loose(raw: &[u8], name: &str) -> Result<(Kind, Vec<u8>), String> {
    let all = miniz_oxide::inflate::decompress_to_vec_zlib(raw)
        .map_err(|e| format!("object {name}: a corrupt zlib stream: {:?}", e.status))?;
    let nul = all
        .iter()
        .position(|b| *b == 0)
        .ok_or_else(|| format!("object {name} has no header"))?;
    let header = String::from_utf8_lossy(&all[..nul]).into_owned();
    let (kind, size) = header
        .split_once(' ')
        .ok_or_else(|| format!("object {name} has a header {header:?}"))?;
    let kind = match kind {
        "commit" => Kind::Commit,
        "tree" => Kind::Tree,
        "blob" => Kind::Blob,
        "tag" => Kind::Tag,
        other => return Err(format!("object {name} is a {other}")),
    };
    let body = all[nul + 1..].to_vec();
    if size.parse::<usize>().ok() != Some(body.len()) {
        return Err(format!(
            "object {name} is {} bytes where its header says {size}",
            body.len()
        ));
    }
    Ok((kind, body))
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, String> {
    let bad = |what: &str| format!("a corrupt delta: {what}");
    let mut at = 0;
    let varint = |at: &mut usize| -> Result<usize, String> {
        let (mut value, mut shift) = (0usize, 0);
        loop {
            let b = *delta.get(*at).ok_or_else(|| bad("cut short"))?;
            *at += 1;
            value |= ((b & 0x7f) as usize) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                return Ok(value);
            }
            if shift > 56 {
                return Err(bad("a size too long"));
            }
        }
    };
    if varint(&mut at)? != base.len() {
        return Err(bad("its source is not the base's size"));
    }
    let target = varint(&mut at)?;
    let mut out = Vec::with_capacity(target);
    while at < delta.len() {
        let cmd = delta[at];
        at += 1;
        if cmd & 0x80 != 0 {
            let (mut offset, mut len) = (0usize, 0usize);
            for bit in 0..4 {
                if cmd & (1 << bit) != 0 {
                    offset |=
                        (*delta.get(at).ok_or_else(|| bad("cut short"))? as usize) << (8 * bit);
                    at += 1;
                }
            }
            for bit in 0..3 {
                if cmd & (0x10 << bit) != 0 {
                    len |= (*delta.get(at).ok_or_else(|| bad("cut short"))? as usize) << (8 * bit);
                    at += 1;
                }
            }
            if len == 0 {
                len = 0x10000;
            }
            out.extend_from_slice(
                base.get(offset..offset.saturating_add(len))
                    .ok_or_else(|| bad("a copy past the base"))?,
            );
        } else if cmd != 0 {
            out.extend_from_slice(
                delta
                    .get(at..at + cmd as usize)
                    .ok_or_else(|| bad("an insert past the end"))?,
            );
            at += cmd as usize;
        } else {
            return Err(bad("an instruction of zero"));
        }
    }
    if out.len() != target {
        return Err(bad("its result is not the size it declares"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Repo(testkit::TempDir);

    impl Repo {
        fn new(tag: &str) -> Repo {
            let dir = testkit::TempDir::new(tag);
            std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
            std::fs::create_dir_all(dir.join(".git/refs")).unwrap();
            Repo(dir)
        }

        fn put(&self, name: &str, kind: &str, body: &[u8]) -> String {
            let mut raw = format!("{kind} {}\0", body.len()).into_bytes();
            raw.extend_from_slice(body);
            let dir = self.0.join(".git/objects").join(&name[..2]);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(&name[2..]),
                miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6),
            )
            .unwrap();
            name.to_string()
        }

        fn tree(&self, name: &str, entries: &[(&str, &str, &str)]) -> String {
            let mut body = Vec::new();
            for (mode, file, sha) in entries {
                body.extend_from_slice(format!("{mode} {file}\0").as_bytes());
                body.extend_from_slice(&unhex(sha).unwrap());
            }
            self.put(name, "tree", &body)
        }

        fn commit(&self, name: &str, tree: &str, parents: &[&str], time: i64) -> String {
            let parents: String = parents.iter().map(|p| format!("parent {p}\n")).collect();
            self.put(name, "commit", format!("tree {tree}\n{parents}author a <a> {time} +0000\ncommitter a <a> {time} +0000\n\nm\n").as_bytes())
        }
    }

    fn id(n: u8) -> String {
        format!("{n:02x}").repeat(20)
    }

    #[test_id(tqilgq8)]
    #[test]
    fn a_branch_that_left_the_landing_ref_lists_only_what_it_changed_since() {
        let r = Repo::new("gitobj-loose");
        let (blob, other, edited) = (id(0xa1), id(0xa2), id(0xa3));
        let sub_old = r.tree(
            &id(0xb1),
            &[("100644", "keep.rs", &blob), ("100644", "x.rs", &blob)],
        );
        let sub_new = r.tree(
            &id(0xb2),
            &[("100644", "keep.rs", &blob), ("100644", "x.rs", &edited)],
        );
        let t_base = r.tree(
            &id(0xc1),
            &[("100644", "a.rs", &blob), ("40000", "sub", &sub_old)],
        );
        let t_land = r.tree(
            &id(0xc2),
            &[("100644", "a.rs", &other), ("40000", "sub", &sub_old)],
        );
        let t_tip = r.tree(
            &id(0xc3),
            &[
                ("100644", "a.rs", &blob),
                ("100644", "new.rs", &blob),
                ("40000", "sub", &sub_new),
            ],
        );
        let base = r.commit(&id(0xd1), &t_base, &[], 100);
        let land = r.commit(&id(0xd2), &t_land, &[&base], 200);
        let tip = r.commit(&id(0xd3), &t_tip, &[&base], 300);
        let odb = Odb::open(&r.0).unwrap();
        assert_eq!(
            odb.changed_since_fork(&land, &tip).unwrap(),
            ["new.rs", "sub/x.rs"],
            "landing's own change to a.rs is not the branch's"
        );
    }

    #[test_id(t6ss5xv)]
    #[test]
    fn a_branch_with_no_commits_of_its_own_changed_nothing_and_a_missing_object_is_named() {
        let r = Repo::new("gitobj-empty");
        let t = r.tree(&id(0xc1), &[]);
        let base = r.commit(&id(0xd1), &t, &[], 100);
        let land = r.commit(&id(0xd2), &t, &[&base], 200);
        let odb = Odb::open(&r.0).unwrap();
        assert_eq!(
            odb.changed_since_fork(&land, &base).unwrap(),
            Vec::<String>::new()
        );
        let missing = id(0xee);
        let err = odb.changed_since_fork(&land, &missing).unwrap_err();
        assert!(
            err.contains(&missing) && err.contains("not in the repository"),
            "{err}"
        );
    }

    #[test_id(tqoihzo)]
    #[test]
    fn a_delta_applies_copies_and_inserts_and_refuses_a_copy_past_its_base() {
        let base = b"hello world";
        let delta = [11u8, 8, 0x91, 6, 5, 3, b'!', b'!', b'!'];
        assert_eq!(apply_delta(base, &delta).unwrap(), b"world!!!");
        let past = [11u8, 4, 0x91, 8, 9];
        assert!(apply_delta(base, &past)
            .unwrap_err()
            .contains("past the base"));
    }

    #[test_id(tjjohc3)]
    #[test]
    fn a_branch_that_already_merged_the_landing_ref_is_measured_from_it() {
        let r = Repo::new("gitobj-merged");
        let (blob, t0) = (id(0xa1), r.tree(&id(0xc0), &[]));
        let t1 = r.tree(&id(0xc1), &[("100644", "t.rs", &blob)]);
        let x = r.commit(&id(0xd0), &t0, &[], 100);
        let tip1 = r.commit(&id(0xd1), &t1, &[&x], 200);
        let l1 = r.commit(&id(0xd2), &t0, &[&x], 300);
        let land = r.commit(&id(0xd3), &t1, &[&l1, &tip1], 400);
        let odb = Odb::open(&r.0).unwrap();
        assert_eq!(
            odb.merge_base(&unhex(&land).unwrap(), &unhex(&tip1).unwrap(), 100)
                .unwrap(),
            Some(unhex(&tip1).unwrap())
        );
        assert_eq!(
            odb.changed_since_fork(&land, &tip1).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(t6ei88f)]
    #[test]
    fn a_walk_past_its_limit_says_how_far_the_branch_is_instead_of_listing_nothing() {
        let r = Repo::new("gitobj-far");
        let t = r.tree(&id(0xc1), &[]);
        let root_a = r.commit(&id(0xd0), &t, &[], 100);
        let root_b = r.commit(&id(0xe0), &t, &[], 100);
        let (mut a, mut b) = (root_a, root_b);
        for n in 1..6u8 {
            a = r.commit(&id(0xd0 + n), &t, &[&a], 100 + n as i64);
            b = r.commit(&id(0xe0 + n), &t, &[&b], 100 + n as i64);
        }
        let odb = Odb::open(&r.0).unwrap();
        let err = odb
            .merge_base(&unhex(&a).unwrap(), &unhex(&b).unwrap(), 4)
            .unwrap_err();
        assert!(err.contains("more than 4 commits"), "{err}");
        assert_eq!(
            odb.merge_base(&unhex(&a).unwrap(), &unhex(&b).unwrap(), 100)
                .unwrap(),
            None,
            "unrelated histories share no base"
        );
    }

    #[test_id(tp4oez5)]
    #[test]
    fn a_ref_delta_in_a_pack_reads_as_the_object_it_rebuilds() {
        let r = Repo::new("gitobj-pack");
        let (base_name, delta_name) = (id(0x11), id(0x22));
        let base = b"hello world";
        let delta = [11u8, 8, 0x91, 6, 5, 3, b'!', b'!', b'!'];
        let deflate = |b: &[u8]| miniz_oxide::deflate::compress_to_vec_zlib(b, 6);
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x02".to_vec();
        let base_at = pack.len() as u32;
        pack.push(0x30 | base.len() as u8);
        pack.extend(deflate(base));
        let delta_at = pack.len() as u32;
        pack.push(0x70 | delta.len() as u8);
        pack.extend(unhex(&base_name).unwrap());
        pack.extend(deflate(&delta));
        let mut idx = vec![0xff, b't', b'O', b'c', 0, 0, 0, 2];
        for byte in 0..=255u32 {
            idx.extend(
                (if byte < 0x11 {
                    0u32
                } else if byte < 0x22 {
                    1
                } else {
                    2
                })
                .to_be_bytes(),
            );
        }
        for name in [&base_name, &delta_name] {
            idx.extend(unhex(name).unwrap());
        }
        idx.extend([0u8; 8]);
        idx.extend(base_at.to_be_bytes());
        idx.extend(delta_at.to_be_bytes());
        let dir = r.0.join(".git/objects/pack");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.pack"), pack).unwrap();
        std::fs::write(dir.join("p.idx"), idx).unwrap();
        let odb = Odb::open(&r.0).unwrap();
        assert_eq!(
            odb.read(&unhex(&base_name).unwrap()).unwrap(),
            (Kind::Blob, base.to_vec())
        );
        assert_eq!(
            odb.read(&unhex(&delta_name).unwrap()).unwrap(),
            (Kind::Blob, b"world!!!".to_vec())
        );
    }
}

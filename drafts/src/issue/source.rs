//! The working source an issue links: which of its links are source pages, how a link's branch and
//! path divide, and the record a render of one carries.

use super::url_at;

/// The extension, after the render's own, of the file that records what a source render is of.
pub const RECORD_EXTENSION: &str = "source";
/// Begins the store key of a source render, so it is never a render of an item's tip.
pub const KEY_PREFIX: &str = "source.";

/// One link of an issue to working source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// An HTML file of a repository; `tail` is `<ref>/<path>` as the URL writes it.
    File {
        owner: String,
        repo: String,
        tail: String,
    },
    /// A repository folder, for the HTML files it holds directly.
    Folder {
        owner: String,
        repo: String,
        tail: String,
    },
    /// An HTML file attached to the issue, rendered alone.
    Attached { url: String },
}

impl Link {
    pub fn url(&self) -> String {
        match self {
            Link::File { owner, repo, tail } => blob_url(owner, repo, tail),
            Link::Folder { owner, repo, tail } => {
                format!("https://github.com/{owner}/{repo}/tree/{tail}")
            }
            Link::Attached { url } => url.clone(),
        }
    }
}

fn blob_url(owner: &str, repo: &str, tail: &str) -> String {
    format!("https://github.com/{owner}/{repo}/blob/{tail}")
}

fn is_html(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".html") || lower.ends_with(".htm")
}

/// The source link `url` is, when it is one.
pub fn link_of(url: &str) -> Option<Link> {
    let url = url.split(['?', '#']).next()?.trim_end_matches('/');
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    let parts: Vec<&str> = path.split('/').collect();
    let file = |owner: &str, repo: &str, tail: &[&str]| {
        let tail = tail.join("/");
        (tail.contains('/') && is_html(&tail)).then(|| Link::File {
            owner: owner.into(),
            repo: repo.into(),
            tail,
        })
    };
    match (host, parts.as_slice()) {
        ("github.com", ["user-attachments", "files", _, name]) => {
            is_html(name).then(|| Link::Attached { url: url.into() })
        }
        ("github.com", [owner, repo, "blob" | "raw", tail @ ..]) => file(owner, repo, tail),
        ("github.com", [owner, repo, "tree", tail @ ..]) if !tail.is_empty() => {
            Some(Link::Folder {
                owner: (*owner).into(),
                repo: (*repo).into(),
                tail: tail.join("/"),
            })
        }
        ("raw.githubusercontent.com", [owner, repo, "refs", "heads" | "tags", tail @ ..])
        | ("raw.githubusercontent.com", [owner, repo, tail @ ..]) => file(owner, repo, tail),
        _ => None,
    }
}

/// The source links of `body`, once each, in the order they first appear.
pub fn links(body: &str) -> Vec<Link> {
    let lower = body.to_ascii_lowercase();
    let mut found: Vec<Link> = Vec::new();
    for (at, _) in lower.match_indices("https://") {
        if let Some(link) = link_of(url_at(&body[at..])) {
            if !found.contains(&link) {
                found.push(link);
            }
        }
    }
    found
}

/// Git in one checkout, as the caller bounds it: the trimmed stdout, or why it failed.
pub type Git<'a> = dyn FnMut(&[&str]) -> Result<String, String> + 'a;

/// The remote of the checkout that is `owner/repo` on the forge.
pub fn remote_of(git: &mut Git, owner: &str, repo: &str) -> Result<String, String> {
    let wanted = format!("{owner}/{repo}").to_ascii_lowercase();
    git(&["remote", "-v"])?
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (name, url) = (words.next()?, words.next()?.to_ascii_lowercase());
            let url = url.trim_end_matches('/').trim_end_matches(".git");
            let rest = url.strip_suffix(&wanted)?;
            (rest.ends_with("github.com/") || rest.ends_with("github.com:"))
                .then(|| name.to_string())
        })
        .next()
        .ok_or_else(|| format!("no remote of the checkout is github.com/{owner}/{repo}"))
}

/// A link's tail divided at its ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct At {
    pub commit: String,
    /// The path within the commit, decoded; empty for its root.
    pub path: String,
}

/// Divides `tail` at the shortest leading run of segments that names a branch or tag of `remote`,
/// or a commit. A branch name may hold a slash, and git lets no branch be a folder of another.
pub fn divide(git: &mut Git, remote: &str, tail: &str) -> Result<At, String> {
    let parts: Vec<&str> = tail.split('/').collect();
    for n in 1..=parts.len() {
        let name = decoded(&parts[..n].join("/"));
        let sha = name.len() == 40 && name.bytes().all(|b| b.is_ascii_hexdigit());
        let revs = [
            Some(format!("refs/remotes/{remote}/{name}")),
            Some(format!("refs/tags/{name}")),
            sha.then(|| name.clone()),
        ];
        for rev in revs.into_iter().flatten() {
            let rev = format!("{rev}^{{commit}}");
            if let Ok(commit) = git(&["rev-parse", "--verify", "--quiet", &rev]) {
                return Ok(At {
                    commit: commit.trim().to_string(),
                    path: decoded(&parts[n..].join("/")),
                });
            }
        }
    }
    Err(format!(
        "{remote} holds no branch, tag or commit that begins {tail:?}"
    ))
}

/// What one link names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The URLs of the source pages.
    pub pages: Vec<String>,
    /// The Markdown files held directly beside them, or why they could not be listed.
    pub stand_ins: Result<Vec<StandIn>, String>,
}

/// A Markdown file beside linked source: where its mock says what it stands in for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandIn {
    pub url: String,
    pub text: Result<String, String>,
}

/// What `link` names, fetched from the forge first. An attached file is its own page, with nothing
/// beside it.
pub fn listing(git: &mut Git, link: &Link) -> Result<Listing, String> {
    let (owner, repo, tail, folder) = match link {
        Link::Attached { url } => {
            return Ok(Listing {
                pages: vec![url.clone()],
                stand_ins: Ok(Vec::new()),
            })
        }
        Link::File { owner, repo, tail } => (owner, repo, tail, false),
        Link::Folder { owner, repo, tail } => (owner, repo, tail, true),
    };
    let remote = remote_of(git, owner, repo)?;
    git(&["fetch", "--quiet", &remote])?;
    let at = divide(git, &remote, tail)?;
    let (path, folder_tail) = match folder {
        true => (at.path.as_str(), tail.as_str()),
        false => {
            let object = format!("{}:{}", at.commit, at.path);
            git(&["cat-file", "-e", &object])
                .map_err(|_| format!("{} holds no {}", at.commit, at.path))?;
            let parent = at.path.rsplit_once('/').map_or("", |(dir, _)| dir);
            (parent, tail.rsplit_once('/').map_or("", |(dir, _)| dir))
        }
    };
    let dir = match path {
        "" => String::new(),
        path => format!("{path}/"),
    };
    let url_of = |name: &str| blob_url(owner, repo, &format!("{folder_tail}/{}", encoded(name)));
    let held = files_in(git, &at.commit, &dir);
    let pages = match folder {
        true => held
            .clone()?
            .iter()
            .filter(|name| is_html(name))
            .map(|name| url_of(name))
            .collect(),
        false => vec![blob_url(owner, repo, tail)],
    };
    let stand_ins = held.map(|names| {
        names
            .iter()
            .filter(|name| name.to_ascii_lowercase().ends_with(".md"))
            .map(|name| StandIn {
                url: url_of(name),
                text: git(&["cat-file", "blob", &format!("{}:{dir}{name}", at.commit)]),
            })
            .collect()
    });
    Ok(Listing { pages, stand_ins })
}

/// The names of the files `commit` holds directly in `dir`, which is empty or ends in `/`.
fn files_in(git: &mut Git, commit: &str, dir: &str) -> Result<Vec<String>, String> {
    let mut args = vec!["ls-tree", "-z", commit];
    if !dir.is_empty() {
        args.extend(["--", dir]);
    }
    Ok(git(&args)?
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let name = path.strip_prefix(dir)?;
            (meta.split(' ').nth(1) == Some("blob")).then(|| name.to_string())
        })
        .collect())
}

/// Percent-encodes every byte of a URL path that is not plain, so it is one shell word.
pub fn encoded(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

pub fn decoded(path: &str) -> String {
    let mut out = Vec::new();
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%')
            .then(|| path.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What a source render is of, kept in the file beside it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    pub url: String,
    /// The commit the page was taken from; `attached` for an attached file.
    pub commit: String,
    /// The image file the render was taken against.
    pub image: String,
    /// The actions taken on the page before the capture, in order.
    pub steps: Vec<String>,
}

impl Record {
    pub fn text(&self) -> String {
        let steps: String = self.steps.iter().map(|s| format!("step: {s}\n")).collect();
        format!(
            "url: {}\ncommit: {}\nimage: {}\n{steps}",
            self.url, self.commit, self.image
        )
    }

    pub fn parse(text: &str) -> Option<Record> {
        let field = |name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
                .map(str::to_string)
        };
        Some(Record {
            url: field("url")?,
            commit: field("commit")?,
            image: field("image")?,
            steps: text
                .lines()
                .filter_map(|l| l.strip_prefix("step: "))
                .map(str::to_string)
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(te26zgi)]
    #[test]
    fn a_source_link_is_an_html_file_a_folder_or_an_attached_page_and_nothing_else() {
        let body = "[c](https://github.com/o/r/blob/design/system/docs/c.html#top)\n\
                    https://github.com/o/r/tree/design/system/docs/ and \
                    https://github.com/user-attachments/files/9/mock.html.\n\
                    https://raw.githubusercontent.com/o/r/refs/heads/main/a/b.htm\n\
                    https://github.com/o/r/blob/main/cube.jsx https://github.com/o/r/blob/main/d.json\n\
                    https://github.com/o/r/issues/7 https://example.com/live.html";
        let urls: Vec<String> = links(body).iter().map(Link::url).collect();
        assert_eq!(
            urls,
            [
                "https://github.com/o/r/blob/design/system/docs/c.html",
                "https://github.com/o/r/tree/design/system/docs",
                "https://github.com/user-attachments/files/9/mock.html",
                "https://github.com/o/r/blob/main/a/b.htm",
            ]
        );
    }

    #[test_id(tpu7fvh)]
    #[test]
    fn a_remote_is_the_forges_owner_and_repository_in_either_url_form() {
        let listed = "up\tgithub.com:O/R.git (fetch)\nx\thttps://github.com/o/r2 (fetch)";
        let mut git = |_: &[&str]| Ok(listed.to_string());
        assert_eq!(remote_of(&mut git, "o", "r").as_deref(), Ok("up"));
        assert!(remote_of(&mut git, "o", "other").is_err());
    }
}

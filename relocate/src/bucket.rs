//! An off-box backup read under the operator's own identity: a `file://` directory, or a bucket
//! through `aws`, whose credentials are the operator's and are stored nowhere here.

use std::fs;
use std::path::{Path, PathBuf};

use crate::host::{Host, LONG, SHORT};

pub enum Bucket {
    Dir(PathBuf),
    S3 { bucket: String, prefix: String },
}

impl Bucket {
    pub fn parse(url: &str) -> Result<Bucket, String> {
        use state_store_sqlite::durability::put::Dest;
        Ok(match Dest::parse(url)? {
            Dest::File(d) => Bucket::Dir(d),
            Dest::S3 { bucket, prefix } => Bucket::S3 { bucket, prefix },
        })
    }

    /// `kind` goes ahead of the prefix (`hourly`, `daily`, ...); empty is the prefix itself.
    fn s3_url(bucket: &str, prefix: &str, kind: &str, name: &str) -> String {
        match kind {
            "" => format!("s3://{bucket}/{prefix}{name}"),
            k => format!("s3://{bucket}/{k}/{prefix}{name}"),
        }
    }

    fn ls(host: &dyn Host, url: &str) -> Result<String, String> {
        let ran = host.run(&["aws", "s3", "ls", url], None, SHORT);
        // `ls` exits 1 and says nothing for a prefix that holds nothing.
        match ran.code {
            0 => Ok(ran.out),
            1 if ran.err.trim().is_empty() => Ok(String::new()),
            code => Err(format!("aws s3 ls {url} exited {code}: {}", ran.said())),
        }
    }

    /// The names of the objects directly under `<kind>/<prefix><dir>/`, sorted.
    pub fn list(&self, host: &dyn Host, kind: &str, dir: &str) -> Result<Vec<String>, String> {
        let mut names: Vec<String> = match self {
            Bucket::Dir(root) => {
                let at = root.join(kind).join(dir);
                match fs::read_dir(&at) {
                    Ok(rd) => rd
                        .flatten()
                        .filter(|e| e.path().is_file())
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect(),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                    Err(e) => return Err(format!("{}: {e}", at.display())),
                }
            }
            Bucket::S3 { bucket, prefix } => {
                let dir = match dir {
                    "" => String::new(),
                    d => format!("{d}/"),
                };
                let url = Self::s3_url(bucket, prefix, kind, &dir);
                Self::ls(host, &url)?
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("PRE "))
                    .filter_map(|l| l.split_whitespace().nth(3).map(String::from))
                    .collect()
            }
        };
        names.sort();
        Ok(names)
    }

    /// Downloads one object, unless `to` already holds it.
    pub fn get(&self, host: &dyn Host, kind: &str, name: &str, to: &Path) -> Result<(), String> {
        if to.exists() {
            return Ok(());
        }
        let io = |e: std::io::Error| format!("{}: {e}", to.display());
        if let Some(dir) = to.parent() {
            fs::create_dir_all(dir).map_err(io)?;
        }
        let part = PathBuf::from(format!("{}.part", to.display()));
        match self {
            Bucket::Dir(root) => {
                let from = root.join(kind).join(name);
                fs::copy(&from, &part).map_err(|e| format!("{}: {e}", from.display()))?;
            }
            Bucket::S3 { bucket, prefix } => {
                let url = Self::s3_url(bucket, prefix, kind, name);
                let part = part.display().to_string();
                host.must(
                    &["aws", "s3", "cp", &url, &part, "--only-show-errors"],
                    None,
                    LONG,
                )?;
            }
        }
        fs::rename(&part, to).map_err(io)
    }

    /// Whether nothing has ever been uploaded here, under the prefix or any kind ahead of it.
    pub fn unused(&self, host: &dyn Host, kinds: &[&str]) -> Result<bool, String> {
        for kind in [""].iter().chain(kinds) {
            let found = match self {
                Bucket::Dir(root) => holds_a_file(&root.join(kind)),
                Bucket::S3 { bucket, prefix } => {
                    !Self::ls(host, &Self::s3_url(bucket, prefix, kind, ""))?
                        .trim()
                        .is_empty()
                }
            };
            if found {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn holds_a_file(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| e.path().is_file() || holds_a_file(&e.path()))
    })
}

//! A stand-in for a crate registry on loopback, speaking cargo's sparse protocol.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// A crate it publishes.
pub struct Package {
    pub name: &'static str,
    pub version: &'static str,
    /// Lines of its manifest after `[package]`.
    pub manifest: &'static str,
    /// The JSON array and object of its index entry.
    pub deps: &'static str,
    pub features: &'static str,
    pub lib: String,
    pub build: String,
    /// The index names a checksum its file does not have.
    pub wrong_checksum: bool,
}

impl Package {
    pub fn new(name: &'static str, version: &'static str) -> Package {
        Package {
            name,
            version,
            manifest: "",
            deps: "[]",
            features: "{}",
            lib: String::new(),
            build: "fn main() {}\n".to_string(),
            wrong_checksum: false,
        }
    }
}

pub struct Registry {
    url: String,
    served: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    hits: Arc<Mutex<Vec<String>>>,
}

fn run(command: &mut Command) -> Vec<u8> {
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let out = command.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    out.stdout
}

/// `package`'s `.crate` file and its index line, made below `dir`.
fn pack(dir: &Path, package: &Package) -> (Vec<u8>, String) {
    let Package { name, version, .. } = package;
    let stem = format!("{name}-{version}");
    let root = dir.join(&stem);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n{}",
        package.manifest
    );
    std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(root.join("src/lib.rs"), &package.lib).unwrap();
    std::fs::write(root.join("build.rs"), &package.build).unwrap();
    let file = dir.join(format!("{stem}.crate"));
    run(Command::new("tar")
        .arg("-czf")
        .arg(&file)
        .arg("-C")
        .arg(dir)
        .arg(&stem));
    let sum = String::from_utf8(run(Command::new("sha256sum").arg(&file))).unwrap();
    let sum = match package.wrong_checksum {
        true => "0".repeat(64),
        false => sum[..64].to_string(),
    };
    let line = format!(
        "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":{},\"cksum\":\"{sum}\",\"features\":{},\"yanked\":false}}\n",
        package.deps, package.features
    );
    (std::fs::read(file).unwrap(), line)
}

fn index_path(name: &str) -> String {
    match name.len() {
        1 | 2 => format!("{}/{name}", name.len()),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

impl Registry {
    /// Serves `packages` until the process ends.
    pub fn serve(dir: &Path, packages: &[Package]) -> Registry {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut map = BTreeMap::from([(
            "config.json".to_string(),
            format!("{{\"dl\":\"{url}/dl\"}}").into_bytes(),
        )]);
        for package in packages {
            let (file, line) = pack(dir, package);
            map.entry(index_path(package.name))
                .or_default()
                .extend_from_slice(line.as_bytes());
            let download = format!("dl/{}/{}/download", package.name, package.version);
            map.insert(download, file);
        }
        let served = Arc::new(Mutex::new(map));
        let hits: Arc<Mutex<Vec<String>>> = Arc::default();
        let (s, h) = (Arc::clone(&served), Arc::clone(&hits));
        std::thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let Ok(reading) = client.try_clone() else {
                    continue;
                };
                let mut lines = BufReader::new(reading).lines().map_while(Result::ok);
                let first = lines.next().unwrap_or_default();
                let _headers = lines.take_while(|l| !l.is_empty()).count();
                let raw_path = first.split(' ').nth(1).unwrap_or_default().to_string();
                let path = raw_path.trim_start_matches('/');
                h.lock().unwrap().push(path.to_string());
                let body = s.lock().unwrap().get(path).cloned();
                let (status, body) = match body {
                    Some(body) => ("200 OK", body),
                    None => ("404 Not Found", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = client
                    .write_all(head.as_bytes())
                    .and_then(|()| client.write_all(&body));
            }
        });
        Registry { url, served, hits }
    }

    /// Marks `name@version` yanked in the served index.
    pub fn yank(&self, name: &str, version: &str) {
        let mut served = self.served.lock().unwrap();
        let entry = served.get_mut(&index_path(name)).unwrap();
        let text = String::from_utf8(entry.clone()).unwrap();
        let needle = format!("\"vers\":\"{version}\"");
        let updated: String = text
            .lines()
            .map(|l| {
                if l.contains(&needle) {
                    l.replace("\"yanked\":false", "\"yanked\":true")
                } else {
                    l.to_string()
                }
            })
            .map(|l| format!("{l}\n"))
            .collect();
        *entry = updated.into_bytes();
    }

    /// Every request path the registry has received so far, in order.
    pub fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }

    /// A cargo config that puts this registry where crates.io is.
    pub fn in_place_of_crates_io(&self) -> String {
        format!(
            "[source.crates-io]\nreplace-with = \"stand-in\"\n\
             [source.stand-in]\nregistry = \"sparse+{}/\"\n",
            self.url
        )
    }
}

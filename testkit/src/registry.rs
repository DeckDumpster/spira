//! A stand-in for a crate registry on loopback, speaking cargo's sparse protocol.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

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
}

fn run(command: &mut Command) -> Vec<u8> {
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
    /// Serves `packages`, one version of each name, until the process ends.
    pub fn serve(dir: &Path, packages: &[Package]) -> Registry {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut served = BTreeMap::from([(
            "config.json".to_string(),
            format!("{{\"dl\":\"{url}/dl\"}}").into_bytes(),
        )]);
        for package in packages {
            let (file, line) = pack(dir, package);
            served.insert(index_path(package.name), line.into_bytes());
            let download = format!("dl/{}/{}/download", package.name, package.version);
            served.insert(download, file);
        }
        std::thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let Ok(reading) = client.try_clone() else {
                    continue;
                };
                let mut lines = BufReader::new(reading).lines().map_while(Result::ok);
                let first = lines.next().unwrap_or_default();
                let _headers = lines.take_while(|l| !l.is_empty()).count();
                let path = first.split(' ').nth(1).unwrap_or_default();
                let path = path.trim_start_matches('/');
                let (status, body) = match served.get(path) {
                    Some(body) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", &[][..]),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = client
                    .write_all(head.as_bytes())
                    .and_then(|()| client.write_all(body));
            }
        });
        Registry { url }
    }

    /// The host and port it listens on.
    pub fn address(&self) -> &str {
        self.url.trim_start_matches("http://")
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

//! Where `deps-lint` learns which programs exist: the tree's own workspace, flake and
//! Containerfile. Nothing here is a list of names. Each source's answer is kept outside the
//! tree and reused while its input files are unchanged.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{LintError, Tree};

pub(crate) const CONTAINERFILE: &str = "spira/testenv/Containerfile";
const LIST_PATH: &str = r#"IFS=:; for d in $PATH; do ls -1 "$d" 2>/dev/null; done"#;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Tool {
    Nix,
    /// The declared container backend's client.
    Engine,
}

/// A tool's stdout, or why it gave none.
pub(crate) type Run = dyn Fn(Tool, &[String]) -> Result<String, String> + Send + Sync;

pub(crate) struct Real;

impl Real {
    pub(crate) fn run(tool: Tool, args: &[String]) -> Result<String, String> {
        use spira_config::bounded::bounded_for;
        use spira_config::container_backend::{Backend, CLIENT_ENV};
        let (program, pre) = match tool {
            Tool::Nix => (spira_config::process::nix_profile_program("nix")?, vec![]),
            Tool::Engine => match Backend::declared()? {
                Backend::Podman => (PathBuf::from("podman"), vec![]),
                Backend::Docker { endpoint } => {
                    (PathBuf::from("docker"), vec!["-H".to_string(), endpoint])
                }
            },
        };
        // batch-job: a cold image system stage or a cold environment download
        let mut c = bounded_for(&program, "900");
        for k in CLIENT_ENV {
            c.env_remove(k);
        }
        let out = c
            .args(pre)
            .args(args)
            .output()
            .map_err(|e| format!("{}: {e}", program.display()))?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            let mut tail: Vec<&str> = said.lines().rev().take(8).collect();
            tail.reverse();
            return Err(format!(
                "{} ended {}: {}",
                program.display(),
                out.status,
                tail.join("\n")
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// The nix name of the system this process runs on.
pub(crate) fn system() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    format!("{}-{os}", std::env::consts::ARCH)
}

/// A directory of this process's own, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn with(files: &[(&str, String)]) -> Result<Scratch, String> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "spira-lint-deps.{}.{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let scratch = Scratch(dir);
        for (name, text) in files {
            std::fs::write(scratch.0.join(name), text).map_err(|e| format!("{name}: {e}"))?;
        }
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize)]
struct Package {
    name: String,
    out: String,
}

#[derive(Deserialize)]
struct Listing {
    entries: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

fn json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|e| format!("unreadable answer: {e}"))
}

/// A kept answer, or `None` for one that is missing, unreadable or empty.
fn recall(file: &Path) -> Option<BTreeSet<String>> {
    let names: BTreeSet<String> = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    (!names.is_empty()).then_some(names)
}

fn keep(file: &Path, names: &BTreeSet<String>) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = file.with_extension(format!("part{}", std::process::id()));
    std::fs::write(&part, serde_json::to_vec(names)?)?;
    std::fs::rename(&part, file)
}

struct Source<'a> {
    what: &'static str,
    id: &'static str,
    /// The files of the tree the answer depends on.
    inputs: &'static [&'static str],
    read: fn(&Sources<'a>) -> Result<BTreeSet<String>, String>,
}

pub(crate) struct Sources<'a> {
    tree: &'a Tree,
    run: &'a Run,
    kept: Option<&'a Path>,
    kept_only: bool,
}

impl<'a> Sources<'a> {
    pub(crate) fn new(
        tree: &'a Tree,
        run: &'a Run,
        kept: Option<&'a Path>,
        kept_only: bool,
    ) -> Self {
        Sources {
            tree,
            run,
            kept,
            kept_only,
        }
    }

    /// Those of `wanted` found in no source. A source is read only while something is still
    /// missing, cheapest first; one that cannot be read is a refusal, or, judging from kept
    /// answers alone, leaves the rule not run.
    pub(crate) fn missing(
        &self,
        mut wanted: BTreeSet<String>,
    ) -> Result<BTreeSet<String>, LintError> {
        if wanted.is_empty() {
            return Ok(wanted);
        }
        let release = crate::shipped::shipped(self.tree)?;
        wanted.retain(|p| !release.contains_key(p));
        let sources: [Source<'a>; 3] = [
            Source {
                what: "spira-env",
                id: "env",
                inputs: &["flake.nix", "flake.lock"],
                read: Sources::environment,
            },
            Source {
                what: "the test image",
                id: "image",
                inputs: &[CONTAINERFILE, "rust-toolchain.toml"],
                read: Sources::image,
            },
            Source {
                what: "the flake's other systems",
                id: "elsewhere",
                inputs: &["flake.nix", "flake.lock"],
                read: Sources::elsewhere,
            },
        ];
        for source in sources {
            if wanted.is_empty() {
                break;
            }
            let found = self.answer(&source).map_err(|e| {
                let why = format!("cannot read {}: {e}", source.what);
                match self.kept_only {
                    true => LintError::NotHere(why),
                    false => LintError::Refused(why),
                }
            })?;
            wanted.retain(|p| !found.contains(p));
        }
        Ok(wanted)
    }

    fn answer(&self, source: &Source<'a>) -> Result<BTreeSet<String>, String> {
        let mut hash = Sha256::new();
        let mut feed = |part: &str| {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        };
        feed(&system());
        feed(LIST_PATH);
        for path in source.inputs {
            feed(&self.text(path)?);
        }
        let key: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let file = self
            .kept
            .map(|d| d.join(format!("{}-{key}.json", source.id)));
        if let Some(names) = file.as_deref().and_then(recall) {
            return Ok(names);
        }
        if self.kept_only {
            return Err("no answer is kept for this tree's inputs".into());
        }
        let names = (source.read)(self)?;
        if names.is_empty() {
            return Err("it holds no program".into());
        }
        if let Some(Err(e)) = file.as_deref().map(|f| keep(f, &names)) {
            eprintln!("deps-lint: cannot keep {}'s answer: {e}", source.what);
        }
        Ok(names)
    }

    fn text(&self, path: &str) -> Result<String, String> {
        self.tree
            .text_of(path)
            .ok_or_else(|| format!("{path}: not in the tree"))
    }

    fn flake(&self) -> Result<Scratch, String> {
        Scratch::with(&[
            ("flake.nix", self.text("flake.nix")?),
            ("flake.lock", self.text("flake.lock")?),
        ])
    }

    fn nix(&self, args: &[&str]) -> Result<String, String> {
        let mut all = vec![
            "--extra-experimental-features".to_string(),
            "nix-command flakes".to_string(),
        ];
        all.extend(args.iter().map(|a| a.to_string()));
        (self.run)(Tool::Nix, &all)
    }

    fn eval(&self, flake: &Path, attr: &str, apply: &str) -> Result<String, String> {
        let target = format!("path:{}#{attr}", flake.display());
        self.nix(&[
            "eval",
            "--json",
            "--no-update-lock-file",
            &target,
            "--apply",
            apply,
        ])
    }

    /// The `bin` of spira-env, built for this system.
    fn environment(&self) -> Result<BTreeSet<String>, String> {
        let flake = self.flake()?;
        let target = format!("path:{}#spira-env", flake.0.display());
        let args = [
            "build",
            "--no-link",
            "--print-out-paths",
            "--no-update-lock-file",
            &target,
        ];
        let mut names = BTreeSet::new();
        for out in self.nix(&args)?.lines() {
            let bin = Path::new(out).join("bin");
            let entries = std::fs::read_dir(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("{}: {e}", bin.display()))?;
                names.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
        Ok(names)
    }

    /// What the Containerfile's `system` stage has on its PATH.
    fn image(&self) -> Result<BTreeSet<String>, String> {
        let toolchain: toml::Table = self
            .text("rust-toolchain.toml")?
            .parse()
            .map_err(|e| format!("rust-toolchain.toml: {e}"))?;
        let channel = toolchain
            .get("toolchain")
            .and_then(|t| t.get("channel"))
            .and_then(|c| c.as_str())
            .ok_or("rust-toolchain.toml names no channel")?;
        let context = Scratch::with(&[("Containerfile", self.text(CONTAINERFILE)?)])?;
        let arg = format!("RUST_VERSION={channel}");
        let file = context.0.join("Containerfile").display().to_string();
        let dir = context.0.display().to_string();
        let engine = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            (self.run)(Tool::Engine, &args)
        };
        let built = engine(&[
            "build",
            "-q",
            "--target",
            "system",
            "--build-arg",
            &arg,
            "-f",
            &file,
            &dir,
        ])?;
        let id = built
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .ok_or("the build named no image")?;
        let listed = engine(&[
            "run",
            "--rm",
            "--network=none",
            id.trim(),
            "sh",
            "-c",
            LIST_PATH,
        ])?;
        Ok(listed.lines().map(str::to_string).collect())
    }

    /// The programs of packages only another system's spira-env has. Their `bin` is listed from
    /// the binary cache: a foreign closure is gigabytes and nothing here can run it.
    fn elsewhere(&self) -> Result<BTreeSet<String>, String> {
        let flake = self.flake()?;
        let systems: Vec<String> = json(&self.eval(&flake.0, "packages", "builtins.attrNames")?)?;
        let packages = |system: &str| -> Result<Vec<Package>, String> {
            json(&self.eval(
                &flake.0,
                &format!("packages.{system}.spira-env.paths"),
                "map (p: { name = p.pname or p.name; out = (p.bin or p).outPath; })",
            )?)
        };
        let here = system();
        let own: BTreeSet<String> = packages(&here)?.into_iter().map(|p| p.name).collect();
        let caches = self.nix(&["config", "show", "substituters"])?;
        let mut names = BTreeSet::new();
        for other in systems.iter().filter(|s| **s != here) {
            for p in packages(other)?
                .into_iter()
                .filter(|p| !own.contains(&p.name))
            {
                let bin = format!("{}/bin", p.out);
                let mut why = "nix names no substituter".to_string();
                let listed = caches.split_whitespace().find_map(|cache| {
                    self.nix(&["store", "ls", "--json", "--store", cache, &bin])
                        .and_then(|t| json::<Listing>(&t))
                        .map_err(|e| why = e)
                        .ok()
                });
                let listed = listed.ok_or_else(|| format!("{bin}: {why}"))?;
                names.extend(listed.entries.into_keys());
            }
        }
        Ok(names)
    }
}

//! The real sccache and the real cargo: the same workspace built in two folders.

use std::path::{Path, PathBuf};
use std::process::Command;

use spira_config::build::{base_dirs, find_on};

/// One sccache server on its own socket and its own disk store, stopped on drop.
struct Cache {
    sccache: PathBuf,
    env: Vec<(String, String)>,
}

impl Cache {
    fn start(at: &Path) -> Cache {
        let path = std::env::var("PATH").unwrap();
        let mut env: Vec<(String, String)> = [
            "PATH",
            "HOME",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
        ]
        .iter()
        .filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?)))
        .collect();
        for (k, f) in [("SCCACHE_DIR", "store"), ("SCCACHE_SERVER_UDS", "sock")] {
            env.push((k.into(), at.join(f).display().to_string()));
        }
        let cache = Cache {
            sccache: find_on(&path, "sccache").expect("sccache on PATH"),
            env,
        };
        cache.sccache(&["--start-server"]);
        cache
    }

    fn sccache(&self, args: &[&str]) -> String {
        let out = Command::new(&self.sccache)
            .env_clear()
            .envs(self.env.iter().cloned())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "sccache {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn hits(&self) -> u64 {
        let json = self.sccache(&["--show-stats", "--stats-format", "json"]);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        v["stats"]["cache_hits"]["counts"]["Rust"]
            .as_u64()
            .unwrap_or(0)
    }

    /// `cargo test` in `tree`, with `settings` on top of the wrapper.
    fn test(&self, tree: &Path, settings: &[(String, String)]) {
        let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .env_clear()
            .envs(self.env.iter().cloned())
            .env("RUSTC_WRAPPER", &self.sccache)
            .env("CARGO_INCREMENTAL", "0")
            .envs(settings.iter().cloned())
            .args(["test", "--offline", "-q"])
            .current_dir(tree)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "cargo test in {}: {}{}",
            tree.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = Command::new(&self.sccache)
            .env_clear()
            .envs(self.env.iter().cloned())
            .arg("--stop-server")
            .output();
    }
}

/// `plain` bakes no folder in; `baked` compiles its own into the library, and its test reads a
/// fixture through it.
fn workspace(root: &Path) {
    let write = |file: &str, text: &str| {
        let p = root.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"plain\", \"baked\"]\nresolver = \"2\"\n",
    );
    for name in ["plain", "baked"] {
        write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
    }
    write("plain/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n");
    write(
        "baked/src/lib.rs",
        "pub fn fixture() -> &'static str {\n    concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/fixture\")\n}\n",
    );
    write("baked/fixture", "here");
    write(
        "baked/tests/reads.rs",
        "#[test]\nfn reads() {\n    assert_eq!(std::fs::read_to_string(baked::fixture()).unwrap(), \"here\");\n}\n",
    );
}

/// Builds folder `one`, then `two`, and returns the second build's cache hits after running its
/// tests again with `one` gone.
fn second_folder_hits(named: bool) -> u64 {
    let t = testkit::TempDir::new("base-dirs");
    let cache = Cache::start(t.path());
    let (one, two) = (t.path().join("one"), t.path().join("two"));
    let settings = |tree: &Path| match named {
        true => base_dirs(tree, Some(&tree.join("target"))),
        false => Vec::new(),
    };
    workspace(&one);
    workspace(&two);
    cache.test(&one, &settings(&one));
    let before = cache.hits();
    cache.test(&two, &settings(&two));
    let hits = cache.hits() - before;
    std::fs::remove_dir_all(&one).unwrap();
    cache.test(&two, &settings(&two));
    hits
}

#[test_id(tbd4k7q)]
#[test]
fn the_same_code_in_a_second_folder_is_a_hit_except_a_crate_that_bakes_its_folder_in() {
    assert_eq!(second_folder_hits(false), 0, "without the setting");
    // `plain` hits; `baked` is compiled again, and its test reads its own folder's fixture.
    assert_eq!(second_folder_hits(true), 1, "with the setting");
}

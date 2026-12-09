//! A manifest directory on disk, as the program reads it: for the tests of what decides from the
//! rows it publishes, which need a real manifest, overlays and logs to read them from.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use watchd::context::Context;

pub struct Site {
    root: PathBuf,
}

impl Site {
    /// The site under `root`, which holds nothing yet.
    pub fn at(root: &Path) -> Site {
        Site { root: root.into() }
    }

    fn put(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the site's directory");
        }
        std::fs::write(&path, text).expect("the site's file");
        path
    }

    /// The harness manifest; `@DIR@` in a row is the site's root.
    pub fn manifest(&self, rows: &str) {
        self.put(
            "watchers",
            &rows.replace("@DIR@", &self.root.display().to_string()),
        );
    }

    /// An overlay file, which adds rows to the manifest; `@DIR@` is the site's root.
    pub fn overlay(&self, file: &str, rows: &str) {
        self.put(
            &format!("overlay/{file}.watchers"),
            &rows.replace("@DIR@", &self.root.display().to_string()),
        );
    }

    /// A log a `log` row names, with `text` as its whole content.
    pub fn log(&self, name: &str, text: &str) -> PathBuf {
        self.put(&format!("{name}.log"), text)
    }

    /// Takes the manifest away.
    pub fn without_manifest(&self) {
        let _ = std::fs::remove_file(self.root.join("watchers"));
    }

    /// What the program reads the site through: the actionable pattern is `ERROR`.
    pub fn context(&self) -> Context {
        Context {
            run: self.root.join("run").display().to_string(),
            watchers: self.root.join("watchers").display().to_string(),
            watchers_overlay: self.root.join("overlay").display().to_string(),
            conf_file: String::new(),
            actionable: "ERROR".into(),
            health_timeout: "1".into(),
            notify_age: "1800".into(),
            id_prefix: String::new(),
            placeholders: HashMap::new(),
            systemctl: "systemctl".into(),
            systemctl_override: None,
            instance: String::new(),
            now: 0,
        }
    }
}

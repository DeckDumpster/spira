//! The programs a move runs, behind one port so a test can stand in for the ones it cannot.

use std::path::Path;
use std::time::Duration;

use spira_config::bounded::bounded_for;

/// Long enough for a download, a clone or an image build.
pub const LONG: u64 = 4 * 3_600;
pub const SHORT: u64 = 300;

#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Ran {
    pub fn said(&self) -> String {
        let text = format!("{}\n{}", self.out.trim(), self.err.trim());
        text.trim()
            .lines()
            .map(spira_config::redact::redact_line)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub trait Host {
    fn run(&self, argv: &[&str], cwd: Option<&Path>, secs: u64) -> Ran;

    fn pause(&self, long: Duration) {
        std::thread::sleep(long);
    }

    /// Stdout of a command that must succeed.
    fn must(&self, argv: &[&str], cwd: Option<&Path>, secs: u64) -> Result<String, String> {
        let ran = self.run(argv, cwd, secs);
        match ran.code {
            0 => Ok(ran.out),
            code => Err(format!(
                "`{}` exited {code}: {}",
                argv.join(" "),
                ran.said()
            )),
        }
    }

    fn git(&self, repo: &Path, args: &[&str]) -> Ran {
        let mut argv = vec!["git"];
        argv.extend(args);
        self.run(&argv, Some(repo), LONG)
    }
}

pub struct Live;

impl Host for Live {
    fn run(&self, argv: &[&str], cwd: Option<&Path>, secs: u64) -> Ran {
        let Some((program, args)) = argv.split_first() else {
            return Ran::default();
        };
        // batch-job: a move downloads, clones and builds; the caller names each step's bound.
        let mut cmd = bounded_for(program, &secs.to_string());
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        match cmd.output() {
            Ok(o) => Ran {
                code: o.status.code().unwrap_or(1),
                out: String::from_utf8_lossy(&o.stdout).into_owned(),
                err: String::from_utf8_lossy(&o.stderr).into_owned(),
            },
            Err(e) => Ran {
                code: 127,
                out: String::new(),
                err: format!("{program}: {e}"),
            },
        }
    }
}

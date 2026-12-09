//! The `batcher` command line: its flags as one value, parsed from an argv alone so a caller
//! that is not a process (a replay) reads the same flags the production argv carries.

use std::path::PathBuf;

use spira_config::process::cfg;

#[derive(Debug, Default)]
pub struct Opts {
    pub cmd: String,
    pub repo: String,
    pub run: Option<PathBuf>,
    pub db: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub round_vm: Option<PathBuf>,
    pub suites: Option<String>,
    pub members: Option<String>,
    pub evidence: Option<String>,
    pub reds: Option<PathBuf>,
    pub after_pass: Option<PathBuf>,
    pub record: Option<PathBuf>,
    pub wt: Option<PathBuf>,
    pub base: Option<String>,
    pub batch: Option<String>,
    pub by: Option<String>,
    pub reason: Option<String>,
    pub all: bool,
    pub out: Option<PathBuf>,
    pub json: bool,
    pub bead: Option<String>,
}

/// `argv` as the process was started: the program name, the command, its repo, then flags.
pub fn parse(argv: &[String]) -> Result<Opts, String> {
    let mut a = argv.iter().skip(1).cloned();
    let cmd = a.next().ok_or("missing command")?;
    let mut a = a.peekable();
    let repo = if a.peek().is_some_and(|f| f.starts_with("--")) {
        String::new()
    } else {
        a.next().unwrap_or_default()
    };
    let mut o = Opts {
        cmd,
        repo,
        ..Opts::default()
    };
    while let Some(f) = a.next() {
        let mut val = || a.next().ok_or(format!("{f} needs a value"));
        match f.as_str() {
            "--run" => o.run = Some(val()?.into()),
            "--db" => o.db = Some(val()?.into()),
            "--home" => o.home = Some(val()?.into()),
            "--round-vm" => o.round_vm = Some(val()?.into()),
            "--suites" => o.suites = Some(val()?),
            "--members" => o.members = Some(val()?),
            "--evidence" => o.evidence = Some(val()?),
            "--reds" => o.reds = Some(val()?.into()),
            "--after-pass" => o.after_pass = Some(val()?.into()),
            "--record" => o.record = Some(val()?.into()),
            "--wt" => o.wt = Some(val()?.into()),
            "--base" => o.base = Some(val()?),
            "--batch" => o.batch = Some(val()?),
            "--repo" => o.repo = val()?,
            "--by" => o.by = Some(val()?),
            "--reason" => o.reason = Some(val()?),
            "--all" => o.all = true,
            "--json" => o.json = true,
            bead if !bead.starts_with("--") && o.cmd == "pairs" && o.bead.is_none() => {
                o.bead = Some(bead.to_string())
            }
            "--out" => o.out = Some(val()?.into()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(o)
}

impl Opts {
    /// What no flag named: `home` is the checkout this process runs from (a per-copy fact the
    /// caller reads), SPIRA_RUN and SPIRA_DB are registered keys read through `cfg`.
    pub fn with_ambient(mut self, home: Option<PathBuf>) -> Result<Opts, String> {
        if self.home.is_none() {
            self.home = home;
        }
        for (slot, key) in [(&mut self.run, "SPIRA_RUN"), (&mut self.db, "SPIRA_DB")] {
            if slot.is_none() {
                let v = cfg(key)?;
                if !v.trim().is_empty() {
                    *slot = Some(PathBuf::from(v));
                }
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::parse;
    use spira_test_id::test_id;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tpsphn8)]
    #[test]
    fn a_repo_given_before_the_flags_is_the_repo() {
        let o = parse(&argv(&[
            "batcher", "cut", "r", "--json", "--by", "operator",
        ]))
        .unwrap();
        assert_eq!((o.cmd.as_str(), o.repo.as_str()), ("cut", "r"));
        assert!(o.json);
        assert_eq!(o.by.as_deref(), Some("operator"));
    }

    #[test_id(t80l7v9)]
    #[test]
    fn a_flag_with_no_value_is_refused() {
        assert!(parse(&argv(&["batcher", "cut", "r", "--run"]))
            .unwrap_err()
            .contains("--run needs a value"));
    }

    #[test_id(thfze7p)]
    #[test]
    fn an_unknown_flag_is_refused() {
        assert!(parse(&argv(&["batcher", "cut", "r", "--nope"])).is_err());
    }
}

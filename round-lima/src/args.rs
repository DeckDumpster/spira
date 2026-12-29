//! `--flag value` words.

use std::collections::BTreeMap;

pub struct Args(BTreeMap<String, String>);

impl Args {
    pub fn parse(words: &[String]) -> Result<Args, String> {
        let mut got = BTreeMap::new();
        let mut it = words.iter();
        while let Some(flag) = it.next() {
            let name = flag
                .strip_prefix("--")
                .ok_or_else(|| format!("unexpected word {flag:?}"))?;
            let value = it.next().ok_or_else(|| format!("--{name} has no value"))?;
            if got.insert(name.to_string(), value.clone()).is_some() {
                return Err(format!("--{name} is given twice"));
            }
        }
        Ok(Args(got))
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn need(&self, name: &str) -> Result<&str, String> {
        self.get(name).ok_or_else(|| format!("--{name} is missing"))
    }

    /// A value that becomes a directory, a ref and a unit name.
    pub fn name(&self, flag: &str) -> Result<&str, String> {
        let v = self.need(flag)?;
        let plain = v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if v.is_empty() || v.starts_with(['.', '-']) || v.contains("..") || !plain {
            return Err(format!("--{flag} {v:?} is not a plain name"));
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Result<Args, String> {
        Args::parse(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
    }

    #[test_id(tpy4eev)]
    #[test]
    fn a_missing_repeated_or_bare_word_is_refused_by_name() {
        assert_eq!(args(&["--round", "r"]).unwrap().need("round"), Ok("r"));
        for (given, say) in [
            (&["round"][..], "round"),
            (&["--round"], "--round has no value"),
            (&["--round", "a", "--round", "b"], "twice"),
        ] {
            let e = args(given).map(drop).unwrap_err();
            assert!(e.contains(say), "{e}");
        }
        assert!(args(&[]).unwrap().need("round").is_err());
    }

    #[test_id(t602tky)]
    #[test]
    fn a_name_that_could_leave_its_directory_or_end_a_ref_is_refused() {
        for bad in ["", "..", "a..b", ".a", "-a", "a/b", "a b", "a;b", "a\nb"] {
            assert!(
                args(&["--round", bad]).unwrap().name("round").is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(
            args(&["--round", "r-auto_1.2"]).unwrap().name("round"),
            Ok("r-auto_1.2")
        );
    }
}

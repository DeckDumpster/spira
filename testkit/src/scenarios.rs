//! A data-driven test program: its list of tests is the scenario files under a directory, read
//! when the program starts, and it speaks the part of libtest's protocol nextest uses. A file
//! with an `id` is one test, listed as `<path without .toml, / as ::>::<id>`; a file without one
//! is no test. A file names a `check` the program compiled in, or a `driver` the program plays.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// What a scenario file asks the program to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plays {
    Check(String),
    Driver(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scenario {
    pub name: String,
    pub id: String,
    pub path: PathBuf,
    pub ignored: bool,
    pub plays: Plays,
}

fn valid_id(id: &str) -> bool {
    id.len() == 7
        && id.starts_with('t')
        && id[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
}

/// Every scenario under `dir` that carries an `id`; a repeated or malformed id is an error.
pub fn discover(dir: &Path) -> Result<Vec<Scenario>, String> {
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    let mut by_id: BTreeMap<String, Scenario> = BTreeMap::new();
    for path in files {
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let Some(s) = read(dir, &path, &text).map_err(|e| format!("{}: {e}", path.display()))?
        else {
            continue;
        };
        if let Some(other) = by_id.get(&s.id) {
            return Err(format!(
                "{}: id {} is also {}'s",
                path.display(),
                s.id,
                other.path.display()
            ));
        }
        by_id.insert(s.id.clone(), s);
    }
    let mut all: Vec<Scenario> = by_id.into_values().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = e.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            walk(&path, out)?;
        } else if path.extension().is_some_and(|x| x == "toml") {
            out.push(path);
        }
    }
    Ok(())
}

fn read(root: &Path, path: &Path, text: &str) -> Result<Option<Scenario>, String> {
    let doc: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let Some(id) = doc.get("id") else {
        return Ok(None);
    };
    let id = id
        .as_str()
        .filter(|i| valid_id(i))
        .ok_or_else(|| format!("id {id} is not a test id: t and six of 0-9a-z"))?
        .to_string();
    let named = |k: &str| doc.get(k).and_then(toml::Value::as_str).map(str::to_string);
    let plays = match (named("check"), named("driver")) {
        (Some(c), None) => Plays::Check(c),
        (None, Some(d)) => Plays::Driver(d),
        _ => return Err("a scenario with an id names a check or a driver, one of them".into()),
    };
    let ignored = match doc.get("ignored") {
        None => false,
        Some(v) => v.as_bool().ok_or("ignored is true or false")?,
    };
    let mut name: Vec<String> = path
        .strip_prefix(root)
        .unwrap_or(path)
        .with_extension("")
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    name.push(id.clone());
    Ok(Some(Scenario {
        name: name.join("::"),
        id,
        path: path.to_path_buf(),
        ignored,
        plays,
    }))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub list: bool,
    pub ignored: bool,
    pub include_ignored: bool,
    pub exact: bool,
    pub skip: Vec<String>,
    pub filters: Vec<String>,
    /// A directory of scenario files in place of the program's own.
    pub scenarios: Option<PathBuf>,
}

/// libtest's flags as nextest and the unit tier's scripts pass them, and `--scenarios <dir>`.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match arg.as_str() {
            "--list" => a.list = true,
            "--ignored" => a.ignored = true,
            "--include-ignored" => a.include_ignored = true,
            "--exact" => a.exact = true,
            "--nocapture" | "--show-output" | "-q" | "--quiet" => {}
            "--skip" => a.skip.push(value("--skip")?),
            "--scenarios" => a.scenarios = Some(PathBuf::from(value("--scenarios")?)),
            "--format" | "--test-threads" | "--color" | "--logfile" => {
                value(arg)?;
            }
            f if f.starts_with("--format=")
                || f.starts_with("--test-threads=")
                || f.starts_with("--color=") => {}
            f if f.starts_with('-') => return Err(format!("unknown flag {f}")),
            filter => a.filters.push(filter.to_string()),
        }
    }
    Ok(a)
}

/// The scenarios the filters name (all when none) minus those a `--skip` names.
pub fn select<'a>(all: &'a [Scenario], a: &Args) -> Vec<&'a Scenario> {
    let named = |name: &str, f: &str| if a.exact { name == f } else { name.contains(f) };
    all.iter()
        .filter(|s| a.filters.is_empty() || a.filters.iter().any(|f| named(&s.name, f)))
        .filter(|s| !a.skip.iter().any(|f| named(&s.name, f)))
        .collect()
}

/// The program: lists or plays what `argv` selects, as libtest writes it. Exit code 0; 101 when a
/// scenario failed; 2 for a usage or discovery fault. `play` runs one scenario and may panic.
pub fn run_program(
    argv: &[String],
    default_dir: &Path,
    play: &dyn Fn(&Scenario) -> Result<(), String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let a = match parse_args(argv) {
        Ok(a) => a,
        Err(why) => return fault(err, why),
    };
    let dir = a
        .scenarios
        .clone()
        .unwrap_or_else(|| default_dir.to_path_buf());
    let all = match discover(&dir) {
        Ok(all) => all,
        Err(why) => return fault(err, why),
    };
    let picked = select(&all, &a);
    if a.list {
        for s in picked.iter().filter(|s| !a.ignored || s.ignored) {
            let _ = writeln!(out, "{}: test", s.name);
        }
        return 0;
    }
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    for s in picked {
        let wanted = a.include_ignored || (a.ignored == s.ignored);
        if !wanted {
            skipped += 1;
            let _ = writeln!(out, "test {} ... ignored", s.name);
            continue;
        }
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| play(s)));
        match ran.unwrap_or_else(|_| Err("panicked".to_string())) {
            Ok(()) => {
                passed += 1;
                let _ = writeln!(out, "test {} ... ok", s.name);
            }
            Err(why) => {
                failed += 1;
                let _ = writeln!(
                    out,
                    "test {} ... FAILED\n---- {} ----\n{why}",
                    s.name, s.name
                );
            }
        }
    }
    let verdict = if failed == 0 { "ok" } else { "FAILED" };
    let _ = writeln!(
        out,
        "test result: {verdict}. {passed} passed; {failed} failed; {skipped} ignored"
    );
    if failed == 0 {
        0
    } else {
        101
    }
}

fn fault(err: &mut dyn Write, why: String) -> i32 {
    let _ = writeln!(err, "scenarios: {why}");
    2
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn dir(files: &[(&str, &str)]) -> crate::TempDir {
        let d = crate::TempDir::new("scenarios");
        for (p, text) in files {
            let path = d.path().join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        d
    }

    fn run(
        d: &Path,
        flags: &[&str],
        play: &dyn Fn(&Scenario) -> Result<(), String>,
    ) -> (i32, String) {
        let argv: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_program(&argv, d, play, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap() + &String::from_utf8(err).unwrap(),
        )
    }

    fn never(_: &Scenario) -> Result<(), String> {
        Err("played".into())
    }

    const A: &str = "id = \"t0aaaaa\"\ncheck = \"a\"\n";
    const B: &str = "id = \"t0bbbbb\"\ncheck = \"b\"\n";

    #[test_id(tkwnv29)]
    #[test]
    fn a_file_added_after_a_listing_is_in_the_next_one_with_its_id_last() {
        let d = dir(&[("m/a.toml", A)]);
        assert_eq!(
            run(d.path(), &["--list"], &never),
            (0, "m::a::t0aaaaa: test\n".into())
        );
        std::fs::write(d.path().join("m/b.toml"), B).unwrap();
        assert_eq!(
            run(d.path(), &["--list", "--format", "terse"], &never).1,
            "m::a::t0aaaaa: test\nm::b::t0bbbbb: test\n"
        );
    }

    #[test_id(txvku8x)]
    #[test]
    fn a_scenario_whose_id_a_skip_names_is_neither_listed_nor_played() {
        let d = dir(&[("a.toml", A), ("b.toml", B)]);
        let played = RefCell::new(Vec::new());
        let play = |s: &Scenario| {
            played.borrow_mut().push(s.id.clone());
            Ok(())
        };
        assert_eq!(
            run(d.path(), &["--list", "--skip", "::t0aaaaa"], &play).1,
            "b::t0bbbbb: test\n"
        );
        assert_eq!(run(d.path(), &["--skip", "::t0aaaaa"], &play).0, 0);
        assert_eq!(*played.borrow(), ["t0bbbbb"]);
    }

    #[test_id(tt5ydvs)]
    #[test]
    fn a_file_with_no_id_is_no_test_and_a_repeated_or_malformed_id_is_refused() {
        let d = dir(&[("shipped.toml", "driver = \"loop\"\n"), ("a.toml", A)]);
        assert_eq!(run(d.path(), &["--list"], &never).1, "a::t0aaaaa: test\n");
        let twice = dir(&[("a.toml", A), ("b.toml", A)]);
        assert!(discover(twice.path()).unwrap_err().contains("t0aaaaa"));
        for bad in [
            "id = \"T0\"\ncheck = \"x\"\n",
            "id = \"t0aaaaa\"\n",
            "id = \"t0aaaaa\"\ncheck = \"x\"\ndriver = \"y\"\n",
        ] {
            let d = dir(&[("a.toml", bad)]);
            assert_eq!(run(d.path(), &["--list"], &never).0, 2, "{bad}");
        }
    }

    #[test_id(t57i0fu)]
    #[test]
    fn an_ignored_scenario_is_listed_with_the_rest_alone_under_ignored_and_played_only_when_asked()
    {
        let d = dir(&[
            (
                "s.toml",
                "id = \"t0sssss\"\ncheck = \"s\"\nignored = true\n",
            ),
            ("a.toml", A),
        ]);
        assert_eq!(
            run(d.path(), &["--list"], &never).1,
            "a::t0aaaaa: test\ns::t0sssss: test\n"
        );
        assert_eq!(
            run(d.path(), &["--list", "--ignored"], &never).1,
            "s::t0sssss: test\n"
        );
        let (code, out) = run(d.path(), &["--exact", "s::t0sssss"], &never);
        assert!(code == 0 && out.contains("s::t0sssss ... ignored"), "{out}");
        let (code, out) = run(d.path(), &["--exact", "s::t0sssss", "--ignored"], &never);
        assert!(code == 101 && out.contains("played"), "{out}");
    }

    #[test_id(t07s0dx)]
    #[test]
    fn exact_plays_the_one_named_and_a_failing_or_panicking_scenario_exits_101() {
        let d = dir(&[("a.toml", A), ("b.toml", B)]);
        let play = |s: &Scenario| match s.id.as_str() {
            "t0bbbbb" => panic!("expected"),
            _ => Ok(()),
        };
        let (code, out) = run(d.path(), &["--exact", "a::t0aaaaa", "--nocapture"], &play);
        assert!(
            code == 0 && out.contains("test a::t0aaaaa ... ok") && !out.contains("b::t0bbbbb"),
            "{out}"
        );
        let (code, out) = run(d.path(), &["--exact", "b::t0bbbbb"], &play);
        assert!(
            code == 101 && out.contains("test b::t0bbbbb ... FAILED"),
            "{out}"
        );
        assert_eq!(run(d.path(), &["--bogus"], &play).0, 2);
    }
}

//! Where a unit gate's build phase went: cargo's `--timings` report read back.

use serde_json::Value;
use std::collections::BTreeSet;

/// Where `cargo build --timings` leaves the latest report, under the tree's target directory.
pub const REPORT: &str = "target/cargo-timings/cargo-timing.html";

const SLOWEST: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub package: String,
    pub kind: String,
    pub secs: f64,
    pub start: f64,
}

/// What names a compiled unit in both reports of a phase: package, version, target and mode.
pub type Key = (String, String, String, String);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Build {
    pub compiled: u64,
    pub fresh: u64,
    pub slowest: Vec<Unit>,
    pub units: BTreeSet<Key>,
    /// Compiles of a unit an earlier report already compiled: the builds resolved something differently.
    pub twice: u64,
}

impl Build {
    /// Two reports of one trial's builds as one: counts summed, the slowest units of both.
    pub fn plus(mut self, o: Build) -> Build {
        self.compiled += o.compiled;
        self.fresh += o.fresh;
        self.twice += o.twice + self.units.intersection(&o.units).count() as u64;
        self.units.extend(o.units);
        self.slowest.extend(o.slowest);
        self.slowest.sort_by(|a, b| b.secs.total_cmp(&a.secs));
        self.slowest.truncate(SLOWEST);
        self
    }

    /// `package/kind:secs@start,…`, slowest first; one token, so gate.log stays splittable.
    pub fn slowest_field(&self) -> String {
        if self.slowest.is_empty() {
            return "-".into();
        }
        let u: Vec<String> = self
            .slowest
            .iter()
            .map(|u| format!("{}/{}:{:.1}@{:.1}", u.package, u.kind, u.secs, u.start))
            .collect();
        u.join(",")
    }

    /// The gate.log fields after the phases.
    pub fn suffix(&self) -> String {
        format!(
            " compiled={} fresh={} slowest={} twice={}",
            self.compiled,
            self.fresh,
            self.slowest_field(),
            self.twice
        )
    }
}

fn kind(target: &str) -> String {
    let t = target.trim();
    let quoted = t.split('"').nth(1).filter(|k| !k.is_empty());
    let mode = t.rsplit_once('(').and_then(|(_, m)| m.strip_suffix(')'));
    match (quoted, mode) {
        (None, None) => "lib".into(),
        (Some(k), None) => k.into(),
        (None, Some(m)) => m.into(),
        (Some(k), Some(m)) => format!("{k}-{m}"),
    }
}

fn summary(html: &str, label: &str) -> Option<u64> {
    html.split_once(&format!("<td>{label}:</td><td>"))?
        .1
        .split('<')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// The report's units and counts. None when the report is not a cargo timing report.
pub fn parse(html: &str) -> Option<Build> {
    let data = html.split_once("const UNIT_DATA = ")?.1;
    let units = serde_json::Deserializer::from_str(data)
        .into_iter::<Value>()
        .next()?
        .ok()?;
    let units = units.as_array()?;
    let text = |u: &Value, field: &str| u[field].as_str().unwrap_or("").to_string();
    let keys = units
        .iter()
        .map(|u| {
            let [name, version, target, mode] =
                ["name", "version", "target", "mode"].map(|f| text(u, f));
            (name, version, target, mode)
        })
        .collect();
    let mut all: Vec<Unit> = units
        .iter()
        .map(|u| Unit {
            package: u["name"].as_str().unwrap_or("?").to_string(),
            kind: kind(u["target"].as_str().unwrap_or("")),
            secs: u["duration"].as_f64().unwrap_or(0.0),
            start: u["start"].as_f64().unwrap_or(0.0),
        })
        .collect();
    all.sort_by(|a, b| b.secs.total_cmp(&a.secs));
    all.truncate(SLOWEST);
    Some(Build {
        compiled: summary(html, "Dirty units").unwrap_or(0),
        fresh: summary(html, "Fresh units").unwrap_or(0),
        slowest: all,
        units: keys,
        twice: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT_HTML: &str = r#"<table><tr><td>Fresh units:</td><td>3</td></tr>
<tr><td>Dirty units:</td><td>7</td></tr>
<tr><td>Total units:</td><td>10</td></tr></table>
<script>
const UNIT_DATA = [
  {"i":0,"name":"runtime","version":"0.1.0","mode":"todo","target":"","start":4.2,"duration":88.4},
  {"i":1,"name":"gate","version":"0.1.0","mode":"todo","target":" gate \"bin\" (test)","start":90.0,"duration":31.0},
  {"i":2,"name":"a","version":"0.1.0","mode":"todo","target":"","start":0.1,"duration":0.5},
  {"i":3,"name":"b","version":"0.1.0","mode":"todo","target":" build-script-build \"custom-build\"","start":0.2,"duration":9.0},
  {"i":4,"name":"c","version":"0.1.0","mode":"todo","target":"","start":0.3,"duration":1.0},
  {"i":5,"name":"d","version":"0.1.0","mode":"todo","target":"","start":0.4,"duration":2.0},
  {"i":6,"name":"e","version":"0.1.0","mode":"todo","target":"","start":0.5,"duration":3.0}
];
const x = 1;
</script>"#;

    #[test_id(t2cwjdh)]
    #[test]
    fn the_five_slowest_units_come_from_the_report_slowest_first() {
        let b = parse(REPORT_HTML).unwrap();
        assert_eq!(
            b.slowest_field(),
            "runtime/lib:88.4@4.2,gate/bin-test:31.0@90.0,b/custom-build:9.0@0.2,e/lib:3.0@0.5,d/lib:2.0@0.4"
        );
    }

    #[test_id(ttvjovq)]
    #[test]
    fn compiled_and_fresh_counts_are_the_reports_dirty_and_fresh_units() {
        let b = parse(REPORT_HTML).unwrap();
        assert_eq!((b.compiled, b.fresh), (7, 3));
    }

    #[test_id(tpeostq)]
    #[test]
    fn a_file_that_is_not_a_timing_report_yields_nothing() {
        assert_eq!(parse("<html>hi</html>"), None);
    }

    #[test_id(t9zkqou)]
    #[test]
    fn the_gate_log_suffix_has_every_field() {
        let b = parse(REPORT_HTML).unwrap();
        assert!(b
            .suffix()
            .starts_with(" compiled=7 fresh=3 slowest=runtime/lib:88.4@4.2,"));
        assert!(b.suffix().contains(" twice="), "{}", b.suffix());
    }

    fn report(units: &str) -> Build {
        parse(&format!("const UNIT_DATA = [{units}];")).unwrap()
    }

    #[test_id(thz70us)]
    #[test]
    fn two_reports_count_the_units_both_compiled() {
        let bins = report(
            r#"{"name":"tokio","mode":"todo","target":"","start":0.0,"duration":2.0},
               {"name":"runtime","mode":"todo","target":"","start":2.0,"duration":3.0}"#,
        );
        let tests = report(
            r#"{"name":"tokio","mode":"todo","target":"","start":0.0,"duration":2.5},
               {"name":"runtime","mode":"todo","target":" (test)","start":2.5,"duration":9.0},
               {"name":"runtime","mode":"run-custom-build","target":"","start":2.5,"duration":0.1}"#,
        );
        assert!(bins.suffix().ends_with(" twice=0"), "{}", bins.suffix());
        let both = bins.plus(tests).suffix();
        assert!(both.ends_with(" twice=1"), "{both}");
    }

    #[test_id(tubv02k)]
    #[test]
    fn two_versions_of_a_package_are_two_units() {
        let unit = |v: &str| {
            report(&format!(
                r#"{{"name":"rand","version":"{v}","mode":"todo","target":"","start":0.0,"duration":2.0}}"#
            ))
        };
        let both = unit("0.8.5").plus(unit("0.9.0"));
        assert_eq!(both.twice, 0, "{both:?}");
        assert_eq!(unit("0.9.0").plus(unit("0.9.0")).twice, 1);
    }
}

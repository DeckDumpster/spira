//! One record per certification pass, whatever repo or lane ran it: the `cert-pass` family.
//! A pass that ends with no record is a lost verified result, so the record is a closed shape
//! that refuses what it cannot place: an unknown cause is an error, never a free-text string.

use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub const FAMILY: &str = "cert-pass";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Green,
    RedAttributed,
    OverCap,
    VmLost,
    Infra,
    ContentionFlake,
}

impl Cause {
    pub const ALL: [Cause; 6] = [Cause::Green, Cause::RedAttributed, Cause::OverCap, Cause::VmLost, Cause::Infra, Cause::ContentionFlake];

    pub fn as_str(self) -> &'static str {
        match self {
            Cause::Green => "green",
            Cause::RedAttributed => "red-attributed",
            Cause::OverCap => "over-cap",
            Cause::VmLost => "vm-lost",
            Cause::Infra => "infra",
            Cause::ContentionFlake => "contention-flake",
        }
    }

    pub fn parse(s: &str) -> Result<Cause, String> {
        Cause::ALL.into_iter().find(|c| c.as_str() == s).ok_or_else(|| {
            let all: Vec<&str> = Cause::ALL.iter().map(|c| c.as_str()).collect();
            format!("loss cause {s:?} is not one of {}", all.join(", "))
        })
    }

    /// The verdict a pass with this cause can carry.
    pub fn verdict(self) -> &'static str {
        match self {
            Cause::Green => "green",
            Cause::RedAttributed | Cause::ContentionFlake => "red",
            Cause::OverCap | Cause::VmLost | Cause::Infra => "incomplete",
        }
    }

    /// From a lane's exit code: 0 green, 1 red, 124/137 the wall, else the lane or the VM was lost.
    pub fn from_exit(rc: i32, vm_lost: bool) -> Cause {
        match rc {
            0 => Cause::Green,
            1 => Cause::RedAttributed,
            124 | 137 => Cause::OverCap,
            _ if vm_lost => Cause::VmLost,
            _ => Cause::Infra,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Read from old rows only; nothing writes it.
    Ec2,
    Proxmox,
    Local,
    Host,
}

impl Place {
    pub fn as_str(self) -> &'static str {
        match self {
            Place::Ec2 => "ec2",
            Place::Proxmox => "proxmox",
            Place::Local => "local",
            Place::Host => "host",
        }
    }

    pub fn parse(s: &str) -> Result<Place, String> {
        [Place::Ec2, Place::Proxmox, Place::Local, Place::Host].into_iter().find(|p| p.as_str() == s).ok_or_else(|| format!("where {s:?} is not one of ec2, proxmox, local, host"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassRecord {
    pub repo: String,
    pub batch: String,
    pub pass: String,
    pub members: Vec<String>,
    pub instance_type: String,
    pub vcpus: Option<u32>,
    pub place: Place,
    pub capacity_wait_s: u64,
    pub boot_s: u64,
    pub build_s: u64,
    pub suites_s: u64,
    /// Wall seconds the attribution legs ran, summed; already inside `suites_s`, so not in the total.
    pub attribution_s: u64,
    pub cause: Cause,
    pub detail: String,
    /// Seconds each fence of the round took on the VM (`fence-<name>.result`), by name.
    pub fences: Vec<(String, u64)>,
    /// Largest bytes the pass held on its VM's disk (round-work, TMPDIR, podman, scratch); `None` when unread.
    pub disk_peak_b: Option<u64>,
    /// The unit tier's build and run seconds, nextest test count, and ten slowest tests as `<binary>/<test>:secs,…`; zero and empty when the pass recorded none.
    pub unit_build_secs: u64,
    pub unit_run_secs: u64,
    pub unit_tests: u64,
    pub unit_slowest: String,
}

/// The largest byte count the pass's DISK lines (`round-vm: DISK <phase> <label> <bytes> <path>`) put on a
/// `total` or `peak` label (`sample` lines are the VM sampler's readings); an `unread` figure or the lower-bound suffix `+unread` never counts as a zero.
pub fn disk_peak_bytes(text: &str) -> Option<u64> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.strip_prefix("round-vm: DISK ")?.split_whitespace();
            let (_phase, label, bytes) = (f.next()?, f.next()?, f.next()?);
            if label != "total" && label != "peak" {
                return None;
            }
            bytes.split('+').next()?.parse::<u64>().ok()
        })
        .max()
}

impl PassRecord {
    pub fn validate(&self) -> Result<(), String> {
        for (name, v) in [("repo", &self.repo), ("batch", &self.batch), ("pass", &self.pass)] {
            if v.trim().is_empty() {
                return Err(format!("a pass record needs a {name}"));
            }
        }
        Ok(())
    }

    pub fn fields(&self) -> Vec<(String, Value)> {
        let f = |k: &str, v: Value| (k.to_string(), v);
        vec![
            f("repo", self.repo.clone().into()),
            f("batch", self.batch.clone().into()),
            f("pass", self.pass.clone().into()),
            f("members", self.members.clone().into()),
            f("instance_type", self.instance_type.clone().into()),
            f("vcpus", self.vcpus.map_or(Value::Null, Value::from)),
            f("where", self.place.as_str().into()),
            f("capacity_wait_s", self.capacity_wait_s.into()),
            f("boot_s", self.boot_s.into()),
            f("build_s", self.build_s.into()),
            f("suites_s", self.suites_s.into()),
            f("attribution_s", self.attribution_s.into()),
            f("verdict", self.cause.verdict().into()),
            f("cause", self.cause.as_str().into()),
            f("detail", self.detail.clone().into()),
            f("fence_s", Value::Object(self.fences.iter().map(|(n, v)| (n.clone(), Value::from(*v))).collect())),
            f("disk_peak_b", self.disk_peak_b.map_or(Value::Null, Value::from)),
            f("unit_build_secs", self.unit_build_secs.into()),
            f("unit_run_secs", self.unit_run_secs.into()),
            f("unit_tests", self.unit_tests.into()),
            f("unit_slowest", self.unit_slowest.clone().into()),
        ]
    }

    pub fn from_row(row: &Value) -> Result<PassRecord, String> {
        let s = |k: &str| row.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("row has no {k}"));
        let n = |k: &str| row.get(k).and_then(Value::as_u64).ok_or_else(|| format!("row has no numeric {k}"));
        let rec = PassRecord {
            repo: s("repo")?,
            batch: s("batch")?,
            pass: s("pass")?,
            members: row.get("members").and_then(Value::as_array).map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            instance_type: s("instance_type")?,
            vcpus: row.get("vcpus").and_then(Value::as_u64).map(|v| v as u32),
            place: Place::parse(&s("where")?)?,
            capacity_wait_s: n("capacity_wait_s")?,
            boot_s: n("boot_s")?,
            build_s: n("build_s")?,
            suites_s: n("suites_s")?,
            attribution_s: row.get("attribution_s").and_then(Value::as_u64).unwrap_or(0),
            cause: Cause::parse(&s("cause")?)?,
            detail: s("detail").unwrap_or_default(),
            fences: row.get("fence_s").and_then(Value::as_object).map(|o| o.iter().filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n))).collect()).unwrap_or_default(),
            disk_peak_b: row.get("disk_peak_b").and_then(Value::as_u64),
            unit_build_secs: row.get("unit_build_secs").and_then(Value::as_u64).unwrap_or(0),
            unit_run_secs: row.get("unit_run_secs").and_then(Value::as_u64).unwrap_or(0),
            unit_tests: row.get("unit_tests").and_then(Value::as_u64).unwrap_or(0),
            unit_slowest: s("unit_slowest").unwrap_or_default(),
        };
        rec.validate()?;
        Ok(rec)
    }

    /// Appends this pass's one row to `<root>/tsd/cert-pass.jsonl`.
    pub fn write(&self, root: &Path, host: &str, ts: &str) -> Result<(), String> {
        self.validate()?;
        let line = crate::build_row(ts, host, FAMILY, &self.fields())?;
        crate::append_line(&crate::family_path(root, FAMILY), &line)
    }

    /// Pushes this pass's phases and verdict to the metrics store; the JSONL row stays the record.
    pub fn push_metrics(&self, sink: &spira_otel::metrics::MetricsSink) {
        use spira_otel::metrics::Point;
        let place = self.place.as_str();
        let labels = [("repo", self.repo.as_str()), ("instance_type", self.instance_type.as_str()), ("place", place), ("verdict", self.cause.verdict()), ("cause", self.cause.as_str())];
        let secs = |name, v: u64| Point::Seconds { name, value: v as f64 };
        sink.push(
            &[
                secs("spira_cert_pass_capacity_wait_seconds", self.capacity_wait_s),
                secs("spira_cert_pass_boot_seconds", self.boot_s),
                secs("spira_cert_pass_build_seconds", self.build_s),
                secs("spira_cert_pass_suites_seconds", self.suites_s),
                secs("spira_cert_pass_attribution_seconds", self.attribution_s),
                secs("spira_cert_pass_total_seconds", self.capacity_wait_s + self.boot_s + self.build_s + self.suites_s),
                Point::Count { name: "spira_cert_pass_verdicts", value: 1 },
                Point::Count { name: "spira_cert_pass_causes", value: 1 },
            ],
            &labels,
        );
        self.push_fence_metrics(sink);
    }

    /// One push per fence: its seconds, labelled with the fence.
    pub fn push_fence_metrics(&self, sink: &spira_otel::metrics::MetricsSink) {
        use spira_otel::metrics::Point;
        for (fence, s) in &self.fences {
            sink.push(&[Point::Seconds { name: "spira_cert_pass_fence_seconds", value: *s as f64 }], &[("repo", self.repo.as_str()), ("place", self.place.as_str()), ("fence", fence.as_str())]);
        }
    }
}

/// Checks that every `(repo, batch, pass)` expected has exactly one row in `text`, and counts
/// passes by key, not lines: a line that is not a pass record is not a pass.
pub fn exactly_one(text: &str, expected: &[(&str, &str, &str)]) -> Result<(), String> {
    let mut seen: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
        if row.get("family").and_then(Value::as_str) != Some(FAMILY) {
            continue;
        }
        if let Ok(r) = PassRecord::from_row(&row) {
            *seen.entry((r.repo, r.batch, r.pass)).or_default() += 1;
        }
    }
    let mut bad = Vec::new();
    for (repo, batch, pass) in expected {
        let n = seen.get(&(repo.to_string(), batch.to_string(), pass.to_string())).copied().unwrap_or(0);
        if n != 1 {
            bad.push(format!("{repo}/{batch}/{pass}: {n} records"));
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("; "))
    }
}

/// Reads `key=value` fields from a CLI into a record: the door for lanes that are not round-vm.
pub fn from_args(args: &[String]) -> Result<PassRecord, String> {
    let mut m: Map<String, Value> = Map::new();
    let mut members = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let key = args[i].strip_prefix("--").ok_or_else(|| format!("unexpected argument {:?}", args[i]))?;
        i += 1;
        let val = args.get(i).ok_or_else(|| format!("--{key} needs a value"))?;
        i += 1;
        match key {
            "members" => members = val.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
            "repo" | "batch" | "pass" | "instance-type" | "where" | "cause" | "detail" => {
                m.insert(key.replace('-', "_"), Value::String(val.clone()));
            }
            "vcpus" | "capacity-wait-s" | "boot-s" | "build-s" | "suites-s" | "attribution-s" => {
                let n: u64 = val.parse().map_err(|_| format!("--{key} must be a whole number"))?;
                m.insert(key.replace('-', "_"), Value::from(n));
            }
            other => return Err(format!("unknown option --{other}")),
        }
    }
    m.insert("members".into(), members.into());
    m.entry("instance_type").or_insert(Value::String(String::new()));
    for k in ["capacity_wait_s", "boot_s", "build_s", "suites_s", "attribution_s"] {
        m.entry(k).or_insert(Value::from(0));
    }
    m.insert("where".into(), m.get("where").cloned().ok_or("--where is required")?);
    let rec = PassRecord::from_row(&Value::Object(m))?;
    if rec.place == Place::Ec2 {
        return Err("where ec2 only reads old rows: no pass runs there".into());
    }
    Ok(rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tau6rtk)]
    #[test]
    fn a_cause_outside_the_closed_set_is_refused() {
        assert!(Cause::parse("flaky").is_err());
        for c in Cause::ALL {
            assert_eq!(Cause::parse(c.as_str()), Ok(c));
        }
    }

    #[test_id(teku1h3)]
    #[test]
    fn a_host_round_is_a_place_a_row_can_carry() {
        assert_eq!(Place::parse("host"), Ok(Place::Host));
        assert_eq!(Place::Host.as_str(), "host");
        let a: Vec<String> = "--repo r --batch b --pass 1 --where host --cause green".split(' ').map(String::from).collect();
        assert_eq!(from_args(&a).unwrap().place, Place::Host);
    }

    #[test_id(tszwihb)]
    #[test]
    fn a_pass_carries_its_attribution_seconds_and_an_older_row_reads_as_zero() {
        let a: Vec<String> = "--repo r --batch b --pass 1 --where host --cause green --attribution-s 42".split(' ').map(String::from).collect();
        let r = from_args(&a).unwrap();
        let mut row: serde_json::Map<String, Value> = r.fields().into_iter().collect();
        assert_eq!(row["attribution_s"], Value::from(42));
        assert_eq!(PassRecord::from_row(&Value::Object(row.clone())).unwrap().attribution_s, 42);
        row.remove("attribution_s");
        assert_eq!(PassRecord::from_row(&Value::Object(row)).unwrap().attribution_s, 0);
    }

    #[test_id(tvuu4zb)]
    #[test]
    fn exit_codes_map_to_their_causes() {
        assert_eq!(Cause::from_exit(0, false), Cause::Green);
        assert_eq!(Cause::from_exit(1, false), Cause::RedAttributed);
        assert_eq!(Cause::from_exit(124, false), Cause::OverCap);
        assert_eq!(Cause::from_exit(2, true), Cause::VmLost);
        assert_eq!(Cause::from_exit(3, false), Cause::Infra);
    }

    #[test_id(t7t7jex)]
    #[test]
    fn an_old_ec2_row_still_reads_and_no_new_one_can_be_written() {
        let a: Vec<String> = "--repo r --batch b --pass 1 --where proxmox --cause green".split(' ').map(String::from).collect();
        let mut row: serde_json::Map<String, Value> = from_args(&a).unwrap().fields().into_iter().collect();
        row.insert("where".into(), "ec2".into());
        assert_eq!(PassRecord::from_row(&Value::Object(row)).unwrap().place, Place::Ec2);
        let a: Vec<String> = "--repo r --batch b --pass 1 --where ec2 --cause green".split(' ').map(String::from).collect();
        assert!(from_args(&a).unwrap_err().contains("old rows"));
    }

    #[test_id(txgjudi)]
    #[test]
    fn from_args_builds_a_forge_batch_record() {
        let a: Vec<String> = "--repo r --batch b --pass 1 --where proxmox --cause vm-lost --vcpus 8 --members a,b".split(' ').map(String::from).collect();
        let r = from_args(&a).unwrap();
        assert_eq!((r.cause, r.vcpus, r.members.len()), (Cause::VmLost, Some(8), 2));
        assert!(from_args(&["--repo".into(), "r".into()]).is_err());
    }

    #[test_id(tl5iecn)]
    #[test]
    fn a_pass_carries_its_unit_timings_through_its_row_and_an_older_row_reads_them_as_empty() {
        let a: Vec<String> = "--repo r --batch b --pass 1 --where proxmox --cause green".split(' ').map(String::from).collect();
        let mut r = from_args(&a).unwrap();
        (r.unit_build_secs, r.unit_run_secs, r.unit_tests, r.unit_slowest) = (41, 73, 12, "a/t:2.5".into());
        let mut row: serde_json::Map<String, Value> = r.fields().into_iter().collect();
        assert_eq!(PassRecord::from_row(&Value::Object(row.clone())).unwrap(), r);
        for k in ["unit_build_secs", "unit_run_secs", "unit_tests", "unit_slowest"] {
            row.remove(k);
        }
        let old = PassRecord::from_row(&Value::Object(row)).unwrap();
        assert_eq!((old.unit_build_secs, old.unit_run_secs, old.unit_tests, old.unit_slowest.as_str()), (0, 0, 0, ""));
    }

    #[test_id(td1hoqy)]
    #[test]
    fn a_pass_records_its_disk_peak_through_its_row_and_an_unread_one_stays_null() {
        let a: Vec<String> = "--repo r --batch b --pass 1 --where proxmox --cause green".split(' ').map(String::from).collect();
        let mut r = from_args(&a).unwrap();
        assert_eq!(r.disk_peak_b, None);
        r.disk_peak_b = Some(4_000_000_000);
        let row: serde_json::Map<String, Value> = r.fields().into_iter().collect();
        assert_eq!(PassRecord::from_row(&Value::Object(row)).unwrap().disk_peak_b, Some(4_000_000_000));
        r.disk_peak_b = None;
        let row: serde_json::Map<String, Value> = r.fields().into_iter().collect();
        assert_eq!(row["disk_peak_b"], Value::Null);
    }

    #[test_id(til9a85)]
    #[test]
    fn the_disk_peak_is_the_largest_total_or_peak_and_unread_is_none() {
        let text = "round-vm: DISK start total 100 -\nround-vm: DISK build cargo-target 9999 /t\nround-vm: DISK build total 700+unread -\nround-vm: DISK suites peak 500 -\nround-vm: DISK suites total unread -\n";
        assert_eq!(disk_peak_bytes(text), Some(700));
        assert_eq!(disk_peak_bytes("round-vm: DISK suites peak unread -\n"), None);
    }

    #[test_id(t021e8j)]
    #[test]
    fn the_peak_is_the_largest_sample_and_stays_after_usage_falls_back() {
        let lines = "round-vm: DISK start total 1000 -\nround-vm: DISK sample total 1500 -\nround-vm: DISK sample total 9000 -\nround-vm: DISK sample total 2000 -\nround-vm: DISK sample total unread -\nround-vm: DISK suites total 2000 -\n";
        assert_eq!(disk_peak_bytes(lines), Some(9000));
        let unread = "round-vm: DISK sample total unread -\nround-vm: DISK sample total unread -\nround-vm: DISK suites total unread -\n";
        assert_eq!(disk_peak_bytes(unread), None);
    }
}

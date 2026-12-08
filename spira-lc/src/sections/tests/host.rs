//! The Host section end to end: `watchtower::host_section::run` against the control store's
//! in-memory backend through the verbs a deployed watchtower pass calls, on the rig's virtual
//! clock, with `certify_par` held by a fake `spira-config` and the stale counts by a fake `target-reap`.

use std::cell::Cell;

use reconciler_engine::lc::Lc;
use spira_desired_state::sections::host;
use watchtower::fsstat::Usage;
use watchtower::host_section::{self as hs, Cfg, Config, Ports, Reaper, Report, Sample, Stale};

use super::*;

struct Dispatch<'a, B: Backend>(&'a Rig<B>);

impl<B: Backend> Lc for Dispatch<'_, B> {
    fn call(&self, args: &[String]) -> (i32, Value) {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        self.0.call(&argv, None)
    }
}

struct Par(Cell<u64>);

impl Config for Par {
    fn get(&self, key: &str) -> Result<u64, String> {
        assert_eq!(key, host::CERTIFY_PAR_KEY);
        Ok(self.0.get())
    }
}

struct Stales {
    scratch: u64,
    targets: u64,
}

impl Reaper for Stales {
    fn stale(&self, what: Stale) -> Result<u64, String> {
        Ok(match what {
            Stale::Scratch => self.scratch,
            Stale::Targets => self.targets,
        })
    }
}

fn secs(r: &Rig<MemBackend>) -> u64 {
    r.clock.now_ms() / 1000
}

fn cfg() -> Cfg {
    Cfg {
        scratch: "scratch".into(),
        worktrees: "worktrees".into(),
        root: "/".into(),
        psi_dir: "psi".into(),
    }
}

/// The 2026-10-31 host samples: scratch 15% free, the worktree disk 94% full, root 40% free, and
/// the io pressure file as the kernel writes it.
fn day_1031() -> Sample {
    let usage = |p: &str| {
        let (avail_mib, size_mib) = match p {
            "scratch" => (1500, 10_000),
            "worktrees" => (600, 10_000),
            "/" => (4_000, 10_000),
            _ => return None,
        };
        Some(Usage {
            avail_mib,
            size_mib,
            used_pct: 100 - avail_mib * 100 / size_mib,
            tmpfs: false,
        })
    };
    let read = |p: &str| {
        (p == "psi/io").then(|| "some avg10=60.00 avg60=70.00 avg300=55.00 total=1\nfull avg10=70.00 avg60=77.00 avg300=52.00 total=2\n".to_string())
    };
    hs::sample(&cfg(), &usage, &read)
}

fn calm() -> Sample {
    Sample {
        scratch: Some(0.9),
        worktrees: Some(0.9),
        root: Some(0.9),
        io: Some(3.0),
    }
}

struct World {
    r: Rig<MemBackend>,
    par: Par,
    stale: Stales,
}

fn world(par: u64, scratch: u64, targets: u64) -> World {
    let r = rig();
    let fragment =
        parse_fragment(include_str!("../../../../desired-state/examples/host.toml")).unwrap();
    for s in spira_desired_state::compose::section_specs(&compose(&[fragment]).unwrap()) {
        r.apply_spec(&s);
    }
    World {
        r,
        par: Par(Cell::new(par)),
        stale: Stales { scratch, targets },
    }
}

impl World {
    fn run(&self, sample: &Sample) -> Result<Report, String> {
        hs::run(
            &Ports {
                lc: &Dispatch(&self.r),
                config: &self.par,
                reaper: &self.stale,
            },
            secs(&self.r),
            sample,
        )
    }

    fn section(&self) -> Value {
        self.r.ok(&["section", "get", "Host/host"], None)["section"].clone()
    }
}

fn condition(s: &Value, type_: &str) -> String {
    s["status"]["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == type_)
        .unwrap()["status"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test_id(t5viedw)]
#[test]
fn the_1031_samples_read_as_the_manifest_levels_and_distance_and_no_24h_field_enters_it() {
    let w = world(2, 20, 20);
    assert!(w.run(&day_1031()).unwrap().published);
    let s = w.section();
    let st = &s["status"];
    assert_eq!(
        st[host::SCRATCH],
        json!({ "value": 0.15, "window": "level" })
    );
    assert_eq!(
        st[host::WORKTREES],
        json!({ "value": 0.06, "window": "level" })
    );
    assert_eq!(st[host::ROOT], json!({ "value": 0.4, "window": "level" }));
    assert_eq!(st[host::IO], json!({ "value": 52.0, "window": "5m" }));
    assert_eq!(
        st[host::CERTIFY_PAR],
        json!({ "value": 2.0, "window": "level" })
    );
    assert!(st.get(host::SHED_FROM).is_none());

    let parsed = spira_desired_state::section::parse_section(&s).unwrap();
    let kind = spira_desired_state::sections::lookup(host::NAME).unwrap();
    // scratch (0.30-0.15)/0.30 + worktrees (0.20-0.06)/0.20 + io (52-40)/40 = 0.5 + 0.7 + 0.3.
    assert!((parsed.distance_value(kind).unwrap().unwrap() - 1.5).abs() < 1e-9);
    let spec = parsed.spec.clone();
    let targets = hs::targets_of(Some(&parsed)).expect("the shipped spec is seeded");
    assert_eq!(spec.len(), 3);
    assert!(
        (hs::distance(&day_1031(), &targets).unwrap() - 1.5).abs() < 1e-9,
        "the status core and the kind's expression agree"
    );
    for word in host::DISTANCE
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
        .filter(|w| w.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
    {
        if word == "max" {
            continue;
        }
        let window = st[word]["window"]
            .as_str()
            .unwrap_or_else(|| panic!("{word} is a status field"));
        assert_ne!(window, "24h", "{word} is a 24 h field in the distance");
    }
    assert_eq!(
        [
            host::SCRATCH_SHORT,
            host::DISK_SHORT,
            host::IO_PRESSURE,
            host::HOST_SHEDDING,
            host::SHED
        ]
        .map(|c| condition(&s, c)),
        ["True", "True", "True", "False", "False"]
    );
}

#[test_id(txihs15)]
#[test]
fn a_term_that_cannot_be_read_publishes_nothing_and_the_section_ages_into_stale() {
    let w = world(2, 0, 0);
    assert!(w.run(&calm()).unwrap().published);
    w.r.clock.advance(16 * MIN);
    let mut blind = calm();
    blind.io = None;
    let rep = w.run(&blind).unwrap();
    assert_eq!(
        (rep.published, rep.unreadable.clone()),
        (false, vec![host::IO])
    );
    let snap = w.r.ok(&["section", "snapshot"], None);
    let item = snap["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["section"]["kind"] == host::NAME)
        .unwrap()
        .clone();
    assert_eq!(
        item["freshness"]["state"],
        json!("Stale"),
        "a guess is never carried"
    );
    assert!(hs::distance(
        &blind,
        &hs::targets_of(None).unwrap_or(hs::Targets {
            scratch: 0.3,
            worktrees: 0.2,
            io: 40.0
        })
    )
    .is_none());
}

#[test_id(t3bojdv)]
#[test]
fn an_unchanged_section_is_published_again_only_at_its_keepalive_and_a_silent_watchtower_reads_stale(
) {
    let w = world(2, 0, 0);
    assert!(w.run(&calm()).unwrap().published);
    w.r.clock.advance(MIN);
    assert!(
        !w.run(&calm()).unwrap().published,
        "the same status inside the keepalive"
    );
    w.r.clock.advance(5 * MIN);
    assert!(w.run(&calm()).unwrap().published, "the keepalive");
    let freshness = |r: &Rig<MemBackend>| {
        let snap = r.ok(&["section", "snapshot"], None);
        let item = snap["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["section"]["kind"] == host::NAME)
            .unwrap()
            .clone();
        item["freshness"]["state"].clone()
    };
    assert_eq!(freshness(&w.r), json!("Fresh"));
    w.r.clock.advance(16 * MIN);
    assert_eq!(
        freshness(&w.r),
        json!("Stale"),
        "when the watchtower stops publishing"
    );
}

#[test_id(trukshm)]
#[test]
fn a_config_that_cannot_state_certify_par_stops_the_pass_before_it_publishes_anything() {
    struct Unreadable;
    impl Config for Unreadable {
        fn get(&self, key: &str) -> Result<u64, String> {
            Err(format!("{key} is unreadable"))
        }
    }
    let w = world(2, 0, 0);
    let head = w.r.head();
    let e = hs::run(
        &Ports {
            lc: &Dispatch(&w.r),
            config: &Unreadable,
            reaper: &w.stale,
        },
        secs(&w.r),
        &calm(),
    )
    .unwrap_err();
    assert!(e.contains("unreadable"), "{e}");
    assert_eq!(w.r.head(), head);
}

#[test_id(tdbutpy)]
#[test]
fn a_published_shed_is_carried_until_certify_par_is_back_where_it_began() {
    let w = world(2, 0, 0);
    let shed = hs::Host {
        sample: calm(),
        certify_par: 2,
        shed_from: Some(3),
        stale_scratch: 0,
        stale_targets: 0,
    };
    let body = hs::section_body(&hs::status_of(None, &shed, secs(&w.r)).0, secs(&w.r));
    w.r.ok(
        &[
            "section",
            "publish-status",
            "--actor",
            host::OWNER,
            "--expect-rev",
            &w.r.rev_of("Host/host"),
        ],
        Some(&body),
    );
    w.run(&calm()).unwrap();
    let s = w.section();
    assert_eq!(
        (
            s["status"][host::SHED_FROM]["value"].as_f64(),
            condition(&s, host::HOST_SHEDDING)
        ),
        (Some(3.0), "True".into())
    );
    w.par.0.set(3);
    w.run(&calm()).unwrap();
    let s = w.section();
    assert!(s["status"].get(host::SHED_FROM).is_none(), "{s}");
    assert_eq!(condition(&s, host::HOST_SHEDDING), "False");
}

#[test_id(tyflc46)]
#[test]
fn a_sample_inside_each_resolution_reads_as_the_stored_one_and_commits_nothing_at_the_keepalive() {
    let w = world(2, 0, 0);
    let head = w.r.head();
    assert!(w.run(&calm()).unwrap().published);
    w.r.clock.advance(hs::KEEPALIVE_SECS * 1000);
    let noisy = Sample {
        io: Some(3.3),
        root: Some(0.901),
        ..calm()
    };
    w.run(&noisy).unwrap();
    assert_eq!(w.r.head(), head + 1, "the store's head moved once");
    let st = w.section()["status"].clone();
    assert_eq!(
        (
            st[host::IO]["value"].as_f64(),
            st[host::ROOT]["value"].as_f64()
        ),
        (Some(3.0), Some(0.9)),
        "{st}"
    );
}

#[test_id(t3wknm7)]
#[test]
fn a_sample_that_moves_past_its_resolution_is_written_at_once_and_flips_the_condition_it_crosses() {
    let w = world(2, 0, 0);
    let under = Sample {
        io: Some(39.5),
        ..calm()
    };
    w.run(&under).unwrap();
    assert_eq!(condition(&w.section(), host::IO_PRESSURE), "False");
    w.r.clock.advance(MIN);
    assert!(
        w.run(&Sample {
            io: Some(40.5),
            ..calm()
        })
        .unwrap()
        .published
    );
    let s = w.section();
    assert_eq!(s["status"][host::IO]["value"], 40.5);
    assert_eq!(condition(&s, host::IO_PRESSURE), "True");
}

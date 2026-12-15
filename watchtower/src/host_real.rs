//! The Host section's ports on the real box: the config for `certify_par`, `target-reap`'s dry
//! run for the stale counts, the store's socket for the section, and the statvfs and `/proc/pressure`
//! reads the sample is made of.

use std::path::{Path, PathBuf};

use reconciler_engine::lc::{Lc, Socket};
use spira_otel::metrics::{MetricsSink, Point};

use crate::host_section::{self as hs, Cfg, Config, Ports, Reaper, Stale};

/// The filesystem root, where the host section measures the root role.
pub const ROOT_PATH: &str = system_paths::ROOT;

/// The config as it is on disk now.
pub struct SpiraConfig;

impl Config for SpiraConfig {
    fn get(&self, key: &str) -> Result<u64, String> {
        let name = key.to_ascii_uppercase().replace('.', "_");
        let v = spira_config::process::fresh(std::slice::from_ref(&name))?
            .remove(&name)
            .ok_or_else(|| format!("{key} is not declared"))?;
        v.parse()
            .map_err(|_| format!("{key} is {v:?}, not a whole number"))
    }
}

/// `target-reap`'s dry run over the worktrees directory, which counts what is stale.
pub struct TargetReap {
    pub worktrees: PathBuf,
}

/// The count after `verb` (`would remove` / `removed`) on the first line that carries one.
pub fn count_after(out: &str, verb: &str) -> Option<u64> {
    out.lines().find_map(|l| {
        let rest = l.split_once(&format!("{verb} "))?.1;
        rest.split_whitespace().next()?.parse().ok()
    })
}

impl TargetReap {
    fn count_in_process(&self, what: Stale) -> Result<String, String> {
        let mut args: Vec<String> = ["--dry-run", "--fraction", "1"].map(String::from).to_vec();
        if what == Stale::Scratch {
            args.push("--scratch".into());
        }
        args.extend(["--worktrees".into(), self.worktrees.display().to_string()]);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        match testenv::target_reap::run(&args, &mut out, &mut err) {
            0 => Ok(String::from_utf8_lossy(&out).into_owned()),
            code => Err(format!(
                "target-reap exited {code}: {}",
                String::from_utf8_lossy(&err).trim()
            )),
        }
    }
}

impl Reaper for TargetReap {
    fn stale(&self, what: Stale) -> Result<u64, String> {
        let out = self.count_in_process(what)?;
        count_after(&out, "would remove")
            .ok_or_else(|| format!("target-reap said no count: {out:?}"))
    }
}

/// Each base as (the role of the mount that holds it, its path); a base no mount holds is left out.
pub fn bases_of(mountinfo: &str, bases: &[PathBuf]) -> Vec<(String, String)> {
    bases
        .iter()
        .filter_map(|b| {
            let path = b.to_string_lossy().into_owned();
            Some((hs::mount_role(mountinfo, &path)?, path))
        })
        .collect()
}

/// The paths the roles are measured at: `scratch` and `psi_dir` are the probes' own, as the
/// caller resolved them, and the worktrees sit under the run directory at the declared subdir.
pub fn cfg_of(run: &Path, scratch: Option<String>, psi_dir: Option<String>) -> Result<Cfg, String> {
    let mountinfo = std::fs::read_to_string(system_paths::PROC_SELF_MOUNTINFO).unwrap_or_default();
    let bases = bases_of(&mountinfo, &spira_config::build_dir::configured_bases());
    Ok(Cfg {
        bases,
        loadavg: system_paths::PROC_LOADAVG.to_string(),
        cpu_online: system_paths::SYS_CPU_ONLINE.to_string(),
        scratch: scratch.unwrap_or_else(|| system_paths::TMP.to_string()),
        worktrees: run
            .join(spira_config::process::cfg("SPIRA_HOST_WORKTREE_SUBDIR")?)
            .to_string_lossy()
            .into_owned(),
        root: ROOT_PATH.to_string(),
        psi_dir: psi_dir.unwrap_or_else(pressure_topic::psi_dir),
    })
}

/// Pushes the absolute readings as gauges, fire-and-forget; a reading not taken is not pushed.
pub fn push_gauges(sink: &MetricsSink, g: &hs::Gauges) {
    for (role, free, size) in &g.fs {
        sink.push(
            &[
                Point::Gauge {
                    name: "spira_host_fs_free_bytes",
                    value: *free as f64,
                },
                Point::Gauge {
                    name: "spira_host_fs_size_bytes",
                    value: *size as f64,
                },
            ],
            &[("role", role)],
        );
    }
    let bare = [
        ("spira_host_io_full_avg60", g.io_full_avg60),
        ("spira_host_load1", g.load1),
        ("spira_host_cores", g.cores.map(|c| c as f64)),
    ];
    for (name, value) in bare {
        if let Some(value) = value {
            sink.push(&[Point::Gauge { name, value }], &[]);
        }
    }
}

/// One watchtower pass over the section, at the real box.
pub fn pass(now: u64, cfg: &Cfg) -> Result<String, String> {
    let lc = Socket(spira_store::lc_call::LcClient::configured()?);
    let sink = MetricsSink::for_component(
        spira_config::process::metrics_endpoint().as_deref(),
        "watchtower",
    );
    pass_with(now, cfg, &lc, &sink, &|p| crate::fsstat::usage(p), &|p| {
        std::fs::read_to_string(p).ok()
    })
}

/// [`pass`] over the store, the sink and the readings it is given. The gauges are pushed before
/// the store is asked, so a store that cannot answer does not silence them.
pub fn pass_with(
    now: u64,
    cfg: &Cfg,
    lc: &dyn Lc,
    sink: &MetricsSink,
    usage: &dyn Fn(&str) -> Option<crate::fsstat::Usage>,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let reaper = TargetReap {
        worktrees: PathBuf::from(&cfg.worktrees),
    };
    push_gauges(sink, &hs::gauges(cfg, usage, read));
    let sample = hs::sample(cfg, usage, read);
    let r = hs::run(
        &Ports {
            lc,
            config: &SpiraConfig,
            reaper: &reaper,
        },
        now,
        &sample,
    )?;
    let unreadable = if r.unreadable.is_empty() {
        String::new()
    } else {
        format!(", not published: cannot read {}", r.unreadable.join(" "))
    };
    Ok(format!(
        "watchtower: host section{}{unreadable}",
        if r.published {
            " — published"
        } else {
            " — unchanged"
        }
    ))
}

/// One pass over the host section, as the sentinel's conditions check ran it after its probes.
pub fn section(run: &Path, now: u64) -> Result<String, String> {
    let getenv = crate::process::getenv;
    cfg_of(
        run,
        getenv("SPIRA_TMP_PROBE_PATH"),
        Some(pressure_topic::psi_dir()),
    )
    .and_then(|c| pass(now, &c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsstat::Usage;
    use std::collections::BTreeMap;

    struct Down;

    impl Lc for Down {
        fn call(&self, _: &[String]) -> (i32, serde_json::Value) {
            (1, serde_json::Value::Null)
        }
    }

    fn cfg() -> Cfg {
        Cfg {
            scratch: "s".into(),
            worktrees: "w".into(),
            root: "r".into(),
            psi_dir: "psi".into(),
            bases: vec![("ssd-b".into(), "b".into())],
            loadavg: "load".into(),
            cpu_online: "online".into(),
        }
    }

    fn usage(path: &str) -> Option<Usage> {
        let (avail_mib, size_mib) = match path {
            "r" => (100, 1000),
            "s" => (5, 50),
            "w" => (7, 70),
            "b" => (9, 90),
            _ => return None,
        };
        Some(Usage {
            avail_mib,
            size_mib,
            used_pct: 0,
            tmpfs: false,
        })
    }

    fn run(files: &[(&str, &str)]) -> BTreeMap<(String, Option<String>), f64> {
        let files: BTreeMap<String, String> = files
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let (_, samples) = spira_otel::metrics::fixture::capture(|sink| {
            let _ = pass_with(0, &cfg(), &Down, sink, &usage, &|p| files.get(p).cloned());
        });
        samples
            .into_iter()
            .filter(|s| s.name.starts_with("spira_host_"))
            .map(|s| ((s.name, s.labels.get("role").cloned()), s.value))
            .collect()
    }

    const MIB: f64 = 1048576.0;
    const PSI: &str = "some avg10=0.00 avg60=1.00 avg300=2.00 total=1\nfull avg10=0.00 avg60=12.50 avg300=3.00 total=1\n";

    #[test_id(tr8qhjz)]
    #[test]
    fn a_pass_pushes_each_roles_free_and_size_bytes_the_io_avg60_load_and_cores() {
        let got = run(&[
            ("psi/io", PSI),
            ("load", "3.25 2.00 1.00 1/100 5\n"),
            ("online", "0-7\n"),
        ]);
        let at = |name: &str, role: Option<&str>| got[&(name.to_string(), role.map(String::from))];
        for (role, free, size) in [
            ("root", 100.0, 1000.0),
            ("scratch", 5.0, 50.0),
            ("worktrees", 7.0, 70.0),
            ("ssd-b", 9.0, 90.0),
        ] {
            assert_eq!(at("spira_host_fs_free_bytes", Some(role)), free * MIB);
            assert_eq!(at("spira_host_fs_size_bytes", Some(role)), size * MIB);
        }
        assert_eq!(at("spira_host_io_full_avg60", None), 12.5);
        assert_eq!(at("spira_host_load1", None), 3.25);
        assert_eq!(at("spira_host_cores", None), 8.0);
    }

    #[test_id(tqndx63)]
    #[test]
    fn an_unreadable_psi_file_pushes_no_io_series_and_the_others_still_go() {
        let got = run(&[("load", "0.50 0 0 1/1 1"), ("online", "0-1")]);
        assert!(!got.keys().any(|(n, _)| n == "spira_host_io_full_avg60"));
        assert_eq!(got[&("spira_host_load1".into(), None)], 0.5);
        assert_eq!(got[&("spira_host_cores".into(), None)], 2.0);
        assert!(got.contains_key(&("spira_host_fs_free_bytes".into(), Some("root".into()))));
    }

    #[test_id(tju3er3)]
    #[test]
    fn a_base_is_named_by_the_basename_of_the_mount_that_holds_it() {
        let abs = |p: &str| format!("{}{p}", system_paths::ROOT);
        let mounts = format!(
            "1 0 8:1 {r} {r} rw - ext4 a b\n2 1 8:16 {r} {} rw - ext4 a b\n",
            abs("srv/ssd-b"),
            r = system_paths::ROOT
        );
        let role = |p: &str| hs::mount_role(&mounts, &abs(p));
        assert_eq!(role("srv/ssd-b/builds").as_deref(), Some("ssd-b"));
        assert_eq!(role("home/x").as_deref(), Some("root"));
        assert_eq!(role("srv/ssd-bb").as_deref(), Some("root"));
        let bases = [abs("srv/ssd-b/builds").into(), abs("srv/ssd-c").into()];
        assert_eq!(
            bases_of(&mounts, &bases),
            [
                ("ssd-b".to_string(), abs("srv/ssd-b/builds")),
                ("root".to_string(), abs("srv/ssd-c"))
            ]
        );
    }

    #[test_id(tj7mtsh)]
    #[test]
    fn online_cores_counts_each_cpu_of_a_list_of_ranges() {
        assert_eq!(hs::online_cores("0-3,6,8-9"), Some(7));
        assert_eq!(hs::online_cores("junk"), None);
    }
}

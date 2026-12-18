//! Host values for rendering a unit template (systemd/render.py's argument set, in Rust) and
//! the render call itself — render.py's own rules, not `release::units::render_from_values`
//! (`release activate`/`install-tarball`'s renderer, which is stricter: any placeholder used
//! with an empty value refuses). That strictness was tried here first and reverted (DESIGN.md
//! "Decisions"): a live `testenv` batch container never sets `SPIRA_DB`/`SPIRA_SNAP_STALE_S`
//! before running this crate's binaries — `install.sh` got them from sourcing conf.sh, which
//! this crate does not — and render.py's original, permissive rule (substitute a known key
//! even when it is empty; refuse only an entirely-unfilled placeholder, plus one special case
//! for `@DOLT@`) is what every caller has actually been relying on. This file is therefore
//! its own renderer, using only [`release::units::placeholders`] and
//! [`release::units::normalize`] (structural parsing that carries no behaviour of its own)
//! from the shared module.

use std::collections::BTreeMap;
use std::path::Path;

/// Everything systemd/render.py's host flags carried, plus the
/// three derived keys it computed (`SPIRA_PROD_COCK`, `SPIRA_PROD_ROOT`, `SPIRA_RELEASE`).
#[derive(Debug, Clone, Default)]
pub struct HostValues {
    pub home: String,
    pub repo: String,
    pub run: String,
    pub db: String,
    pub cockpit: String,
    pub dolt_data: String,
    pub dolt: String,
    pub prod: String,
    pub instance: String,
    pub snap_stale_s: String,
    pub watchtower_start_timeout_s: String,
    pub path_tail: String,
    /// `bin/` of the pinned spira-env, ahead of the system directories on every unit's PATH.
    pub env_bin: String,
    /// `SPIRA_SCCACHE_DAV_ADDR` (sp-xtdqi) — this box's own LAN address for the shared
    /// compilation cache, if any. Empty is a legal value (the template is never installed
    /// when it is, per `manifest::Inputs::sccache_dav_addr_set`), substituted as empty like
    /// `SPIRA_DOLT_DATA` rather than refused, in case a caller ever renders the template
    /// directly (`--render`) without going through the manifest's own gate.
    pub sccache_dav_addr: String,
    /// `SPIRA_SCCACHE_DAV_ROOT`: the directory the shared compilation cache keeps its entries in.
    pub sccache_dav_root: String,
    /// Where the test-only container daemon listens (`SPIRA_TEST_DOCKER_SOCKET`, resolved).
    pub test_docker_socket: String,
    pub repo_map: String,
    pub lc_password_file: String,
    /// `SPIRA_LC_STORE_PATH`: the control store lc-serve is conditioned on. Empty: no store to
    /// wait for.
    pub lc_store_path: String,
    /// The spec SPIRA_TOML names — the one source every rendered unit runs under.
    pub toml: String,
    /// `SPIRA_WATCHDOG_EVERY_SECS`: seconds between the watchdog's passes on its timer.
    pub watchdog_every_s: String,
    /// `SPIRA_DOLT_MEM_LIMIT_MIB` and `SPIRA_DOLT_MEM_MAX_MIB`: the store server's target and kill.
    pub dolt_mem_limit_mib: String,
    pub dolt_mem_max_mib: String,
    /// The MQTT broker's Unix socket, its only listener (`spira_config::broker::socket_path`).
    pub broker_socket: String,
    /// The Unix user a SYSTEM unit runs as (`@SPIRA_UNIT_USER@`); set only by the phase that installs one.
    pub unit_user: String,
}

impl HostValues {
    /// The `@KEY@` -> value map render.py built, including the `SPIRA_PROD` empty-to-`SPIRA_HOME`
    /// fallback and the three derived keys.
    pub fn to_map(&self) -> BTreeMap<String, String> {
        let prod = if self.prod.is_empty() {
            self.home.clone()
        } else {
            self.prod.clone()
        };
        let prod_root = dirname(&prod);
        let mut m = BTreeMap::new();
        m.insert("SPIRA_HOME".into(), self.home.clone());
        m.insert("SPIRA_REPO".into(), self.repo.clone());
        m.insert("SPIRA_RUN".into(), self.run.clone());
        m.insert("SPIRA_DB".into(), self.db.clone());
        m.insert("SPIRA_REPO_MAP".into(), self.repo_map.clone());
        m.insert(
            "SPIRA_LC_PASSWORD_FILE".into(),
            self.lc_password_file.clone(),
        );
        m.insert("SPIRA_LC_STORE_PATH".into(), self.lc_store_path.clone());
        m.insert("SPIRA_TOML".into(), self.toml.clone());
        m.insert("SPIRA_COCKPIT".into(), self.cockpit.clone());
        m.insert("SPIRA_DOLT_DATA".into(), self.dolt_data.clone());
        m.insert(
            "SPIRA_DOLT_MEM_LIMIT_MIB".into(),
            self.dolt_mem_limit_mib.clone(),
        );
        m.insert(
            "SPIRA_DOLT_MEM_MAX_MIB".into(),
            self.dolt_mem_max_mib.clone(),
        );
        m.insert(
            "SPIRA_SCCACHE_DAV_ADDR".into(),
            self.sccache_dav_addr.clone(),
        );
        m.insert(
            "SPIRA_SCCACHE_DAV_ROOT".into(),
            self.sccache_dav_root.clone(),
        );
        m.insert("SPIRA_BROKER_SOCKET".into(), self.broker_socket.clone());
        m.insert(
            "SPIRA_TEST_DOCKER_SOCKET".into(),
            self.test_docker_socket.clone(),
        );
        m.insert("TEST_DOCKER_DIR".into(), dirname(&self.test_docker_socket));
        m.insert("DOLT".into(), self.dolt.clone());
        m.insert("SPIRA_PROD".into(), prod.clone());
        m.insert("SPIRA_INSTANCE".into(), self.instance.clone());
        m.insert("SPIRA_SNAP_STALE_S".into(), self.snap_stale_s.clone());
        m.insert(
            "SPIRA_WATCHTOWER_START_TIMEOUT_S".into(),
            self.watchtower_start_timeout_s.clone(),
        );
        m.insert(
            "SPIRA_PATH_TAIL".into(),
            if self.path_tail.is_empty() {
                String::new()
            } else {
                format!(":{}", self.path_tail)
            },
        );
        m.insert("SPIRA_ENV_PATH".into(), self.env_bin.clone());
        m.insert("SPIRA_PROD_COCK".into(), format!("{prod_root}/cockpit"));
        m.insert("SPIRA_PROD_ROOT".into(), prod_root.clone());
        m.insert("SPIRA_UNIT_USER".into(), self.unit_user.clone());
        m.insert("SPIRA_RELEASE".into(), prod_root);
        m
    }
}

/// `dirname(prod)`, matching Python's `os.path.dirname` (no trailing-slash trimming beyond
/// one level, no symlink resolution — render.py ran this on a string, not a real path).
fn dirname(p: &str) -> String {
    match p.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => p[..i].to_string(),
        None => String::new(),
    }
}

/// Render one template (systemd/render.py's rules). `template_name` is used only for error
/// messages and the `spira-*.timer` `Unit=` rewrite — it need not match `path`'s basename.
pub fn render(
    template_name: &str,
    text: &str,
    host: &HostValues,
    watcher: Option<&str>,
) -> Result<String, String> {
    let map = host.to_map();
    // render.py's own special case, checked against the RAW template before substitution:
    // an empty DOLT is fine for a template that never names it, but a refusal — not a
    // silent empty ExecStart — for one that does.
    if text.contains("@DOLT@") && map.get("DOLT").is_none_or(|v| v.is_empty()) {
        return Err(format!("{template_name}: dolt is not on PATH; install dolt before rendering units that need it"));
    }
    let mut out = text.to_string();
    for k in release::units::placeholders(text) {
        if let Some(v) = map.get(&k) {
            out = out.replace(&format!("@{k}@"), v);
        }
    }
    if let Some(w) = watcher {
        out = out.replace("%i", w);
    }
    if template_name.starts_with("spira-") && template_name.ends_with(".timer") {
        out = out
            .lines()
            .map(|l| {
                match l
                    .strip_prefix("Unit=spira-")
                    .and_then(|r| r.strip_suffix(".service"))
                {
                    Some(name)
                        if !name.is_empty()
                            && name
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') =>
                    {
                        format!("Unit=spira-{name}-{}.service", host.instance)
                    }
                    _ => l.to_string(),
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let left = release::units::placeholders(&out);
    if !left.is_empty() {
        return Err(format!(
            "{template_name} has placeholders nothing fills: {}",
            left.join(", ")
        ));
    }
    Ok(release::units::normalize(&out))
}

/// Render the template at `path`, naming it by its own basename.
pub fn render_file(
    path: &Path,
    host: &HostValues,
    watcher: Option<&str>,
) -> Result<String, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    render(&name, &text, host, watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tny01wh)]
    #[test]
    fn the_test_daemon_starts_from_the_release_and_hands_podman_its_own_store_and_socket() {
        let host = HostValues {
            prod: "rel/current/spira".into(),
            ..hv()
        };
        let template = include_str!("../../systemd/spira-test-docker.service");
        let unit = render("spira-test-docker.service", template, &host, None).unwrap();
        assert_eq!(
            directives(&unit)
                .into_iter()
                .filter(|l| l.starts_with("ExecStart="))
                .collect::<Vec<_>>(),
            [
                "ExecStart=rel/current/spira/docker-test-daemon.sh --root run/test-docker-store \
              --runroot %t/spira-test-docker --transient-store=true system service --time=0 \
              unix://run/test-docker/spira-test-docker.sock"
            ],
            "{unit}"
        );
        assert!(
            directives(&unit).contains(&"RuntimeDirectoryPreserve=yes"),
            "{unit}"
        );
        // The launcher becomes the host's podman with those words, so systemd's main process is podman.
        let launcher = include_str!("../../spira/docker-test-daemon.sh");
        assert_eq!(
            directives(launcher).last(),
            Some(&r#"exec /usr/bin/podman "$@""#),
            "{launcher}"
        );
    }

    #[test_id(tvy26i5)]
    #[test]
    fn the_test_daemon_removes_the_entries_it_cannot_fetch_and_only_those_before_it_serves() {
        let dir = testkit::TempDir::new("daemon-launcher");
        let calls = dir.path().join("calls");
        let podman = dir.path().join("podman");
        testkit::write_exe(
            &podman,
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in *' ps '*) printf 'lost Storage\\nlive Up 2 hours\\nmade Created\\nbroken Up 1 hour\\n' ;; *' inspect '*broken*) exit 1 ;; esac\n",
                calls.display()
            ),
        );
        let launcher = include_str!("../../spira/docker-test-daemon.sh");
        let host_podman = directives(launcher)
            .last()
            .and_then(|l| l.split(' ').nth(1))
            .unwrap();
        let launcher = launcher.replace(host_podman, podman.to_str().unwrap());
        let store = dir.mkdir("store");
        std::fs::create_dir_all(store.join("volumes/lost")).unwrap();
        let root = store.to_str().unwrap();
        let ran = std::process::Command::new("bash")
            .args(["-c", &launcher, "launcher"])
            .args(["--root", root, "system", "service"])
            .status()
            .unwrap();
        assert!(ran.success());
        assert_eq!(
            std::fs::read_to_string(calls)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                format!("--root {root} ps --all --external --format {{{{.ID}}}} {{{{.Status}}}}"),
                format!("--root {root} rm --force lost"),
                format!("--root {root} inspect --format {{{{.ID}}}} live"),
                format!("--root {root} inspect --format {{{{.ID}}}} made"),
                format!("--root {root} inspect --format {{{{.ID}}}} broken"),
                format!("--root {root} rm --force broken"),
                format!("--root {root} volume ls --quiet"),
                format!("unshare find {root}/volumes -mindepth 1 -delete"),
                format!("--root {root} system service"),
            ]
        );
    }

    fn hv() -> HostValues {
        HostValues {
            home: "h/spira".into(),
            repo: "h".into(),
            run: "run".into(),
            db: "db".into(),
            cockpit: "h/cockpit".into(),
            dolt_data: "".into(),
            dolt: "usr/bin/dolt".into(),
            prod: "".into(),
            instance: "prod".into(),
            snap_stale_s: "600".into(),
            watchtower_start_timeout_s: "360".into(),
            path_tail: "".into(),
            env_bin: "h/.local/lib/spira-env/bin".into(),
            lc_store_path: String::new(),
            lc_password_file: "h/lc.credential".into(),
            toml: "h/cfg.toml".into(),
            sccache_dav_addr: "".into(),
            sccache_dav_root: "run/sccache-dav".into(),
            test_docker_socket: "run/test-docker/spira-test-docker.sock".into(),
            repo_map: "".into(),
            watchdog_every_s: "60".into(),
            dolt_mem_limit_mib: "40000".into(),
            dolt_mem_max_mib: "50000".into(),
            unit_user: String::new(),
            broker_socket: "run/fixture-broker.sock".into(),
        }
    }

    fn repo_template(name: &str) -> String {
        let path = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd")
            .join(name);
        render_file(&path, &hv(), None).unwrap()
    }

    fn directives(text: &str) -> Vec<&str> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    }

    fn lc_serve_conditions(store: &str) -> (String, Vec<String>) {
        let path = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/lc-serve.service");
        let out = render_file(
            &path,
            &HostValues {
                lc_store_path: store.into(),
                ..hv()
            },
            None,
        )
        .unwrap();
        let conditions = directives(&out)
            .into_iter()
            .filter(|l| l.starts_with("ConditionPathExists="))
            .map(str::to_string)
            .collect();
        (out, conditions)
    }

    #[test_id(t7v01bv)]
    #[test]
    fn lc_serve_waits_on_the_configured_control_store() {
        assert_eq!(
            lc_serve_conditions("s/control.db").1,
            ["ConditionPathExists=s/control.db"]
        );
    }

    #[test_id(tpu77n2)]
    #[test]
    fn lc_serve_has_no_condition_when_no_control_store_is_configured() {
        let (out, conditions) = lc_serve_conditions("");
        assert_eq!(
            conditions,
            ["ConditionPathExists="],
            "an empty assignment resets the list"
        );
        assert!(!out.contains("@SPIRA_LC_STORE_PATH@"), "{out}");
    }

    #[test_id(txputbj)]
    #[test]
    fn the_broker_listens_on_the_configured_unix_socket_only_and_keeps_what_it_retains() {
        let dir = testkit::TempDir::new("broker-conf");
        let socket = dir.join("fixture-broker.sock").display().to_string();
        let host = HostValues {
            run: dir.path().display().to_string(),
            broker_socket: socket.clone(),
            ..hv()
        };
        let templates = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd");
        crate::broker::place_conf(&templates, &host).unwrap();
        let conf = std::fs::read_to_string(dir.join(crate::broker::CONF_FILE)).unwrap();
        let lines = directives(&conf);
        let listeners: Vec<&&str> = lines
            .iter()
            .filter(|l| l.starts_with("listener "))
            .collect();
        assert_eq!(
            listeners,
            [&format!("listener 0 {socket}").as_str()],
            "one listener, port 0 (a Unix socket, no TCP port): {conf}"
        );
        assert!(!lines.iter().any(|l| l.starts_with("port ")), "{conf}");
        for want in [
            "persistence true",
            "sys_interval 0",
            "max_keepalive 0",
            "allow_anonymous true",
            "connection_messages true",
        ] {
            assert!(lines.contains(&want), "{want}: {conf}");
        }
        let logs: Vec<&&str> = lines.iter().filter(|l| l.starts_with("log_")).collect();
        assert_eq!(
            logs,
            [
                &"log_dest stderr",
                &"log_type error",
                &"log_type warning",
                &"log_type notice"
            ],
            "{conf}"
        );
        assert!(!conf.contains('@'), "{conf}");
    }

    #[test_id(tu6jr9f)]
    #[test]
    fn the_broker_unit_runs_mosquitto_from_spira_env_on_the_rendered_config() {
        let unit = repo_template("spira-broker.service");
        assert!(
            directives(&unit)
                .contains(&"ExecStart=h/.local/lib/spira-env/bin/mosquitto -c run/mosquitto.conf"),
            "{unit}"
        );
        assert!(!unit.contains('@'), "{unit}");
    }

    #[test_id(t3xeh2i)]
    #[test]
    fn the_subscriber_unit_runs_the_releases_spira_sub_under_its_instance_name() {
        let path = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/spira-sub@.service");
        let unit = render_file(&path, &hv(), Some("concierge")).unwrap();
        let want = format!(
            "ExecStart={}/bin/spira-sub run --as concierge",
            hv().to_map()["SPIRA_PROD_ROOT"]
        );
        assert!(directives(&unit).contains(&want.as_str()), "{unit}");
        assert!(!unit.contains('@') && !unit.contains("%i"), "{unit}");
    }

    #[test_id(th6sc9u)]
    #[test]
    fn proc_starts_unit_renders_with_exactly_two_capabilities_and_a_non_root_user() {
        let path = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/spira-proc-starts.service");
        let text = render_file(
            &path,
            &HostValues {
                unit_user: "operator".into(),
                ..hv()
            },
            None,
        )
        .unwrap();
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        assert!(
            lines.contains(&"CapabilityBoundingSet=CAP_BPF CAP_PERFMON"),
            "{text}"
        );
        assert!(
            lines.contains(&"AmbientCapabilities=CAP_BPF CAP_PERFMON"),
            "{text}"
        );
        assert!(lines.contains(&"NoNewPrivileges=yes"), "{text}");
        assert!(lines.contains(&"User=operator"), "{text}");
        assert!(!text.contains('@'), "{text}");
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.starts_with("CapabilityBoundingSet=")
                    || l.starts_with("AmbientCapabilities="))
                .count(),
            2
        );
    }

    #[test_id(tbcdl03)]
    #[test]
    fn prod_falls_back_to_home_and_derives_release_keys() {
        let m = hv().to_map();
        assert_eq!(m["SPIRA_PROD"], "h/spira");
        assert_eq!(m["SPIRA_PROD_ROOT"], "h");
        assert_eq!(m["SPIRA_RELEASE"], "h");
        assert_eq!(m["SPIRA_PROD_COCK"], "h/cockpit");
        assert_eq!(m["SPIRA_PATH_TAIL"], "");
    }

    #[test_id(tvt4xtb)]
    #[test]
    fn an_explicit_prod_is_kept_and_path_tail_gets_a_leading_colon() {
        let mut h = hv();
        h.prod = "rel/current/spira".into();
        h.path_tail = "opt/extra/bin".into();
        let m = h.to_map();
        assert_eq!(m["SPIRA_PROD"], "rel/current/spira");
        assert_eq!(m["SPIRA_PROD_ROOT"], "rel/current");
        assert_eq!(m["SPIRA_RELEASE"], "rel/current");
        assert_eq!(m["SPIRA_PROD_COCK"], "rel/current/cockpit");
        assert_eq!(m["SPIRA_PATH_TAIL"], ":opt/extra/bin");
    }

    #[test_id(tewvklc)]
    #[test]
    fn a_service_renders_and_an_unfilled_placeholder_refuses() {
        let out = render("x.service", "ExecStart=@SPIRA_HOME@/x\n", &hv(), None).unwrap();
        assert_eq!(out, "ExecStart=h/spira/x\n");
        let e = render("y.service", "ExecStart=@NOPE@\n", &hv(), None).unwrap_err();
        assert!(e.contains("NOPE"), "{e}");
    }

    #[test_id(t1an8xy)]
    #[test]
    fn a_known_key_substitutes_even_when_its_value_is_empty() {
        // render.py's own permissive rule: SPIRA_DOLT_DATA is a known key, just an empty one
        // here — substituted as empty, not refused. Real callers never hit this in practice
        // (units.sh only ever installs a template that uses it when SPIRA_DOLT_DATA is set),
        // but a batch container that has not sourced conf.sh leaves other keys
        // (SPIRA_DB, SPIRA_SNAP_STALE_S) genuinely empty and still needs this to render.
        let out = render(
            "z.service",
            "Environment=SPIRA_DOLT_DATA=@SPIRA_DOLT_DATA@\n",
            &hv(),
            None,
        )
        .unwrap();
        assert_eq!(out, "Environment=SPIRA_DOLT_DATA=\n");
        let out = render(
            "w.service",
            "Environment=PATH=/bin@SPIRA_PATH_TAIL@\n",
            &hv(),
            None,
        )
        .unwrap();
        assert_eq!(out, "Environment=PATH=/bin\n");
    }

    #[test_id(trzmxuc)]
    #[test]
    fn dolt_is_the_one_key_refused_when_empty_and_used() {
        let mut h = hv();
        h.dolt = "".into();
        let e = render(
            "dolt-beads.service",
            "ExecStart=@DOLT@ sql-server\n",
            &h,
            None,
        )
        .unwrap_err();
        assert!(e.contains("dolt"), "{e}");
        // A template that never names @DOLT@ is unaffected by DOLT being empty.
        let out = render("other.service", "ExecStart=/bin/true\n", &h, None).unwrap();
        assert_eq!(out, "ExecStart=/bin/true\n");
    }

    #[test_id(tv4ys0v)]
    #[test]
    fn an_instanced_template_substitutes_percent_i() {
        let out = render(
            "spira-sub@.service",
            "ExecStart=/w %i\n",
            &hv(),
            Some("testview"),
        )
        .unwrap();
        assert_eq!(out, "ExecStart=/w testview\n");
    }

    #[test_id(tb5sxdw)]
    #[test]
    fn a_timer_template_gains_the_instance_suffix_on_its_unit_line() {
        let out = render(
            "spira-sentinel.timer",
            "[Unit]\nUnit=spira-sentinel.service\n",
            &hv(),
            None,
        )
        .unwrap();
        assert_eq!(out, "[Unit]\nUnit=spira-sentinel-prod.service\n");
    }
}

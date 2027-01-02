//! The gate's container fences run for real under `bash` against a scripted container client
//! on the selected backend. The other backend's client is a tripwire that logs and fails, so a
//! fence that reaches for it shows in the log.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use testkit::ClearedEnv as _;
use testkit::{git, TempDir};

fn sys_path() -> String {
    testkit::script_path()
}

pub(crate) fn spira() -> PathBuf {
    testkit::manifest_dir()
        .join("../spira")
        .canonicalize()
        .unwrap()
}

const SPIRA_CONFIG: &str =
    "#!/bin/bash\ncase \"$1\" in resolve) cat \"$STUB_RESOLVED\" ;; env-bootstrap) ;; *) exit 1 ;; esac\n";
const RELEASE: &str = "#!/bin/bash\n[ \"$1\" = config-stage ] && printf '%s\\n' \"$STUB_TOML\"\n";
const TRIPWIRE: &str =
    "#!/bin/bash\necho \"$(basename \"$0\") $*\" >> \"$STUB_TRIPWIRE\"\nexit 1\n";
const GATE: &str = r#"#!/bin/bash
[ "$1" != alert-drill ] || exec "$STUB_REAL_GATE" "$@"
[ "$1" != run-guard ] || exec "$STUB_REAL_GATE" "$@"
if [ "$1" = alert-routes ]; then
    while [ $# -gt 0 ]; do case "$1" in --provisioning) from="$2" ;; --out) out="$2" ;; esac; shift; done
    cp -r "$from" "$out"
    exit
fi
if [ "${2:-}" = --follow ]; then
    finished="" listening=""
    : > "$3"
    while IFS= read -r line; do
        echo "$line" >> "$3"
        case "$line" in
        *level=error*) echo "$line"; exit 1 ;;
        *'finished provisioning'*) finished=1 ;;
        *'HTTP Server Listen'*) listening=1 ;;
        esac
        [ -z "$finished" ] || [ -z "$listening" ] || exit 0
    done
    exit 3
fi
in="$(cat)"
[ -n "$in" ] || exit 3
if grep -q 'level=error' <<<"$in"; then grep 'level=error' <<<"$in"; exit 1; fi
grep -q 'finished provisioning' <<<"$in" && grep -q 'HTTP Server Listen' <<<"$in" || exit 3
"#;
/// A `timeout` whose limit on the log follow has already passed: the follow gives what was logged
/// and ends 124. Every other call keeps the real one.
const EXPIRED_FOLLOW: &str = r#"#!/bin/bash
echo "$*" >> "$STUB_LIMITS"
case " $* " in
*" logs -f "*)
    shift
    cmd=()
    for a; do [ "$a" = -f ] || cmd+=("$a"); done
    "${cmd[@]}"
    exit 124 ;;
esac
exec "$(dirname "$0")/../sysbin/timeout" "$@"
"#;
/// The scripted client's `exec` for an alert drill: what is written to a store is kept, and its
/// stand-in relays what the scripted Grafana and the probes send to that store's stand-in.
const DRILL_EXEC: &str = r#"#!/bin/bash
[ "$1" != -i ] || shift
store="$1"; shift
mkdir -p "$STUB_DRILL"
case "$1" in
sh) case "$3" in *samples*) cat >> "$STUB_DRILL/$store.samples" ;; *) cat >/dev/null ;; esac ;;
wget) echo "/probe probe" >> "$STUB_DRILL/$store.heard" ;;
*/stand-in) touch "$STUB_DRILL/$store.heard"; exec tail -n +1 -f "$STUB_DRILL/$store.heard" >&2 ;;
esac
"#;
/// The scripted Grafana, started beside a store: a rule of `$STUB_RULES` (`uid address metric
/// threshold`) notifies when the largest value written for its metric exceeds the threshold;
/// metric `-` is a rule that always fires. A store that cannot be read is heard only from the rules
/// whose provisioned `execErrState` is not `OK`. As the real one does, it takes each address from its
/// environment, and evaluates often enough to fire only with the lowered interval in both its
/// configuration and the provisioning it has mounted, and no hold still counted in minutes.
const DRILL_GRAFANA: &str = r#"#!/bin/bash
store="$1"
mkdir -p "$STUB_DRILL"
touch "$STUB_DRILL/$store.samples"
unreachable=""
! tr '\0' '\n' < "$STUB_RUNS/$store.args" | grep -qx -- -httpListenAddr=:8429 || unreachable=1
args="$(tr '\0' '\n' < "$STUB_RUNS/${store%-v*}-g${store##*-v}.args")"
ini="$(grep -m1 ':/etc/grafana/grafana.ini:ro$' <<<"$args")"
for clock in scheduler_tick_interval min_interval admin_config_poll_interval alertmanager_config_poll_interval; do
    grep -qx "$clock = 1s" "${ini%%:*}" || exit 0
done
grep -qx 'enable = configurableSchedulerTick' "${ini%%:*}" || exit 0
mounted="$(grep -m1 ':/etc/grafana/provisioning:ro$' <<<"$args")"
intervals="$(grep -rhE '^[ -]*interval:' "${mounted%%:*}/alerting")"
[ -n "$intervals" ] && ! grep -qv ': 1s$' <<<"$intervals" || exit 0
! grep -rqE '^ *for: .*[mh]' "${mounted%%:*}/alerting" || exit 0
errs="$(awk '/uid:/ {u=$NF} /execErrState:/ && $NF != "OK" {print u}' "${mounted%%:*}"/alerting/*.yaml)"
while read -r uid address metric threshold; do
    url="$(grep -m1 "^$address=" <<<"$args")"
    case "$url" in "$address=http://127.0.0.1:9999/"*) path="${url##*/}" ;; *) continue ;; esac
    name="$uid"
    if [ -n "$unreachable" ]; then
        grep -qx -- "$uid" <<<"$errs" || continue
        [ "$uid" = spira-metrics-store-unreachable ] || name=DatasourceError
    else
        over=""
        while read -r series value _; do
            case "$series" in "$metric"|"$metric{"*) [ "$value" -le "$threshold" ] || over=1 ;; esac
        done < "$STUB_DRILL/$store.samples"
        [ -n "$over" ] || continue
    fi
    echo "logger=ngalert.sender.router rule_uid=$uid org_id=1 level=info msg=\"Sending alerts to local notifier\" count=1" >> "$STUB_DRILL/${store%-v*}-g${store##*-v}.log"
    if [ "$uid" = "${STUB_LOST:-}" ] && { [ -n "${STUB_LOST_ALWAYS:-}" ] || ! [ -e "$STUB_DRILL/lost-$uid" ]; }; then
        : > "$STUB_DRILL/lost-$uid"
        echo "stand-in: the connection for /$path was reset" >> "$STUB_DRILL/$store.heard"
        echo 'logger=ngalert.notifier.alertmanager org=1 level=error component=dispatcher msg="Notify for alerts failed" num_alerts=1 err="spira-page/webhook[0]: notify retry canceled due to unrecoverable error after 1 attempts: Post \"<redacted>\": read tcp 127.0.0.1:41000->127.0.0.1:9999: read: connection reset by peer"' >> "$STUB_DRILL/${store%-v*}-g${store##*-v}.log"
        continue
    fi
    printf '/%s {"alerts":[{"status":"firing","labels":{"alertname":"%s"},"generatorURL":"http://g/alerting/grafana/%s/view?orgId=1"}]}\n' \
        "$path" "$name" "$uid" >> "$STUB_DRILL/$store.heard"
done < "$STUB_RULES"
if [ -p "$STUB_READING" ]; then exec 9>"$STUB_READING"; echo "$$" >&9; fi
if [ -p "$STUB_DRILLING" ]; then echo "$$" > "$STUB_DRILLING"; fi
"#;
const RULES: &str = "\
spira-forge-calls-without-a-cause SPIRA_ALARM_URL spira_gh_api_calls 0
spira-forge-delivery-over-bound SPIRA_ALARM_URL spira_runtime_forge_delivery_to_act_seconds 10
spira-gate-unit-test-recompiled SPIRA_ALARM_URL spira_gate_unit_test_recompiled_total 0
spira-restart-downtime-over-bound SPIRA_ALARM_URL spira_release_restart_downtime_seconds 0
spira-restart-downtime-without-bound SPIRA_ALARM_URL spira_release_restart_downtime_seconds 0
spira-bead-store-error-burst SPIRA_ALARM_URL spira_bead_store_calls 9
spira-bead-store-all-failing SPIRA_ALARM_URL spira_bead_store_calls 0
spira-builder-sessions-timing-out SPIRA_ALARM_URL spira_tsd_value -1
spira-builder-sessions-not-submitting SPIRA_ALARM_URL spira_tsd_value -1
spira-ci-provision-failed SPIRA_ALARM_URL spira_ci_provision_failed 0
spira-config-resolve-failed SPIRA_ALARM_URL spira_config_resolve_failures 0
spira-landing-pass-slow SPIRA_ALARM_URL spira_component_duration_seconds 1800
spira-lc-requests-over-limit SPIRA_ALARM_URL spira_lc_requests_over 4
spira-lc-requests-mostly-over-limit SPIRA_ALARM_URL spira_lc_requests_over 0
spira-lifecycle-refusal-repeats SPIRA_ALARM_URL spira_tsd_value 2
spira-prod-unit-timed-out SPIRA_ALARM_URL spira_unit_runs 0
spira-release-activate-failed SPIRA_ALARM_URL spira_component_invocations 0
spira-release-verify-failed SPIRA_ALARM_URL spira_component_invocations 0
spira-round-vm-clones-not-up SPIRA_ALARM_URL spira_round_vm_clones 0
spira-metrics-store-unreachable SPIRA_ALARM_URL spira_never 0
";
const ROUND_VM: &str = "#!/bin/bash\ncat \"$STUB_PLAN\"\n";
const FINDMNT: &str = r#"#!/bin/bash
for last; do :; done
case "$last" in "$STUB_STORAGE"*) echo 2:2 ;; *) echo 1:1 ;; esac
"#;
const CLIENT: &str = r#"#!/bin/bash
me="$(basename "$0")"
echo "$me $*" >> "$STUB_CALLS"
if [ "$me" = docker ]; then
    [ -z "${DOCKER_HOST:-}" ] || { echo "DOCKER_HOST leaked into the client" >&2; exit 1; }
    [ "$1" = -H ] && [ "$2" = "$STUB_ENDPOINT" ] || { echo "not the configured endpoint" >&2; exit 1; }
    shift 2
    [ -z "${STUB_DOWN:-}" ] || { echo "Cannot connect to the Docker daemon at $STUB_ENDPOINT" >&2; exit 1; }
else
    while [ "${1#--}" != "$1" ]; do shift 2; done
fi
verb="$1"; shift
state="$STUB_STATE"
case "$verb" in
info)
    case "$*" in
    *DockerRootDir*) [ -z "${STUB_INFO_ERRS:-}" ] || { echo "$STUB_INFO_ERRS" >&2; exit 1; }
        [ -n "${STUB_NO_STORAGE:-}" ] || echo "$STUB_STORAGE" ;;
    *) if [ -n "${STUB_ROOTFUL:-}" ]; then echo '{"SecurityOptions":["name=seccomp"]}'; else echo '{"SecurityOptions":["name=seccomp","name=rootless"]}'; fi ;;
    esac ;;
run)
    all=("$@")
    name="" detached=0 stdin=0 network=""
    while [ $# -gt 0 ]; do case "$1" in --name) name="$2"; shift ;; --network) network="$2"; shift ;; --cidfile) [ -e "$2" ] && exit 125; echo stubid > "$2"; shift ;; -d) detached=1 ;; -i) stdin=1 ;; esac; shift; done
    [ "$stdin" = 0 ] || cat >/dev/null
    if [ -n "${STUB_RUNS:-}" ]; then
        mkdir -p "$STUB_RUNS"
        printf '%s\0' "${all[@]}" > "$STUB_RUNS/$name.args"
        set -- "${all[@]}" ""
        while [ $# -gt 1 ]; do
            if [ "$1" = -v ]; then
                src="${2%%:*}"; rest="${2#*:}"; dst="${rest%%:*}"; opts=""; [ "$rest" = "$dst" ] || opts="${rest#*:}"
                if [ -e "$src" ]; then
                    printf '%s\t%s\t%s\t%s\t%s\n' "$src" "$dst" "$opts" "$(stat -c %a "$src")" "$(stat -c %a "$(dirname "$src")")" >> "$STUB_RUNS/$name.mounts"
                    [ ! -f "$src" ] || cp "$src" "$STUB_RUNS/$name.bytes.$(basename "$dst")"
                    if [ "$me" = docker ] && [ -d "$src" ] && [ "$opts" != ro ]; then
                        mkdir "$src/remapped" && echo data > "$src/remapped/file" && chmod 0555 "$src/remapped"
                    fi
                fi
            fi
            shift
        done
    fi
    if [ -p "${STUB_RUN_HELD:-}" ]; then echo "$name" > "$STUB_RUN_HELD"; read -r _ < "$STUB_RUN_HELD.release"; fi
    if [ -n "${STUB_NO_SECOND_STACK:-}" ] && [ "$network" = none ] && ls "$STUB_DRILL"/lost-* >/dev/null 2>&1; then echo "stub: no second stack" >&2; exit 125; fi
    exec 8>"$state/$name"   # an exit after `rm` must not bring the container back
    echo running >&8
    case "$network" in container:*) mkdir -p "$state/../netns"; echo "${network#container:}" > "$state/../netns/$name" ;; esac
    case "$network" in container:*) drill-grafana "${network#container:}"; [ -z "${STUB_GRAFANA_EXITS:-}" ] || unlink "$state/$name" ;; esac
    if [ "$detached" = 1 ]; then [ -z "${STUB_DETACHED_SLEEP:-}" ] || sleep "$STUB_DETACHED_SLEEP"; echo "$name"; exit 0; fi
    [ ! -f "$STUB_RUN_OUT" ] || cat "$STUB_RUN_OUT"
    [ -z "${STUB_RUN_SLEEP:-}" ] || sleep "$STUB_RUN_SLEEP"
    echo exited > /proc/self/fd/8
    exit "${STUB_RUN_RC:-0}" ;;
logs)
    follow=""; for a; do [ "$a" != -f ] || follow=1; last="$a"; done
    if [ -p "$STUB_READING" ] && [ ! -e "$STUB_READING.sent" ]; then
        : > "$STUB_READING.sent"; exec 9>"$STUB_READING"; echo "$$" >&9
    fi
    if [ -n "$follow" ] && [ "$(cat "$state/$last")" = running ]; then exec tail -n +1 -f "$STUB_LOGS"; fi
    case "$last" in spira-alert-drill-*-g*) [ -z "${STUB_DRILL_LOG_FAILS:-}" ] || { echo "stub: logs of $last: no such container" >&2; exit 125; } ;; esac
    cat "$STUB_LOGS" "$STUB_DRILL/$last.log" 2>/dev/null; true ;;
inspect) for last; do :; done; [ -f "$state/$last" ] || exit 1; [ "$(cat "$state/$last")" = running ] && echo true || echo false ;;
rm) for last; do :; done; [ -f "$state/$last" ] || exit 1
    if [ -n "${STUB_RM_REFUSES:-}" ]; then
        mkdir -p "$state/../refused"; seen="$(cat "$state/../refused/$last" 2>/dev/null || echo 0)"
        if [ "$seen" -lt "$STUB_RM_REFUSES" ]; then
            echo $((seen + 1)) > "$state/../refused/$last"
            echo "Error: removing container $last: it is changing state" >&2; exit 125
        fi
    fi
    if [ "$me" = podman ]; then
        for dep in "$state"/../netns/*; do
            [ -f "$dep" ] && [ "$(cat "$dep")" = "$last" ] && [ -f "$state/$(basename "$dep")" ] || continue
            echo "Error: container $last has dependent containers which must be removed before it: $(basename "$dep")" >&2; exit 125
        done
    fi
    unlink "$state/$last"; echo "$last" ;;
unshare) exec "$@" ;;
rmi) for last; do :; done; rm "$state/../images/${last##*:}" ;;
ps)
    [ -z "${STUB_NEEDS_CWD:-}" ] || env pwd >/dev/null 2>&1 || { echo "error getting current working directory" >&2; exit 1; }
    if [ -n "${STUB_PS_REFUSES:-}" ]; then
        seen="$(cat "$state/../ps-refused" 2>/dev/null || echo 0)"
        if [ "$seen" -lt "$STUB_PS_REFUSES" ]; then echo $((seen + 1)) > "$state/../ps-refused"; echo "Error: the listing is busy" >&2; exit 125; fi
    fi
    f=""; for a; do case "$a" in name=*) f="${a#name=}" ;; esac; done; [ ! -p "${STUB_LISTED:-}" ] || echo "$f" > "$STUB_LISTED"; for n in "$state"/*; do [ -e "$n" ] || continue; basename "$n" | grep -E -- "$f" || true; done ;;
commit) mkdir -p "$state/../images"; : > "$state/../images/${2##*:}" ;;
images) for n in "$state"/../images/*; do [ -e "$n" ] || continue; echo "localhost/spira-preflight-pkgs:$(basename "$n")"; done ;;
image) case "$*" in
    "inspect --format {{.Id}} "*) echo "${STUB_BASE_ID:-base-one}"; exit 0 ;;
    *spira-preflight-pkgs:*) for last; do :; done; [ -e "$state/../images/${last##*:}" ] && exit 0
        [ "$me" = podman ] || echo "Error: No such image: $last" >&2; exit 1 ;;
    esac
    [ -z "${STUB_IMAGE_HANGS:-}" ] || case "$*" in *"$STUB_IMAGE_HANGS"*) exec sleep 600 ;; esac
    [ -z "${STUB_IMAGE_ERRS:-}" ] || case "$*" in *"$STUB_IMAGE_ERRS"*) echo "Error: the image store is locked" >&2; [ "$me" = docker ] && exit 1 || exit 125 ;; esac
    [ -z "${STUB_IMAGE_ABSENT:-}" ] || case "$*" in *"$STUB_IMAGE_ABSENT"*) [ "$me" = podman ] || { for last; do :; done; echo "Error: No such image: $last" >&2; }; exit 1 ;; esac
    case "$*" in *Entrypoint*) for last; do :; done; echo "entrypoint-of-$last" ;; esac ;;
exec) [ -z "${STUB_HEALTH_DOWN:-}" ] || exit 1; drill-exec "$@" ;;
*) ;;
esac
"#;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Backend {
    Docker,
    Podman,
}

pub(crate) struct Rig {
    pub(crate) dir: TempDir,
    toml: PathBuf,
    backend: Backend,
    pub(crate) tree: PathBuf,
    endpoint: String,
    env: Vec<(String, String)>,
    system_path: String,
}

fn make_writable(p: &Path) {
    let Ok(m) = p.symlink_metadata() else { return };
    if m.is_dir() {
        let mode = m.permissions().mode() | 0o200;
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            make_writable(&e.path());
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        make_writable(&self.dir);
    }
}

pub(crate) fn write(path: impl AsRef<Path>, text: &str) {
    let p = path.as_ref();
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

pub(crate) const COMMIT: [&str; 4] = ["-c", "user.name=t", "-c", "user.email=t@example.com"];

impl Rig {
    fn new(backend: Backend) -> Rig {
        Rig::with_metrics_data(backend, true)
    }

    fn with_metrics_data(backend: Backend, set: bool) -> Rig {
        Rig::with_config(backend, set, &[])
    }

    /// The rig with the host's own backend client on its PATH in place of the scripted one.
    pub(crate) fn real(backend: Backend, extra: &[(&str, &str)]) -> Rig {
        let rig = Rig::with_config(backend, false, extra);
        std::fs::remove_file(rig.dir.join("bin/podman")).ok();
        std::fs::remove_file(rig.dir.join("bin/docker")).ok();
        let bin = rig.system_bin();
        let name = match backend {
            Backend::Docker => "docker",
            Backend::Podman => "podman",
        };
        let real = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
            .map(|d| d.join(name))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("no {name} on PATH"));
        std::os::unix::fs::symlink(real, bin.join(name)).unwrap();
        rig
    }

    pub(crate) fn with_config(backend: Backend, set: bool, extra: &[(&str, &str)]) -> Rig {
        let dir = TempDir::new("container-fences");
        let endpoint = format!("unix://{}/rootless.sock", dir.display());
        let (name, host) = match backend {
            Backend::Docker => ("docker", endpoint.as_str()),
            Backend::Podman => ("podman", ""),
        };
        let metrics_data = if set {
            dir.join("metrics-data").display().to_string()
        } else {
            String::new()
        };
        let cache_root = dir.join("cache-root").display().to_string();
        let run_dir = dir.join("run").display().to_string();
        let mut keys = vec![
            ("SPIRA_RUN", run_dir.as_str()),
            ("SPIRA_CONTAINER_BACKEND", name),
            ("SPIRA_DOCKER_HOST", host),
            ("SPIRA_METRICS_DATA", metrics_data.as_str()),
            ("SPIRA_PREFLIGHT_CACHE_ROOT", cache_root.as_str()),
        ];
        keys.extend_from_slice(extra);
        let toml = spira_config::process::fixture_toml(&dir, &keys);
        let doc = spira_config::validate(&std::fs::read_to_string(&toml).unwrap()).unwrap();
        let home = spira();
        let repo = home.parent().unwrap().to_path_buf();
        let env: BTreeMap<String, String> =
            [("HOME".to_string(), dir.display().to_string())].into();
        let resolved = spira_config::resolve::resolve(spira_config::resolve::ResolveInput {
            env: &env,
            home: &home,
            repo: &repo,
            toml: Some(&doc),
            conf_d: &home.join("conf.d"),
        })
        .unwrap_or_else(|_| panic!("the fixture config resolves"));
        write(dir.join("resolved.sh"), &resolved.to_sh_all());
        for d in ["bin", "state", "cache-root"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(dir.join("tmp"))
            .unwrap();
        let (live, other) = match backend {
            Backend::Docker => ("docker", "podman"),
            Backend::Podman => ("podman", "docker"),
        };
        for (n, body) in [
            ("spira-config", SPIRA_CONFIG),
            ("release", RELEASE),
            ("gate", GATE),
            ("round-vm", ROUND_VM),
            ("findmnt", FINDMNT),
            ("drill-exec", DRILL_EXEC),
            ("drill-grafana", DRILL_GRAFANA),
            (live, CLIENT),
            (other, TRIPWIRE),
        ] {
            testkit::write_exe(dir.join("bin").join(n), body);
        }
        let tree = dir.join("tree");
        std::fs::create_dir_all(tree.join("spira/metrics/grafana/provisioning")).unwrap();
        std::fs::create_dir_all(tree.join("spira/metrics/grafana/dashboards")).unwrap();
        std::os::unix::fs::symlink(home.join("conf.sh"), tree.join("spira/conf.sh")).unwrap();
        for f in [
            "metrics-stack.sh",
            "container-client.sh",
            "metrics/stack.env",
            "metrics/collector.yaml",
        ] {
            std::fs::copy(home.join(f), tree.join("spira").join(f)).unwrap();
        }
        write(
            tree.join("spira/metrics/grafana/provisioning/a.yaml"),
            "a\n",
        );
        write(tree.join("spira/metrics/grafana/dashboards/d.json"), "{}\n");
        write(
            tree.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.90\"\n",
        );
        write(tree.join("README"), "one\n");
        git(&tree, &["init", "-q", "-b", "main"]);
        git(&tree, &["add", "-A"]);
        let mut c = COMMIT.to_vec();
        c.extend(["commit", "-qm", "base"]);
        git(&tree, &c);
        write(dir.join("logs"), "");
        write(
            dir.join("metrics-data/grafana/plugins/victoriametrics-logs-datasource/plugin.json"),
            "{\n  \"info\": {\n    \"version\": \"0.33.1\"\n  }\n}\n",
        );
        write(dir.join("rules"), RULES);
        write(
            dir.join("plan"),
            "plan=setup\nnpaths=3\ntouched=flake.nix\n",
        );
        let gate = testkit::bin_exe("gate").display().to_string();
        Rig {
            toml,
            backend,
            tree,
            endpoint,
            env: vec![("STUB_REAL_GATE".into(), gate)],
            system_path: sys_path(),
            dir,
        }
    }

    fn state(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.join("state"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn scratch(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.join("tmp"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn assert_nothing_left(&self) {
        assert!(
            self.scratch().is_empty(),
            "scratch left: {:?}",
            self.scratch()
        );
        assert!(
            self.state().is_empty(),
            "container left: {:?}",
            self.state()
        );
    }

    fn run_files(&self, suffix: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.dir.join("runs"))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(suffix))
            .collect();
        v.sort();
        v
    }

    fn run_args(&self, unit: &str) -> Vec<String> {
        let f = self.run_files(&format!("-{unit}.args"));
        assert_eq!(f.len(), 1, "no recorded run for {unit}");
        std::fs::read_to_string(&f[0])
            .unwrap()
            .split_terminator('\0')
            .map(str::to_string)
            .collect()
    }

    fn tripwire(&self) -> String {
        std::fs::read_to_string(self.dir.join("tripwire")).unwrap_or_default()
    }

    pub(crate) fn commit(&self, file: &str) {
        let path = self.tree.join(file);
        let before = std::fs::read_to_string(&path).unwrap_or_default();
        write(path, &format!("{before}# changed\n"));
        git(&self.tree, &["add", "-A"]);
        let mut c = COMMIT.to_vec();
        c.extend(["commit", "-qm", "change"]);
        git(&self.tree, &c);
    }

    pub(crate) fn set(&mut self, k: &str, v: &str) {
        self.env.push((k.into(), v.into()));
    }

    /// Without this a test of the time limit races it: the limit also bounds the container's
    /// start, so a slow host is cut before there is a log to follow.
    fn expire_the_follow(&self) {
        testkit::write_exe(self.dir.join("bin/timeout"), EXPIRED_FOLLOW);
    }

    /// The limit `timeout` was given for the one call whose command line holds `words`.
    fn limit_of(&self, words: &str) -> u64 {
        let all = std::fs::read_to_string(self.dir.join("limits")).unwrap();
        let found: Vec<&str> = all.lines().filter(|l| l.contains(words)).collect();
        assert_eq!(found.len(), 1, "{words}: {all}");
        found[0].split(' ').next().unwrap().parse().unwrap()
    }

    fn system_bin(&self) -> PathBuf {
        let bin = self.dir.join("sysbin");
        if bin.exists() {
            return bin;
        }
        std::fs::create_dir_all(&bin).unwrap();
        for d in self.system_path.split(':') {
            let Ok(entries) = std::fs::read_dir(d) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name();
                if name == "docker"
                    || name == "podman"
                    || bin.join(&name).symlink_metadata().is_ok()
                {
                    continue;
                }
                let _ = std::os::unix::fs::symlink(e.path(), bin.join(&name));
            }
        }
        bin
    }

    pub(crate) fn command(&self, script: &str, args: &[&str]) -> Command {
        let mut c = Command::new("bash");
        c.arg(spira().join(script))
            .args(args)
            .env_cleared()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.dir.join("bin").display(),
                    self.system_bin().display()
                ),
            )
            .env("HOME", &*self.dir)
            .env("TMPDIR", self.dir.join("tmp"))
            .env("STUB_RUNS", self.dir.join("runs"))
            .env("SPIRA_TOML", &self.toml)
            .env("DOCKER_HOST", "unix:///nowhere.sock")
            .env("GIT_CONFIG_GLOBAL", system_paths::DEV_NULL)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("STUB_TOML", &self.toml)
            .env("STUB_HOME", spira())
            .env("STUB_RESOLVED", self.dir.join("resolved.sh"))
            .env("STUB_CALLS", self.dir.join("calls"))
            .env("STUB_TRIPWIRE", self.dir.join("tripwire"))
            .env("STUB_STATE", self.dir.join("state"))
            .env("STUB_LOGS", self.dir.join("logs"))
            .env("STUB_LIMITS", self.dir.join("limits"))
            .env("STUB_READING", self.dir.join("reading"))
            .env("STUB_DRILLING", self.dir.join("drilling"))
            .env("STUB_RUN_OUT", self.dir.join("run-out"))
            .env("STUB_PLAN", self.dir.join("plan"))
            .env("STUB_DRILL", self.dir.join("drill"))
            .env("STUB_RULES", self.dir.join("rules"))
            .env("STUB_ENDPOINT", &self.endpoint)
            .env("STUB_STORAGE", self.dir.join("daemon-storage"))
            // gate-sweep.sh removes old batch homes; unset, it looks in the host's /tmp.
            .env(
                "SPIRA_BATCH_HOME_GLOB",
                self.dir.join("homes/spira-batch-*"),
            )
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null());
        c
    }

    fn run(&self, script: &str, args: &[&str]) -> (i32, String) {
        let o: Output = self.command(script, args).output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        (o.status.code().unwrap_or(-1), text)
    }

    fn gate_bin(&self) -> String {
        self.dir.join("bin/gate").display().to_string()
    }

    fn grafana(&self, extra: &[&str]) -> (i32, String) {
        let (gate, tree) = (self.gate_bin(), self.tree.display().to_string());
        let mut a = vec!["--tree", &tree, "--gate-bin", &gate];
        a.extend_from_slice(extra);
        self.run("grafana-load.sh", &a)
    }

    fn metrics(&self, extra: &[&str]) -> (i32, String) {
        let (gate, tree) = (self.gate_bin(), self.tree.display().to_string());
        let mut a = vec!["--tree", &tree, "--gate-bin", &gate];
        a.extend_from_slice(extra);
        self.run("metrics-ready.sh", &a)
    }

    fn preflight(&self, extra: &[&str]) -> (i32, String) {
        let tree = self.tree.display().to_string();
        let sysfs = self.dir.join("sysfs").display().to_string();
        let mut a = vec!["--tree", &tree, "--sysfs", &sysfs];
        a.extend_from_slice(extra);
        self.run("round-image-preflight.sh", &a)
    }

    fn disk(&self, majmin: &str, rotational: u8) {
        let dev = self.dir.join("sysfs/dev/block").join(majmin);
        write(dev.join("queue/rotational"), &format!("{rotational}\n"));
    }

    fn assert_endpoint_only(&self) {
        assert!(
            self.tripwire().is_empty(),
            "the other backend was reached: {}",
            self.tripwire()
        );
        if self.backend == Backend::Docker {
            let prefix = format!("docker -H {} ", self.endpoint);
            for c in self.calls() {
                assert!(
                    c.starts_with(&prefix),
                    "a call missed the configured endpoint: {c}"
                );
            }
        }
    }
}

/// What the scripted follower says on the rig's FIFO: its pid once it is reading, then `None`
/// once every process holding the FIFO open has gone.
fn follower(rig: &Rig) -> std::sync::mpsc::Receiver<Option<String>> {
    follower_at(rig, "reading")
}

fn follower_at(rig: &Rig, name: &str) -> std::sync::mpsc::Receiver<Option<String>> {
    let fifo = rig.dir.join(name);
    let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, Read};
        let mut r = std::io::BufReader::new(std::fs::File::open(fifo).unwrap());
        let mut pid = String::new();
        r.read_line(&mut pid).unwrap();
        let _ = tx.send(Some(pid.trim().to_string()));
        r.read_to_end(&mut Vec::new()).unwrap();
        let _ = tx.send(None);
    });
    rx
}

fn heard(rx: &std::sync::mpsc::Receiver<Option<String>>) -> Option<String> {
    rx.recv_timeout(std::time::Duration::from_secs(30)) // clock-safe: caps the wait for the follower's signal
        .expect("the scripted follower said nothing")
}

fn start_grafana(rig: &Rig, extra: &[&str]) -> std::process::Child {
    let (gate, tree) = (rig.gate_bin(), rig.tree.display().to_string());
    let mut args = vec!["--tree", &tree, "--gate-bin", &gate, "--force"];
    args.extend_from_slice(extra);
    rig.command("grafana-load.sh", &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn finished(child: std::process::Child) -> (i32, String) {
    let o = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    (o.status.code().unwrap_or(-1), text)
}

const BOTH: [Backend; 2] = [Backend::Docker, Backend::Podman];
const PROVISIONED: &str =
    "logger=provisioning msg=\"finished provisioning\"\nlogger=http msg=\"HTTP Server Listen\"\n";

// covers: UC-safety-fences-36
#[test_id(t3gjzuc)]
#[test]
fn metrics_ready_replays_the_podman_arguments_the_launcher_passes() {
    let rig = Rig::new(Backend::Podman);
    write(
        rig.dir.join("run-out"),
        "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
    );
    let (rc, out) = rig.metrics(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    let tree = rig.tree.display().to_string();
    let data = rig.dir.join("metrics-data").display().to_string();
    let scratch = format!("{}/", rig.dir.join("tmp").display());
    let recorded = |unit: &str| -> String {
        let args: Vec<String> = rig
            .run_args(unit)
            .iter()
            .map(|a| {
                let a = a.replace(&tree, "TREE").replace(&data, "LIVE");
                if a.starts_with("spira.metrics_data=") && a.ends_with("/data") {
                    return "OWNER".to_string();
                }
                match a.strip_prefix(&scratch).and_then(|r| r.split_once('/')) {
                    Some((_, rest)) => format!("WORK/{rest}"),
                    None if a.ends_with(&format!("-{unit}")) => "NAME".to_string(),
                    None => a,
                }
            })
            .collect();
        args.join(" ")
    };
    let head = "--name NAME --network none --pull never";
    // A Mac's containers share the podman machine, so the launcher labels them as its own.
    let label = match cfg!(target_os = "macos") {
        true => "--label OWNER ",
        false => "",
    };
    let common = format!("--rm {label}--security-opt no-new-privileges -e GOMAXPROCS=1");
    assert_eq!(
        recorded("victoria-metrics"),
        format!("{head} {common} -v WORK/data/vm:/storage docker.io/victoriametrics/victoria-metrics:v1.102.1 -storageDataPath=/storage -retentionPeriod=30d -httpListenAddr=:8428 -inmemoryDataFlushInterval=1m")
    );
    assert_eq!(
        recorded("victoria-logs"),
        format!("{head} {common} -v WORK/data/logs:/storage docker.io/victoriametrics/victoria-logs:v1.53.0 -storageDataPath=/storage -retentionPeriod=1d -httpListenAddr=:9428 -inmemoryDataFlushInterval=1m")
    );
    assert_eq!(
        recorded("otel-collector"),
        format!("{head} {common} -v TREE/spira/metrics/collector.yaml:/etc/otelcol/config.yaml:ro docker.io/otel/opentelemetry-collector-contrib:0.108.0 --config=/etc/otelcol/config.yaml")
    );
    let grafana_env = [
        "GF_SECURITY_ADMIN_PASSWORD__FILE=/run/credential",
        "GF_ANALYTICS_REPORTING_ENABLED=false",
        "GF_ANALYTICS_CHECK_FOR_UPDATES=false",
        "GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false",
        "GF_USERS_ALLOW_SIGN_UP=false",
        "GF_AUTH_ANONYMOUS_ENABLED=false",
        "GF_DATABASE_WAL=true",
        "GF_UNIFIED_ALERTING_RESOLVED_ALERT_RETENTION=720h",
        "GF_UNIFIED_ALERTING_NOTIFICATION_LOG_RETENTION=720h",
        "SPIRA_ALARM_URL=http://192.0.2.1:9433/grafana",
    ]
    .map(|e| format!("-e {e}"))
    .join(" ");
    assert_eq!(
        recorded("grafana"),
        format!("{head} -v LIVE/grafana/plugins:/var/lib/grafana/plugins:ro {common} --user 0:0 {grafana_env} -v WORK/data/grafana.credential:/run/credential:ro -v WORK/data/grafana-alarm.credential:/run/alarm-token:ro -v WORK/data/grafana:/var/lib/grafana -v WORK/provisioning:/etc/grafana/provisioning:ro -v TREE/spira/metrics/grafana/dashboards:/var/lib/grafana-dashboards:ro docker.io/grafana/grafana:11.2.0")
    );
}

// covers: UC-safety-fences-36
#[test_id(t1hrolk)]
#[test]
fn the_launcher_and_the_load_fence_start_grafana_with_a_write_ahead_logged_store() {
    for b in BOTH {
        let rig = Rig::new(b);
        write(
            rig.dir.join("run-out"),
            "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
        );
        let (rc, out) = rig.metrics(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        let args = rig.run_args("grafana");
        assert!(args.iter().any(|a| a == "GF_DATABASE_WAL=true"), "{args:?}");

        let rig = Rig::new(b);
        write(rig.dir.join("logs"), PROVISIONED);
        let (rc, out) = rig.grafana(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        let runs = rig.run_files(".args");
        assert_eq!(runs.len(), 1, "{runs:?}");
        let run = std::fs::read_to_string(&runs[0]).unwrap();
        assert!(run.contains("-e\0GF_DATABASE_WAL=true\0"), "{run:?}");
    }
}

#[test_id(tn8edvz)]
#[test]
fn the_dashboard_provider_does_not_rescan_files_that_are_fixed_for_the_containers_life() {
    let provider =
        std::fs::read_to_string(spira().join("metrics/grafana/provisioning/dashboards/spira.yaml"))
            .unwrap();
    let interval: u64 = provider
        .lines()
        .find_map(|l| l.trim().strip_prefix("updateIntervalSeconds:"))
        .expect("the provider sets updateIntervalSeconds")
        .trim()
        .parse()
        .unwrap();
    assert!(interval >= 3600, "{interval}");
}

// covers: UC-safety-fences-36
#[test_id(t8fk2qa)]
#[test]
fn grafana_load_passes_a_finished_provisioning_and_removes_its_container() {
    for b in BOTH {
        let rig = Rig::new(b);
        write(rig.dir.join("logs"), PROVISIONED);
        rig.commit("spira/metrics/grafana/dashboards/d.json");
        let (rc, out) = rig.grafana(&["--base", "HEAD~1"]);
        assert_eq!(rc, 0, "{out}");
        assert!(out.contains("fence: grafana-load checked"), "{out}");
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        rig.assert_endpoint_only();
        let calls = rig.calls();
        let run = calls
            .iter()
            .find(|c| c.contains(" run -d --name spira-grafana-load-"))
            .unwrap_or_else(|| panic!("no run: {calls:?}"));
        let plugins = format!(
            "{}:/var/lib/grafana/plugins:ro",
            rig.dir.join("metrics-data/grafana/plugins").display()
        );
        assert!(run.contains("--network none"), "{run}");
        assert!(run.contains("--pull never"), "{run}");
        assert!(run.contains("--log-driver json-file"), "{run}");
        assert!(!run.contains("GF_INSTALL_PLUGINS"), "{run}");
        assert!(run.contains(&plugins), "{run}");
        assert!(run.contains("docker.io/grafana/grafana:11.2.0"), "{run}");
    }
}

// covers: UC-safety-fences-36
#[test_id(tzhwdpt)]
#[test]
fn a_fence_in_a_check_runner_with_no_containers_is_left_to_the_gate() {
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.commit("spira/metrics/grafana/dashboards/d.json");
        rig.commit("spira/metrics/stack.env");
        rig.env
            .push((system_paths::boxed::NO_CONTAINERS_ENV.into(), "1".into()));
        for (rc, out) in [
            rig.grafana(&["--base", "HEAD~2"]),
            rig.metrics(&["--base", "HEAD~2"]),
        ] {
            assert_eq!(rc, 0, "{out}");
            assert!(out.contains("not run here, left to the gate"), "{out}");
            assert!(!out.contains("checked"), "{out}");
        }
        assert!(rig.run_files(".args").is_empty());
        // Exit 75 for another cause stays no verdict.
        testkit::write_exe(rig.dir.join("bin/release"), "#!/bin/sh\nexit 1\n");
        let (rc, out) = rig.grafana(&["--base", "HEAD~2"]);
        assert_eq!(rc, 75, "{out}");
        assert!(!out.contains("left to the gate"), "{out}");
    }
}

// covers: UC-safety-fences-36
#[test_id(t4mx9hw)]
#[test]
fn grafana_load_prints_the_provisioner_error_line_verbatim_as_a_red() {
    for b in BOTH {
        let rig = Rig::new(b);
        let line =
            "logger=provisioning.alerting level=error msg=\"cannot provision\" err=\"bad rule\"";
        write(
            rig.dir.join("logs"),
            &format!("t=1 logger=x level=info msg=ok\n{line}\n"),
        );
        let (rc, out) = rig.grafana(&["--force"]);
        assert_eq!(rc, 1, "{out}");
        assert!(out.contains(line), "{out}");
        assert!(rig.state().is_empty());
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(t3zr5pe)]
#[test]
fn grafana_load_stops_a_grafana_that_never_finishes_at_the_time_limit() {
    for b in BOTH {
        let rig = Rig::new(b);
        write(rig.dir.join("logs"), "t=1 msg=\"starting\"\n");
        rig.expire_the_follow();
        let (rc, out) = rig.grafana(&["--force", "--timeout", "600"]);
        assert_eq!(rc, 75, "{out}");
        assert!(
            out.contains("could not run: Grafana") && out.contains("still starting after 600s"),
            "{out}"
        );
        assert!(out.contains("t=1 msg=\"starting\""), "{out}");
        assert_eq!(rig.limit_of(" logs -f "), 600);
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tq7d1ns)]
#[test]
fn grafana_load_removes_its_container_when_interrupted() {
    for b in BOTH {
        let rig = Rig::new(b);
        write(rig.dir.join("logs"), "t=1 msg=\"starting\"\n");
        let reading = follower(&rig);
        let mut child = start_grafana(&rig, &[]);
        assert!(heard(&reading).is_some());
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        let st = child.wait().unwrap();
        assert_eq!(st.code(), Some(130));
        assert_eq!(heard(&reading), None, "the follower outlived the fence");
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
    }
}

// covers: UC-safety-fences-36
#[test_id(tpgvgbi)]
#[test]
fn grafana_load_probes_nothing_so_a_health_endpoint_that_is_down_is_no_red() {
    let mut rig = Rig::new(Backend::Docker);
    write(rig.dir.join("logs"), PROVISIONED);
    rig.set("STUB_HEALTH_DOWN", "1");
    let (rc, out) = rig.grafana(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("fence: grafana-load checked"), "{out}");
    assert!(rig.state().is_empty());
}

// covers: UC-safety-fences-36
#[test_id(twytotf)]
#[test]
fn grafana_load_passes_on_lines_grafana_writes_after_the_fence_started_reading() {
    for b in BOTH {
        let rig = Rig::new(b);
        write(rig.dir.join("logs"), "t=1 msg=\"starting\"\n");
        let reading = follower(&rig);
        let child = start_grafana(&rig, &[]);
        assert!(heard(&reading).is_some());
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(rig.dir.join("logs"))
            .unwrap();
        std::io::Write::write_all(&mut log, PROVISIONED.as_bytes()).unwrap();
        let (rc, out) = finished(child);
        assert_eq!(rc, 0, "{out}");
        assert!(out.contains("fence: grafana-load checked"), "{out}");
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        rig.assert_endpoint_only();
    }
}

/// Ends the follower of a fence that is reading, after `container` becomes the container's state.
fn end_the_follow(rig: &Rig, container: &str) -> (i32, String) {
    write(rig.dir.join("logs"), "t=1 msg=\"starting\"\n");
    let reading = follower(rig);
    let child = start_grafana(rig, &["--timeout", "600"]);
    let pid: i32 = heard(&reading).unwrap().parse().unwrap();
    let name = format!("spira-grafana-load-{}", child.id());
    write(rig.dir.join("state").join(name), container);
    unsafe { libc::kill(pid, libc::SIGTERM) };
    finished(child)
}

// covers: UC-safety-fences-36
#[test_id(tlyii4f)]
#[test]
fn grafana_load_reports_a_grafana_that_exits_while_starting_as_exited() {
    for b in BOTH {
        let rig = Rig::new(b);
        let (rc, out) = end_the_follow(&rig, "exited\n");
        assert_eq!(rc, 75, "{out}");
        assert!(out.contains("exited during start"), "{out}");
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tm34wgu)]
#[test]
fn grafana_load_does_not_call_a_running_grafana_exited_when_its_log_follow_ends() {
    let rig = Rig::new(Backend::Podman);
    let (rc, out) = end_the_follow(&rig, "running\n");
    assert_eq!(rc, 75, "{out}");
    assert!(out.contains("log follow ended"), "{out}");
    assert!(!out.contains("exited during start"), "{out}");
    assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
}

// covers: UC-safety-fences-36
#[test_id(tn48b2a)]
#[test]
fn grafana_load_reports_the_time_limit_however_slowly_its_built_reader_answers() {
    let rig = Rig::new(Backend::Podman);
    testkit::write_exe(
        rig.dir.join("bin/cargo"),
        "#!/bin/bash\nwhile [ \"$1\" != -- ]; do shift; done; shift\nexec gate \"$@\"\n",
    );
    write(rig.dir.join("logs"), "t=1 msg=\"starting\"\n");
    rig.expire_the_follow();
    let tree = rig.tree.display().to_string();
    let (rc, out) = rig.run(
        "grafana-load.sh",
        &["--tree", &tree, "--force", "--timeout", "600"],
    );
    assert_eq!(rc, 75, "{out}");
    assert!(out.contains("still starting after 600s"), "{out}");
    let (reader, follower) = (
        rig.limit_of("-- grafana-log --follow"),
        rig.limit_of(" logs -f "),
    );
    assert!(reader > follower, "reader {reader}s, follower {follower}s");
    assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
}

// covers: UC-safety-fences-36
#[test_id(t2rq0hi)]
#[test]
fn a_host_with_no_installed_plugin_copy_still_gives_a_verdict_and_mounts_no_plugin() {
    for fence in ["grafana", "metrics"] {
        let rig = Rig::with_metrics_data(Backend::Podman, false);
        write(rig.dir.join("logs"), PROVISIONED);
        write(
            rig.dir.join("run-out"),
            "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
        );
        let (rc, out) = if fence == "grafana" {
            rig.grafana(&["--force"])
        } else {
            rig.metrics(&["--force"])
        };
        assert_eq!(rc, 0, "{fence}: {out}");
        assert!(
            out.contains(
                "no installed copy of the Grafana plugin victoriametrics-logs-datasource 0.33.1"
            ),
            "{fence}: {out}"
        );
        let calls = rig.calls();
        assert!(calls.iter().any(|c| c.contains(" run ")), "{calls:?}");
        assert!(
            !calls.iter().any(|c| c.contains("lib/grafana/plugins")),
            "{calls:?}"
        );
    }
}

// covers: UC-safety-fences-36
#[test_id(tqkdaz9)]
#[test]
fn a_fence_whose_image_or_plugin_the_host_lacks_could_not_run_and_starts_nothing() {
    for (b, fence) in BOTH
        .into_iter()
        .flat_map(|b| [(b, "grafana"), (b, "metrics")])
    {
        let mut rig = Rig::new(b);
        write(rig.dir.join("logs"), PROVISIONED);
        rig.set("STUB_IMAGE_ABSENT", "1");
        let (rc, out) = if fence == "grafana" {
            rig.grafana(&["--force"])
        } else {
            rig.metrics(&["--force"])
        };
        assert_eq!(rc, 75, "{fence}: {out}");
        assert!(
            out.contains(&format!(
                ": could not run: {} has no docker.io/",
                if b == Backend::Docker {
                    "docker"
                } else {
                    "podman"
                }
            )) && out.contains("pulls nothing"),
            "{fence}: {out}"
        );
        assert!(
            !rig.calls()
                .iter()
                .any(|c| c.contains(" pull ") || c.contains(" run ")),
            "{:?}",
            rig.calls()
        );
    }
    for fence in ["grafana", "metrics"] {
        let rig = Rig::new(Backend::Podman);
        write(rig.dir.join("logs"), PROVISIONED);
        write(
            rig.dir.join("run-out"),
            "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
        );
        write(
            rig.dir
                .join("metrics-data/grafana/plugins/victoriametrics-logs-datasource/plugin.json"),
            "{\"info\": {\"version\": \"0.1.0\"}}\n",
        );
        let (rc, out) = if fence == "grafana" {
            rig.grafana(&["--force"])
        } else {
            rig.metrics(&["--force"])
        };
        assert_eq!(rc, 75, "{fence}: {out}");
        assert!(
            out.contains(": could not run: ")
                && out.contains(
                    "holds version 0.1.0, not the pinned victoriametrics-logs-datasource 0.33.1"
                ),
            "{fence}: {out}"
        );
        assert!(
            !rig.calls()
                .iter()
                .any(|c| c.contains(" pull ") || c.contains(" run -d")),
            "{:?}",
            rig.calls()
        );
    }
}

// covers: UC-safety-fences-36
#[test_id(tk4w8rd)]
#[test]
fn a_client_that_hangs_or_errs_on_the_image_check_is_asked_once_more_and_is_the_hosts_fault() {
    let image = "docker.io/grafana/grafana:";
    let cases = [
        (Backend::Podman, "STUB_IMAGE_HANGS", "no answer within 5s"),
        (
            Backend::Podman,
            "STUB_IMAGE_ERRS",
            "Error: the image store is locked",
        ),
        (
            Backend::Docker,
            "STUB_IMAGE_ERRS",
            "Error: the image store is locked",
        ),
    ];
    for (b, knob, cause) in cases {
        for fence in ["grafana", "metrics"] {
            let mut rig = Rig::new(b);
            write(rig.dir.join("logs"), PROVISIONED);
            rig.set(knob, "grafana/grafana");
            write(
                rig.dir.join("run-out"),
                "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
            );
            let (rc, out) = if fence == "grafana" {
                rig.grafana(&["--force"])
            } else {
                rig.metrics(&["--force"])
            };
            assert_eq!(rc, 75, "{fence} {knob}: {out}");
            let said = format!("could not say whether it has {image}");
            let (_, why) = gate::parse::fence_could_not_run(
                out.lines().find(|l| l.contains(&said)).unwrap_or(""),
            )
            .unwrap_or_else(|| panic!("{fence} {knob}: {out}"));
            assert!(
                why.starts_with(&format!(
                    "{} {said}",
                    if b == Backend::Docker {
                        "docker"
                    } else {
                        "podman"
                    }
                )) && why.contains(cause)
                    && why.contains("this is the host, not the branch"),
                "{fence} {knob}: {out}"
            );
            assert!(
                !out.contains(&format!("has no {image}")) && !out.contains("pulls nothing"),
                "{fence} {knob}: {out}"
            );
            let asked: Vec<String> = rig
                .calls()
                .into_iter()
                .filter(|c| c.contains(" image ") && c.contains(image))
                .collect();
            assert_eq!(asked.len(), 2, "{fence} {knob}: {asked:?}");
            assert!(
                !rig.calls()
                    .iter()
                    .any(|c| c.contains(" pull ") || (c.contains(" run ") && c.contains(image))),
                "{:?}",
                rig.calls()
            );
        }
    }
}

// covers: UC-safety-fences-36
#[test_id(tbhj7pq)]
#[test]
fn the_scripted_client_does_not_bring_back_a_container_removed_while_its_run_was_ending() {
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.set("STUB_RUN_SLEEP", "1");
        rig.set("STUB_HELD", &rig.dir.join("held").display().to_string());
        testkit::write_exe(
            rig.dir.join("bin/sleep"),
            "#!/bin/bash\necho held > \"$STUB_HELD\"\nread -r _ < \"$STUB_HELD.release\"\n",
        );
        let release = rig.dir.join("held.release");
        fifo(&release);
        let held = follower_at(&rig, "held");
        let client = |args: &[&str]| {
            let (name, mut all) = match b {
                Backend::Docker => ("docker", vec!["-H", rig.endpoint.as_str()]),
                Backend::Podman => ("podman", vec![]),
            };
            all.extend_from_slice(args);
            let mut c = rig.command(&rig.dir.join("bin").join(name).display().to_string(), &all);
            c.env_remove("DOCKER_HOST");
            c
        };

        let mut running = client(&["run", "--name", "c", "image"]).spawn().unwrap();
        heard(&held);
        assert_eq!(rig.state(), ["c"]);
        assert!(client(&["rm", "-f", "c"]).status().unwrap().success());
        std::fs::write(&release, "\n").unwrap();
        assert!(running.wait().unwrap().success());
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
    }
}

// covers: UC-safety-fences-36
#[test_id(tb2h8ue)]
#[test]
fn metrics_ready_passes_on_the_ready_text_and_is_red_without_it_leaving_no_container() {
    for b in BOTH {
        let rig = Rig::new(b);
        write(
            rig.dir.join("run-out"),
            "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
        );
        let (rc, out) = rig.metrics(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            out.contains("fence: metrics-ready checked 4 services"),
            "{out}"
        );
        rig.assert_nothing_left();
        rig.assert_endpoint_only();

        write(rig.dir.join("run-out"), "nothing useful\n");
        let (rc, out) = rig.metrics(&["--force"]);
        assert_eq!(rc, 1, "{out}");
        assert!(out.contains("never printed"), "{out}");
        rig.assert_nothing_left();
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tj5s3ky)]
#[test]
fn round_image_preflight_passes_when_setup_exits_zero_and_is_red_with_the_failing_line() {
    for b in BOTH {
        let rig = Rig::new(b);
        rig.disk("1:1", 0);
        rig.disk("2:2", 0);
        write(rig.dir.join("run-out"), "+ apt-get update\n");
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        assert!(out.contains("setup exited 0"), "{out}");
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        rig.assert_endpoint_only();

        let mut rig = Rig::new(b);
        rig.disk("1:1", 0);
        rig.disk("2:2", 0);
        write(
            rig.dir.join("run-out"),
            "+ apt-get update\n+ cargo build --frobnicate\nerror: boom\n",
        );
        rig.set("STUB_RUN_RC", "1");
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 1, "{out}");
        assert!(
            out.contains("failing setup line: + cargo build --frobnicate"),
            "{out}"
        );
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tfx14n7)]
#[test]
fn round_image_preflight_names_its_container_in_a_cid_file_in_either_plan_and_removes_it() {
    for b in BOTH {
        for plan in [
            "plan=setup",
            "plan=package-list\napt_line=apt-get install -y x",
        ] {
            let rig = Rig::new(b);
            rig.disk("1:1", 0);
            rig.disk("2:2", 0);
            write(
                rig.dir.join("plan"),
                &format!("{plan}\nnpaths=3\ntouched=flake.nix\n"),
            );
            let (rc, out) = rig.preflight(&["--force"]);
            assert_eq!(rc, 0, "{out}");
            let args = rig.run_files(".args");
            assert_eq!(args.len(), 1, "{args:?}");
            let name = args[0].file_stem().unwrap().to_str().unwrap().to_string();
            assert!(name.starts_with("spira-round-image-preflight-"), "{name}");
            let cid = Path::new(system_paths::TMP).join(format!("{name}.cid"));
            let run = std::fs::read_to_string(&args[0]).unwrap();
            assert!(
                run.contains(&format!("--cidfile\0{}\0", cid.display())),
                "{run:?}"
            );
            assert!(!cid.exists(), "cid file left: {}", cid.display());
        }
    }
}

fn kept_log(out: &str) -> PathBuf {
    let line = out
        .lines()
        .find_map(|l| l.strip_prefix("round-image-preflight: kept log: "))
        .unwrap_or_else(|| panic!("no kept log named: {out}"));
    PathBuf::from(line.trim())
}

fn kept_logs(rig: &Rig) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(rig.dir.join("cache-root/logs"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn assert_stage_seconds_add_up(out: &str) {
    let line = out
        .lines()
        .find_map(|l| l.strip_prefix("round-image-preflight: stage seconds: "))
        .unwrap_or_else(|| panic!("no stage seconds: {out}"));
    let n = |k: &str| -> u64 {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| panic!("no {k} in {line}"))
            .parse()
            .unwrap()
    };
    let sum = n("container-start") + n("apt") + n("toolchain") + n("rest");
    let wall: u64 = out
        .split("wall ")
        .nth(1)
        .and_then(|t| t.split('s').next())
        .and_then(|t| t.parse().ok())
        .unwrap_or_else(|| panic!("no wall: {out}"));
    assert_eq!(sum, wall, "{out}");
}

// covers: UC-safety-fences-36
#[test_id(tktffor)]
#[test]
fn round_image_preflight_keeps_its_log_and_stage_seconds_on_a_pass_and_on_a_red() {
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.disk("1:1", 0);
        rig.disk("2:2", 0);
        write(rig.dir.join("run-out"), "+ apt-get update\nsetup output\n");
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        let log = kept_log(&out);
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("setup output"));
        assert_stage_seconds_add_up(&out);
        assert!(
            out.contains("container-start=") && out.contains("rest="),
            "{out}"
        );

        write(rig.dir.join("run-out"), "+ cargo build\nred output\n");
        rig.set("STUB_RUN_RC", "1");
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 1, "{out}");
        let red = kept_log(&out);
        assert_ne!(red, log);
        assert!(std::fs::read_to_string(&red)
            .unwrap()
            .contains("red output"));
        assert_stage_seconds_add_up(&out);
    }
}

// covers: UC-safety-fences-36
#[test_id(t1kl2e7)]
#[test]
fn round_image_preflight_keeps_a_bounded_number_of_logs_and_the_newest_is_its_own() {
    let rig = Rig::new(Backend::Docker);
    rig.disk("1:1", 0);
    rig.disk("2:2", 0);
    let dir = rig.dir.join("cache-root/logs");
    for i in 0..30 {
        write(dir.join(format!("preflight-{i:03}.log")), "old\n");
        let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000 + i);
        std::fs::File::options()
            .append(true)
            .open(dir.join(format!("preflight-{i:03}.log")))
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    let own = kept_log(&out);
    let kept = kept_logs(&rig);
    assert_eq!(kept.len(), 20, "{kept:?}");
    assert!(kept.contains(&own), "{kept:?}");
    assert!(kept.contains(&dir.join("preflight-029.log")), "{kept:?}");
    assert!(!kept.contains(&dir.join("preflight-000.log")), "{kept:?}");
}

// covers: UC-safety-fences-36
#[test_id(t5ciht7)]
#[test]
fn round_image_preflight_reads_the_stage_marks_from_the_log_and_keeps_the_bound_exact() {
    let mut rig = Rig::new(Backend::Docker);
    rig.disk("1:1", 0);
    rig.disk("2:2", 0);
    let dir = rig.dir.join("cache-root/logs");
    for i in 0..20 {
        write(dir.join(format!("preflight-{i:03}.log")), "old\n");
    }
    write(
        rig.dir.join("run-out"),
        "@stage begin 0\n@stage rustup 99999999999\n@stage cargo 99999999999\n",
    );
    rig.set("STUB_RUN_SLEEP", "2");
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    assert_stage_seconds_add_up(&out);
    assert!(
        out.contains("container-start=0 apt=") && out.contains(" toolchain=0 rest=0"),
        "{out}"
    );
    let kept = kept_logs(&rig);
    assert_eq!(kept.len(), 20, "{kept:?}");
    assert!(kept.contains(&kept_log(&out)), "{kept:?}");
}

// covers: UC-safety-fences-36
#[test_id(tc6i97c)]
#[test]
fn a_round_image_preflight_that_cannot_start_its_container_keeps_no_log_and_removes_none() {
    let rig = Rig::new(Backend::Docker);
    rig.disk("1:1", 0);
    rig.disk("2:2", 0);
    write(rig.dir.join("cache-root/logs/preflight-old.log"), "old\n");
    std::fs::remove_file(rig.tree.join("rust-toolchain.toml")).unwrap();
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("no channel"), "{out}");
    assert_eq!(kept_logs(&rig).len(), 1, "{:?}", kept_logs(&rig));
}

// covers: UC-safety-fences-36
#[test_id(tosv2vm)]
#[test]
fn a_skipped_round_image_preflight_keeps_no_log_and_removes_none() {
    let rig = Rig::new(Backend::Docker);
    rig.disk("1:1", 0);
    rig.disk("2:2", 0);
    write(rig.dir.join("plan"), "plan=skip\nnpaths=3\n");
    write(rig.dir.join("cache-root/logs/preflight-old.log"), "old\n");
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(kept_logs(&rig).len(), 1, "{:?}", kept_logs(&rig));
}

// covers: UC-safety-fences-36
#[test_id(ts9n4vd)]
#[test]
fn round_image_preflight_refuses_a_daemon_whose_storage_is_on_a_rotational_disk() {
    let rig = Rig::new(Backend::Docker);
    rig.disk("1:1", 0);
    rig.disk("2:2", 1);
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains("docker daemon's storage") && out.contains("rotational"),
        "{out}"
    );
    assert!(
        !rig.calls().iter().any(|c| c.contains(" run ")),
        "a container started"
    );
    assert!(rig.tripwire().is_empty());
}

// covers: UC-safety-fences-36
#[test_id(tr1g6mf)]
#[test]
fn a_fence_whose_endpoint_does_not_answer_is_no_verdict_naming_backend_and_endpoint() {
    for fence in ["grafana", "metrics", "preflight"] {
        let mut rig = Rig::new(Backend::Docker);
        rig.disk("1:1", 0);
        rig.disk("2:2", 0);
        rig.set("STUB_DOWN", "1");
        let (rc, out) = match fence {
            "grafana" => rig.grafana(&["--force"]),
            "metrics" => rig.metrics(&["--force"]),
            _ => rig.preflight(&["--force"]),
        };
        assert_eq!(rc, 75, "{fence}: {out}");
        assert!(
            out.contains("docker") && out.contains(&rig.endpoint),
            "{fence}: {out}"
        );
        assert!(rig.tripwire().is_empty(), "{fence}: podman was tried");
        assert!(rig.state().is_empty());
    }
}

// covers: UC-safety-fences-36
#[test_id(tm0e7ya)]
#[test]
fn a_rootful_daemon_and_a_missing_client_are_refused_and_podman_is_never_tried() {
    let mut rig = Rig::new(Backend::Docker);
    rig.set("STUB_ROOTFUL", "1");
    let (rc, out) = rig.metrics(&["--force"]);
    assert_eq!(rc, 75, "{out}");
    assert!(out.contains("not rootless"), "{out}");
    assert!(rig.tripwire().is_empty());

    let rig = Rig::new(Backend::Docker);
    std::fs::remove_file(rig.dir.join("bin/docker")).unwrap();
    let (rc, out) = rig.metrics(&["--force"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains("docker client is not runnable") && out.contains(&rig.endpoint),
        "{out}"
    );
    assert!(rig.tripwire().is_empty());
}

fn decoy_system_path(rig: &mut Rig) {
    let decoys = rig.dir.join("decoys");
    std::fs::create_dir_all(&decoys).unwrap();
    let log = rig.dir.join("decoy-log");
    for n in ["docker", "podman"] {
        testkit::write_exe(
            decoys.join(n),
            &format!(
                "#!/bin/bash\necho \"$(basename \"$0\") $*\" >> '{}'\necho 'Cannot connect to the Docker daemon' >&2\nexit 1\n",
                log.display()
            ),
        );
    }
    rig.system_path = format!("{}:{}", decoys.display(), sys_path());
}

fn decoy_log(rig: &Rig) -> String {
    std::fs::read_to_string(rig.dir.join("decoy-log")).unwrap_or_default()
}

fn assert_decoy_is_resolved_by_the_unfiltered_path(rig: &Rig, client: &str) {
    let o = Command::new("bash")
        .args(["-c", &format!("{client} info")])
        .env_cleared()
        .env(
            "PATH",
            format!("{}:{}", rig.dir.join("bin").display(), rig.system_path),
        )
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(
        decoy_log(rig).contains(&format!("{client} info")),
        "{client} decoy not resolved"
    );
    std::fs::remove_file(rig.dir.join("decoy-log")).unwrap();
}

// covers: UC-safety-fences-36
#[test_id(tdk5r2n)]
#[test]
fn a_missing_docker_client_is_not_found_whatever_docker_the_system_path_holds() {
    let mut rig = Rig::new(Backend::Docker);
    decoy_system_path(&mut rig);
    std::fs::remove_file(rig.dir.join("bin/docker")).unwrap();
    assert_decoy_is_resolved_by_the_unfiltered_path(&rig, "docker");
    let (rc, out) = rig.metrics(&["--force"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains("docker client is not runnable") && out.contains(&rig.endpoint),
        "{out}"
    );
    assert!(!out.contains("endpoint does not answer"), "{out}");
    assert!(decoy_log(&rig).is_empty(), "{}", decoy_log(&rig));
    assert!(rig.tripwire().is_empty());
}

// covers: UC-safety-fences-36
#[test_id(tp7c3wq)]
#[test]
fn a_missing_podman_client_is_not_found_whatever_podman_the_system_path_holds() {
    let mut rig = Rig::new(Backend::Podman);
    decoy_system_path(&mut rig);
    std::fs::remove_file(rig.dir.join("bin/podman")).unwrap();
    assert_decoy_is_resolved_by_the_unfiltered_path(&rig, "podman");
    let (rc, out) = rig.metrics(&["--force"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains("container backend podman: podman is not on PATH"),
        "{out}"
    );
    assert!(decoy_log(&rig).is_empty(), "{}", decoy_log(&rig));
    assert!(rig.tripwire().is_empty());
}

// covers: UC-safety-fences-36
#[test_id(tz8p2lc)]
#[test]
fn a_diff_that_touches_no_input_makes_no_client_call_and_still_prints_the_fence_line() {
    for b in BOTH {
        let rig = Rig::new(b);
        rig.commit("README");
        let (rc, out) = rig.grafana(&["--base", "HEAD~1"]);
        assert_eq!(rc, 0, "{out}");
        assert!(out.contains("fence: grafana-load checked"), "{out}");
        let (rc, out) = rig.metrics(&["--base", "HEAD~1"]);
        assert_eq!(rc, 0, "{out}");
        assert!(out.contains("fence: metrics-ready checked"), "{out}");
        write(rig.dir.join("plan"), "plan=skip\nnpaths=3\ntouched=\n");
        let (rc, out) = rig.preflight(&["--base", "HEAD~1"]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            out.contains("fence: round-image-preflight checked"),
            "{out}"
        );
        assert!(rig.calls().is_empty(), "client called: {:?}", rig.calls());
        assert!(rig.tripwire().is_empty());
    }
}

// covers: UC-safety-fences-36
#[test_id(tg4w9xr)]
#[test]
fn the_sweep_removes_an_orphaned_grafana_container_and_keeps_one_whose_process_lives() {
    for b in BOTH {
        let rig = Rig::new(b);
        let mut sleeper = Command::new("sleep").arg("30").spawn().unwrap();
        let live = format!("spira-grafana-load-{}", sleeper.id());
        for n in [
            "spira-grafana-load-999999",
            live.as_str(),
            "other-container",
        ] {
            write(rig.dir.join("state").join(n), "running\n");
        }
        write(rig.dir.join("batch-ps"), "");
        let mut sweep = rig.command("gate-sweep.sh", &[&rig.tree.display().to_string()]);
        sweep.env("SPIRA_PODMAN_PS_FILE", rig.dir.join("batch-ps"));
        let o = sweep.output().unwrap();
        let (rc, out) = (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        );
        let _ = sleeper.kill();
        let _ = sleeper.wait();
        assert_eq!(rc, 0, "{out}");
        let mut want = vec![live, "other-container".to_string()];
        want.sort();
        assert_eq!(rig.state(), want);
        rig.assert_endpoint_only();
    }
}

fn interrupted_leaves_nothing(rig: &Rig, script: &str, args: &[&str], container: &str) {
    let mut child = rig.command(script, args).spawn().unwrap();
    let prefix = format!("{container}-{}", child.id());
    let started = || rig.state().iter().any(|n| n.starts_with(&prefix));
    while !started() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "the fence exited before it started its container"
        );
        std::thread::sleep(std::time::Duration::from_millis(50)); // clock-safe: ends at the marker or the script's exit; the runner's per-test deadline bounds a hang
    }
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    child.wait().unwrap();
    if script == "metrics-ready.sh" {
        rig.assert_nothing_left();
    }
    assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
}

const APT: &str = "plan=setup\nnpaths=3\ntouched=flake.nix\napt_line=apt-get install -y -qq git";

fn runs_named(rig: &Rig, suffix: &str) -> usize {
    rig.calls()
        .iter()
        .filter(|c| c.contains(" run --name spira-round-image-preflight-"))
        .filter(|c| c.contains(" -i ") == (suffix == "-pkgs"))
        .count()
}

// covers: UC-safety-fences-36
#[test_id(t3e1uvf)]
#[test]
fn round_image_preflight_installs_packages_once_per_base_image_content_and_install_line() {
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.disk("1:1", 0);
        rig.disk("2:2", 0);
        write(rig.dir.join("plan"), &format!("{APT}\n"));
        let pass = |rig: &Rig, installs: usize, setups: usize| {
            let (rc, out) = rig.preflight(&["--force"]);
            assert_eq!(rc, 0, "{out}");
            assert_eq!(runs_named(rig, "-pkgs"), installs, "{out}");
            assert_eq!(runs_named(rig, ""), setups, "{out}");
            let at = |mark: &str| out.lines().position(|l| l == mark);
            assert!(
                at("gate-own-clock begin") < at("gate-own-clock end")
                    && at("gate-own-clock begin").is_some(),
                "{out}"
            );
            assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
            assert_stage_seconds_add_up(&out);
        };
        pass(&rig, 1, 1);
        pass(&rig, 1, 2);
        let setup = rig
            .calls()
            .into_iter()
            .rfind(|c| c.contains("/guest.sh"))
            .unwrap();
        assert!(
            setup.contains(
                "-e PREFLIGHT_INSTALLED=apt-get install -y -qq git localhost/spira-preflight-pkgs:"
            ),
            "{setup}"
        );
        write(rig.dir.join("plan"), &format!("{APT} jq\n"));
        pass(&rig, 2, 3);
        rig.set("STUB_BASE_ID", "base-two");
        pass(&rig, 3, 4);
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tncjzp5)]
#[test]
fn the_preflight_guests_apt_get_skips_only_the_install_the_image_carries() {
    let guest = std::fs::read_to_string(spira().join("round-image-preflight-guest.sh")).unwrap();
    let shim = guest
        .split_once("<<'APT'\n")
        .and_then(|(_, rest)| rest.split_once("\nAPT\n"))
        .map(|(body, _)| body)
        .expect("the guest writes its apt-get");
    let dir = TempDir::new("preflight-apt");
    testkit::write_exe(dir.join("apt-get"), shim);
    testkit::write_exe(dir.join("real"), "#!/bin/sh\necho \"real $*\"\n");
    let said = |args: &[&str]| {
        let o = Command::new(dir.join("apt-get"))
            .args(args)
            .env_cleared()
            .env("PREFLIGHT_APT", dir.join("real"))
            .env("PREFLIGHT_INSTALLED", "apt-get install -y -qq git jq")
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let carried = said(&["install", "-y", "-qq", "git", "jq"]);
    assert!(!carried.contains("real"), "{carried}");
    assert_eq!(
        said(&["install", "-y", "-qq", "rustup"]),
        "real install -y -qq rustup\n"
    );
    assert_eq!(said(&["update", "-qq"]), "real update -qq\n");
}

/// A removal that takes 40 s: any `timeout` allowing it less has cut it off. Nothing waits.
const SLOW_REMOVAL: &str = r#"#!/bin/bash
case " $* " in *" rm -f "*) echo "$*" >> "$STUB_STATE/../removals"; [ "$1" -ge 40 ] || exit 124 ;; esac
exec "$(dirname "$0")/../sysbin/timeout" "$@"
"#;

/// A `du` that counts the GiB written in the `gib` files under the root and in the stub's images.
const DU_GIB: &str = r#"#!/bin/bash
for root; do :; done
{ find "$root" -name gib -exec cat {} +; cat "$STUB_STATE"/../images/* 2>/dev/null; } | awk '{ s += $1 } END { printf "%d\t.\n", s * 1048576 }'
"#;

const DEAD: &str = "spira-round-image-preflight-999999999";

fn preflight_rig(b: Backend, extra: &[(&str, &str)]) -> Rig {
    let rig = Rig::with_config(b, true, extra);
    rig.disk("1:1", 0);
    rig.disk("2:2", 0);
    std::fs::create_dir_all(rig.dir.join("cache-root/storage")).unwrap();
    rig
}

fn leftover(rig: &Rig, name: &str) {
    write(rig.dir.join("state").join(name), "exited\n");
}

// covers: UC-safety-fences-36
#[test_id(tpf1s0w)]
#[test]
fn a_round_image_preflight_waits_for_a_slow_removal_of_its_own_and_of_a_leftover() {
    for b in BOTH {
        let rig = preflight_rig(b, &[]);
        testkit::write_exe(rig.dir.join("bin/timeout"), SLOW_REMOVAL);
        leftover(&rig, DEAD);
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        // A later pass would clear what the run's own removal gave up on, so read each deadline.
        let removals = std::fs::read_to_string(rig.dir.join("removals")).unwrap();
        let own = |l: &str| l.contains("spira-round-image-preflight-") && !l.contains(DEAD);
        assert!(removals.lines().any(own), "{removals}");
        for line in removals.lines() {
            let secs: u64 = line.split(' ').next().unwrap().parse().unwrap();
            assert!(secs >= 40, "cut off: {removals}");
        }
        let (_, after) = out.split_once("fence: round-image-preflight").unwrap();
        assert!(after.contains("gate-own-clock begin"), "{out}");
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tpf2l3k)]
#[test]
fn the_sweep_clears_a_dead_preflights_containers_keeps_a_live_one_and_says_what_stays() {
    for b in BOTH {
        let mut rig = preflight_rig(b, &[]);
        let live = format!("spira-round-image-preflight-{}", std::process::id());
        let pkgs = format!("{DEAD}-pkgs");
        for n in [DEAD, &pkgs, &live] {
            leftover(&rig, n);
        }
        write(rig.dir.join("batch-ps"), "");
        let sweep = |rig: &Rig| {
            let mut c = rig.command("gate-sweep.sh", &[&rig.tree.display().to_string()]);
            c.env("SPIRA_PODMAN_PS_FILE", rig.dir.join("batch-ps"));
            let o = c.output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        sweep(&rig);
        assert_eq!(rig.state(), vec![live.clone()]);

        leftover(&rig, DEAD);
        rig.set("STUB_RM_REFUSES", "99");
        sweep(&rig);
        let log = std::fs::read_to_string(rig.dir.join("run/run-guard.log")).unwrap();
        let said = |text: &str| {
            text.lines().any(|l| {
                l.starts_with(&format!("could not remove {DEAD}: "))
                    && l.contains("it is changing state")
            })
        };
        assert!(said(&log), "{log}");
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        assert!(said(&out), "{out}");
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tpf3b7q)]
#[test]
fn an_over_bound_preflight_root_loses_the_least_recently_used_and_nothing_a_running_one_uses() {
    let rig = preflight_rig(
        Backend::Podman,
        &[("SPIRA_PREFLIGHT_CACHE_BUDGET_GIB", "8")],
    );
    testkit::write_exe(rig.dir.join("bin/du"), DU_GIB);
    let root = rig.dir.join("cache-root");
    let caches = ["a", "b", "c"].map(|c| root.join("cache").join(c));
    for c in &caches {
        write(c.join("gib"), "2\n");
    }
    for (image, used) in [("old", 1_000), ("new", 4_000_000_000)] {
        write(rig.dir.join("images").join(image), "3\n");
        let stamp = root.join(format!("used/localhost_spira-preflight-pkgs_{image}"));
        write(&stamp, "");
        std::fs::File::options()
            .append(true)
            .open(stamp)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(used))
            .unwrap();
    }
    let images = || {
        let mut v: Vec<String> = std::fs::read_dir(rig.dir.join("images"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let running = root.join(format!("running/{}", std::process::id()));
    write(&running, "");
    leftover(&rig, DEAD);
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
    assert_eq!(images(), ["new", "old"]);
    assert!(caches.iter().all(|c| c.join("gib").exists()), "{out}");

    std::fs::remove_file(running).unwrap();
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(images(), ["new"], "{out}");
    assert_eq!(
        caches.map(|c| c.join("gib").exists()),
        [false, true, true],
        "{out}"
    );
}

/// A `flock` that notes what the root holds when a run asks to be marked as running.
const FLOCK_NOTING: &str = r#"#!/bin/bash
[ "$2" != 1800 ] || ls "$STUB_STATE/../cache-root" > "$STUB_STATE/../at-marking"
exec "$(dirname "$0")/../sysbin/flock" "$@"
"#;

// covers: UC-safety-fences-36
#[test_id(tpf6m8d)]
#[test]
fn a_round_image_preflight_is_marked_running_before_it_makes_anything_a_trim_removes() {
    let rig = preflight_rig(Backend::Docker, &[]);
    testkit::write_exe(rig.dir.join("bin/flock"), FLOCK_NOTING);
    let (rc, out) = rig.preflight(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    let held = std::fs::read_to_string(rig.dir.join("at-marking")).unwrap();
    assert!(!held.lines().any(|l| l == "cache" || l == "tmp"), "{held}");
}

/// How the preflight is killed: as the gate ends a phase, or with what no trap sees.
#[derive(Clone, Copy, Debug)]
enum Kill {
    PhaseEnd,
    Uncatchable,
}

// covers: UC-safety-fences-36
#[test_id(tsn2a4t)]
#[test]
fn a_killed_round_image_preflight_leaves_no_container_in_either_stage() {
    use std::os::unix::process::CommandExt;
    for b in BOTH {
        for plan in ["plan=setup\n", APT] {
            for kill in [Kill::PhaseEnd, Kill::Uncatchable] {
                let mut rig = Rig::with_config(b, true, &[("SPIRA_PREFLIGHT_TIMEOUT", "120")]);
                rig.disk("1:1", 0);
                rig.disk("2:2", 0);
                write(rig.dir.join("plan"), &format!("{plan}\nnpaths=3\n"));
                rig.set("STUB_RUN_SLEEP", "20");
                let (tree, sysfs) = (
                    rig.tree.display().to_string(),
                    rig.dir.join("sysfs").display().to_string(),
                );
                let mut child = rig
                    .command(
                        "round-image-preflight.sh",
                        &["--tree", &tree, "--sysfs", &sysfs, "--force"],
                    )
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn()
                    .unwrap();
                while rig.state().is_empty() {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "the fence exited before it started its container"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(50)); // clock-safe: ends at the marker or the script's exit; the runner's per-test deadline bounds a hang
                }
                let group = -(child.id() as i32);
                match kill {
                    Kill::PhaseEnd => unsafe {
                        libc::kill(group, libc::SIGTERM);
                        std::thread::sleep(std::time::Duration::from_secs(2)); // clock-safe: the gate's own grace before its SIGKILL
                        libc::kill(group, libc::SIGKILL);
                    },
                    Kill::Uncatchable => unsafe {
                        libc::kill(child.id() as i32, libc::SIGKILL);
                    },
                }
                child.wait().unwrap();
                // Shorter than the client's own 20s: only a removal empties this.
                for _ in 0..100 {
                    if rig.state().is_empty() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100)); // clock-safe: a bounded wait for the guard's removal
                }
                assert!(
                    rig.state().is_empty(),
                    "{kill:?} {plan}: container left: {:?}",
                    rig.state()
                );
                rig.assert_endpoint_only();
            }
        }
    }
}

// covers: UC-safety-fences-36
#[test_id(tn5k8vz)]
#[test]
fn round_image_preflight_and_metrics_ready_leave_no_container_when_interrupted() {
    for b in BOTH {
        let mut rig = Rig::with_config(b, true, &[("SPIRA_PREFLIGHT_TIMEOUT", "120")]);
        rig.disk("1:1", 0);
        rig.disk("2:2", 0);
        rig.set("STUB_RUN_SLEEP", "8");
        let (tree, sysfs) = (
            rig.tree.display().to_string(),
            rig.dir.join("sysfs").display().to_string(),
        );
        interrupted_leaves_nothing(
            &rig,
            "round-image-preflight.sh",
            &["--tree", &tree, "--sysfs", &sysfs, "--force"],
            "spira-round-image-preflight",
        );
        interrupted_leaves_nothing(
            &rig,
            "metrics-ready.sh",
            &["--tree", &tree, "--gate-bin", &rig.gate_bin(), "--force"],
            "spira-metrics-ready",
        );
    }
}

// covers: UC-safety-fences-36
#[test_id(tc3y7ud)]
#[test]
fn round_image_preflight_and_metrics_ready_leave_no_container_at_their_time_limit() {
    for b in BOTH {
        let mut rig = Rig::with_config(b, true, &[("SPIRA_PREFLIGHT_TIMEOUT", "1")]);
        rig.disk("1:1", 0);
        rig.disk("2:2", 0);
        rig.set("STUB_RUN_SLEEP", "3");
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 1, "{out}");
        assert!(out.contains("killed at the 1s limit"), "{out}");
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        let (rc, out) = rig.metrics(&["--force", "--timeout", "1"]);
        assert_eq!(rc, 1, "{out}");
        rig.assert_nothing_left();
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tx2b9ge)]
#[test]
fn round_image_preflight_refuses_a_daemon_that_reports_no_storage_directory() {
    for (knob, said) in [
        ("STUB_NO_STORAGE", "the daemon reports no storage directory"),
        (
            "STUB_INFO_ERRS",
            "the daemon did not say where it keeps its storage (Error: the daemon is busy)",
        ),
    ] {
        let mut rig = Rig::new(Backend::Docker);
        rig.disk("1:1", 0);
        rig.set(knob, "Error: the daemon is busy");
        let (rc, out) = rig.preflight(&["--force"]);
        assert_eq!(rc, 75, "{out}");
        assert!(
            out.contains("docker") && out.contains(&rig.endpoint) && out.contains(said),
            "{out}"
        );
        assert!(!rig.calls().iter().any(|c| c.contains(" run ")));
    }
}

// covers: UC-safety-fences-36
#[test_id(tp7m3xw)]
#[test]
fn metrics_ready_on_docker_reads_a_world_readable_config_copy_and_keeps_service_data_off_the_host()
{
    let rig = Rig::new(Backend::Docker);
    let cfg = rig.tree.join("spira/metrics/collector.yaml");
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
    let bytes = std::fs::read(&cfg).unwrap();
    write(
        rig.dir.join("run-out"),
        "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
    );
    let (rc, out) = rig.metrics(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains("fence: metrics-ready checked 4 services"),
        "{out}"
    );

    let mounts = &rig.run_files("-otel-collector.mounts");
    let line = std::fs::read_to_string(&mounts[0]).unwrap();
    let cols: Vec<&str> = line
        .lines()
        .find(|l| l.contains("\t/etc/otelcol/config.yaml\t"))
        .unwrap()
        .split('\t')
        .collect();
    assert_ne!(
        Path::new(cols[0]),
        cfg.as_path(),
        "the tree's own file was bound"
    );
    assert_eq!((cols[3], cols[4]), ("644", "700"), "{line}");
    let copy = &rig.run_files("-otel-collector.bytes.config.yaml")[0];
    assert_eq!(std::fs::read(copy).unwrap(), bytes);

    for (unit, target) in [
        ("victoria-metrics", "storage"),
        ("victoria-logs", "storage"),
        ("grafana", "var/lib/grafana"),
    ] {
        let a = rig.run_args(unit);
        assert!(
            a.windows(2)
                .any(|w| w[0] == "--tmpfs" && w[1].trim_start_matches('/') == target),
            "{unit}: {a:?}"
        );
        for w in a
            .windows(2)
            .filter(|w| matches!(w[0].as_str(), "-v" | "--volume" | "--mount"))
        {
            let to = w[1].split(':').nth(1).unwrap_or("");
            assert_ne!(
                to.trim_start_matches('/'),
                target,
                "{unit} binds its data dir: {a:?}"
            );
        }
    }
    assert_eq!(
        std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(std::fs::read(&cfg).unwrap(), bytes);
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tq4n8zr)]
#[test]
fn metrics_ready_on_podman_binds_the_trees_config_and_scratch_data_as_before() {
    let rig = Rig::new(Backend::Podman);
    write(
        rig.dir.join("run-out"),
        "starting server at x\nstarted server at y\nEverything is ready\nHTTP Server Listen\n",
    );
    let (rc, out) = rig.metrics(&["--force"]);
    assert_eq!(rc, 0, "{out}");
    let cfg = rig.tree.join("spira/metrics/collector.yaml");
    let a = rig.run_args("otel-collector").join(" ");
    assert!(
        a.contains(&format!("-v {}:/etc/otelcol/config.yaml:ro", cfg.display())),
        "{a}"
    );
    for (unit, target) in [
        ("victoria-metrics", ":/storage"),
        ("victoria-logs", ":/storage"),
        ("grafana", ":/var/lib/grafana"),
    ] {
        let a = rig.run_args(unit);
        assert!(!a.iter().any(|x| x == "--tmpfs"), "{unit}: {a:?}");
        assert!(
            a.windows(2)
                .any(|w| w[0] == "-v" && w[1].ends_with(target) && w[1].contains("/data/")),
            "{unit} lost its scratch data bind: {a:?}"
        );
    }
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(t9d94bk)]
#[test]
fn a_fence_that_could_not_judge_a_touched_input_reports_its_inputs_and_its_own_program() {
    for fence in ["grafana", "metrics", "preflight"] {
        let mut rig = Rig::new(Backend::Podman);
        let record = rig.dir.join("step-inputs.jsonl");
        rig.set("STEP_INPUTS_FILE", &record.display().to_string());
        rig.set("STUB_IMAGE_ABSENT", "1");
        rig.set("STUB_DOWN", "1");
        write(
            rig.dir.join("plan"),
            "plan=full\nnpaths=2\ntouched=flake.nix\ninputs=flake.nix round-vm/ami-setup.sh\n",
        );
        rig.commit(match fence {
            "grafana" | "metrics" => "spira/container-client.sh",
            _ => "flake.nix",
        });
        let (rc, out) = match fence {
            "grafana" => rig.grafana(&["--base", "HEAD~1"]),
            "metrics" => rig.metrics(&["--base", "HEAD~1"]),
            _ => rig.preflight(&["--base", "HEAD~1"]),
        };
        assert_eq!(rc, 75, "{fence}: {out}");
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&record)
            .unwrap_or_else(|e| panic!("{fence}: no record: {e}\n{out}"))
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "{fence}: {lines:?}");
        let (step, own) = match fence {
            "grafana" => ("grafana-load", "spira/grafana-load.sh"),
            "metrics" => ("metrics-ready", "spira/metrics-ready.sh"),
            _ => ("round-image-preflight", "spira/round-image-preflight.sh"),
        };
        assert_eq!(lines[0]["step"], step);
        let inputs: Vec<&str> = lines[0]["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(inputs.contains(&own), "{fence}: {inputs:?}");
        assert!(
            inputs.contains(&if fence == "preflight" {
                "flake.nix"
            } else {
                "spira/container-client.sh"
            }),
            "{fence}: {inputs:?}"
        );
    }
}

// covers: UC-safety-fences-36
#[test_id(tkwqz9p)]
#[test]
fn a_fence_that_judged_or_skipped_reports_no_inputs() {
    let mut rig = Rig::new(Backend::Podman);
    let record = rig.dir.join("step-inputs.jsonl");
    rig.set("STEP_INPUTS_FILE", &record.display().to_string());
    rig.commit("README");
    let (rc, out) = rig.metrics(&["--base", "HEAD~1"]);
    assert_eq!(rc, 0, "{out}");
    assert!(!record.exists(), "a skipped fence reports nothing");
}

const ALERTING: &str = "spira/metrics/grafana/provisioning/alerting";
const ROUTES: &str = "spira/metrics/alert-routes";
const STORE_DRILL: &str = "spira/metrics/alert-drills/spira-metrics-store-unreachable.toml";

/// A rig whose tree carries the shipped alert rules and drills, drilled by the built gate.
fn drill_rig(b: Backend) -> Rig {
    let rig = Rig::new(b);
    for dir in [ALERTING, "spira/metrics/alert-drills", ROUTES] {
        std::fs::create_dir_all(rig.tree.join(dir)).unwrap();
        let from = spira().join("..").join(dir);
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), rig.tree.join(dir).join(e.file_name())).unwrap();
        }
    }
    git(&rig.tree, &["add", "-A"]);
    let mut c = COMMIT.to_vec();
    c.extend(["commit", "-qm", "rules"]);
    git(&rig.tree, &c);
    write(rig.dir.join("logs"), PROVISIONED);
    rig
}

fn amend(rig: &Rig, file: &str, from: &str, to: &str) {
    let path = rig.tree.join(file);
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(before.contains(from), "{file} holds no {from}");
    write(path, &before.replace(from, to));
    rig.commit(file);
}

fn drilled(out: &str) -> &str {
    out.lines()
        .find(|l| l.starts_with("fence: alert-drill checked"))
        .unwrap_or_else(|| panic!("no drill fence line: {out}"))
}

// covers: UC-safety-fences-36
#[test_id(t34meuk)]
#[test]
fn a_changed_rule_file_drills_its_rules_on_unpublished_containers_and_they_fire() {
    for b in BOTH {
        let rig = drill_rig(b);
        rig.commit(&format!("{ALERTING}/gate-recompile.yaml"));
        let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "60"]);
        assert_eq!(rc, 0, "{out}");
        let line = drilled(&out);
        assert!(
            line.contains("checked 1 rules: spira-gate-unit-test-recompiled "),
            "{line}"
        );
        rig.assert_nothing_left();
        rig.assert_endpoint_only();
        let runs: Vec<String> = rig
            .calls()
            .into_iter()
            .filter(|c| c.contains(" run -d --name spira-alert-drill-"))
            .collect();
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert!(runs[0].contains("--network none"), "{runs:?}");
        assert!(
            runs[1].contains("--network container:spira-alert-drill-"),
            "{runs:?}"
        );
        assert!(
            runs.iter()
                .all(|r| r.contains("--pull never") && !r.contains(" -p ")),
            "{runs:?}"
        );
        // Each ends and removes itself past the 60s limit, Grafana before the store it lives in.
        let lifetime = |run: &str| -> u64 {
            assert!(run.contains(" --rm --entrypoint timeout "), "{run}");
            let mut words = run
                .split(' ')
                .skip_while(|w| !w.contains(':') || !w.contains('/'));
            while let Some(w) = words.next() {
                if w.contains("victoria-metrics:") || w.contains("grafana/grafana:") {
                    return words.next().unwrap().parse().unwrap();
                }
            }
            panic!("no image in {run}")
        };
        let (store, grafana) = (lifetime(&runs[0]), lifetime(&runs[1]));
        for run in &runs {
            assert!(run.contains(" entrypoint-of-"), "{run}");
        }
        assert!(60 < grafana && grafana < store, "{grafana} {store}");
    }
}

// covers: UC-safety-fences-36
#[test_id(t7kzyrk)]
#[test]
fn a_silent_rule_is_red_by_name_beside_one_that_fires_on_the_same_stack() {
    let rig = drill_rig(Backend::Podman);
    amend(
        &rig,
        "spira/metrics/alert-drills/spira-forge-delivery-over-bound.toml",
        "value = 30,",
        "value = 5,",
    );
    rig.commit(&format!("{ALERTING}/forge-wakes.yaml"));
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "3"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("red: spira-forge-delivery-over-bound: did not fire within 3s")
            && !out.contains("red: spira-forge-calls-without-a-cause"),
        "{out}"
    );
    let line = drilled(&out);
    assert!(
        line.contains("checked 2 rules: spira-forge-calls-without-a-cause ")
            && line.ends_with(", spira-forge-delivery-over-bound red"),
        "{line}"
    );
    let stores = rig
        .calls()
        .iter()
        .filter(|c| c.contains(" run -d --name spira-alert-drill-") && c.contains("--network none"))
        .count();
    assert_eq!(stores, 1, "{:?}", rig.calls());
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tna11uq)]
#[test]
fn a_post_the_stand_in_lost_is_heard_again_on_a_fresh_stack_and_the_rule_passes() {
    let mut rig = drill_rig(Backend::Podman);
    rig.set("STUB_LOST", "spira-forge-delivery-over-bound");
    rig.commit(&format!("{ALERTING}/forge-wakes.yaml"));
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "10"]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        !out.contains("did not fire") && !out.contains("could not run"),
        "{out}"
    );
    let line = drilled(&out);
    assert!(
        line.contains("checked 2 rules: spira-forge-calls-without-a-cause ")
            && line.contains(", spira-forge-delivery-over-bound ")
            && !line.contains("not run"),
        "{line}"
    );
    let stores = rig
        .calls()
        .iter()
        .filter(|c| c.contains(" run -d --name spira-alert-drill-") && c.contains("--network none"))
        .count();
    assert_eq!(stores, 2, "{:?}", rig.calls());
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tiv7qtl)]
#[test]
fn a_silent_rule_beside_one_whose_post_the_stand_in_lost_is_still_red_by_name() {
    let mut rig = drill_rig(Backend::Podman);
    amend(
        &rig,
        "spira/metrics/alert-drills/spira-forge-delivery-over-bound.toml",
        "value = 30,",
        "value = 5,",
    );
    rig.set("STUB_LOST", "spira-forge-calls-without-a-cause");
    rig.commit(&format!("{ALERTING}/forge-wakes.yaml"));
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "5"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("red: spira-forge-delivery-over-bound: did not fire within 5s")
            && !out.contains("could not run"),
        "{out}"
    );
    let line = drilled(&out);
    assert!(
        line.starts_with("fence: alert-drill checked 2 rules: spira-forge-calls-without-a-cause ")
            && !line.contains("spira-forge-calls-without-a-cause red")
            && line.ends_with(", spira-forge-delivery-over-bound red"),
        "{line}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tl0g9ok)]
#[test]
fn a_silent_rule_whose_grafana_log_cannot_be_read_could_not_run_and_is_not_called_silent() {
    let mut rig = drill_rig(Backend::Podman);
    amend(
        &rig,
        "spira/metrics/alert-drills/spira-forge-delivery-over-bound.toml",
        "value = 30,",
        "value = 5,",
    );
    rig.set("STUB_DRILL_LOG_FAILS", "1");
    rig.commit(&format!("{ALERTING}/forge-wakes.yaml"));
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "3"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains("could not run: spira-forge-delivery-over-bound:")
            && out.contains("Grafana's log could not be read")
            && !out.contains("did not fire")
            && !out.contains("red:"),
        "{out}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(td04tlf)]
#[test]
fn a_rule_whose_post_is_lost_twice_is_neither_red_nor_unjudged_and_both_errors_are_quoted() {
    let mut rig = drill_rig(Backend::Podman);
    rig.set("STUB_LOST", "spira-forge-delivery-over-bound");
    rig.set("STUB_LOST_ALWAYS", "1");
    rig.commit(&format!("{ALERTING}/forge-wakes.yaml"));
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "10"]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        !out.contains("did not fire")
            && !out.contains("could not run")
            && !out.contains("alert-drill: red"),
        "{out}"
    );
    let verdict = out
        .lines()
        .find(|l| {
            l.starts_with("alert-drill: spira-forge-delivery-over-bound: fired, its post was lost:")
        })
        .unwrap_or_else(|| panic!("{out}"));
    assert!(
        verdict.contains("stand-in: the connection for /SPIRA_ALARM_URL was reset"),
        "{verdict}"
    );
    assert!(
        out.contains("Notify for alerts failed") && out.contains("read: connection reset by peer"),
        "{out}"
    );
    let line = drilled(&out);
    assert!(
        line.starts_with("fence: alert-drill checked 2 rules: spira-forge-calls-without-a-cause ")
            && line.ends_with(", spira-forge-delivery-over-bound fired, post lost"),
        "{line}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tjz3t7x)]
#[test]
fn a_rule_whose_post_was_lost_and_cannot_be_fired_again_could_not_run_and_does_not_pass() {
    let mut rig = drill_rig(Backend::Podman);
    rig.set("STUB_LOST", "spira-forge-delivery-over-bound");
    rig.set("STUB_NO_SECOND_STACK", "1");
    rig.commit(&format!("{ALERTING}/forge-wakes.yaml"));
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "10"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains("could not run: spira-forge-delivery-over-bound: it could not be fired again"),
        "{out}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tak69h7)]
#[test]
fn a_drills_time_limit_starts_when_grafana_does_not_when_its_setup_does() {
    let mut rig = drill_rig(Backend::Podman);
    rig.set("STUB_DETACHED_SLEEP", "2");
    rig.commit(&format!("{ALERTING}/forge-wakes.yaml"));
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "3"]);
    assert_eq!(rc, 0, "{out}");
    assert!(!out.contains("did not fire"), "{out}");
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(txjbcnc)]
#[test]
fn a_drill_under_its_rules_threshold_is_red_at_the_time_limit_and_leaves_nothing() {
    for b in BOTH {
        let rig = drill_rig(b);
        amend(
            &rig,
            "spira/metrics/alert-drills/spira-gate-unit-test-recompiled.toml",
            "value = 3,",
            "value = 0,",
        );
        let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "3"]);
        assert_eq!(rc, 1, "{out}");
        assert!(
            out.contains("red: spira-gate-unit-test-recompiled: did not fire within 3s"),
            "{out}"
        );
        rig.assert_nothing_left();
        rig.assert_endpoint_only();
    }
}

const HELD_RULE: &str = "spira-gate-unit-test-recompiled";

/// A rig whose last commit holds `HELD_RULE` for fifteen minutes.
fn held_rig(b: Backend) -> Rig {
    let rig = drill_rig(b);
    amend(
        &rig,
        &format!("{ALERTING}/gate-recompile.yaml"),
        "for: 0s",
        "for: 15m",
    );
    rig
}

// covers: UC-safety-fences-36
#[test_id(tw82pyt)]
#[test]
fn a_rule_that_holds_for_minutes_fires_inside_the_cutoff_of_one_that_does_not() {
    for b in BOTH {
        let rig = held_rig(b);
        let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "60"]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            drilled(&out).contains(&format!("checked 1 rules: {HELD_RULE} ")),
            "{out}"
        );
        rig.assert_nothing_left();
    }
}

// covers: UC-safety-fences-36
#[test_id(tpztrh1)]
#[test]
fn a_rule_that_holds_for_minutes_is_red_at_the_cutoff_when_its_drill_is_under_threshold() {
    let rig = held_rig(Backend::Podman);
    amend(
        &rig,
        &format!("spira/metrics/alert-drills/{HELD_RULE}.toml"),
        "value = 3,",
        "value = 0,",
    );
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "3"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains(&format!("red: {HELD_RULE}: did not fire within 3s")),
        "{out}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tdmf73g)]
#[test]
fn a_drill_whose_grafana_stopped_could_not_run_and_is_not_red_against_the_rule() {
    let mut rig = drill_rig(Backend::Podman);
    rig.set("STUB_GRAFANA_EXITS", "1");
    amend(
        &rig,
        &format!("spira/metrics/alert-drills/{HELD_RULE}.toml"),
        "value = 3,",
        "value = 0,",
    );
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "3"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains(&format!(
            "could not run: {HELD_RULE}: could not ask whether Grafana was running after 3s: exit status: 1"
        )) && !out.contains("red:"),
        "{out}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(toq0gmo)]
#[test]
fn a_drill_whose_grafana_ends_stops_waiting_long_before_its_cutoff() {
    let mut rig = drill_rig(Backend::Podman);
    rig.set("STUB_GRAFANA_EXITS", "1");
    amend(
        &rig,
        &format!("spira/metrics/alert-drills/{HELD_RULE}.toml"),
        "value = 3,",
        "value = 0,",
    );
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "120"]);
    assert_eq!(rc, 75, "{out}");
    assert!(
        out.contains(&format!(
            "could not run: {HELD_RULE}: Grafana ended by itself within "
        )) && !out.contains("red:"),
        "{out}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tfcq6dy)]
#[test]
fn a_changed_route_drills_only_the_rule_it_routes() {
    for b in BOTH {
        let rig = drill_rig(b);
        let route = |receiver: &str| {
            format!(
                "- receiver: {receiver}\n  object_matchers: [[spira_rule, \"=\", spira-landing-pass-slow]]"
            )
        };
        amend(
            &rig,
            &format!("{ROUTES}/spira-landing-pass-slow.yaml"),
            &route("spira-page"),
            &route("spira-page-cleared"),
        );
        let (rc, out) = rig.grafana(&["--base", "HEAD~1"]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            drilled(&out).contains("checked 1 rules: spira-landing-pass-slow "),
            "{out}"
        );
        rig.assert_nothing_left();
    }
}

// covers: UC-safety-fences-36
#[test_id(tfa5oxl)]
#[test]
fn a_rule_added_without_a_drill_is_red_by_name_and_its_neighbour_is_still_drilled() {
    let rig = drill_rig(Backend::Podman);
    let file = format!("{ALERTING}/gate-recompile.yaml");
    let added = "      - uid: spira-new-rule\n        title: New\n        condition: C\n";
    let path = rig.tree.join(&file);
    let before = std::fs::read_to_string(&path).unwrap();
    write(path, &format!("{before}{added}"));
    rig.commit(&file);
    let (rc, out) = rig.grafana(&["--base", "HEAD~1"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("red: spira-new-rule: the rule has no drill"),
        "{out}"
    );
    assert!(
        drilled(&out).contains("spira-gate-unit-test-recompiled "),
        "{out}"
    );
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tpxov43)]
#[test]
fn a_branch_touching_no_alert_input_starts_no_drill() {
    for b in BOTH {
        let rig = drill_rig(b);
        rig.commit("README");
        let (rc, out) = rig.grafana(&["--base", "HEAD~1"]);
        assert_eq!(rc, 0, "{out}");
        assert!(rig.calls().is_empty(), "client called: {:?}", rig.calls());
        assert!(!out.contains("alert-drill"), "{out}");
        rig.commit("spira/metrics/grafana/dashboards/d.json");
        let (rc, out) = rig.grafana(&["--base", "HEAD~1"]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            !rig.calls()
                .iter()
                .any(|c| c.contains(" run -d --name spira-alert-drill-")),
            "{:?}",
            rig.calls()
        );
    }
}

// covers: UC-safety-fences-36
#[test_id(tss5bay)]
#[test]
fn an_interrupted_drill_leaves_no_container_and_no_scratch() {
    for b in BOTH {
        let rig = drill_rig(b);
        write(rig.dir.join("rules"), "");
        // A drill file alone is no load input, so the drill is the only thing running.
        rig.commit("spira/metrics/alert-drills/spira-gate-unit-test-recompiled.toml");
        let reading = follower(&rig);
        let (gate, tree) = (rig.gate_bin(), rig.tree.display().to_string());
        let mut child = rig
            .command(
                "grafana-load.sh",
                &["--tree", &tree, "--gate-bin", &gate, "--base", "HEAD~1"],
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(heard(&reading).is_some());
        let drill = format!("spira-alert-drill-{}-", child.id());
        assert_eq!(rig.state(), [format!("{drill}g0"), format!("{drill}v0")]);
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        assert_eq!(child.wait().unwrap().code(), Some(130));
        rig.assert_nothing_left();
    }
}

// covers: UC-safety-fences-36
#[test_id(tqv1pm8)]
#[test]
fn a_backend_without_the_pinned_store_image_could_not_drill_and_names_it() {
    for b in BOTH {
        let mut rig = drill_rig(b);
        rig.set("STUB_IMAGE_ABSENT", "victoria-metrics");
        rig.commit(&format!("{ALERTING}/gate-recompile.yaml"));
        let (rc, out) = rig.grafana(&["--base", "HEAD~1"]);
        assert_eq!(rc, 75, "{out}");
        assert!(
            out.contains("could not run: ")
                && out.contains("has no docker.io/victoriametrics/victoria-metrics:v1.102.1"),
            "{out}"
        );
        assert!(
            !rig.calls().iter().any(|c| c.contains(" run ")),
            "{:?}",
            rig.calls()
        );
        rig.assert_nothing_left();
    }
}

// covers: UC-safety-fences-36
#[test_id(t0rvzun)]
#[test]
fn the_sweep_removes_an_orphaned_drills_containers_and_keeps_a_live_drills() {
    for b in BOTH {
        let rig = Rig::new(b);
        let live = format!("spira-alert-drill-{}-v0", std::process::id());
        for n in [
            "spira-alert-drill-999999-g0",
            "spira-alert-drill-999999-v0",
            live.as_str(),
        ] {
            write(rig.dir.join("state").join(n), "running\n");
        }
        write(rig.dir.join("batch-ps"), "");
        let mut sweep = rig.command("gate-sweep.sh", &[&rig.tree.display().to_string()]);
        sweep.env("SPIRA_PODMAN_PS_FILE", rig.dir.join("batch-ps"));
        let o = sweep.output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(rig.state(), vec![live]);
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tl1gk82)]
#[test]
fn the_store_rules_drill_starts_the_store_elsewhere_and_hears_no_other_rule() {
    for b in BOTH {
        let rig = drill_rig(b);
        rig.commit(STORE_DRILL);
        let (rc, out) = rig.grafana(&[
            "--base",
            "HEAD~1",
            "--drill-timeout",
            "60",
            "--drill-quiet",
            "2",
        ]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            drilled(&out).contains("checked 1 rules: spira-metrics-store-unreachable "),
            "{out}"
        );
        let calls = rig.calls();
        let store = calls
            .iter()
            .find(|c| c.contains(" run -d --name spira-alert-drill-") && c.contains("-v0 "))
            .unwrap_or_else(|| panic!("no store: {calls:?}"));
        assert!(store.contains("-httpListenAddr=:8429"), "{store}");
        assert!(
            !calls.iter().any(|c| c.contains("--post-file=")),
            "{calls:?}"
        );
        rig.assert_nothing_left();
    }
}

// covers: UC-safety-fences-36
#[test_id(tunecux)]
#[test]
fn a_second_rule_that_notifies_of_the_store_outage_reds_the_store_drill_by_name() {
    let rig = drill_rig(Backend::Podman);
    amend(
        &rig,
        &format!("{ALERTING}/gate-recompile.yaml"),
        "execErrState: OK",
        "execErrState: Error",
    );
    rig.commit(STORE_DRILL);
    let (rc, out) = rig.grafana(&[
        "--base",
        "HEAD~1",
        "--drill-timeout",
        "60",
        "--drill-quiet",
        "2",
    ]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("red: spira-metrics-store-unreachable: ") && out.contains("DatasourceError"),
        "{out}"
    );
    rig.assert_nothing_left();
}

const DRILLED_RULE: &str = "spira-gate-unit-test-recompiled";

/// A backend that refuses each container's first removal, as one does while the container is
/// changing state, and a podman that refuses a store whose network namespace a Grafana still holds.
fn refusing_rig(b: Backend) -> Rig {
    let mut rig = drill_rig(b);
    rig.set("STUB_RM_REFUSES", "1");
    rig
}

fn drill_and_load_inputs_changed(rig: &Rig) {
    rig.commit(&format!("{ALERTING}/gate-recompile.yaml"));
}

/// What the backend lists under the names a drill run starts: the listing the session leftover
/// check reads, not the scripted client's state directory.
fn drill_and_load_containers(rig: &Rig) -> Vec<String> {
    let name = if rig.backend == Backend::Docker {
        "docker"
    } else {
        "podman"
    };
    let client = rig.dir.join("bin").join(name).display().to_string();
    let mut args = Vec::new();
    if rig.backend == Backend::Docker {
        args.extend(["-H", rig.endpoint.as_str()]);
    }
    args.extend([
        "ps",
        "-a",
        "--filter",
        "name=^spira-(grafana-load|alert-drill)-",
        "--format",
        "{{.Names}}",
    ]);
    let o = rig
        .command(&client, &args)
        .env_remove("DOCKER_HOST")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn assert_no_drill_or_load_container(rig: &Rig) {
    let left = drill_and_load_containers(rig);
    assert!(left.is_empty(), "container left: {left:?}");
    rig.assert_nothing_left();
}

// covers: UC-safety-fences-36
#[test_id(tizrq2y)]
#[test]
fn the_listing_that_shows_no_leak_does_show_a_planted_one() {
    for b in BOTH {
        let rig = drill_rig(b);
        for n in [
            "spira-grafana-load-5",
            "spira-alert-drill-5-v3",
            "unrelated-1",
        ] {
            write(rig.dir.join("state").join(n), "running\n");
        }
        assert_eq!(
            drill_and_load_containers(&rig),
            ["spira-alert-drill-5-v3", "spira-grafana-load-5"]
        );
    }
}

// covers: UC-safety-fences-36
#[test_id(tq8modn)]
#[test]
fn a_drill_that_ends_with_a_rule_that_did_not_fire_leaves_no_container_when_removals_are_refused_once(
) {
    for b in BOTH {
        let rig = refusing_rig(b);
        amend(
            &rig,
            &format!("spira/metrics/alert-drills/{DRILLED_RULE}.toml"),
            "value = 3,",
            "value = 0,",
        );
        drill_and_load_inputs_changed(&rig);
        let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "3"]);
        assert_eq!(rc, 1, "{out}");
        assert!(out.contains("did not fire within 3s"), "{out}");
        assert_no_drill_or_load_container(&rig);
    }
}

// covers: UC-safety-fences-36
#[test_id(thhgwgg)]
#[test]
fn a_passing_drill_leaves_no_container_when_removals_are_refused_once() {
    for b in BOTH {
        let rig = refusing_rig(b);
        drill_and_load_inputs_changed(&rig);
        let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "60"]);
        assert_eq!(rc, 0, "{out}");
        drilled(&out);
        assert_no_drill_or_load_container(&rig);
    }
}

// covers: UC-safety-fences-36
#[test_id(ti45zu5)]
#[test]
fn a_drill_ended_by_sigterm_leaves_no_container_when_removals_are_refused_once() {
    for b in BOTH {
        let rig = refusing_rig(b);
        write(rig.dir.join("rules"), "");
        drill_and_load_inputs_changed(&rig);
        let drilling = follower_at(&rig, "drilling");
        let (gate, tree) = (rig.gate_bin(), rig.tree.display().to_string());
        let mut child = rig
            .command(
                "grafana-load.sh",
                &["--tree", &tree, "--gate-bin", &gate, "--base", "HEAD~1"],
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(heard(&drilling).is_some());
        let live = rig.state();
        assert!(
            live.iter().any(|n| n.starts_with("spira-grafana-load-"))
                && live.iter().any(|n| n.ends_with("-g0"))
                && live.iter().any(|n| n.ends_with("-v0")),
            "the drill and the load were not both up: {live:?}"
        );
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        assert_eq!(child.wait().unwrap().code(), Some(130));
        assert_no_drill_or_load_container(&rig);
    }
}

// covers: UC-safety-fences-36
#[test_id(trxhhk2)]
#[test]
fn a_load_that_hits_its_time_limit_leaves_no_container_when_removals_are_refused_once() {
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.set("STUB_RM_REFUSES", "1");
        write(rig.dir.join("logs"), "t=1 msg=\"starting\"\n");
        rig.expire_the_follow();
        let (rc, out) = rig.grafana(&["--force", "--timeout", "600"]);
        assert_eq!(rc, 75, "{out}");
        assert!(out.contains("still starting after 600s"), "{out}");
        assert_no_drill_or_load_container(&rig);
    }
}

// covers: UC-safety-fences-36
#[test_id(towtonv)]
#[test]
fn the_gates_own_drop_removes_what_a_refused_removal_left_when_nothing_follows_it() {
    for b in BOTH {
        let rig = refusing_rig(b);
        amend(
            &rig,
            &format!("spira/metrics/alert-drills/{DRILLED_RULE}.toml"),
            "value = 3,",
            "value = 0,",
        );
        drill_and_load_inputs_changed(&rig);
        write(
            rig.dir.join("bin/gate-direct"),
            "#!/bin/bash\nexec \"$STUB_REAL_GATE\" alert-drill \"$@\"\n",
        );
        let direct = rig.dir.join("bin/gate-direct").display().to_string();
        let (tree, work) = (rig.tree.display().to_string(), rig.dir.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        write(rig.dir.join("token"), "t\n");
        let (token, work) = (
            rig.dir.join("token").display().to_string(),
            work.display().to_string(),
        );
        let client: Vec<&str> = match b {
            Backend::Docker => vec!["docker", "-H", &rig.endpoint],
            Backend::Podman => vec!["podman"],
        };
        let remove = if b == Backend::Docker {
            "rm -f -v"
        } else {
            "rm -f -t 0 -v"
        };
        let mut args = vec![
            "--tree",
            &tree,
            "--work",
            &work,
            "--base",
            "HEAD~1",
            "--name",
            "spira-alert-drill-7",
            "--vm-image",
            "victoria-metrics",
            "--grafana-image",
            "grafana",
            "--token",
            &token,
            "--remove",
            remove,
            "--limit",
            "3",
            "--quiet",
            "1",
            "--",
        ];
        args.extend(client);
        let o = rig
            .command(&direct, &args)
            .env_remove("DOCKER_HOST")
            .output()
            .unwrap();
        let out =
            String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(1), "{out}");
        assert!(out.contains("did not fire within 3s"), "{out}");
        assert_no_drill_or_load_container(&rig);
    }
}

fn fifo(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

/// Every line written to the FIFO at `path`, by however many writers in turn.
fn lines_of(path: PathBuf) -> std::sync::mpsc::Receiver<String> {
    fifo(&path);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(said) = std::fs::read_to_string(&path) {
            if said.lines().any(|l| tx.send(l.to_string()).is_err()) {
                break;
            }
        }
    });
    rx
}

fn next(rx: &std::sync::mpsc::Receiver<String>) -> String {
    rx.recv_timeout(std::time::Duration::from_secs(30)) // clock-safe: caps the wait for the client's line
        .expect("the scripted client said nothing")
}

fn readable(fd: std::os::fd::RawFd) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd, owned by this frame.
    unsafe { libc::poll(&mut p, 1, 30_000) == 1 }
}

/// The child's exit, or a failure once it has had 30 s.
fn exited(child: &mut std::process::Child) -> std::process::ExitStatus {
    let fd = testkit::pidfd(child.id()).expect("a child not yet reaped");
    assert!(
        readable(std::os::fd::AsRawFd::as_raw_fd(&fd)),
        "still running after 30s"
    );
    child.wait().unwrap()
}

/// Runs `command` so that the end of every process it leaves, its guard among them, is an event:
/// each inherits the write end of one pipe.
fn holding_a_pipe(command: &mut Command) -> (std::process::Child, std::sync::mpsc::Receiver<()>) {
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let (read, write) = std::io::pipe().unwrap();
    let raw = write.as_raw_fd();
    // SAFETY: dup2 is async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            libc::dup2(raw, 9);
            Ok(())
        })
    };
    let child = command.spawn().unwrap();
    drop(write);
    let (tx, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::Read::read_to_end(
            &mut std::fs::File::from(OwnedFd::from(read)),
            &mut Vec::new(),
        );
        let _ = tx.send(());
    });
    (child, ended)
}

fn every_process_ended(ended: &std::sync::mpsc::Receiver<()>) {
    ended
        .recv_timeout(std::time::Duration::from_secs(90)) // clock-safe: caps the wait for the pipe to close
        .expect("a process of the run is still there");
}

/// A guard over the run whose process is `pid`, on the rig's scripted backend.
struct Guard<'a> {
    rig: &'a Rig,
    dir: PathBuf,
}

const GUARDED_LOAD: &str = "spira-grafana-load-7";
const GUARDED_STORE: &str = "spira-alert-drill-7-v0";

impl<'a> Guard<'a> {
    fn new(rig: &'a Rig) -> Self {
        let dir = rig.dir.join("guard");
        std::fs::create_dir_all(&dir).unwrap();
        testkit::write_exe(
            rig.dir.join("bin/run-guard"),
            "#!/bin/bash\nexec \"$STUB_REAL_GATE\" run-guard \"$@\"\n",
        );
        Guard { rig, dir }
    }

    fn client(&self) -> Vec<String> {
        match self.rig.backend {
            Backend::Docker => vec!["docker".into(), "-H".into(), self.rig.endpoint.clone()],
            Backend::Podman => vec!["podman".into()],
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let exe = self.rig.dir.join("bin/run-guard").display().to_string();
        let mut c = self.rig.command(&exe, args);
        c.env_remove("DOCKER_HOST");
        c
    }

    fn watch(&self, pid: u32) -> Command {
        let (dir, pid) = (self.dir.display().to_string(), pid.to_string());
        let log = self.rig.dir.join("guard.log").display().to_string();
        let mut args = vec![
            "watch",
            &dir,
            &pid,
            &log,
            GUARDED_LOAD,
            "spira-alert-drill-7",
            "rm -f -v",
            "30",
            "--",
        ];
        let client = self.client();
        args.extend(client.iter().map(String::as_str));
        let mut c = self.command(&args);
        c.env("STUB_LISTED", self.rig.dir.join("listed"));
        c
    }

    /// The guard, watching: its directory is ready for starts.
    fn watching(&self, pid: u32) -> std::process::Child {
        let mut watch = self.watch(pid).stdout(Stdio::piped()).spawn().unwrap();
        let out = watch.stdout.take().unwrap();
        assert!(
            readable(std::os::fd::AsRawFd::as_raw_fd(&out)),
            "the guard never said it was ready"
        );
        let mut ready = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut ready).unwrap();
        assert_eq!(ready, "ready\n");
        watch
    }

    fn start(&self) -> Command {
        let dir = self.dir.display().to_string();
        let client = self.client();
        let words = client.len().to_string();
        let mut args = vec!["client", &dir, "30", &words];
        args.extend(client.iter().map(String::as_str));
        args.extend(["run", "-d", "--name", GUARDED_STORE, "image"]);
        self.command(&args)
    }
}

fn a_run_process() -> std::process::Child {
    Command::new("sleep").arg("600").spawn().unwrap()
}

// covers: UC-safety-fences-36
#[test_id(t0zxi70)]
#[test]
fn a_start_in_flight_when_the_run_dies_is_removed_and_a_later_one_is_refused() {
    for b in BOTH {
        let rig = Rig::new(b);
        let guard = Guard::new(&rig);
        let mut run = a_run_process();
        let mut watch = guard.watching(run.id());
        let held = lines_of(rig.dir.join("held"));
        fifo(&rig.dir.join("held.release"));
        let listed = lines_of(rig.dir.join("listed"));
        let mut starting = guard
            .start()
            .env("STUB_RUN_HELD", rig.dir.join("held"))
            .spawn()
            .unwrap();
        assert_eq!(next(&held), GUARDED_STORE);
        run.kill().unwrap();
        run.wait().unwrap();
        // The first pass lists the load and the drill and finds nothing yet.
        next(&listed);
        next(&listed);
        // The second waits for the start, so nothing more is listed while it is held.
        let early = listed.recv_timeout(std::time::Duration::from_secs(2)); // clock-safe: a bounded look for a listing that must not come
        assert!(
            early.is_err(),
            "the watch did not wait for the start: {early:?}"
        );
        std::fs::write(rig.dir.join("held.release"), "go\n").unwrap();
        assert!(exited(&mut starting).success());
        assert!(exited(&mut watch).success());
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());

        assert_eq!(guard.start().status().unwrap().code(), Some(125));
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
        rig.assert_endpoint_only();
    }
}

// covers: UC-safety-fences-36
#[test_id(tueu1a9)]
#[test]
fn a_callers_kill_of_a_start_takes_the_backend_client_with_it() {
    let rig = Rig::new(Backend::Podman);
    let guard = Guard::new(&rig);
    let mut run = a_run_process();
    let mut watch = guard.watching(run.id());
    let held = lines_of(rig.dir.join("held"));
    fifo(&rig.dir.join("held.release"));
    let mut starting = guard
        .start()
        .env("STUB_RUN_HELD", rig.dir.join("held"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(next(&held), GUARDED_STORE);
    let mut out = starting.stdout.take().unwrap();
    let (tx, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::Read::read_to_end(&mut out, &mut Vec::new());
        let _ = tx.send(());
    });
    starting.kill().unwrap();
    exited(&mut starting);
    ended
        .recv_timeout(std::time::Duration::from_secs(30)) // clock-safe: caps the wait for the client's pipe to close
        .expect("the backend client outlived the start");
    run.kill().unwrap();
    run.wait().unwrap();
    assert!(exited(&mut watch).success());
}

// covers: UC-safety-fences-36
#[test_id(tu1l6wf)]
#[test]
fn a_container_that_cannot_be_removed_is_named_with_the_backends_error() {
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.set("STUB_RM_REFUSES", "99");
        write(rig.dir.join("state").join(GUARDED_LOAD), "running\n");
        let mut run = Command::new("true").spawn().unwrap();
        let pid = run.id();
        run.wait().unwrap();
        let guard = Guard::new(&rig);
        assert!(guard.watch(pid).output().unwrap().status.success());
        let log = std::fs::read_to_string(rig.dir.join("guard.log")).unwrap();
        assert!(
            log.contains(&format!("could not remove {GUARDED_LOAD}: "))
                && log.contains("it is changing state"),
            "{log}"
        );

        write(rig.dir.join("logs"), PROVISIONED);
        let (rc, out) = rig.grafana(&["--force"]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            out.lines()
                .any(|l| l.starts_with("could not remove spira-grafana-load-")
                    && l.contains("it is changing state")),
            "{out}"
        );
    }
}

// covers: UC-safety-fences-36
#[test_id(tpf4c9d)]
#[test]
fn the_guard_removes_the_containers_after_the_runs_working_directory_is_gone() {
    use std::io::BufRead;
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.set("STUB_NEEDS_CWD", "1");
        write(rig.dir.join("state").join(GUARDED_LOAD), "running\n");
        let cwd = rig.dir.join("gone");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut run = Command::new("sleep").arg("600").spawn().unwrap();
        let guard = Guard::new(&rig);
        let mut watch = guard
            .watch(run.id())
            .current_dir(&cwd)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        std::io::BufReader::new(watch.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        std::fs::remove_dir(&cwd).unwrap();
        run.kill().unwrap();
        run.wait().unwrap();
        assert!(watch.wait().unwrap().success());
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
    }
}

// covers: UC-safety-fences-36
#[test_id(t4m5tok)]
#[test]
fn what_the_trap_could_not_remove_the_guard_removes_after_the_run() {
    for b in BOTH {
        let mut rig = Rig::new(b);
        rig.set("STUB_RM_REFUSES", "3");
        write(rig.dir.join("logs"), PROVISIONED);
        let (gate, tree) = (rig.gate_bin(), rig.tree.display().to_string());
        let mut command = rig.command(
            "grafana-load.sh",
            &["--tree", &tree, "--gate-bin", &gate, "--force"],
        );
        command.stdout(Stdio::null()).stderr(Stdio::piped());
        let (child, ended) = holding_a_pipe(&mut command);
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            said.contains("could not remove spira-grafana-load-"),
            "{said}"
        );
        every_process_ended(&ended);
        assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
    }
}

// covers: UC-safety-fences-36
#[test_id(tdg76wa)]
#[test]
fn a_refused_listing_does_not_end_the_guard_with_the_containers_up() {
    let mut rig = Rig::new(Backend::Podman);
    rig.set("STUB_PS_REFUSES", "2");
    write(rig.dir.join("state").join(GUARDED_LOAD), "running\n");
    let mut run = Command::new("true").spawn().unwrap();
    let pid = run.id();
    run.wait().unwrap();
    let guard = Guard::new(&rig);
    assert!(guard.watch(pid).output().unwrap().status.success());
    assert!(rig.state().is_empty(), "container left: {:?}", rig.state());
}

// covers: UC-safety-fences-36
#[test_id(tt5oso7)]
#[test]
fn a_host_with_no_user_manager_drills_the_same_and_a_killed_run_is_still_cleaned() {
    let rig = drill_rig(Backend::Podman);
    testkit::write_exe(
        rig.dir.join("bin/systemd-run"),
        "#!/bin/bash\necho 'Failed to connect to bus' >&2\nexit 1\n",
    );
    drill_and_load_inputs_changed(&rig);
    let (rc, out) = rig.grafana(&["--base", "HEAD~1", "--drill-timeout", "60"]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("fence: grafana-load checked"), "{out}");
    drilled(&out);
    assert!(out.contains("no systemd user manager"), "{out}");

    write(rig.dir.join("rules"), "");
    let drilling = follower_at(&rig, "drilling");
    let (gate, tree) = (rig.gate_bin(), rig.tree.display().to_string());
    let mut command = rig.command(
        "grafana-load.sh",
        &[
            "--tree",
            &tree,
            "--gate-bin",
            &gate,
            "--base",
            "HEAD~1",
            "--drill-timeout",
            "10",
        ],
    );
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let (mut child, ended) = holding_a_pipe(&mut command);
    assert!(heard(&drilling).is_some());
    child.kill().unwrap();
    child.wait().unwrap();
    every_process_ended(&ended);
    assert_no_drill_or_load_container_left(&rig);
}

/// As `assert_no_drill_or_load_container`, for a run killed with its scratch still there.
fn assert_no_drill_or_load_container_left(rig: &Rig) {
    let left = drill_and_load_containers(rig);
    assert!(left.is_empty(), "container left: {left:?}");
}

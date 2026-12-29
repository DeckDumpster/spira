//! A round of a repository with a check policy: each registered round check runs once on the
//! round VM, in its own image, with the fixtures it names mounted read-only.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use spira_config::check_policy::{
    fixture_env, Check, Isolation, RoundRun, FIXTURES_REFUSED, ISOLATION_REFUSED, NEVER_PULL,
    OFFLINE_FLAGS, PODMAN_NO_PROXY,
};

use crate::run::shell_quote;

/// Where the staged fixtures are pushed to on the VM, relative to its home.
pub const REMOTE_FIXTURES: &str = "round-fixtures";

/// The results subdirectory the fixtures are staged in on the host.
pub const STAGED_FIXTURES: &str = "staged-fixtures";

pub fn read(file: &str) -> Result<RoundRun, String> {
    let text =
        fs::read_to_string(file).map_err(|e| format!("round-vm run: --policy-run {file}: {e}"))?;
    let run: RoundRun = serde_json::from_str(&text)
        .map_err(|e| format!("round-vm run: --policy-run {file}: {e}"))?;
    if run.checks.is_empty() {
        return Err(format!(
            "round-vm run: --policy-run {file}: no round check to run"
        ));
    }
    Ok(run)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(from).map_err(|e| format!("{}: {e}", from.display()))?;
    if meta.is_dir() {
        fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        for e in fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
            let e = e.map_err(|e| format!("{}: {e}", from.display()))?;
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        fs::copy(from, to)
            .map(|_| ())
            .map_err(|e| format!("{}: {e}", from.display()))
    } else {
        Err(format!(
            "{} is neither a file nor a directory",
            from.display()
        ))
    }
}

/// Copies each fixture into `into/<name>` and checks the copy against its registered digest: what
/// is pushed to the VM is exactly what was verified.
pub fn stage(run: &RoundRun, into: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(into);
    fs::create_dir_all(into).map_err(|e| format!("{}: {e}", into.display()))?;
    for f in &run.fixtures {
        let copy = into.join(&f.name);
        copy_tree(Path::new(&f.path), &copy)
            .map_err(|e| format!("fixture {}: cannot be read: {e}", f.name))?;
        check_fixture(&f.name, &copy.to_string_lossy(), &f.sha256)?;
    }
    Ok(())
}

fn guest_fixture(name: &str) -> String {
    format!("{}/{name}", system_paths::guest::FOREIGN_FIXTURES)
}

/// The directory under a pass's home that records each check container until the daemon no longer
/// holds it.
#[macro_export]
macro_rules! check_records {
    () => {
        "round-containers"
    };
}
pub const CHECK_RECORDS: &str = check_records!();

/// The results file of a check whose container could not be removed: its id, then why.
macro_rules! unremoved_suffix {
    () => {
        ".unremoved"
    };
}
pub(crate) use unremoved_suffix;
const UNREMOVED: &str = unremoved_suffix!();

fn unremoved_name(file: &str) -> Option<&str> {
    file.strip_prefix("check.")?.strip_suffix(UNREMOVED)
}

/// The names of the unremoved-container files in `dir`, sorted.
pub fn unremoved_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| unremoved_name(n).is_some())
        .collect();
    names.sort();
    names
}

/// One line for each check container the pass's results say could not be removed.
pub fn unremoved_lines(results_dir: &Path) -> Vec<String> {
    unremoved_files(results_dir)
        .iter()
        .filter_map(|file| {
            let text = fs::read_to_string(results_dir.join(file)).ok()?;
            let (id, why) = text.split_once('\n')?;
            Some(format!(
                "round-vm run: check {}: container {id} could not be removed: {}",
                unremoved_name(file)?,
                why.trim()
            ))
        })
        .collect()
}

/// The check name and container ID of each record under `home` a client has written an ID for.
pub fn recorded_containers(home: &Path) -> Vec<(String, String)> {
    let mut held: Vec<(String, String)> = fs::read_dir(home.join(CHECK_RECORDS))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().into_string().ok()?;
            let (name, _) = file.strip_suffix(".cid")?.rsplit_once('.')?;
            let id = fs::read_to_string(e.path()).ok()?.trim().to_string();
            (!id.is_empty()).then(|| (name.to_string(), id))
        })
        .collect();
    held.sort();
    held
}

/// Says in the results that `name`'s container `id` may still be there, and why.
pub fn write_unremoved(results_dir: &Path, name: &str, id: &str, why: &str) -> std::io::Result<()> {
    fs::write(
        results_dir.join(format!("check.{name}{UNREMOVED}")),
        format!("{id}\n{why}\n"),
    )
}

/// Removes every check container recorded under `$HOME`, for a pass whose entry was killed. It
/// exits non-zero while any cannot be removed.
pub fn reap_script() -> String {
    format!(
        "set -u\n{CLIENT}ctr_reap_all \"$HOME/{}\"\n",
        crate::run::REMOTE_RESULTS.trim_end_matches('/')
    )
}

/// The offline profile's words on `run`; `$proxy_env` is set by the profile's preflight.
fn offline_run() -> String {
    format!(" {} {NEVER_PULL} $proxy_env", OFFLINE_FLAGS.join(" "))
}

fn fixture_mount(name: &str) -> String {
    format!("-v \"$fx/{name}:{}:ro,z\"", guest_fixture(name))
}

fn invocation(c: &Check, isolation: Option<Isolation>) -> String {
    let argv: Vec<String> = c.argv.iter().map(|a| shell_quote(a)).collect();
    let timeout = c
        .timeout
        .map_or(String::new(), |t| format!("timeout -k 5 {t} "));
    if !c.needs.is_empty() && isolation.is_none() {
        let env: Vec<String> = c
            .env
            .iter()
            .map(|(k, v)| shell_quote(&format!("{k}={v}")))
            .collect();
        return format!("{timeout}env {} {}", env.join(" "), argv.join(" "));
    }
    // `timeout` runs programs, not the shell function `ctr`.
    let client = if c.timeout.is_some() {
        r#"bash -c "$(declare -f ctr); ctr \"\$@\"" ctr"#
    } else {
        "ctr"
    };
    let (tree, offline) = match isolation {
        Some(Isolation::Offline) => ("$work/tree", offline_run() + " --user \"$who\""),
        None => ("$PWD", String::new()),
    };
    let mut words = vec![format!(
        "{client} run --rm --cidfile \"$rec.cid\" --pids-limit \"$pids_limit\"{offline} -v \"{tree}:/work:Z\" -w /work"
    )];
    for n in &c.fixtures {
        words.push(format!(
            "{} -e {}",
            fixture_mount(n),
            shell_quote(&format!("{}={}", fixture_env(n), guest_fixture(n)))
        ));
    }
    // Before the check's own variables, which win.
    words.push(r#"${ROUND_CHECK_SCCACHE_ENDPOINT:+-e "SHARED_SCCACHE_ENDPOINT=$ROUND_CHECK_SCCACHE_ENDPOINT"}"#.to_string());
    for (k, v) in &c.env {
        words.push(format!("-e {}", shell_quote(&format!("{k}={v}"))));
    }
    words.push(shell_quote(&c.image));
    words.extend(argv);
    format!("{timeout}{}", words.join(" "))
}

/// The client a pass's containers are removed with: the backend it was started on, never a default.
macro_rules! records_client {
    () => {
        concat!(
    r#"ctr() {
    case "${SPIRA_CONTAINER_BACKEND:?}" in
        podman) podman "$@" ;;
        docker) env -u DOCKER_HOST -u DOCKER_CONTEXT -u DOCKER_TLS_VERIFY -u DOCKER_CERT_PATH -u DOCKER_API_VERSION "DOCKER_CONFIG=$HOME/docker-config" docker -H "${SPIRA_DOCKER_HOST:?}" "$@" ;;
        *) echo "container backend $SPIRA_CONTAINER_BACKEND is not podman or docker" >&2; return 1 ;;
    esac
}
ctr_within() { timeout 30 bash -c "$(declare -f ctr); ctr \"\$@\"" ctr "$@"; }
ctr_records="$HOME/"#,
    $crate::check_records!(),
    r#""
# A launch's record names the client and daemon it used; the client writes the ID beside it.
ctr_record() {
    local rec
    mkdir -p "$ctr_records" && rec=$(mktemp "$ctr_records/$1.XXXXXX") &&
        printf 'export SPIRA_CONTAINER_BACKEND=%q SPIRA_DOCKER_HOST=%q PATH=%q\n' "${SPIRA_CONTAINER_BACKEND:?}" "${SPIRA_DOCKER_HOST-}" "$PATH" > "$rec" &&
        printf '%s\n' "$rec"
}
# Succeeds only when the daemon says it holds no container of that ID; else prints why it may.
ctr_gone() {
    local said
    said=$(ctr_within container inspect --format '{{.Id}}' "$1" 2>&1) && { echo 'the daemon still holds it'; return 1; }
    case "${said,,}" in *'no such container'*|*'no such object'*) return 0 ;; esac
    printf '%s\n' "$said"
    return 1
}
# Removes one record's container, and drops the record only once the daemon no longer holds the ID.
ctr_reap() {
    local rec="$1" res="$2" cid name why
    [ -n "$rec" ] || return 0
    cid=$(cat "$rec.cid" 2>/dev/null)
    if [ -n "$cid" ]; then
        name=${rec##*/}; name=${name%.*}
        why=$(
            # A record gone from under this one was dropped by another reaper, which confirmed it.
            . "$rec" 2>/dev/null || exit 0
            ctr_gone "$cid" >/dev/null && exit 0
            # `docker rm --force` may first wait out the container's stop timeout; `kill` does not.
            case "$SPIRA_CONTAINER_BACKEND" in
                podman) opts='--ignore --time 0' ;;
                *) opts=--volumes; ctr_within kill "$cid" >/dev/null 2>&1 ;;
            esac
            said=$(ctr_within rm --force $opts "$cid" 2>&1) && said=
            # A removal already under way, as `--rm` starts one, is waited for.
            case "$said" in *'already in progress'*) for _ in {1..50}; do ctr_gone "$cid" >/dev/null && exit 0; sleep 0.2; done ;; esac
            held=$(ctr_gone "$cid") && exit 0
            printf '%s' "${said:-$held}"
            exit 1
        ) || {
            why=${why//$'\n'/ }
            [ -d "$res" ] && printf '%s\n%s\n' "$cid" "$why" > "$res/check.$name"#,
    $crate::policy_run::unremoved_suffix!(),
    r#""
            printf 'round-vm: %s: container %s could not be removed: %s\n' "${3:-check $name}" "$cid" "$why" >&2
            return 1
        }
    fi
    rm -f "$rec" "$rec.cid"
}
ctr_reap_all() {
    local rec left=0
    for rec in "$ctr_records"/*; do
        case "$rec" in *.cid) continue ;; esac
        [ -f "$rec" ] || continue
        ctr_reap "$rec" "$1" || left=1
    done
    return "$left"
}
"#
        )
    };
}
pub(crate) use records_client;
const CLIENT: &str = records_client!();

/// The entry the round VM runs in the tree's clone: each check, then its `check.<name>.result`
/// (`<status> <secs> <rc>`, `fault` for a cut or an image that would not start) and
/// `check.<name>.out`. It exits 0 when every check is ok, 1 when one is red, 3 on a fault.
pub fn entry(run: &RoundRun) -> String {
    build_entry(run, false)
}

/// [`entry`] for a pass an executor runs: before the first check, each fixture the adapter
/// delivered is checked against its registered digest by `round-vm fixture-check`, and one that is
/// absent or differs ends the pass with [`FIXTURES_REFUSED`] and no check run.
pub fn executor_entry(run: &RoundRun) -> String {
    build_entry(run, true)
}

/// Why the pass ran no check, when it refused to where it ran.
pub fn refusal(results_dir: &Path) -> Option<String> {
    [
        (
            FIXTURES_REFUSED,
            "the round checks' fixtures were refused where the checks run",
        ),
        (
            ISOLATION_REFUSED,
            "the offline isolation profile cannot hold where the checks run",
        ),
    ]
    .iter()
    .find_map(|(file, what)| {
        let why = fs::read_to_string(results_dir.join(file)).ok()?;
        Some(format!(
            "{what}, so no check ran and there is no verdict: {}",
            why.trim()
        ))
    })
}

const VERIFY_PRELUDE: &str = r#"refuse() { printf 'round-vm: %s\n' "$1" | tee "$res/fixtures.refused" >&2; exit 3; }
command -v round-vm >/dev/null || refuse 'this pass finds no round-vm to check the fixtures with'
"#;

fn verify_line(f: &spira_config::check_policy::Fixture) -> String {
    format!(
        "msg=$(round-vm fixture-check --name {} --path \"$fx/\"{} --sha256 {} 2>&1) || refuse \"$msg\"\n",
        shell_quote(&f.name),
        shell_quote(&f.name),
        shell_quote(&f.sha256)
    )
}

/// The steps a pass on an executor adds to the entry, for the driver's build contract.
pub fn verification_steps() -> String {
    format!(
        "{VERIFY_PRELUDE}{}",
        verify_line(&spira_config::check_policy::Fixture {
            name: "NAME".into(),
            path: String::new(),
            sha256: "SHA".into(),
        })
    )
}

/// What the offline profile proves of the runtime before the first check, and the private
/// directory, outside the results, that each check's copy of the tree is made in.
const PROFILE_PRELUDE: &str = r#"refuse_profile() { printf 'round-vm: %s\n' "$1" | tee "$res/isolation.refused" >&2; exit 3; }
case "${SPIRA_CONTAINER_BACKEND:?}" in
    podman)
        said=$(ctr info --format '{{.Host.Security.Rootless}}' 2>&1) || refuse_profile "cannot verify that podman is rootless: $said"
        [ "$said" = true ] || refuse_profile "the offline isolation profile needs a rootless runtime, and this podman is not rootless (it answered $said)"
        proxy_env=PODMAN_NO_PROXY ;;
    docker)
        said=$(ctr info --format '{{.SecurityOptions}}' 2>&1) || refuse_profile "cannot verify that the docker daemon is rootless: $said"
        case "$said" in *name=rootless*) ;; *) refuse_profile "the offline isolation profile needs a rootless runtime, and this docker daemon is not rootless" ;; esac
        proxy_env= ;;
    *) refuse_profile "container backend $SPIRA_CONTAINER_BACKEND is not podman or docker" ;;
esac
"#;

const PROFILE_WORKDIR: &str = r#"work="$HOME/round-isolated"
trap 'ctr_reap_all "$res"; rm -rf "$fx" "$work"' EXIT
rm -rf "$work" && mkdir "$work" || refuse_profile 'cannot make a private directory for the checks'
"#;

fn image_line(image: &str) -> String {
    format!(
        "said=$(ctr image inspect {image} 2>&1 >/dev/null) || refuse_profile {}\"$said\"\n",
        shell_quote(&format!(
            "the image {image} is not on the host under its digest, and the offline isolation profile never pulls; load it first: "
        )),
        image = shell_quote(image),
    )
}

/// Before the first check: finds the guest identity that owns a private copy inside a container,
/// which the rootless runtime's user mapping decides and the image's default user need not be,
/// and proves that it reads the tree and every fixture and writes the copy. Checks run as it
/// (`$who`). Any check's image that can run `stat` serves, the mapping being the runtime's.
/// `-w /` because a runtime refuses to start in a workdir its user cannot enter.
fn identity_probe(run: &RoundRun, images: &BTreeSet<&str>) -> String {
    let images: Vec<String> = images.iter().map(|i| shell_quote(i)).collect();
    let contain = format!(
        "ctr run --rm --pids-limit \"$pids_limit\"{} -v \"$work/tree:/work:Z\"",
        offline_run()
    );
    let mounts: String = run
        .fixtures
        .iter()
        .map(|f| format!(" {}", fixture_mount(&f.name)))
        .collect();
    let paths: String = run
        .fixtures
        .iter()
        .map(|f| format!(" {}", guest_fixture(&f.name)))
        .collect();
    format!(
        r#"said=$(git clone --quiet --no-hardlinks "$PWD" "$work/tree" 2>&1) || refuse_profile "cannot make a private copy of the tree: $said"
probe=
for image in {images}; do
    who=$({contain} -w / --entrypoint stat "$image" -c %u:%g /work 2>"$work/said") && {{ probe=$image; break; }}
done
[ -n "$probe" ] || refuse_profile "cannot read who owns the private copy in a container: $(cat "$work/said")"
case "$who" in *[!0-9:]*|:*|*:|'') refuse_profile "cannot read who owns the private copy in a container: it answered $who" ;; esac
said=$({contain}{mounts} --user "$who" -w /work --entrypoint sh "$probe" -c 'find . "$@" -type f -exec cat {{}} + >/dev/null && : > .round-vm-probe' sh{paths} 2>&1) || refuse_profile "the identity $who cannot read and write its private copy and fixtures: $said"
"#,
        images = images.join(" "),
    )
}

/// A copy of the round's tree for one check, which leaves the results directory behind.
fn private_copy(out: &str) -> String {
    format!(
        "rm -rf \"$work/tree\" && git clone --quiet --no-hardlinks \"$PWD\" \"$work/tree\" > \"$res/{out}\" 2>&1 || rc=125\n[ \"$rc\" -ne 0 ] || "
    )
}

/// The steps the offline profile adds to a pass, for the driver's build contract.
pub fn isolation_steps() -> String {
    executor_entry(&RoundRun {
        isolation: Some(Isolation::Offline),
        checks: vec![Check {
            name: "NAME".into(),
            argv: vec!["ARGV".into()],
            image: "IMAGE".into(),
            env: [("KEY".to_string(), "VALUE".to_string())].into(),
            timeout: Some(1),
            needs: vec![],
            fixtures: vec!["FIXTURE".into()],
        }],
        fixtures: vec![spira_config::check_policy::Fixture {
            name: "FIXTURE".into(),
            path: String::new(),
            sha256: "SHA".into(),
        }],
    })
}

/// Checks the fixture at `path` against `sha256`: the executor-side half of the delivery.
pub fn check_fixture(name: &str, path: &str, sha256: &str) -> Result<(), String> {
    match spira_config::check_policy::digest_path(Path::new(path)) {
        Ok(d) if d == sha256 => Ok(()),
        Ok(d) => Err(format!(
            "fixture {name}: registered digest {sha256} but {path} holds {d}"
        )),
        Err(_) if fs::symlink_metadata(path).is_err() => Err(format!(
            "fixture {name}: absent at {path} (registered digest {sha256})"
        )),
        Err(e) => Err(format!("fixture {name}: {e}")),
    }
}

fn build_entry(run: &RoundRun, verify: bool) -> String {
    // An entry ended by a signal it can see removes its containers; one killed outright leaves
    // them recorded for whoever stops it, or for the next pass's first step.
    let mut s = format!(
        "set -u\nres=\"$HOME/round-work/.runtime/spira/batch-results\"; fx=\"$HOME/round-fixtures\"\nexport STEP_INPUTS_FILE=\"$res/step-inputs.jsonl\"\ntrap 'ctr_reap_all \"$res\"; rm -rf \"$fx\"' EXIT\nworst=0\n{CLIENT}rm -f \"$res\"/check.*{UNREMOVED}\nctr_reap_all \"$res\"\n"
    );
    if verify && !run.fixtures.is_empty() {
        s.push_str(VERIFY_PRELUDE);
        for f in &run.fixtures {
            s.push_str(&verify_line(f));
        }
    }
    if run.isolation.is_some() {
        s.push_str(&PROFILE_PRELUDE.replace("PODMAN_NO_PROXY", PODMAN_NO_PROXY));
        let images: BTreeSet<&str> = run.checks.iter().map(|c| c.image.as_str()).collect();
        for image in &images {
            s.push_str(&image_line(image));
        }
        s.push_str(PROFILE_WORKDIR);
        s.push_str(&identity_probe(run, &images));
    }
    for c in &run.checks {
        let (out, result) = (
            RoundRun::output_file(&c.name),
            RoundRun::result_file(&c.name),
        );
        let direct = !c.needs.is_empty() && run.isolation.is_none();
        let (before, after) = if direct {
            Default::default()
        } else {
            (
                format!("rec=$(ctr_record {}) || rc=125\n", shell_quote(&c.name)),
                format!("ctr_reap \"$rec\" \"$res\" 2>> \"$res/{out}\"\n"),
            )
        };
        s.push_str(&format!(
            "t0=$(date +%s); rc=0\n{before}{}{} > \"$res/{out}\" 2>&1 || rc=$?\nelapsed=$(( $(date +%s) - t0 ))\n{after}case \"$rc\" in 0) st=ok;; 124|137{}) st=fault;; *) st=red;; esac\nprintf '%s %s %s\\n' \"$st\" \"$elapsed\" \"$rc\" > \"$res/{result}\"\ncase \"$st\" in fault) worst=3;; red) [ \"$worst\" -eq 0 ] && worst=1;; esac\n",
            if direct {
                String::new()
            } else if run.isolation.is_some() {
                private_copy(&out)
            } else {
                format!(
                    "ctr pull --quiet {} > \"$res/{out}\" 2>&1 || rc=125\n[ \"$rc\" -ne 0 ] || ",
                    shell_quote(&c.image)
                )
            },
            invocation(c, run.isolation),
            if direct { "" } else { "|125" },
        ));
    }
    s.push_str("exit \"$worst\"\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_config::check_policy::{CheckPolicy, Fixture};

    fn run(fixture: &Path) -> RoundRun {
        let digest = spira_config::check_policy::digest_path(fixture).unwrap();
        let p = CheckPolicy::parse(
            "r",
            &format!(
                "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"i\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", \"cat $SPIRA_FIXTURE_DATA\"]\nimage = \"img:1\"\nfixtures = [\"data\"]\nenv = {{ K = \"it's\" }}\n[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
                fixture.display()
            ),
        )
        .unwrap();
        p.round_run()
    }

    #[test_id(tusovzo)]
    #[test]
    fn a_check_runs_in_its_image_with_its_fixture_read_only_and_leaves_its_own_result() {
        let d = testkit::TempDir::new("policy-run-entry");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let e = entry(&run(&f));
        assert!(e.contains("ctr pull --quiet 'img:1'"), "{e}");
        assert!(
            e.contains(&format!("-v \"$fx/data:{}:ro,z\"", guest_fixture("data"))),
            "{e}"
        );
        assert!(e.contains("-e 'K=it'\\''s'"), "{e}");
        let shared = e.find(r#"-e "SHARED_SCCACHE_ENDPOINT=$ROUND_CHECK"#);
        assert!(
            shared.is_some_and(|at| at < e.find("-e 'K=").unwrap()),
            "{e}"
        );
        assert!(
            e.contains("check.slow.result") && e.contains("check.slow.out"),
            "{e}"
        );
        assert!(
            !e.contains("check.fast"),
            "a gate check is not run unless it is a round check"
        );
        assert!(
            e.contains("rm -rf \"$fx\""),
            "the staged fixtures are removed"
        );
    }

    #[test_id(td7vaf4)]
    #[test]
    fn a_check_entry_exports_the_step_inputs_file_into_the_results() {
        let d = testkit::TempDir::new("policy-run-inputs");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let names =
            |text: &str| text.contains("export STEP_INPUTS_FILE=\"$res/step-inputs.jsonl\"");
        assert!(!names("res=x"), "the matcher can fail");
        assert!(names(&entry(&run(&f))));
    }

    #[test_id(tynyu0r)]
    #[test]
    fn a_check_entry_starts_its_containers_on_the_exported_backend_and_endpoint_only() {
        let d = testkit::TempDir::new("policy-run-docker");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let script = entry(&run(&f));
        assert!(script.contains(CLIENT), "the entry defines the client");
        let rest = script.replace(CLIENT, "");
        assert!(rest.contains("ctr pull --quiet"), "{rest}");
        assert!(rest.contains("ctr run --rm"), "{rest}");
        for program in ["podman", "docker"] {
            assert!(
                !rest.contains(program),
                "{program} is named outside the client: {rest}"
            );
        }
        assert!(CLIENT.contains("docker -H \"${SPIRA_DOCKER_HOST:?}\""));
        assert!(CLIENT.contains("${SPIRA_CONTAINER_BACKEND:?}"));
    }

    #[test_id(tndltoc)]
    #[test]
    fn a_policy_run_is_the_vm_entry_run_in_the_clone_and_takes_no_ci_entry() {
        let d = testkit::TempDir::new("policy-run-args");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let spec = d.path().join("run.json");
        fs::write(&spec, serde_json::to_string(&run(&f)).unwrap()).unwrap();
        let args = |extra: &[&str]| {
            let mut a: Vec<String> = ["tree", "--policy-run", spec.to_str().unwrap()]
                .map(String::from)
                .into();
            a.extend(extra.iter().map(|s| s.to_string()));
            crate::run::parse_run_args(&a)
        };
        let ok = args(&[]).unwrap();
        assert_eq!(ok.ci_image.as_deref(), Some(crate::run::ON_HOST));
        assert!(ok.ci_entry.unwrap().contains("check.slow.result"));
        let e = args(&["--ci-entry", "x"]).unwrap_err();
        assert!(
            e.contains("--policy-run") && e.contains("--ci-entry"),
            "{e}"
        );
    }

    const PINNED: &str =
        "img@sha256:1111111111111111111111111111111111111111111111111111111111111111";

    fn profiled(fixture: &Path) -> RoundRun {
        let digest = spira_config::check_policy::digest_path(fixture).unwrap();
        CheckPolicy::parse(
            "r",
            &format!(
                "isolation = \"offline\"\n[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{PINNED}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\"]\nimage = \"{PINNED}\"\nfixtures = [\"data\"]\ntimeout = 60\n[[round_check]]\nname = \"other\"\nargv = [\"true\"]\nimage = \"{PINNED}\"\n[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
                fixture.display()
            ),
        )
        .unwrap()
        .round_run()
    }

    fn both_entries(tag: &str) -> [String; 2] {
        let d = testkit::TempDir::new(tag);
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let r = profiled(&f);
        [entry(&r), executor_entry(&r)]
    }

    fn launches(e: &str) -> Vec<&str> {
        e.lines().filter(|l| l.contains("ctr run ")).collect()
    }

    #[test_id(tog7gbg)]
    #[test]
    fn a_profiled_check_runs_offline_with_no_capability_and_never_pulls() {
        for e in both_entries("policy-run-profile-flags") {
            assert!(!e.contains("ctr pull"), "{e}");
            let runs = launches(&e);
            assert_eq!(runs.len(), 4, "two identity probes and two checks: {e}");
            for run in runs {
                for flag in [
                    "--network none",
                    "--cap-drop ALL",
                    "--security-opt no-new-privileges",
                    "--pull=never",
                ] {
                    assert!(run.contains(flag), "{flag}: {run}");
                }
            }
        }
    }

    #[test_id(ti9erth)]
    #[test]
    fn a_profiled_check_mounts_a_private_copy_and_neither_the_clone_nor_the_results() {
        for e in both_entries("policy-run-profile-mounts") {
            for run in launches(&e) {
                assert!(run.contains("-v \"$work/tree:/work:Z\""), "{run}");
                assert!(!run.contains("$PWD") && !run.contains("$res:"), "{run}");
                assert!(!run.contains(".sock"), "{run}");
            }
            assert!(
                e.contains("work=\"$HOME/round-isolated\""),
                "the copy is made outside the results: {e}"
            );
            assert!(e.contains(":ro,z\""), "fixtures are read-only: {e}");
        }
    }

    #[test_id(to6jph3)]
    #[test]
    fn a_profiled_entry_checks_rootlessness_and_each_image_before_the_first_container() {
        for e in both_entries("policy-run-profile-preflight") {
            let first = e.find("ctr run ").expect(&e);
            for check in [
                "{{.Host.Security.Rootless}}",
                "{{.SecurityOptions}}",
                &format!("ctr image inspect '{PINNED}'"),
            ] {
                assert!(e.find(check).is_some_and(|at| at < first), "{check}: {e}");
            }
            assert!(e.contains("isolation.refused"), "{e}");
        }
    }

    #[test_id(t8t3qtr)]
    #[test]
    fn staging_verifies_the_copy_that_is_pushed_and_refuses_another_digest() {
        let d = testkit::TempDir::new("policy-run-stage");
        let f = d.path().join("data");
        fs::create_dir(&f).unwrap();
        fs::write(f.join("a"), "one").unwrap();
        let r = run(&f);
        let staged = d.path().join("staged");
        stage(&r, &staged).unwrap();
        assert_eq!(fs::read_to_string(staged.join("data/a")).unwrap(), "one");
        fs::write(f.join("a"), "two").unwrap();
        let e = stage(&r, &staged).unwrap_err();
        assert!(
            e.contains("fixture data") && e.contains(&r.fixtures[0].sha256),
            "{e}"
        );
        let _: &Fixture = &r.fixtures[0];
    }

    #[test_id(t70k84m)]
    #[test]
    fn an_executor_entry_checks_each_fixture_before_the_first_check_and_a_vm_entry_does_not() {
        let d = testkit::TempDir::new("policy-run-verify");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let r = run(&f);
        let e = executor_entry(&r);
        let check = e.find("round-vm fixture-check --name 'data'").expect(&e);
        assert!(check < e.find("ctr pull").unwrap(), "{e}");
        assert!(e.contains(&r.fixtures[0].sha256), "{e}");
        assert!(!entry(&r).contains("fixture-check"));
    }

    #[test_id(tsm3u5p)]
    #[test]
    fn a_fixture_is_accepted_on_its_digest_and_refused_absent_or_changed() {
        let d = testkit::TempDir::new("policy-run-check");
        let f = d.path().join("data");
        fs::write(&f, "x").unwrap();
        let sha = spira_config::check_policy::digest_path(&f).unwrap();
        let path = f.to_str().unwrap();
        assert_eq!(check_fixture("data", path, &sha), Ok(()));
        let e = check_fixture("data", path, "0000").unwrap_err();
        assert!(
            e.contains("fixture data") && e.contains("0000") && e.contains(&sha),
            "{e}"
        );
        let gone = d.path().join("gone");
        let e = check_fixture("data", gone.to_str().unwrap(), &sha).unwrap_err();
        assert!(e.contains("absent") && e.contains(&sha), "{e}");
    }
}

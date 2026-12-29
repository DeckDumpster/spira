//! `round-vm worker`: the receiver a round executor's adapter delegates to on the executor host.
//! It runs a job from [`crate::job`] through the engine a host pass uses. The site owns
//! placement, transport and supervision; every input it supplies is a named argument.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use spira_config::container_backend::Backend;

use crate::config::{must_cfg, must_cfg_parse};
use crate::host::LocalRemote;
use crate::job::{decode, AttrSpec, BatchSpec};
use crate::procs::{block_termination_signals, FileLock};
use crate::run::{git, refuse, BareMirror, BatchJob, Remote};
use crate::spool::{is_job_name, AttrJob, Build};

pub const USAGE: &str = "usage: round-vm worker batch --checkout DIR --home DIR --cargo-home DIR [--base DIR]|attr --checkout DIR --home DIR|image --tag TAG";

pub fn verb(args: &[String]) -> i32 {
    let ran = match args.split_first() {
        Some((v, rest)) if v == "batch" => batch(rest),
        Some((v, rest)) if v == "attr" => attr(rest),
        Some((v, rest)) if v == "image" => image(rest),
        _ => Err(USAGE.to_string()),
    };
    ran.unwrap_or_else(|e| refuse(format_args!("worker: {e}")))
}

struct Named(BTreeMap<&'static str, String>);

impl Named {
    fn parse(args: &[String], known: &[&'static str]) -> Result<Named, String> {
        let mut got = BTreeMap::new();
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let Some(name) = known.iter().find(|k| **k == flag.as_str()) else {
                return Err(format!("unknown argument {flag}; {USAGE}"));
            };
            let Some(value) = it.next().filter(|v| !v.is_empty()) else {
                return Err(format!("{flag} has no value; {USAGE}"));
            };
            if got.insert(*name, value.clone()).is_some() {
                return Err(format!("{flag} is given twice; {USAGE}"));
            }
        }
        Ok(Named(got))
    }

    fn optional(&self, flag: &str) -> Option<&str> {
        self.0.get(flag).map(String::as_str)
    }

    fn need(&self, flag: &str) -> Result<&str, String> {
        self.optional(flag)
            .ok_or_else(|| format!("{flag} is missing; {USAGE}"))
    }
}

fn stdin() -> Result<String, String> {
    let mut body = String::new();
    std::io::stdin()
        .read_to_string(&mut body)
        .map_err(|e| format!("the job on stdin: {e}"))?;
    Ok(body)
}

fn directory(flag: &str, path: &str) -> Result<PathBuf, String> {
    std::fs::canonicalize(path)
        .ok()
        .filter(|p| p.is_dir())
        .ok_or_else(|| format!("{flag} {path} is not a directory"))
}

/// The pass's home, made if the site has not.
fn home_of(named: &Named) -> Result<PathBuf, String> {
    let path = named.need("--home")?;
    std::fs::create_dir_all(path).map_err(|e| format!("--home {path}: {e}"))?;
    directory("--home", path)
}

fn head(flag: &str, checkout: &Path) -> Result<String, String> {
    git(&["-C", &checkout.to_string_lossy(), "rev-parse", "HEAD"])
        .map_err(|e| format!("{flag} {} is not a git checkout: {e}", checkout.display()))
}

fn require_commit(checkout: &Path, head: &str, commit: &str) -> Result<(), String> {
    if head == commit {
        return Ok(());
    }
    Err(format!(
        "--checkout {} holds {head}, and the job names commit {commit}; check out the job's commit",
        checkout.display()
    ))
}

/// What the executor host's own spira-config says of a pass run on it.
struct HostConfig {
    host_addr: String,
    mirror_port: u16,
}

impl HostConfig {
    fn read() -> Result<HostConfig, String> {
        let host_addr = spira_config::hostaddr::resolve(
            &must_cfg("SPIRA_ROUND_VM_HOST_ADDR")?,
            spira_config::hostaddr::PROBE,
        )
        .map_err(|e| format!("SPIRA_ROUND_VM_HOST_ADDR: {e}"))?;
        Ok(HostConfig {
            host_addr,
            mirror_port: must_cfg_parse("SPIRA_ROUND_VM_MIRROR_PORT")?,
        })
    }
}

/// Fills the bare mirror in the pass's home that the round scripts clone from. They name it by
/// the host's address, which the home's git config rewrites to the directory: no daemon serves it.
/// Holds the home's lock: attribution reruns share the home.
fn fill_mirror(
    home: &Path,
    config: &HostConfig,
    fill: impl FnOnce(&BareMirror) -> Result<(), String>,
) -> Result<BareMirror, String> {
    let _lock = FileLock::exclusive(&home.join("worker.lock"))?;
    let mirror = BareMirror(home.join("mirror.git"));
    mirror.init()?;
    git(&[
        "config",
        "--file",
        &home.join(".gitconfig").to_string_lossy(),
        "--replace-all",
        &format!("url.{}/.insteadOf", home.display()),
        &format!("git://{}:{}/", config.host_addr, config.mirror_port),
    ])?;
    fill(&mirror)?;
    Ok(mirror)
}

/// The site's inputs and the host's settings a [`BatchJob`] carries beside the job's own.
struct Site {
    config: HostConfig,
    ctr_fit_secs: u64,
    container: Backend,
    cargo_home: PathBuf,
    ssh_log: PathBuf,
    round_ref: String,
    resume: Option<ResumeStore>,
}

/// The executor host's own resume store, read from its config: the controller sends neither.
struct ResumeStore {
    url: String,
    credentials: Option<PathBuf>,
}

impl ResumeStore {
    fn read() -> Option<ResumeStore> {
        let url = crate::config::toml_only("SPIRA_ROUND_VM_RESUME_URL")?;
        Self::of(
            url,
            crate::config::toml_only("SPIRA_ROUND_VM_RESUME_CREDENTIALS"),
        )
    }

    /// A `dir:` store that is not absolute would resolve inside the pass's home and be lost with it.
    fn of(url: String, credentials: Option<String>) -> Option<ResumeStore> {
        if url
            .strip_prefix("dir:")
            .is_some_and(|d| !d.starts_with('/'))
        {
            eprintln!("round-vm worker: RESUME-FAILED: the resume store {url} is not an absolute path, so a re-run of this tree skips nothing");
            return None;
        }
        Some(ResumeStore {
            url,
            credentials: credentials.map(PathBuf::from),
        })
    }
}

/// The controller's `cache_home` is its own path, so the site's `--cargo-home` stands in for it.
fn batch_job(spec: BatchSpec, site: Site) -> Result<BatchJob, String> {
    spira_config::unit_tier::DenyList::parse(&spec.deny_list)
        .map_err(|e| format!("the job's deny_list: {e}"))?;
    Ok(BatchJob {
        host_addr: site.config.host_addr,
        mirror_port: site.config.mirror_port,
        suites: spec.suites,
        maxpar: spec.maxpar,
        toolchain: spec.toolchain,
        components: spec.components,
        cache_home: Some(site.cargo_home.display().to_string()),
        testenv_registry: spec.testenv_registry,
        resume_url: spec
            .resume_pass
            .as_ref()
            .and(site.resume.as_ref())
            .map(|r| r.url.clone()),
        resume_pass: spec.resume_pass.clone(),
        setup_alarm_secs: spec.setup_alarm_secs,
        cap_secs: spec.cap_secs,
        testenv_limits: spec.testenv_limits,
        pids_limit: spec.pids_limit,
        testenv_network: spira_config::testenv_network::Network::parse(&spec.testenv_network)?,
        testenv_security: spira_config::testenv_security::FixtureSecurity::parse(
            &spec.testenv_fixture_security,
        )?,
        tailscale: spec.tailscale,
        post_guard_secs: spec.post_guard_secs,
        ctr_fit_secs: site.ctr_fit_secs,
        lint: spec.lint,
        image_tag: spec.image_tag,
        ssh_log: site.ssh_log,
        round_ref: site.round_ref,
        round_sha: spec.commit,
        ci_entry: spec.ci_entry,
        ci_image: spec.ci_image,
        ci_workdir: spec.ci_workdir,
        fences: spec.fences,
        deny_list: spec.deny_list,
        only: spec.only,
        round_batch: spec.round_batch,
        members: spec.members,
        upgrade_members: spec.upgrade_members,
        sccache_endpoint: spec.sccache_endpoint,
        check_sccache_endpoint: spec.check_sccache_endpoint,
        container: site.container,
        cancel: Default::default(),
    })
}

/// A pass's own exit code, except the two an adapter's caller reads as a fault of the adapter.
fn pass_status(rc: i32) -> i32 {
    match rc {
        crate::executor::UNREACHABLE | 255 => {
            eprintln!("round-vm worker: the pass ended with {rc}, which is no verdict");
            2
        }
        rc => rc,
    }
}

fn batch(args: &[String]) -> Result<i32, String> {
    let named = Named::parse(args, &["--checkout", "--base", "--home", "--cargo-home"])?;
    let spec: BatchSpec = decode(&stdin()?)?;
    let checkout = directory("--checkout", named.need("--checkout")?)?;
    let cargo_home = directory("--cargo-home", named.need("--cargo-home")?)?;
    require_commit(&checkout, &head("--checkout", &checkout)?, &spec.commit)?;
    // The harness round reads its config fixture from the base, and the lint judges against it.
    let base = if spec.lint || spec.ci_entry.is_none() {
        Some(named.need("--base")?)
    } else {
        named.optional("--base")
    };
    let base = base.map(|b| directory("--base", b)).transpose()?;
    if let Some(base) = &base {
        head("--base", base)?;
    }
    let config = HostConfig::read()?;
    let ctr_fit_secs = must_cfg_parse("SPIRA_ROUND_VM_CTR_FIT_SECS")?;
    let container = crate::host::declared_backend()?;
    let home = home_of(&named)?;
    // A foreign entry's container mounts these two as its warm cache.
    if spec.ci_entry.is_some() && spec.ci_image.as_deref() != Some(crate::run::ON_HOST) {
        for sub in ["target", "cargo"] {
            let dir = cargo_home.join(sub);
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
    }
    let round_ref = format!("refs/rounds/{}-{}", std::process::id(), spec.commit);
    let mirror = fill_mirror(&home, &config, |m| {
        m.fetch(&checkout, "HEAD", &round_ref)?;
        match &base {
            Some(base) => m.fetch(base, "HEAD", "refs/heads/base"),
            None => m.drop_ref("refs/heads/base"),
        }
    })?;
    let resume = ResumeStore::read();
    let credentials = resume.as_ref().and_then(|r| r.credentials.clone());
    let job = batch_job(
        spec,
        Site {
            config,
            ctr_fit_secs,
            container,
            cargo_home,
            ssh_log: home.join(crate::run::SSH_LOG_FILE),
            round_ref: round_ref.clone(),
            resume,
        },
    )?;
    let job = Arc::new(job);
    let signalled = Arc::new(AtomicI32::new(0));
    let (cancel, heard) = (job.clone(), signalled.clone());
    block_termination_signals(move |sig| {
        heard.store(sig, Ordering::SeqCst);
        cancel.cancel.raise();
    });
    let remote = LocalRemote { home };
    deliver_resume_credentials(&remote, &job, credentials.as_deref());
    let ran = remote.run_batch("", &job);
    if let Err(e) = mirror.drop_ref(&round_ref) {
        eprintln!("round-vm worker: {e}");
    }
    match signalled.load(Ordering::SeqCst) {
        0 => ran.map(pass_status),
        sig => Ok(128 + sig),
    }
}

fn deliver_resume_credentials(remote: &LocalRemote, job: &BatchJob, credentials: Option<&Path>) {
    let Some(dir) = credentials else {
        return;
    };
    if job
        .resume_url
        .as_deref()
        .is_some_and(|u| u.starts_with("s3://"))
    {
        crate::run::push_resume_credentials(remote, "", dir);
    }
}

fn plain(what: &str, word: &str) -> Result<(), String> {
    if is_job_name(word) {
        Ok(())
    } else {
        Err(format!("the job's {what} {word:?} is not [A-Za-z0-9._-]+"))
    }
}

fn attr(args: &[String]) -> Result<i32, String> {
    let named = Named::parse(args, &["--checkout", "--home"])?;
    let spec: AttrSpec = decode(&stdin()?)?;
    plain("job", &spec.job)?;
    plain("name", &spec.name)?;
    let build = Build::parse(&spec.build)
        .ok_or_else(|| format!("the job's build {:?} is not a build word", spec.build))?;
    let checkout = directory("--checkout", named.need("--checkout")?)?;
    head("--checkout", &checkout)?;
    let config = HostConfig::read()?;
    let home = home_of(&named)?;
    let branch = format!("refs/heads/{}", spec.name);
    let mirror = fill_mirror(&home, &config, |m| m.fetch(&checkout, "HEAD", &branch))?;
    let job = AttrJob {
        host_addr: config.host_addr,
        mirror_port: config.mirror_port,
        job: spec.job,
        mirror_ref: spec.name,
        suites: spec.suites,
        build,
        toolchain: spec.toolchain,
    };
    let ran = LocalRemote { home }.run_attr("", &job);
    if let Err(e) = mirror.drop_ref(&branch) {
        eprintln!("round-vm worker: {e}");
    }
    ran.map(pass_status)
}

fn image(args: &[String]) -> Result<i32, String> {
    let named = Named::parse(args, &["--tag"])?;
    let held = crate::host::image_present(named.need("--tag")?)?;
    println!("{}", if held { "present" } else { "absent" });
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tvb470c)]
    #[test]
    fn a_missing_unknown_or_repeated_site_argument_is_refused_by_name() {
        let known = &["--home", "--checkout"];
        let got = Named::parse(&args(&["--home", "h"]), known).unwrap();
        assert!(got
            .need("--checkout")
            .unwrap_err()
            .contains("--checkout is missing"));
        for (given, say) in [
            (&["--nope", "x"][..], "--nope"),
            (&["--home"], "--home has no value"),
            (&["--home", "a", "--home", "b"], "twice"),
        ] {
            let e = Named::parse(&args(given), known).map(|_| ()).unwrap_err();
            assert!(e.contains(say), "{e}");
        }
    }

    #[test_id(tumr2fe)]
    #[test]
    fn a_pass_never_reports_the_adapter_fault_statuses_as_a_verdict() {
        for (rc, want) in [(0, 0), (1, 1), (3, 3), (124, 124), (69, 2), (255, 2)] {
            assert_eq!(pass_status(rc), want, "{rc}");
        }
    }

    #[test_id(t29qjk1)]
    #[test]
    fn a_checkout_at_another_commit_is_refused_naming_both() {
        let e = require_commit(Path::new("co"), "aaa", "bbb").unwrap_err();
        assert!(e.contains("aaa") && e.contains("bbb"), "{e}");
        assert!(require_commit(Path::new("co"), "aaa", "aaa").is_ok());
    }

    #[test_id(tuqjv6k)]
    #[test]
    fn a_job_name_that_would_leave_its_directory_is_refused() {
        for bad in ["", "..", "a/b", ".x", "a b"] {
            assert!(plain("job", bad).is_err(), "{bad:?}");
        }
        assert!(plain("job", "attr-j1.2_x").is_ok());
    }

    #[test_id(tsgtnnj)]
    #[test]
    fn the_site_cargo_home_stands_in_for_the_controllers_cache_home() {
        let spec = BatchSpec {
            commit: "abc".into(),
            suites: None,
            maxpar: 1,
            toolchain: None,
            components: vec!["clippy".into()],
            cache_home: Some("ctl/cargo".into()),
            testenv_registry: None,
            setup_alarm_secs: 1,
            cap_secs: 2,
            testenv_limits: String::new(),
            pids_limit: 3,
            testenv_network: "offline".into(),
            testenv_fixture_security: vec!["--userns=host".into()],
            tailscale: false,
            post_guard_secs: 4,
            lint: false,
            image_tag: None,
            ci_entry: None,
            ci_image: None,
            ci_workdir: None,
            fences: String::new(),
            deny_list: String::new(),
            only: String::new(),
            round_batch: String::new(),
            members: vec!["m".into()],
            upgrade_members: Vec::new(),
            sccache_endpoint: String::new(),
            check_sccache_endpoint: String::new(),
            resume_pass: None,
            contract: String::new(),
        };
        let job = batch_job(
            spec,
            Site {
                config: HostConfig {
                    host_addr: "192.0.2.9".into(),
                    mirror_port: 1,
                },
                ctr_fit_secs: 5,
                container: Backend::Podman,
                cargo_home: "site/cargo".into(),
                ssh_log: "ssh.log".into(),
                round_ref: "refs/rounds/1-abc".into(),
                resume: None,
            },
        )
        .unwrap();
        assert_eq!(job.cache_home.as_deref(), Some("site/cargo"));
        assert_eq!((job.round_sha.as_str(), job.ctr_fit_secs), ("abc", 5));
        assert_eq!(job.components, ["clippy"]);
        assert_eq!(job.members, ["m"]);
        assert!(!job.tailscale);
        assert_eq!(job.testenv_security.words(), ["--userns=host"]);
    }

    fn ordinary_spec(pass: Option<&str>) -> BatchSpec {
        BatchSpec {
            commit: "abc".into(),
            suites: None,
            maxpar: 1,
            toolchain: None,
            components: vec![],
            cache_home: None,
            testenv_registry: None,
            setup_alarm_secs: 1,
            cap_secs: 2,
            testenv_limits: String::new(),
            pids_limit: 3,
            testenv_network: "offline".into(),
            testenv_fixture_security: vec!["--userns=host".into()],
            tailscale: false,
            post_guard_secs: 4,
            lint: false,
            image_tag: None,
            ci_entry: None,
            ci_image: None,
            ci_workdir: None,
            fences: String::new(),
            deny_list: String::new(),
            only: String::new(),
            round_batch: String::new(),
            members: vec![],
            upgrade_members: Vec::new(),
            sccache_endpoint: String::new(),
            check_sccache_endpoint: String::new(),
            resume_pass: pass.map(str::to_string),
            contract: String::new(),
        }
    }

    fn site(resume: Option<ResumeStore>) -> Site {
        Site {
            config: HostConfig {
                host_addr: "192.0.2.9".into(),
                mirror_port: 1,
            },
            ctr_fit_secs: 5,
            container: Backend::Podman,
            cargo_home: "site/cargo".into(),
            ssh_log: "ssh.log".into(),
            round_ref: "refs/rounds/1-abc".into(),
            resume,
        }
    }

    fn store() -> Option<ResumeStore> {
        Some(ResumeStore {
            url: "dir:/host/store".into(),
            credentials: None,
        })
    }

    #[test_id(tn8e3ib)]
    #[test]
    fn an_ordinary_pass_is_handed_the_hosts_own_store_and_its_pass_name() {
        let job = batch_job(ordinary_spec(Some("b.p2")), site(store())).unwrap();
        assert_eq!(job.resume_url.as_deref(), Some("dir:/host/store"));
        assert_eq!(job.resume_pass.as_deref(), Some("b.p2"));
    }

    #[test_id(t5d1vfi)]
    #[test]
    fn a_host_with_no_store_or_a_job_with_no_pass_is_handed_no_store() {
        let job = batch_job(ordinary_spec(Some("b.p2")), site(None)).unwrap();
        assert_eq!(job.resume_url, None);
        let job = batch_job(ordinary_spec(None), site(store())).unwrap();
        assert_eq!(job.resume_url, None);
    }

    #[test_id(t2oz3ct)]
    #[test]
    fn a_relative_dir_store_is_refused_and_an_absolute_or_s3_one_is_kept() {
        assert!(ResumeStore::of("dir:rel/store".into(), None).is_none());
        let abs = testkit::TempDir::new("worker-resume-abs");
        let store = format!("dir:{}", abs.path().display());
        assert!(ResumeStore::of(store, None).is_some());
        let s3 = ResumeStore::of("s3://b/p".into(), Some("creds".into())).unwrap();
        assert_eq!(s3.credentials.as_deref(), Some(Path::new("creds")));
    }
}

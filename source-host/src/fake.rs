//! A host for the program's tests: every answer from its fields, every call recorded.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use deciders::host_wire::Activation;
use ports::{Clock, VirtualClock};
use spira_otel::metrics::MetricsSink;

use crate::read::{Failed, Host, Later, Listing, Memo};

pub struct Fake {
    pub config: BTreeMap<String, String>,
    pub run: PathBuf,
    pub life: String,
    pub home: PathBuf,
    /// Read the halt from `run` as the real host does; otherwise nothing is held.
    pub held_from_run: bool,
    pub enabled: Vec<String>,
    pub listing: Result<Listing, String>,
    pub file_states: BTreeMap<String, String>,
    pub free: BTreeMap<String, i64>,
    /// What podman prints, by its first argument; a missing one failed.
    pub podman_out: BTreeMap<String, String>,
    /// What docker prints, by its first argument after `-H <endpoint>`; a missing one failed.
    pub docker_out: BTreeMap<String, String>,
    /// An `info` asked now does not answer until [`Fake::finish_info`].
    pub info_hangs: bool,
    pub info_waiting: Mutex<Vec<Arc<Later>>>,
    /// An `images` asked now does not answer until [`Fake::finish_images`].
    pub images_hang: bool,
    pub images_waiting: Mutex<Vec<Arc<Later>>>,
    pub clock: VirtualClock,
    /// A free-space reading blocks until [`Fake::release`].
    pub free_hangs: bool,
    pub released: (Mutex<bool>, Condvar),
    /// Programs that are not installed.
    pub absent: Vec<String>,
    /// Why the seams cannot be resolved.
    pub seams_refused: Option<String>,
    pub server: Option<String>,
    pub sessions: Vec<String>,
    pub panes: String,
    pub hooks: String,
    /// A program whose every run fails.
    pub failing: Option<String>,
    pub calls: Mutex<Vec<String>>,
    pub memo: Mutex<Memo>,
    /// Where the metrics go; none is a disabled sink.
    pub metrics_endpoint: Option<String>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            config: BTreeMap::new(),
            run: PathBuf::new(),
            life: String::new(),
            home: PathBuf::new(),
            held_from_run: false,
            enabled: vec![],
            listing: Ok(Listing::default()),
            file_states: BTreeMap::new(),
            free: BTreeMap::new(),
            podman_out: BTreeMap::new(),
            docker_out: BTreeMap::new(),
            info_hangs: false,
            info_waiting: Mutex::default(),
            images_hang: false,
            images_waiting: Mutex::default(),
            clock: VirtualClock::new(0),
            free_hangs: false,
            released: Default::default(),
            absent: vec![],
            seams_refused: None,
            server: None,
            sessions: vec![],
            panes: String::new(),
            hooks: String::new(),
            failing: None,
            calls: Mutex::default(),
            memo: Mutex::default(),
            metrics_endpoint: None,
        }
    }
}

impl Fake {
    fn call(&self, line: String) {
        self.calls.lock().unwrap().push(line);
    }

    pub fn with(&self, prefix: &str) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter_map(|c| c.strip_prefix(prefix).map(String::from))
            .collect()
    }

    pub fn podman_asked(&self, first: &str) -> usize {
        self.with("podman ")
            .iter()
            .filter(|c| c.split(' ').next() == Some(first))
            .count()
    }

    pub fn docker_asked(&self, first: &str) -> usize {
        self.with("docker ")
            .iter()
            .filter(|c| c.split(' ').nth(2) == Some(first))
            .count()
    }

    /// Every call of a container client, by either backend.
    pub fn client_calls(&self) -> Vec<String> {
        let mut calls = self.with("podman ");
        calls.extend(self.with("docker "));
        calls
    }

    /// Ends every `info` left hanging.
    pub fn finish_info(&self, root: Option<&str>) {
        for waiting in self.info_waiting.lock().unwrap().drain(..) {
            waiting.say(
                root.map(String::from)
                    .ok_or_else(|| Failed::Said("exit 1".into())),
            );
        }
    }

    /// Ends every `info` left hanging as cut off at its bound.
    pub fn cut_info(&self, ms: u64) {
        for waiting in self.info_waiting.lock().unwrap().drain(..) {
            waiting.say(Err(Failed::Cut { ms }));
        }
    }

    /// Ends every `images` left hanging as cut off at its bound.
    pub fn cut_images(&self, ms: u64) {
        for waiting in self.images_waiting.lock().unwrap().drain(..) {
            waiting.say(Err(Failed::Cut { ms }));
        }
    }

    /// Ends every `images` left hanging.
    pub fn finish_images(&self, listed: Option<&str>) {
        for waiting in self.images_waiting.lock().unwrap().drain(..) {
            waiting.say(
                listed
                    .map(String::from)
                    .ok_or_else(|| Failed::Said("exit 1".into())),
            );
        }
    }

    /// Ends every blocked free-space reading.
    pub fn release(&self) {
        *self.released.0.lock().unwrap() = true;
        self.released.1.notify_all();
    }

    fn block_until_released(&self) {
        let held = self.released.0.lock().unwrap();
        drop(self.released.1.wait_while(held, |r| !*r).unwrap());
    }

    /// A fake that declares `backend` with its endpoint.
    pub fn declaring(backend: &str, docker_host: &str) -> Fake {
        let mut fake = Fake::default();
        fake.config
            .insert("SPIRA_CONTAINER_BACKEND".into(), backend.into());
        fake.config
            .insert("SPIRA_DOCKER_HOST".into(), docker_host.into());
        fake.config
            .insert("SPIRA_CONTAINER_CLEANUP".into(), "spira".into());
        fake
    }

    pub fn tmux_asked(&self) -> Vec<String> {
        self.with("tmux ")
    }

    pub fn ran(&self) -> Vec<String> {
        self.with("run ")
    }
}

impl Host for Fake {
    fn cfg(&self, key: &str) -> Result<String, String> {
        self.config
            .get(key)
            .cloned()
            .ok_or_else(|| format!("{key} unknown"))
    }

    fn run_dir(&self) -> Result<PathBuf, String> {
        Ok(self.run.clone())
    }

    fn life(&self) -> String {
        self.life.clone()
    }

    fn home(&self) -> Result<PathBuf, String> {
        Ok(self.home.clone())
    }

    fn held(&self) -> Option<String> {
        self.held_from_run
            .then(|| reconciler::held_in(&self.run))
            .flatten()
    }

    fn enabled(&self, _: &str) -> Vec<String> {
        self.enabled.clone()
    }

    fn listing(&self) -> Result<Listing, String> {
        self.listing.clone()
    }

    fn file_state(&self, unit: &str) -> Result<String, String> {
        self.file_states
            .get(unit)
            .cloned()
            .ok_or_else(|| format!("no state for {unit}"))
    }

    fn activation(&self) -> Result<Option<Activation>, String> {
        Ok(None)
    }

    fn free_pct(&self, path: &str) -> Option<i64> {
        if self.free_hangs {
            self.block_until_released();
        }
        self.free.get(path).copied()
    }

    fn container_later(
        &self,
        program: &str,
        args: &[&str],
        _: &'static [&'static str],
    ) -> Arc<Later> {
        self.call(format!("{program} {}", args.join(" ")));
        let (out, verb) = match program {
            "docker" => (&self.docker_out, args[2]),
            _ => (&self.podman_out, args[0]),
        };
        let later = Arc::new(Later::default());
        match verb {
            "info" if self.info_hangs => self.info_waiting.lock().unwrap().push(later.clone()),
            "images" if self.images_hang => self.images_waiting.lock().unwrap().push(later.clone()),
            _ => later.say(
                out.get(verb)
                    .cloned()
                    .ok_or_else(|| Failed::Said("exit 1".into())),
            ),
        }
        later
    }

    fn client_wait(&self) -> Duration {
        Duration::ZERO
    }

    fn clock(&self) -> &dyn Clock {
        &self.clock
    }

    fn slow_after(&self) -> Duration {
        Duration::ZERO
    }

    fn metrics(&self) -> MetricsSink {
        MetricsSink::new(
            self.metrics_endpoint.as_deref(),
            "fixture",
            Duration::from_secs(5),
        )
    }

    fn say(&self, line: String) {
        self.call(format!("say {line}"));
    }

    fn installed(&self, program: &str) -> bool {
        !self.absent.iter().any(|a| a == program)
    }

    fn tmux_ok(&self, args: &[&str]) -> bool {
        self.call(format!("tmux {}", args.join(" ")));
        let session = args.last().map(|s| s.trim_start_matches('='));
        session.is_some_and(|s| self.sessions.iter().any(|h| h == s))
    }

    fn tmux(&self, args: &[&str]) -> String {
        self.call(format!("tmux {}", args.join(" ")));
        if args[0] == "list-panes" {
            self.panes.clone()
        } else {
            self.hooks.clone()
        }
    }

    fn tmux_server(&self) -> Option<String> {
        self.server.clone()
    }

    fn on_main(&self, _: &Path) -> Option<bool> {
        None
    }

    fn run(&self, program: &str, args: &[&str], _: &[&str]) -> Result<(), String> {
        self.call(
            format!("run {program} {}", args.join(" "))
                .trim_end()
                .to_string(),
        );
        match &self.failing {
            Some(p) if p == program => Err(format!("{program} failed")),
            _ => Ok(()),
        }
    }

    fn output(&self, program: &str, args: &[&str], _: &[&str]) -> Result<String, String> {
        self.call(format!("output {program} {}", args.join(" ")));
        Ok(String::new())
    }

    fn offline_images(&self) -> Result<BTreeSet<String>, String> {
        Ok(BTreeSet::new())
    }

    fn seams(&self) -> Result<reconciler::Seams, String> {
        match &self.seams_refused {
            Some(why) => Err(why.clone()),
            None => Ok(reconciler::Seams::bare()),
        }
    }

    fn memo(&self) -> &Mutex<Memo> {
        &self.memo
    }
}

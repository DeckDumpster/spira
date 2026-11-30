//! The EC2 provider behind the provider seam (DESIGN.md §3.3, §3.5). One tagged instance per
//! pass; every operation resolves the instance through its tag, so an instance without the
//! tag cannot be addressed at all (G4), and `destroy` re-checks the name before it terminates.
//! The instance joins the tailnet from user-data; SSM is the control path for key delivery and
//! diagnosis. The cloud is reached only through [`Ec2Api`].

use spira_config::bounded::Counted as _;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::provider::{vm_name, Provider, Timing};
use crate::schema::now;

pub const TAG_KEY: &str = "spira-round-vm";
pub const DEFAULT_INSTANCE_TYPE: &str = "c7i.8xlarge";
pub const HANDLE_PREFIX: &str = "ec2-";

pub fn is_ec2_handle(handle: &str) -> bool {
    handle.starts_with(HANDLE_PREFIX)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inst {
    pub id: String,
    pub handle: String,
    pub name: String,
    pub running: bool,
    pub launched_at: u64,
    pub instance_type: String,
}

pub const AMI_AUTO: &str = "auto";
pub const AMI_OWNER_TAG: (&str, &str) = ("spill:owner", "round");
pub const AMI_RECIPE_TAG: &str = "recipe-sha";
/// The round image's root device: the build workflow maps its volume as `/dev/sda1`
/// (.github/workflows/round-ami-build.yml), the Ubuntu base image's own root name.
pub const ROOT_DEVICE: &str = system_paths::guest::ROOT_DEVICE;

/// A round image as the CI build tagged it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub id: String,
    pub recipe_sha: String,
    pub created: String,
}

/// The newest image carrying `expected` as its recipe-sha. Creation dates are ISO-8601 in one
/// zone, so they order as strings. A newer image of another recipe is not a reason to refuse:
/// a candidate round's image is built before it lands and is newer than main's until it does.
pub fn select_image(images: &[Image], expected: &str) -> Result<String, String> {
    images
        .iter()
        .filter(|i| i.recipe_sha == expected)
        .max_by(|a, b| a.created.cmp(&b.created))
        .map(|i| i.id.clone())
        .ok_or_else(|| match images.iter().max_by(|a, b| a.created.cmp(&b.created)) {
            None => format!("no AMI tagged {}={} {AMI_RECIPE_TAG} exists; run the round-ami-build workflow", AMI_OWNER_TAG.0, AMI_OWNER_TAG.1),
            Some(newest) => format!(
                "no round AMI carries {AMI_RECIPE_TAG} {expected:?} (the newest, {}, carries {:?}); run the round-ami-build workflow",
                newest.id, newest.recipe_sha
            ),
        })
}

/// None when an image carries `expected`; otherwise the stale-image line.
pub fn ami_staleness(images: &[Image], expected: &str) -> Option<String> {
    select_image(images, expected).err().map(|_| match images.iter().max_by(|a, b| a.created.cmp(&b.created)) {
        None => format!("round AMI stale for recipe {expected}: no image tagged {}={} exists", AMI_OWNER_TAG.0, AMI_OWNER_TAG.1),
        Some(i) => format!("round AMI stale for recipe {expected}: newest image {} is tagged {AMI_RECIPE_TAG} {}", i.id, i.recipe_sha),
    })
}

/// A round image with the storage it pins, as `describe-images` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageStore {
    pub image: Image,
    pub name: String,
    pub snapshots: Vec<String>,
    pub gib: u64,
}

/// Newest round images kept regardless of use: the current one and the one before it.
pub const KEEP_IMAGES: usize = 2;
const IMAGE_NAME_PREFIX: &str = "spira-round-";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub removed: Vec<String>,
    pub gib: u64,
}

impl std::fmt::Display for PruneReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "removed {} round image(s) {:?}, freed {} GiB", self.removed.len(), self.removed, self.gib)
    }
}

/// The images to remove: not among the newest [`KEEP_IMAGES`], not the newest carrying
/// `current_recipe`, not launched-from by any live instance, and named as a round image.
pub fn prune_plan(stores: &[ImageStore], in_use: &[String], current_recipe: &str) -> Vec<ImageStore> {
    let mut by_age: Vec<&ImageStore> = stores.iter().filter(|s| s.name.starts_with(IMAGE_NAME_PREFIX)).collect();
    by_age.sort_by(|a, b| b.image.created.cmp(&a.image.created));
    let current = by_age.iter().find(|s| s.image.recipe_sha == current_recipe).map(|s| s.image.id.clone());
    by_age
        .into_iter()
        .skip(KEEP_IMAGES)
        .filter(|s| Some(&s.image.id) != current.as_ref() && !in_use.contains(&s.image.id))
        .cloned()
        .collect()
}

pub trait Ec2Api {
    /// Launches one instance of `ami` and `instance_type` tagged `TAG_KEY=handle`, `Name=name`; its instance id.
    fn run(&self, ami: &str, instance_type: &str, handle: &str, name: &str, user_data: &str) -> Result<String, String>;
    /// `run` with the same argv under `--dry-run`: Ok only when AWS would have launched it.
    fn run_dry(&self, ami: &str, instance_type: &str, handle: &str, name: &str, user_data: &str) -> Result<(), String>;
    /// Every available image tagged as a round image, with its recipe-sha.
    fn images(&self) -> Result<Vec<Image>, String>;
    /// Every round image in any state, with its name and snapshots.
    fn image_stores(&self) -> Result<Vec<ImageStore>, String>;
    /// The image id of every instance in the account that is not terminated, tagged or not.
    fn images_in_use(&self) -> Result<Vec<String>, String>;
    fn deregister_image(&self, id: &str) -> Result<(), String>;
    fn delete_snapshot(&self, id: &str) -> Result<(), String>;
    /// The live instance tagged with `handle`; None once it is terminated or never existed.
    fn find(&self, handle: &str) -> Result<Option<Inst>, String>;
    /// Every live instance carrying `TAG_KEY`; an untagged instance is never listed.
    fn list_tagged(&self) -> Result<Vec<Inst>, String>;
    fn terminate(&self, id: &str) -> Result<(), String>;
    /// Why the instance tagged `handle` ended (its StateReason and transition reason), when AWS still lists it.
    fn end_reason(&self, _handle: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Runs `script` on the instance through SSM: (exit code, output).
    fn ssm(&self, id: &str, script: &str) -> Result<(i32, String), String>;
    /// The tailnet IPv4 address of the online peer `hostname`.
    fn tailnet_addr(&self, hostname: &str) -> Result<Option<String>, String>;
}

#[derive(Debug, Clone)]
pub struct Ec2Config {
    pub profile: String,
    pub region: String,
    pub ami: String,
    pub instance_types: Vec<String>,
    pub subnet: String,
    pub security_group: String,
    pub instance_profile: String,
    pub spot_first: bool,
    pub tailscale_key_file: String,
    pub run_deadline: Duration,
    pub host_addr: String,
    pub recipe_sha: String,
    /// A recipe whose image is baking: `auto` launches an image carrying it, or refuses as pending.
    pub candidate_recipe: Option<String>,
    /// How long after boot the instance powers itself off, and so terminates: zero is unset.
    pub max_lifetime: Duration,
}

pub const MAX_LIFETIME_KEY: &str = "SPIRA_ROUND_VM_EC2_MAX_LIFETIME_SECS";

/// The lifetime is counted from launch and the power-off is scheduled from user-data, after boot:
/// it is scheduled this much early so that boot, the power-off and the terminate all fit inside it.
pub const SHUTDOWN_MARGIN: Duration = Duration::from_secs(600);

const LAUNCH_CONFIRM_TRIES: u32 = 3;
const SSM_REGISTER_TRIES: u32 = 90;

/// The ordered launch candidates: the list key if it names any, else the single key, else the default.
pub fn instance_types(list: &str, single: &str) -> Vec<String> {
    let listed: Vec<String> = list.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect();
    if !listed.is_empty() {
        return listed;
    }
    vec![if single.is_empty() { DEFAULT_INSTANCE_TYPE.to_string() } else { single.to_string() }]
}

/// Whether AWS refused a launch for want of quota or capacity, which a smaller type may not share.
pub fn refused_for_capacity(err: &str) -> bool {
    ["VcpuLimitExceeded", "InsufficientInstanceCapacity", "InstanceLimitExceeded", "SpotInstanceTermination", "capacity-not-available"].iter().any(|c| err.contains(c))
}

const THROTTLE_CODES: [&str; 3] = ["RequestLimitExceeded", "Throttling", "ThrottlingException"];

/// The AWS request-rate refusal code in `err`, if it is one: the call was not processed, so it is
/// safe to repeat, and it says nothing about the branch.
pub fn throttle_code(err: &str) -> Option<&'static str> {
    THROTTLE_CODES.iter().find(|c| err.contains(**c)).copied()
}

pub const THROTTLE_BACKOFF: [Duration; 4] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(30)];

/// Repeats `call` after each delay while AWS answers with a request-rate refusal; the last
/// refusal comes back naming how many repeats were spent.
pub fn retry_throttled<T>(delays: &[Duration], sleep: &mut dyn FnMut(Duration), mut call: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let mut spent = 0;
    loop {
        match call() {
            Err(e) if throttle_code(&e).is_some() && spent < delays.len() => {
                eprintln!("round-vm: AWS refused for request rate ({e}); retry {}/{} after {}s", spent + 1, delays.len(), delays[spent].as_secs());
                sleep(delays[spent]);
                spent += 1;
            }
            Err(e) if spent > 0 && throttle_code(&e).is_some() => return Err(format!("{e} (still refused after {spent} retries with backoff)")),
            other => return other,
        }
    }
}

/// Tries each type in order, moving on only when `launch` is refused for capacity; the type that
/// launched, or the last refusal.
pub fn first_accepted<T>(types: &[String], mut launch: impl FnMut(&str) -> Result<T, String>) -> Result<(String, T), String> {
    let mut refusals: Vec<String> = Vec::new();
    for t in types {
        match launch(t) {
            Ok(v) => return Ok((t.clone(), v)),
            Err(e) if refused_for_capacity(&e) => {
                eprintln!("round-vm: EC2 refused {t} ({e}); trying the next instance type");
                refusals.push(format!("{t}: {e}"));
            }
            Err(e) => return Err(e),
        }
    }
    Err(format!("every configured EC2 instance type was refused: {}", refusals.join("; ")))
}

/// vCPUs of an EC2 size name such as `c7i.8xlarge`; None for a name this does not recognise.
pub fn vcpus_of(instance_type: &str) -> Option<u32> {
    let size = instance_type.split_once('.')?.1;
    match size {
        "large" => Some(2),
        "xlarge" => Some(4),
        _ => size.strip_suffix("xlarge")?.parse::<u32>().ok().map(|n| n * 4),
    }
}

impl Ec2Config {
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Ec2Config {
        let s = |k: &str| get(k).map(|v| v.trim().to_string()).unwrap_or_default();
        let deadline = s("SPIRA_ROUND_VM_EC2_RUN_DEADLINE").parse().unwrap_or(7200);
        Ec2Config {
            profile: s("SPIRA_ROUND_VM_EC2_PROFILE"),
            region: s("SPIRA_ROUND_VM_EC2_REGION"),
            ami: s("SPIRA_ROUND_VM_EC2_AMI"),
            instance_types: instance_types(&s("SPIRA_ROUND_VM_EC2_INSTANCE_TYPES"), &s("SPIRA_ROUND_VM_EC2_INSTANCE_TYPE")),
            subnet: s("SPIRA_ROUND_VM_EC2_SUBNET"),
            security_group: s("SPIRA_ROUND_VM_EC2_SECURITY_GROUP"),
            instance_profile: s("SPIRA_ROUND_VM_EC2_INSTANCE_PROFILE"),
            spot_first: s("SPIRA_ROUND_VM_EC2_MARKET") != "on-demand",
            tailscale_key_file: s("SPIRA_ROUND_VM_EC2_TAILSCALE_KEY_FILE"),
            run_deadline: Duration::from_secs(deadline),
            host_addr: s("SPIRA_ROUND_VM_EC2_HOST_ADDR"),
            recipe_sha: crate::recipe::sha(),
            candidate_recipe: None,
            max_lifetime: Duration::from_secs(s(MAX_LIFETIME_KEY).parse().unwrap_or(0)),
        }
    }

    /// What the provider cannot start without, by key name.
    pub fn missing(&self) -> Vec<String> {
        let mut m: Vec<String> = [
            ("SPIRA_ROUND_VM_EC2_PROFILE (the AWS profile)", &self.profile),
            ("SPIRA_ROUND_VM_EC2_REGION", &self.region),
            ("SPIRA_ROUND_VM_EC2_AMI (an image id, or auto)", &self.ami),
            ("SPIRA_ROUND_VM_EC2_SUBNET", &self.subnet),
            ("SPIRA_ROUND_VM_EC2_TAILSCALE_KEY_FILE (the tailscale auth key file)", &self.tailscale_key_file),
            ("SPIRA_ROUND_VM_EC2_HOST_ADDR (this host's tailnet address)", &self.host_addr),
        ]
        .iter()
        .filter(|(_, v)| v.is_empty())
        .map(|(k, _)| k.to_string())
        .collect();
        // Without it, an instance whose state cannot be read is never proven dead.
        if self.max_lifetime.is_zero() {
            m.push(format!("{MAX_LIFETIME_KEY} (a positive number of seconds)"));
        }
        if !self.tailscale_key_file.is_empty() {
            match std::fs::read_to_string(&self.tailscale_key_file) {
                Ok(k) if !k.trim().is_empty() => {}
                _ => m.push(format!("the tailscale auth key file {} (unreadable or empty)", self.tailscale_key_file)),
            }
        }
        m
    }
}

pub struct Ec2<A: Ec2Api> {
    pub api: A,
    tailscale_key: String,
    run_deadline: Duration,
    max_lifetime: Duration,
    ami: String,
    instance_types: Vec<String>,
    recipe_sha: String,
    candidate_recipe: Option<String>,
    resolved: std::sync::Mutex<Option<String>>,
    confirm_poll: Duration,
}

impl<A: Ec2Api> Ec2<A> {
    /// Refuses, naming everything missing, rather than starting half-configured.
    pub fn new(api: A, cfg: &Ec2Config) -> Result<Ec2<A>, String> {
        let missing = cfg.missing();
        if !missing.is_empty() {
            return Err(format!("round-vm: the EC2 provider cannot start; missing: {}", missing.join("; ")));
        }
        let key = std::fs::read_to_string(&cfg.tailscale_key_file).map_err(|e| format!("{}: {e}", cfg.tailscale_key_file))?;
        Ok(Ec2 {
            api,
            tailscale_key: key.trim().to_string(),
            run_deadline: cfg.run_deadline,
            max_lifetime: cfg.max_lifetime,
            ami: cfg.ami.clone(),
            instance_types: cfg.instance_types.clone(),
            recipe_sha: cfg.recipe_sha.clone(),
            candidate_recipe: cfg.candidate_recipe.clone(),
            resolved: std::sync::Mutex::new(None),
            confirm_poll: if cfg!(test) { Duration::ZERO } else { Duration::from_secs(2) },
        })
    }

    /// The image to launch: the configured id, or under `auto` the newest tagged round image,
    /// resolved once per process.
    fn image(&self) -> Result<String, String> {
        if self.ami != AMI_AUTO {
            return Ok(self.ami.clone());
        }
        let mut g = self.resolved.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = g.as_ref() {
            return Ok(id.clone());
        }
        let id = select_image(&self.api.images()?, self.candidate_recipe.as_deref().unwrap_or(&self.recipe_sha))?;
        *g = Some(id.clone());
        Ok(id)
    }

    /// The candidate recipe no image carries yet; None once it is imaged, or when an image id is pinned.
    fn pending_recipe(&self) -> Result<Option<String>, String> {
        let Some(recipe) = self.candidate_recipe.as_ref().filter(|_| self.ami == AMI_AUTO) else { return Ok(None) };
        Ok(self.image_for(recipe)?.is_none().then(|| recipe.clone()))
    }

    /// The newest image built from `recipe_sha`, whatever the release's own recipe is.
    pub fn image_for(&self, recipe_sha: &str) -> Result<Option<String>, String> {
        Ok(select_image(&self.api.images()?, recipe_sha).ok())
    }

    /// Deregisters the round images [`prune_plan`] selects and deletes their snapshots.
    pub fn prune_images(&self) -> Result<PruneReport, String> {
        let stores = self.api.image_stores()?;
        let in_use = self.api.images_in_use()?;
        let plan = prune_plan(&stores, &in_use, &self.recipe_sha);
        let mut report = PruneReport::default();
        for s in plan {
            self.api.deregister_image(&s.image.id).map_err(|e| format!("{report}; deregister {}: {e}", s.image.id))?;
            for snap in &s.snapshots {
                self.api.delete_snapshot(snap).map_err(|e| format!("{report}; {} deregistered but snapshot {snap}: {e}", s.image.id))?;
            }
            report.removed.push(s.image.id.clone());
            report.gib += s.gib;
        }
        Ok(report)
    }

    pub fn ami_check(&self) -> Result<Option<String>, String> {
        Ok(ami_staleness(&self.api.images()?, &self.recipe_sha))
    }

    /// The production launch, asked of AWS with `--dry-run`: no instance, no cost.
    pub fn probe_dry(&self) -> Result<(), String> {
        let handle = self.next_id()?;
        let ami = self.image().map_err(|e| format!("image selection: {e}"))?;
        first_accepted(&self.instance_types, |t| self.api.run_dry(&ami, t, &handle, &vm_name(&handle), &user_data(&self.tailscale_key, &vm_name(&handle), self.max_lifetime)))
            .map(|_| ())
            .map_err(|e| format!("dry-run launch: {e}"))
    }

    /// Launches one instance through the production path with no local fallback, waits for SSM to
    /// run `true` on it, terminates it and confirms it is gone. Every failure names its step and
    /// still terminates what was launched.
    pub fn probe(&self, tries: u32, poll: Duration) -> Result<(), String> {
        let handle = self.next_id()?;
        self.clone_to(&handle, &vm_name(&handle)).map_err(|e| format!("launch: {e}"))?;
        let mut step = Err("ssm: never answered".to_string());
        for i in 0..tries.max(1) {
            step = match self.guest_exec(&handle, &["true"]) {
                Ok(0) => Ok(()),
                Ok(rc) => Err(format!("ssm: `true` exited {rc}")),
                Err(e) => Err(format!("ssm: {e}")),
            };
            if step.is_ok() || i + 1 == tries {
                break;
            }
            std::thread::sleep(poll);
        }
        let gone = crate::provider::destroy_verified(self, &handle, Timing { boot_tries: 1, poll, gone_tries: tries.max(1) })
            .map_err(|e| format!("terminate: {e}"));
        match (step, gone) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(a), Ok(())) => Err(a),
            (Ok(()), Err(b)) => Err(b),
            (Err(a), Err(b)) => Err(format!("{a}; {b}")),
        }
    }

    fn inst(&self, handle: &str) -> Result<Inst, String> {
        self.api.find(handle)?.ok_or_else(|| format!("no EC2 instance tagged {TAG_KEY}={handle}"))
    }

    fn with_end_reason(&self, handle: &str, what: String) -> String {
        match self.api.end_reason(handle) {
            Ok(Some(r)) => format!("{what}; AWS reports {r}"),
            Ok(None) => format!("{what}; describe-instances found no instance at all"),
            Err(e) => format!("{what}; end reason unreadable: {e}"),
        }
    }

    /// A launch that returned an id has not launched until a live instance carries its tag; one
    /// AWS ended at once (spot reclaim, capacity) is reported with AWS's reason so the ladder can move on.
    fn confirm_launched(&self, id: &str, handle: &str, instance_type: &str) -> Result<(), String> {
        for i in 0..LAUNCH_CONFIRM_TRIES {
            if self.api.find(handle)?.is_some() {
                return Ok(());
            }
            if i + 1 < LAUNCH_CONFIRM_TRIES {
                std::thread::sleep(self.confirm_poll);
            }
        }
        Err(self.with_end_reason(handle, format!("RunInstances returned {id} for {instance_type} but no live instance is tagged {TAG_KEY}={handle}")))
    }

    fn script(&self, handle: &str, script: &str) -> Result<(i32, String), String> {
        let i = self.inst(handle)?;
        let mut last = String::new();
        for n in 0..SSM_REGISTER_TRIES {
            match self.api.ssm(&i.id, script) {
                Err(e) if e.contains("InvalidInstanceId") => last = e,
                other => return other,
            }
            if n + 1 < SSM_REGISTER_TRIES {
                std::thread::sleep(self.confirm_poll);
            }
        }
        Err(format!("{} never registered with SSM after {SSM_REGISTER_TRIES} tries: {last}", i.id))
    }
}

/// Attempts at `tailscale up` before the instance gives up; each waits its attempt number times
/// [`TAILSCALE_BACKOFF_SECS`] after a failure. One failed `tailscale up` at boot left two round
/// VMs logged out until round-vm destroyed them (2026-10-30, sp-lnqksp).
pub const TAILSCALE_UP_TRIES: u32 = 10;
pub const TAILSCALE_BACKOFF_SECS: u32 = 5;
/// Seconds to wait for tailscaled to be active before the first `tailscale up`.
pub const TAILSCALED_READY_SECS: u32 = 60;

/// Instance user-data: first schedule the power-off that ends the instance at `lifetime` (it
/// launches with instance-initiated shutdown behaviour terminate), then wait for tailscaled and
/// join the tailnet as `hostname`, ephemeral and tagged, retrying with backoff until logged in.
/// The key is never echoed.
pub fn user_data(auth_key: &str, hostname: &str, lifetime: Duration) -> String {
    format!(
        "#!/bin/bash\nset +x\n\
shutdown -P +{mins}\n\
for _w in $(seq 1 {ready}); do systemctl is-active --quiet tailscaled && break; sleep 1; done\n\
for _i in $(seq 1 {tries}); do\n\
  tailscale up --auth-key={key} --hostname={host} --advertise-tags=tag:round-vm --accept-dns=false --timeout=60s && break\n\
  echo \"round-vm: tailscale up attempt $_i of {tries} failed\" >&2\n\
  sleep $((_i * {backoff}))\n\
done\n\
tailscale status >/dev/null 2>&1 || echo \"round-vm: tailscale never logged in after {tries} attempts\" >&2\n",
        mins = lifetime.saturating_sub(SHUTDOWN_MARGIN).as_secs() / 60,
        ready = TAILSCALED_READY_SECS,
        tries = TAILSCALE_UP_TRIES,
        backoff = TAILSCALE_BACKOFF_SECS,
        key = sh_quote(auth_key),
        host = sh_quote(hostname)
    )
}

pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn counter() -> u32 {
    static N: AtomicU32 = AtomicU32::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

impl<A: Ec2Api> Provider for Ec2<A> {
    fn next_id(&self) -> Result<String, String> {
        Ok(format!("{HANDLE_PREFIX}{:x}-{:x}-{:x}", now(), std::process::id(), counter()))
    }

    fn clone_to(&self, vmid: &str, name: &str) -> Result<(), String> {
        if self.api.find(vmid)?.is_some() {
            return Err(format!("EC2 instance {vmid} already exists"));
        }
        let ami = self.image()?;
        let (chosen, _) = first_accepted(&self.instance_types, |t| {
            let id = self.api.run(&ami, t, vmid, name, &user_data(&self.tailscale_key, name, self.max_lifetime))?;
            self.confirm_launched(&id, vmid, t)
        })?;
        eprintln!("round-vm: EC2 instance type {chosen} for {vmid}");
        Ok(())
    }

    fn image_pending(&self) -> Result<Option<String>, String> {
        self.pending_recipe()
    }

    fn instance_type(&self, vmid: &str) -> Option<String> {
        self.api.find(vmid).ok().flatten().map(|i| i.instance_type).filter(|t| !t.is_empty())
    }

    fn start(&self, vmid: &str) -> Result<(), String> {
        self.inst(vmid).map(|_| ()).map_err(|e| self.with_end_reason(vmid, e))
    }

    fn guest_addr(&self, vmid: &str, _iface: &str) -> Result<Option<String>, String> {
        let i = self.inst(vmid)?;
        if !i.running {
            return Ok(None);
        }
        self.api.tailnet_addr(&i.name)
    }

    fn guest_exec(&self, vmid: &str, argv: &[&str]) -> Result<i32, String> {
        let cmd: Vec<String> = argv.iter().map(|a| sh_quote(a)).collect();
        self.script(vmid, &cmd.join(" ")).map(|(rc, _)| rc)
    }

    fn guest_file_write(&self, vmid: &str, path: &str, content: &str) -> Result<(), String> {
        let (rc, out) = self.script(vmid, &format!("printf %s {} > {}", sh_quote(content), sh_quote(path)))?;
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("writing {path} exited {rc}: {}", out.trim()))
        }
    }

    fn alive(&self, vmid: &str) -> Result<bool, String> {
        Ok(self.api.find(vmid)?.map(|i| i.running).unwrap_or(false))
    }

    fn stop(&self, _vmid: &str) -> Result<(), String> {
        Ok(())
    }

    fn destroy(&self, vmid: &str) -> Result<(), String> {
        let Some(i) = self.api.find(vmid)? else { return Ok(()) };
        if i.name != vm_name(vmid) {
            return Err(format!("refusing to terminate EC2 instance {}: it is named {:?}, not {:?}", i.id, i.name, vm_name(vmid)));
        }
        self.api.terminate(&i.id)
    }

    fn tags_of(&self, vmid: &str) -> Result<Vec<String>, String> {
        Ok(self.api.find(vmid)?.map(|_| vec![crate::provider::OWNER_TAG.to_string()]).unwrap_or_default())
    }

    fn name_of(&self, vmid: &str) -> Result<Option<String>, String> {
        Ok(self.api.find(vmid)?.map(|i| i.name))
    }

    fn shutdown(&self, _vmid: &str) -> Result<(), String> {
        Err("EC2 instances are not templates".into())
    }

    fn make_template(&self, _vmid: &str) -> Result<(), String> {
        Err("EC2 instances are not templates".into())
    }

    fn is_template(&self, _vmid: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn stale(&self) -> Vec<String> {
        let t = now();
        match self.api.list_tagged() {
            Ok(v) => v
                .into_iter()
                .filter(|i| i.launched_at + self.run_deadline.as_secs() < t)
                .map(|i| i.handle)
                .collect(),
            Err(e) => {
                eprintln!("round-vm: EC2 leak reaper cannot list tagged instances: {e}");
                Vec::new()
            }
        }
    }

    fn tagged(&self) -> Vec<(String, u64)> {
        match self.api.list_tagged() {
            Ok(v) => v.into_iter().map(|i| (i.handle, i.launched_at)).collect(),
            Err(e) => {
                eprintln!("round-vm: EC2 reconciler cannot list tagged instances: {e}");
                Vec::new()
            }
        }
    }

    fn diagnose(&self, vmid: &str) -> String {
        match self.script(vmid, "tailscale status 2>&1 | head -20; systemctl show tailscaled -p ActiveState,SubState,Result,ExecMainStatus,ExecMainExitTimestamp 2>&1; tail -n 20 /var/log/cloud-init-output.log 2>&1") {
            Ok((rc, out)) => format!("SSM diagnosis (exit {rc}): {}", out.trim()),
            Err(e) => match self.api.end_reason(vmid) {
                Ok(Some(r)) => format!("SSM diagnosis failed: {e}; AWS reports {r}"),
                _ => format!("SSM diagnosis failed: {e}"),
            },
        }
    }
}

/// The real API: the `aws` CLI under a named profile, and `tailscale status --json`.
pub struct AwsCli {
    pub profile: String,
    pub region: String,
    pub subnet: String,
    pub security_group: String,
    pub instance_profile: String,
    pub spot_first: bool,
    pub scratch: std::path::PathBuf,
}

impl AwsCli {
    pub fn new(cfg: &Ec2Config, scratch: std::path::PathBuf) -> AwsCli {
        AwsCli {
            profile: cfg.profile.clone(),
            region: cfg.region.clone(),
            subnet: cfg.subnet.clone(),
            security_group: cfg.security_group.clone(),
            instance_profile: cfg.instance_profile.clone(),
            spot_first: cfg.spot_first,
            scratch,
        }
    }

    fn base(&self) -> Vec<String> {
        ["--profile", &self.profile, "--region", &self.region].iter().map(|s| s.to_string()).collect()
    }

    fn aws(&self, args: Vec<String>) -> Result<String, String> {
        retry_throttled(&THROTTLE_BACKOFF, &mut std::thread::sleep, || self.aws_once(args.clone()))
    }

    fn aws_once(&self, args: Vec<String>) -> Result<String, String> {
        let mut argv = self.base();
        argv.extend(args);
        let out = crate::procs::command("aws").args(&argv).counted().output().map_err(|e| format!("aws: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(format!("aws {}: {}", argv.get(4).map(String::as_str).unwrap_or(""), String::from_utf8_lossy(&out.stderr).trim()))
        }
    }

    pub fn run_args(&self, ami: &str, instance_type: &str, handle: &str, name: &str, user_data_file: &str, spot: bool) -> Vec<String> {
        let (ok, ov) = AMI_OWNER_TAG;
        let mut a: Vec<String> = vec![
            "ec2".into(), "run-instances".into(),
            "--image-id".into(), ami.to_string(),
            "--instance-type".into(), instance_type.to_string(),
            "--subnet-id".into(), self.subnet.clone(),
            "--count".into(), "1".into(),
            "--instance-initiated-shutdown-behavior".into(), "terminate".into(),
            "--user-data".into(), format!("file://{user_data_file}"),
            // gp3 named outright: AWS refuses Throughput/Iops on a mapping whose type it
            // would otherwise take as "standard". 500 MiB/s keeps the volume itself from
            // capping the initialization rate.
            "--block-device-mappings".into(),
            format!("DeviceName={ROOT_DEVICE},Ebs={{VolumeType=gp3,Iops=6000,Throughput=500}}"),
            "--tag-specifications".into(),
            format!("ResourceType=instance,Tags=[{{Key={ok},Value={ov}}},{{Key={TAG_KEY},Value={handle}}},{{Key=Name,Value={name}}}]"),
            format!("ResourceType=volume,Tags=[{{Key={ok},Value={ov}}}]"),
            "--query".into(), "Instances[0].InstanceId".into(),
            "--output".into(), "text".into(),
        ];
        if spot {
            a.extend(["--instance-market-options".into(), "MarketType=spot,SpotOptions={SpotInstanceType=one-time,InstanceInterruptionBehavior=terminate}".into()]);
        }
        if !self.security_group.is_empty() {
            a.extend(["--security-group-ids".into(), self.security_group.clone()]);
        }
        if !self.instance_profile.is_empty() {
            a.extend(["--iam-instance-profile".into(), format!("Name={}", self.instance_profile)]);
        }
        a
    }

    fn dry_flag(&self, mut a: Vec<String>, dry: bool) -> Vec<String> {
        if dry {
            a.push("--dry-run".into());
        }
        a
    }

    fn launch(&self, ami: &str, instance_type: &str, handle: &str, name: &str, user_data: &str, dry: bool) -> Result<String, String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(&self.scratch).map_err(|e| format!("{}: {e}", self.scratch.display()))?;
        let file = self.scratch.join(format!("user-data.{handle}"));
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        f.write_all(user_data.as_bytes()).map_err(|e| e.to_string())?;
        let path = file.to_string_lossy();
        let once = |spot: bool| self.aws_once(self.dry_flag(self.run_args(ami, instance_type, handle, name, &path, spot), dry));
        let r = retry_throttled(&THROTTLE_BACKOFF, &mut std::thread::sleep, || {
            if self.spot_first {
                once(true).or_else(|spot_err| {
                    eprintln!("round-vm: spot launch refused ({spot_err}); falling back to on-demand");
                    once(false)
                })
            } else {
                once(false)
            }
        });
        let _ = std::fs::remove_file(&file);
        r.map(|s| s.trim().to_string())
    }

    fn describe(&self, handle: Option<&str>) -> Result<Vec<Inst>, String> {
        let tag = match handle {
            Some(h) => format!("Name=tag:{TAG_KEY},Values={h}"),
            None => format!("Name=tag-key,Values={TAG_KEY}"),
        };
        let out = self.aws(vec![
            "ec2".into(), "describe-instances".into(),
            "--filters".into(), tag,
            "Name=instance-state-name,Values=pending,running,stopping,stopped,shutting-down".into(),
            "--output".into(), "json".into(),
        ])?;
        parse_instances(&out)
    }
}

/// A dry-run RunInstances succeeds by failing with `DryRunOperation`; any other error, or an
/// instance actually launched, is a fault.
pub fn dry_run_verdict(r: Result<String, String>) -> Result<(), String> {
    match r {
        Err(e) if e.contains("DryRunOperation") => Ok(()),
        Err(e) => Err(e),
        Ok(id) => Err(format!("--dry-run launched instance {id}")),
    }
}

impl Ec2Api for AwsCli {
    fn images(&self) -> Result<Vec<Image>, String> {
        let out = self.aws(vec![
            "ec2".into(), "describe-images".into(), "--owners".into(), "self".into(),
            "--filters".into(),
            format!("Name=tag:{},Values={}", AMI_OWNER_TAG.0, AMI_OWNER_TAG.1),
            "Name=state,Values=available".into(),
            "--output".into(), "json".into(),
        ])?;
        parse_images(&out)
    }

    fn image_stores(&self) -> Result<Vec<ImageStore>, String> {
        let out = self.aws(vec![
            "ec2".into(), "describe-images".into(), "--owners".into(), "self".into(),
            "--filters".into(), format!("Name=tag:{},Values={}", AMI_OWNER_TAG.0, AMI_OWNER_TAG.1),
            "--output".into(), "json".into(),
        ])?;
        parse_image_stores(&out)
    }

    fn images_in_use(&self) -> Result<Vec<String>, String> {
        let out = self.aws(vec![
            "ec2".into(), "describe-instances".into(),
            "--filters".into(), "Name=instance-state-name,Values=pending,running,stopping,stopped,shutting-down".into(),
            "--query".into(), "Reservations[].Instances[].ImageId".into(), "--output".into(), "json".into(),
        ])?;
        serde_json::from_str::<Vec<String>>(&out).map_err(|e| format!("describe-instances: {e}"))
    }

    fn deregister_image(&self, id: &str) -> Result<(), String> {
        self.aws(vec!["ec2".into(), "deregister-image".into(), "--image-id".into(), id.into()]).map(|_| ())
    }

    fn delete_snapshot(&self, id: &str) -> Result<(), String> {
        self.aws(vec!["ec2".into(), "delete-snapshot".into(), "--snapshot-id".into(), id.into()]).map(|_| ())
    }

    fn run(&self, ami: &str, instance_type: &str, handle: &str, name: &str, user_data: &str) -> Result<String, String> {
        self.launch(ami, instance_type, handle, name, user_data, false)
    }

    fn run_dry(&self, ami: &str, instance_type: &str, handle: &str, name: &str, user_data: &str) -> Result<(), String> {
        dry_run_verdict(self.launch(ami, instance_type, handle, name, user_data, true))
    }

    fn find(&self, handle: &str) -> Result<Option<Inst>, String> {
        Ok(self.describe(Some(handle))?.into_iter().find(|i| i.handle == handle))
    }

    fn list_tagged(&self) -> Result<Vec<Inst>, String> {
        self.describe(None)
    }

    fn end_reason(&self, handle: &str) -> Result<Option<String>, String> {
        let out = self.aws(vec![
            "ec2".into(), "describe-instances".into(),
            "--filters".into(), format!("Name=tag:{TAG_KEY},Values={handle}"),
            "--output".into(), "json".into(),
        ])?;
        Ok(parse_end_reason(&out))
    }

    fn terminate(&self, id: &str) -> Result<(), String> {
        self.aws(vec!["ec2".into(), "terminate-instances".into(), "--instance-ids".into(), id.into()]).map(|_| ())
    }

    fn ssm(&self, id: &str, script: &str) -> Result<(i32, String), String> {
        let params = serde_json::json!({"commands": [script]}).to_string();
        let cmd = self
            .aws(vec![
                "ssm".into(), "send-command".into(), "--instance-ids".into(), id.into(),
                "--document-name".into(), "AWS-RunShellScript".into(),
                "--parameters".into(), params,
                "--query".into(), "Command.CommandId".into(), "--output".into(), "text".into(),
            ])?
            .trim()
            .to_string();
        // batch-job: SSM diagnose command polled until its own deadline
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let out = self.aws(vec![
                "ssm".into(), "get-command-invocation".into(), "--command-id".into(), cmd.clone(),
                "--instance-id".into(), id.into(), "--output".into(), "json".into(),
            ]);
            if let Ok(out) = out {
                let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
                match v.get("Status").and_then(Value::as_str) {
                    Some("Pending" | "InProgress" | "Delayed") | None => {}
                    Some(_) => {
                        let rc = v.get("ResponseCode").and_then(Value::as_i64).unwrap_or(-1) as i32;
                        let text = v.get("StandardOutputContent").and_then(Value::as_str).unwrap_or("");
                        let err = v.get("StandardErrorContent").and_then(Value::as_str).unwrap_or("");
                        return Ok((rc, format!("{text}{err}")));
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!("SSM command {cmd} on {id} timed out"));
            }
        }
    }

    fn tailnet_addr(&self, hostname: &str) -> Result<Option<String>, String> {
        let out = crate::procs::command("tailscale").args(["status", "--json"]).counted().output().map_err(|e| format!("tailscale: {e}"))?;
        if !out.status.success() {
            return Err(format!("tailscale status: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        peer_addr(&String::from_utf8_lossy(&out.stdout), hostname)
    }
}

/// The IPv4 of the online peer `hostname` in `tailscale status --json`.
pub fn peer_addr(json: &str, hostname: &str) -> Result<Option<String>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("tailscale status: {e}"))?;
    let Some(peers) = v.get("Peer").and_then(Value::as_object) else { return Ok(None) };
    Ok(peers
        .values()
        .filter(|p| p.get("HostName").and_then(Value::as_str) == Some(hostname) && p.get("Online").and_then(Value::as_bool) == Some(true))
        .find_map(|p| {
            p.get("TailscaleIPs")
                .and_then(Value::as_array)
                .and_then(|ips| ips.iter().filter_map(Value::as_str).find(|ip| !ip.contains(':')))
                .map(String::from)
        }))
}

pub fn parse_image_stores(json: &str) -> Result<Vec<ImageStore>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("describe-images: {e}"))?;
    let raw = v.get("Images").and_then(Value::as_array).cloned().unwrap_or_default();
    let images = parse_images(&serde_json::json!({ "Images": raw }).to_string())?;
    Ok(raw
        .iter()
        .filter(|i| i.get("ImageId").and_then(Value::as_str).is_some_and(|id| !id.is_empty()))
        .zip(images)
        .map(|(i, image)| {
            let ebs: Vec<&Value> = i.get("BlockDeviceMappings").and_then(Value::as_array).into_iter().flatten().filter_map(|m| m.get("Ebs")).collect();
            ImageStore {
                image,
                name: i.get("Name").and_then(Value::as_str).unwrap_or("").to_string(),
                snapshots: ebs.iter().filter_map(|e| e.get("SnapshotId").and_then(Value::as_str)).map(String::from).collect(),
                gib: ebs.iter().filter_map(|e| e.get("VolumeSize").and_then(Value::as_u64)).sum(),
            }
        })
        .collect())
}

pub fn parse_images(json: &str) -> Result<Vec<Image>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("describe-images: {e}"))?;
    Ok(v.get("Images")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|i| Image {
            id: i.get("ImageId").and_then(Value::as_str).unwrap_or("").to_string(),
            created: i.get("CreationDate").and_then(Value::as_str).unwrap_or("").to_string(),
            recipe_sha: i
                .get("Tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|t| t.get("Key").and_then(Value::as_str) == Some(AMI_RECIPE_TAG))
                .and_then(|t| t.get("Value").and_then(Value::as_str))
                .unwrap_or("")
                .to_string(),
        })
        .filter(|i| !i.id.is_empty())
        .collect())
}

/// "State: Code (Message); transition: reason" for the first tagged instance in `describe-instances` output.
pub fn parse_end_reason(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    let i = v.get("Reservations")?.as_array()?.iter().flat_map(|r| r.get("Instances").and_then(Value::as_array).into_iter().flatten()).next()?;
    let state = i.pointer("/State/Name").and_then(Value::as_str).unwrap_or("unknown");
    let code = i.pointer("/StateReason/Code").and_then(Value::as_str).unwrap_or("none");
    let msg = i.pointer("/StateReason/Message").and_then(Value::as_str).unwrap_or("");
    let transition = i.get("StateTransitionReason").and_then(Value::as_str).unwrap_or("");
    Some(format!("state {state}, reason {code} ({msg}), transition {transition:?}"))
}

pub fn parse_instances(json: &str) -> Result<Vec<Inst>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("describe-instances: {e}"))?;
    let mut out = Vec::new();
    for r in v.get("Reservations").and_then(Value::as_array).into_iter().flatten() {
        for i in r.get("Instances").and_then(Value::as_array).into_iter().flatten() {
            let tag = |k: &str| {
                i.get("Tags")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|t| t.get("Key").and_then(Value::as_str) == Some(k))
                    .and_then(|t| t.get("Value").and_then(Value::as_str))
                    .map(String::from)
            };
            let Some(handle) = tag(TAG_KEY) else { continue };
            let state = i.pointer("/State/Name").and_then(Value::as_str).unwrap_or("");
            if state == "terminated" {
                continue;
            }
            out.push(Inst {
                id: i.get("InstanceId").and_then(Value::as_str).unwrap_or("").to_string(),
                handle,
                name: tag("Name").unwrap_or_default(),
                running: state == "running",
                launched_at: i.get("LaunchTime").and_then(Value::as_str).and_then(parse_iso).unwrap_or(0),
                instance_type: i.get("InstanceType").and_then(Value::as_str).unwrap_or("").to_string(),
            });
        }
    }
    Ok(out)
}

/// Seconds since the epoch of `YYYY-MM-DDTHH:MM:SS[.fff](Z|+00:00)`.
pub fn parse_iso(s: &str) -> Option<u64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|p| p.get(..2).and_then(|x| x.parse::<i64>().ok()));
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + hh * 3600 + mm * 60 + ss).ok()
}

#[cfg(test)]
mod tests {
    #[test_id(tymwl93)]
    #[test]
    fn a_request_limit_is_retried_with_backoff_then_named_when_it_persists() {
        let err = "aws run-instances: An error occurred (RequestLimitExceeded) when calling the RunInstances operation";
        let delays = [Duration::from_secs(2), Duration::from_secs(5)];
        let (mut slept, mut calls) = (Vec::new(), 0);
        let r: Result<(), String> = super::retry_throttled(&delays, &mut |d| slept.push(d), || { calls += 1; Err(err.to_string()) });
        assert_eq!((calls, slept), (3, delays.to_vec()));
        let e = r.unwrap_err();
        assert!(e.contains("RequestLimitExceeded") && e.contains("after 2 retries"), "{e}");
    }

    #[test_id(tpbymhz)]
    #[test]
    fn a_request_limit_that_clears_launches_and_other_errors_are_not_retried() {
        let mut n = 0;
        let ok = super::retry_throttled(&[Duration::ZERO; 3], &mut |_| {}, || { n += 1; if n < 3 { Err("Throttling: Rate exceeded".to_string()) } else { Ok(n) } });
        assert_eq!(ok, Ok(3));
        let mut calls = 0;
        let r: Result<(), String> = super::retry_throttled(&[Duration::ZERO; 3], &mut |_| {}, || { calls += 1; Err("UnauthorizedOperation".to_string()) });
        assert_eq!((calls, r.is_err()), (1, true));
    }

    #[test_id(tawrb0h)]
    #[test]
    fn a_request_limit_is_not_a_capacity_refusal_so_no_smaller_type_is_tried() {
        assert_eq!(super::throttle_code("(RequestLimitExceeded)"), Some("RequestLimitExceeded"));
        assert!(!super::refused_for_capacity("RequestLimitExceeded"));
        let mut tried = 0;
        let r = super::first_accepted(&["a".to_string(), "b".to_string()], |_| { tried += 1; Err::<(), _>("RequestLimitExceeded".to_string()) });
        assert_eq!((tried, r.is_err()), (1, true));
    }

    use super::*;

    #[test_id(th4mzt4)]
    #[test]
    fn iso_times_parse_to_epoch_seconds() {
        assert_eq!(parse_iso("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_iso("2026-10-10T01:02:03.000Z"), Some(1791594123));
        assert_eq!(parse_iso("garbage"), None);
    }

    #[test_id(tjqqvau)]
    #[test]
    fn end_reason_names_a_spot_interruption_and_a_shutdown() {
        let spot = r#"{"Reservations":[{"Instances":[{"State":{"Name":"terminated"},"StateReason":{"Code":"Server.SpotInstanceTermination","Message":"Server.SpotInstanceTermination: Spot instance termination"},"StateTransitionReason":"Server.SpotInstanceTermination: x"}]}]}"#;
        let r = parse_end_reason(spot).unwrap();
        assert!(r.contains("terminated") && r.contains("Server.SpotInstanceTermination"), "{r}");
        let user = r#"{"Reservations":[{"Instances":[{"State":{"Name":"terminated"},"StateReason":{"Code":"Client.UserInitiatedShutdown"},"StateTransitionReason":"User initiated"}]}]}"#;
        assert!(parse_end_reason(user).unwrap().contains("Client.UserInitiatedShutdown"));
        assert!(parse_end_reason(r#"{"Reservations":[]}"#).is_none());
    }

    #[test_id(tih8hqh)]
    #[test]
    fn describe_output_keeps_tagged_live_instances_only() {
        let json = r#"{"Reservations":[{"Instances":[
          {"InstanceId":"i-1","State":{"Name":"running"},"LaunchTime":"2026-10-10T01:02:03+00:00","Tags":[{"Key":"spira-round-vm","Value":"ec2-a"},{"Key":"Name","Value":"round-ec2-a"}]},
          {"InstanceId":"i-2","State":{"Name":"running"},"Tags":[{"Key":"Name","Value":"someone-elses"}]},
          {"InstanceId":"i-3","State":{"Name":"terminated"},"Tags":[{"Key":"spira-round-vm","Value":"ec2-b"}]}]}]}"#;
        let v = parse_instances(json).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].id.as_str(), v[0].handle.as_str(), v[0].name.as_str(), v[0].running), ("i-1", "ec2-a", "round-ec2-a", true));
    }

    #[test_id(txdi5w4)]
    #[test]
    fn tailnet_peer_is_found_by_hostname_only_when_online() {
        let json = r#"{"Peer":{"k1":{"HostName":"round-ec2-a","Online":true,"TailscaleIPs":["100.64.0.9","fd7a::9"]},
                                "k2":{"HostName":"round-ec2-b","Online":false,"TailscaleIPs":["100.64.0.10"]}}}"#;
        assert_eq!(peer_addr(json, "round-ec2-a").unwrap().as_deref(), Some("100.64.0.9"));
        assert_eq!(peer_addr(json, "round-ec2-b").unwrap(), None);
        assert_eq!(peer_addr(json, "round-ec2-c").unwrap(), None);
    }

    #[test_id(t9regjq)]
    #[test]
    fn the_defaults_are_a_c7i_spot_first_and_the_market_key_turns_spot_off() {
        let none = Ec2Config::from_lookup(&|_| None);
        assert_eq!(none.instance_types, ["c7i.8xlarge"]);
        assert!(none.spot_first);
        let od = Ec2Config::from_lookup(&|k| (k == "SPIRA_ROUND_VM_EC2_MARKET").then(|| "on-demand".to_string()));
        assert!(!od.spot_first);
    }

    #[test_id(t9l9zc0)]
    #[test]
    fn missing_names_each_gap_and_a_configured_provider_starts() {
        let d = TempDir::new();
        let good = config(&d);
        assert!(good.missing().is_empty());
        for (name, clear) in [
            ("EC2_PROFILE", (|c: &mut Ec2Config| c.profile.clear()) as fn(&mut Ec2Config)),
            ("EC2_REGION", |c| c.region.clear()),
            ("EC2_AMI", |c| c.ami.clear()),
            ("EC2_SUBNET", |c| c.subnet.clear()),
            ("EC2_TAILSCALE_KEY_FILE", |c| c.tailscale_key_file.clear()),
            ("EC2_HOST_ADDR", |c| c.host_addr.clear()),
            ("EC2_MAX_LIFETIME_SECS", |c| c.max_lifetime = Duration::ZERO),
        ] {
            let mut c = config(&d);
            clear(&mut c);
            let m = c.missing();
            assert_eq!(m.len(), 1, "{name}: {m:?}");
            assert!(m[0].contains(name), "{name}: {m:?}");
        }
        assert!(Ec2::new(FakeEc2::default(), &good).is_ok());
    }

    #[test_id(teg3oo7)]
    #[test]
    fn user_data_quotes_the_key_and_joins_as_the_instance_name() {
        let u = user_data("tskey-a'b", "round-ec2-a", LIFETIME);
        assert!(u.contains("--auth-key='tskey-a'\\''b'") && u.contains("--hostname='round-ec2-a'") && u.contains("tag:round-vm"), "{u}");
    }

    #[test_id(ta3r5td)]
    #[test]
    fn user_data_waits_for_tailscaled_and_retries_tailscale_up_without_echoing_the_key() {
        let u = user_data("tskey-secret", "round-ec2-a", LIFETIME);
        assert!(u.starts_with("#!/bin/bash\nset +x\n"), "{u}");
        assert!(u.contains("systemctl is-active --quiet tailscaled"), "waits for tailscaled: {u}");
        assert!(u.contains(&format!("for _i in $(seq 1 {TAILSCALE_UP_TRIES}); do")) && u.contains("&& break"), "retries: {u}");
        assert_eq!(u.matches("tskey-secret").count(), 1, "the key appears once, in the tailscale up argv: {u}");
        assert!(!u.contains("echo") || u.lines().filter(|l| l.contains("echo")).all(|l| !l.contains("tskey")), "{u}");
    }

    const LIFETIME: Duration = Duration::from_secs(4 * 3600);

    #[test_id(t0tgxcq)]
    #[test]
    fn a_launched_instance_powers_itself_off_at_the_configured_lifetime_and_terminates() {
        let d = TempDir::new();
        let key = d.path().join("ts.key");
        std::fs::write(&key, "tskey-auth-abc\n").unwrap();
        let cfg = Ec2Config::from_lookup(&|k| {
            let v = match k {
                MAX_LIFETIME_KEY => "10830",
                "SPIRA_ROUND_VM_EC2_TAILSCALE_KEY_FILE" => key.to_str().unwrap(),
                "SPIRA_ROUND_VM_EC2_PROFILE" | "SPIRA_ROUND_VM_EC2_REGION" | "SPIRA_ROUND_VM_EC2_SUBNET" | "SPIRA_ROUND_VM_EC2_HOST_ADDR" => "x",
                "SPIRA_ROUND_VM_EC2_AMI" => "ami-1",
                _ => return None,
            };
            Some(v.to_string())
        });
        let fake = FakeEc2::default();
        Ec2::new(fake.clone(), &cfg).unwrap().clone_to("h1", "n1").unwrap();
        let u = fake.user_data()[0].clone();
        let first = u.lines().nth(2).unwrap_or_default();
        assert_eq!(first, "shutdown -P +170", "10830 s less the boot margin, in whole minutes rounded down, before anything that can hang: {u}");
        let none = Ec2Config::from_lookup(&|_| None);
        assert!(none.missing().iter().any(|m| m.contains(MAX_LIFETIME_KEY)), "no instance launches without a lifetime");
    }

    use crate::provider::{destroy_verified, provision, DestroyError, ProvisionSpec, Timing};
    use crate::testutil::{FakeEc2, TempDir};

    const T: Timing = Timing { boot_tries: 2, poll: Duration::ZERO, gone_tries: 2 };

    fn config(d: &TempDir) -> Ec2Config {
        let key = d.path().join("ts.key");
        std::fs::write(&key, "tskey-auth-abc\n").unwrap();
        Ec2Config {
            profile: "p".into(), region: "r".into(), ami: "ami-1".into(), instance_types: vec!["c7i.8xlarge".into()], subnet: "subnet-1".into(),
            security_group: String::new(), instance_profile: String::new(), spot_first: true, tailscale_key_file: key.to_string_lossy().into(),
            run_deadline: Duration::from_secs(7200), host_addr: "100.64.0.1".into(), recipe_sha: "sha-now".into(), candidate_recipe: None, max_lifetime: LIFETIME,
        }
    }

    fn spec() -> ProvisionSpec<'static> {
        ProvisionSpec { iface: "ens18", ssh_user: "root", pubkey: "ssh-ed25519 AAAA host", timing: T }
    }

    #[test_id(t0rywj6)]
    #[test]
    fn dry_run_succeeds_only_on_dryrunoperation() {
        let ok = "aws ec2: An error occurred (DryRunOperation) when calling the RunInstances operation: Request would have succeeded, but DryRun flag is set.";
        assert_eq!(dry_run_verdict(Err(ok.into())), Ok(()));
        let denied = "aws ec2: An error occurred (UnauthorizedOperation) when calling the RunInstances operation: not authorized";
        assert_eq!(dry_run_verdict(Err(denied.into())).unwrap_err(), denied);
        assert!(dry_run_verdict(Ok("i-1".into())).unwrap_err().contains("launched instance i-1"));
    }

    #[test_id(t69jjrs)]
    #[test]
    fn ssm_retries_invalid_instance_id_until_registered_then_gives_up() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        p.clone_to("h1", "n1").unwrap();
        fake.ssm_unregistered_for(5);
        assert_eq!(p.guest_exec("h1", &["true"]).unwrap(), 0);
        fake.ssm_unregistered_for(SSM_REGISTER_TRIES + 1);
        let e = p.guest_exec("h1", &["true"]).unwrap_err();
        assert!(e.contains("never registered with SSM") && e.contains("InvalidInstanceId"), "{e}");
    }

    #[test_id(tiv2ymy)]
    #[test]
    fn probe_dry_launches_nothing_and_names_the_failing_step() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        p.probe_dry().unwrap();
        assert!(fake.ids().is_empty());
        fake.fail_run();
        assert!(p.probe_dry().unwrap_err().contains("dry-run launch: fake run-instances refused"));
    }

    #[test_id(twj1dmg)]
    #[test]
    fn probe_launches_runs_true_terminates_and_confirms_gone() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        p.probe(2, Duration::ZERO).unwrap();
        assert_eq!(fake.scripts(), ["'true'"]);
        assert!(fake.ids().is_empty(), "{:?}", fake.ids());
        fake.fail_run();
        assert!(p.probe(2, Duration::ZERO).unwrap_err().starts_with("launch: "));
    }

    #[test_id(tf3m0w4)]
    #[test]
    fn provision_run_and_verified_destroy() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        let vm = provision(&p, &spec(), &mut |_| {}).unwrap();
        assert!(is_ec2_handle(&vm.handle) && vm.addr.starts_with("100.64.0."), "{vm:?}");
        assert_eq!(p.name_of(&vm.handle).unwrap(), Some(vm_name(&vm.handle)));
        let scripts = fake.scripts().join("\n");
        assert!(scripts.contains(&format!("{}/.ssh/authorized_keys", system_paths::ROOT_HOME)) && scripts.contains("ssh-ed25519 AAAA host"), "{scripts}");
        assert!(fake.user_data()[0].contains("--auth-key='tskey-auth-abc'"), "the tailscale key reaches the instance in user-data");
        destroy_verified(&p, &vm.handle, T).unwrap();
        assert!(fake.ids().is_empty(), "terminated: {:?}", fake.ids());
        destroy_verified(&p, &vm.handle, T).unwrap();
    }

    #[test_id(tdyauw2)]
    #[test]
    fn an_instance_that_never_reaches_the_tailnet_is_diagnosed_then_destroyed() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        fake.never_joins_tailnet();
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        let e = provision(&p, &spec(), &mut |_| {}).unwrap_err();
        assert!(e.reason.contains("did not come up") && e.reason.contains("SSM diagnosis") && e.reason.contains("diagnostic output"), "{}", e.reason);
        assert!(fake.scripts().iter().any(|s| s.contains("tailscale status")));
        assert!(fake.scripts().iter().any(|s| s.contains("systemctl show tailscaled")), "unit state comes from systemd, not a log");
        assert!(!fake.scripts().iter().any(|s| s.contains("journalctl")), "nothing reads the journal");
        assert!(fake.ids().is_empty(), "leaked {:?}", fake.ids());
        assert!(e.doomed.is_none());
    }

    #[test_id(ta49xyt)]
    #[test]
    fn destroy_of_a_wrongly_named_instance_is_refused() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        fake.plant("i-9", Some("ec2-x"), "somebody-elses", 0);
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        let e = destroy_verified(&p, "ec2-x", T).unwrap_err();
        assert!(matches!(e, DestroyError::NotOurs(_)), "{e:?}");
        assert!(p.destroy("ec2-x").unwrap_err().contains("refusing"));
        assert_eq!(fake.ids(), ["i-9"]);
    }

    #[test_id(tvlzode)]
    #[test]
    fn an_untagged_instance_cannot_be_addressed_by_any_handle() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        fake.plant("i-7", None, "round-ec2-y", 0);
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        assert_eq!(p.name_of("ec2-y").unwrap(), None);
        destroy_verified(&p, "ec2-y", T).unwrap();
        assert_eq!(fake.ids(), ["i-7"]);
    }

    #[test_id(t866xz3)]
    #[test]
    fn the_reaper_names_stale_tagged_instances_and_never_an_untagged_one() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        fake.plant("i-old", Some("ec2-old"), "round-ec2-old", 1);
        fake.plant("i-untagged", None, "round-ec2-untagged", 1);
        fake.plant("i-new", Some("ec2-new"), "round-ec2-new", crate::schema::now());
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        assert_eq!(p.stale(), ["ec2-old"]);
    }

    fn image(id: &str, sha: &str, created: &str) -> Image {
        Image { id: id.into(), recipe_sha: sha.into(), created: created.into() }
    }

    #[test_id(t1rh9vd)]
    #[test]
    fn auto_selects_the_newest_image_when_its_recipe_matches() {
        let imgs = [image("ami-old", "sha-old", "2026-10-01T00:00:00.000Z"), image("ami-new", "sha-now", "2026-10-09T00:00:00.000Z")];
        assert_eq!(select_image(&imgs, "sha-now").unwrap(), "ami-new");
    }

    #[test_id(tpfgtla)]
    #[test]
    fn a_newer_image_of_another_recipe_does_not_hide_the_matching_one() {
        let imgs = [image("ami-old", "sha-now", "2026-10-01T00:00:00.000Z"), image("ami-cand", "sha-cand", "2026-10-09T00:00:00.000Z")];
        assert_eq!(select_image(&imgs, "sha-now").unwrap(), "ami-old");
        assert_eq!(select_image(&imgs, "sha-cand").unwrap(), "ami-cand");
        let e = select_image(&imgs, "sha-none").unwrap_err();
        assert!(e.contains("ami-cand") && e.contains("sha-cand") && e.contains("sha-none"), "{e}");
        assert!(select_image(&[], "sha-now").unwrap_err().contains("no AMI"));
    }

    #[test_id(tffy2nj)]
    #[test]
    fn a_stale_newest_image_is_reported_and_a_matching_one_clears() {
        let old = Image { id: "ami-old".into(), recipe_sha: "aaa".into(), created: "2026-10-18".into() };
        let new = Image { id: "ami-new".into(), recipe_sha: "bbb".into(), created: "2026-10-21".into() };
        let stale = ami_staleness(std::slice::from_ref(&old), "bbb").unwrap();
        assert!(stale.contains("round AMI stale for recipe bbb") && stale.contains("aaa"), "{stale}");
        assert_eq!(ami_staleness(&[old, new], "bbb"), None);
        assert!(ami_staleness(&[], "bbb").unwrap().contains("no image"));
    }

    #[test_id(t482ych)]
    #[test]
    fn describe_images_output_yields_id_date_and_recipe_tag() {
        let json = r#"{"Images":[{"ImageId":"ami-1","CreationDate":"2026-10-09T00:00:00.000Z","Tags":[{"Key":"recipe-sha","Value":"abc"}]},
                                 {"ImageId":"ami-2","CreationDate":"2026-10-10T00:00:00.000Z"}]}"#;
        let v = parse_images(json).unwrap();
        assert_eq!(v, [image("ami-1", "abc", "2026-10-09T00:00:00.000Z"), image("ami-2", "", "2026-10-10T00:00:00.000Z")]);
    }

    #[test_id(tykbin0)]
    #[test]
    fn auto_launches_the_selected_image_and_a_stale_one_launches_nothing() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        fake.plant_image("ami-new", "sha-now", "2026-10-09T00:00:00.000Z");
        let mut c = config(&d);
        c.ami = AMI_AUTO.into();
        let p = Ec2::new(fake.clone(), &c).unwrap();
        provision(&p, &spec(), &mut |_| {}).unwrap();
        assert_eq!(fake.launched_amis(), ["ami-new"]);

        let stale = FakeEc2::default();
        stale.plant_image("ami-stale", "sha-other", "2026-10-09T00:00:00.000Z");
        let p = Ec2::new(stale.clone(), &c).unwrap();
        let e = provision(&p, &spec(), &mut |_| {}).unwrap_err();
        assert!(e.reason.contains("sha-other") && e.reason.contains("sha-now"), "{}", e.reason);
        assert!(stale.ids().is_empty());

        c.ami = "ami-pinned".into();
        let pinned = FakeEc2::default();
        provision(&Ec2::new(pinned.clone(), &c).unwrap(), &spec(), &mut |_| {}).unwrap();
        assert_eq!(pinned.launched_amis(), ["ami-pinned"]);
    }

    #[test_id(tv038nu)]
    #[test]
    fn a_candidate_recipe_picks_its_own_image_and_with_none_launches_nothing() {
        let d = TempDir::new();
        let mut c = config(&d);
        c.ami = AMI_AUTO.into();
        c.candidate_recipe = Some("sha-cand".into());
        let none = FakeEc2::default();
        none.plant_image("ami-now", "sha-now", "2026-10-09T00:00:00.000Z");
        let p = Ec2::new(none.clone(), &c).unwrap();
        assert_eq!(p.image_pending().unwrap().as_deref(), Some("sha-cand"));
        assert!(provision(&p, &spec(), &mut |_| {}).is_err());
        assert!(none.launched_amis().is_empty());

        let have = FakeEc2::default();
        have.plant_image("ami-now", "sha-now", "2026-10-10T00:00:00.000Z");
        have.plant_image("ami-cand", "sha-cand", "2026-10-09T00:00:00.000Z");
        let p = Ec2::new(have.clone(), &c).unwrap();
        assert_eq!(p.image_pending().unwrap(), None);
        provision(&p, &spec(), &mut |_| {}).unwrap();
        assert_eq!(have.launched_amis(), ["ami-cand"]);

        c.ami = "ami-pinned".into();
        let pinned = FakeEc2::default();
        let p = Ec2::new(pinned.clone(), &c).unwrap();
        assert_eq!(p.image_pending().unwrap(), None);
        provision(&p, &spec(), &mut |_| {}).unwrap();
        assert_eq!(pinned.launched_amis(), ["ami-pinned"]);
    }

    #[test_id(tyugv4d)]
    #[test]
    fn instance_types_prefer_the_list_then_the_single_key_then_the_default() {
        assert_eq!(instance_types("a.x, b.y,,", "c.z"), ["a.x", "b.y"]);
        assert_eq!(instance_types("", "c.z"), ["c.z"]);
        assert_eq!(instance_types(" ", ""), [DEFAULT_INSTANCE_TYPE]);
        let c = Ec2Config::from_lookup(&|k| (k == "SPIRA_ROUND_VM_EC2_INSTANCE_TYPES").then(|| "c7i.8xlarge,c7i.4xlarge".to_string()));
        assert_eq!(c.instance_types, ["c7i.8xlarge", "c7i.4xlarge"]);
    }

    #[test_id(tk5yed1)]
    #[test]
    fn a_vcpu_limit_refusal_moves_to_the_next_type_and_all_refused_is_an_error() {
        let d = TempDir::new();
        let mut c = config(&d);
        c.instance_types = vec!["c7i.8xlarge".into(), "c7i.4xlarge".into()];
        let fake = FakeEc2::default();
        fake.refuse_type("c7i.8xlarge");
        let ec2 = Ec2::new(fake.clone(), &c).unwrap();
        let vm = provision(&ec2, &spec(), &mut |_| {}).unwrap();
        assert_eq!(fake.launched_types(), ["c7i.4xlarge"]);
        assert_eq!(ec2.instance_type(&vm.handle).as_deref(), Some("c7i.4xlarge"));

        let all = FakeEc2::default();
        all.refuse_type("c7i.8xlarge");
        all.refuse_type("c7i.4xlarge");
        let e = provision(&Ec2::new(all.clone(), &c).unwrap(), &spec(), &mut |_| {}).expect_err("refused");
        assert!(all.launched_types().is_empty() && format!("{e:?}").contains("c7i.4xlarge"), "{e:?}");
    }

    #[test_id(trqnw6c)]
    #[test]
    fn an_instance_ended_at_launch_names_its_aws_reason_and_the_ladder_moves_on() {
        let d = TempDir::new();
        let mut c = config(&d);
        c.instance_types = vec!["c7i.8xlarge".into(), "c7i.4xlarge".into()];
        let fake = FakeEc2::default();
        fake.vanish_type("c7i.8xlarge", "Server.InsufficientInstanceCapacity");
        let ec2 = Ec2::new(fake.clone(), &c).unwrap();
        let vm = provision(&ec2, &spec(), &mut |_| {}).unwrap();
        assert_eq!(ec2.instance_type(&vm.handle).as_deref(), Some("c7i.4xlarge"));

        let all = FakeEc2::default();
        all.vanish_type("c7i.8xlarge", "Server.InsufficientInstanceCapacity");
        all.vanish_type("c7i.4xlarge", "Server.InsufficientInstanceCapacity");
        let e = provision(&Ec2::new(all, &c).unwrap(), &spec(), &mut |_| {}).expect_err("refused");
        let e = format!("{e:?}");
        assert!(e.contains("InsufficientInstanceCapacity") && e.contains("i-0001") && e.contains("c7i.4xlarge"), "{e}");

        let other = FakeEc2::default();
        other.vanish_type("c7i.8xlarge", "Client.InternalError");
        let e = provision(&Ec2::new(other.clone(), &c).unwrap(), &spec(), &mut |_| {}).expect_err("refused");
        assert!(format!("{e:?}").contains("Client.InternalError") && other.launched_types() == ["c7i.8xlarge"], "{e:?}");
    }

    #[test_id(tcpyqxa)]
    #[test]
    fn only_a_capacity_refusal_tries_the_next_type() {
        let types = vec!["a".to_string(), "b".to_string()];
        let mut tried = Vec::new();
        let r: Result<(String, ()), String> = first_accepted(&types, |t| {
            tried.push(t.to_string());
            Err("UnauthorizedOperation".into())
        });
        assert!(r.is_err() && tried == ["a"]);
    }

    #[test_id(thb9atk)]
    #[test]
    fn vcpus_follow_the_size_name() {
        assert_eq!(vcpus_of("c7i.8xlarge"), Some(32));
        assert_eq!(vcpus_of("c7i.4xlarge"), Some(16));
        assert_eq!(vcpus_of("c7i.xlarge"), Some(4));
        assert_eq!(vcpus_of("c7i.large"), Some(2));
        assert_eq!(vcpus_of("c7i.metal-24xl"), None);
        assert_eq!(vcpus_of("nonsense"), None);
    }

    #[test_id(tw3te5j)]
    #[test]
    fn the_provider_refuses_to_start_naming_everything_missing() {
        let d = TempDir::new();
        let mut c = config(&d);
        c.profile.clear();
        c.tailscale_key_file = d.path().join("absent").to_string_lossy().into();
        let e = Ec2::new(FakeEc2::default(), &c).err().expect("refused");
        assert!(e.contains("SPIRA_ROUND_VM_EC2_PROFILE") && e.contains("tailscale auth key file") && e.contains("absent"), "{e}");
        let none = Ec2Config::from_lookup(&|_| None);
        assert!(none.missing().len() >= 5);
    }

    fn store(id: &str, sha: &str, created: &str) -> ImageStore {
        ImageStore { image: image(id, sha, created), name: format!("spira-round-{sha}-{created}"), snapshots: vec![format!("snap-{id}")], gib: 100 }
    }

    fn ids(v: &[ImageStore]) -> Vec<&str> {
        v.iter().map(|s| s.image.id.as_str()).collect()
    }

    #[test_id(tq71os6)]
    #[test]
    fn prune_keeps_the_newest_two_the_current_recipe_and_anything_in_use() {
        let stores = [
            store("ami-1", "a", "2026-10-14"),
            store("ami-2", "b", "2026-10-15"),
            store("ami-3", "c", "2026-10-16"),
            store("ami-4", "d", "2026-10-17"),
            store("ami-5", "e", "2026-10-18"),
            store("ami-6", "f", "2026-10-19"),
        ];
        assert_eq!(ids(&prune_plan(&stores, &[], "zzz")), ["ami-4", "ami-3", "ami-2", "ami-1"]);
        assert_eq!(ids(&prune_plan(&stores, &["ami-2".into()], "c")), ["ami-4", "ami-1"]);
        assert!(prune_plan(&stores[..2], &[], "a").is_empty());
    }

    #[test_id(tk6do9t)]
    #[test]
    fn prune_never_selects_an_image_that_is_not_named_as_a_round_image() {
        let mut other = store("ami-ci", "x", "2026-10-01");
        other.name = "ephemeral-ci-runner-1".into();
        let stores = [other, store("ami-1", "a", "2026-10-02"), store("ami-2", "b", "2026-10-03"), store("ami-3", "c", "2026-10-04")];
        assert_eq!(ids(&prune_plan(&stores, &[], "zzz")), ["ami-1"]);
    }

    #[test_id(toni0c0)]
    #[test]
    fn describe_images_output_yields_name_snapshots_and_size() {
        let json = r#"{"Images":[{"ImageId":"ami-1","Name":"spira-round-x","CreationDate":"2026-10-09T00:00:00.000Z",
            "BlockDeviceMappings":[{"DeviceName":"/dev/sda1","Ebs":{"SnapshotId":"snap-1","VolumeSize":100}},{"DeviceName":"/dev/sdb","VirtualName":"ephemeral0"}]}]}"#;
        let v = parse_image_stores(json).unwrap();
        assert_eq!((v[0].name.as_str(), v[0].snapshots.clone(), v[0].gib), ("spira-round-x", vec!["snap-1".to_string()], 100));
    }

    #[test_id(tlvp2sr)]
    #[test]
    fn prune_images_deregisters_then_deletes_snapshots_and_reports_the_gib() {
        let d = TempDir::new();
        let fake = FakeEc2::default();
        for (i, day) in ["14", "15", "16", "17"].iter().enumerate() {
            fake.plant_store(store(&format!("ami-{i}"), &format!("s{i}"), &format!("2026-10-{day}")));
        }
        fake.plant_in_use("ami-1");
        let p = Ec2::new(fake.clone(), &config(&d)).unwrap();
        let r = p.prune_images().unwrap();
        assert_eq!((r.removed, r.gib), (vec!["ami-0".to_string()], 100));
        assert_eq!(fake.removed(), ["deregister ami-0", "snapshot snap-ami-0"]);
    }
}

//! The provider seam (DESIGN.md §3.3) and the operations built once on top of it:
//! provision, key delivery and verified destroy. Every guarantee about a VM's lifecycle
//! (G2 no leak, G3 verified destroy, G4 the name fence) lives here, so it holds for every
//! provider, and the Proxmox provider only has to speak its API.

use std::time::Duration;

use crate::schema::Vm;

pub trait Provider {
    /// A VMID nobody holds right now (the hypervisor's own allocator).
    fn next_id(&self) -> Result<String, String>;
    /// Clones the round template to `vmid`, named `name`.
    fn clone_to(&self, vmid: &str, name: &str) -> Result<(), String>;
    fn start(&self, vmid: &str) -> Result<(), String>;
    /// The guest's IPv4 address on `iface`, once its agent reports one.
    fn guest_addr(&self, vmid: &str, iface: &str) -> Result<Option<String>, String>;
    /// Runs `argv` in the guest through its agent; the command's exit code.
    fn guest_exec(&self, vmid: &str, argv: &[&str]) -> Result<i32, String>;
    /// Writes `content` to the ABSOLUTE `path` in the guest through its agent.
    fn guest_file_write(&self, vmid: &str, path: &str, content: &str) -> Result<(), String>;
    fn alive(&self, vmid: &str) -> Result<bool, String>;
    fn stop(&self, vmid: &str) -> Result<(), String>;
    fn destroy(&self, vmid: &str) -> Result<(), String>;
    /// The tags on the VM; empty if it has none or the VMID does not exist.
    fn tags_of(&self, vmid: &str) -> Result<Vec<String>, String>;
    /// The VM's name, or None if the VMID does not exist.
    fn name_of(&self, vmid: &str) -> Result<Option<String>, String>;
    /// `template` only (DESIGN.md §2.2b) from here. Graceful shutdown, waited on, so the guest flushes its disks.
    fn shutdown(&self, vmid: &str) -> Result<(), String>;
    /// Converts the (stopped) VM into a template.
    fn make_template(&self, vmid: &str) -> Result<(), String>;
    fn is_template(&self, vmid: &str) -> Result<bool, String>;
    /// Blocks (bounded) while an ephemeral CI VM provisions, so a sweep VM does not boot against it.
    fn hold_for_ci(&self) {}
}

/// The only name round-vm gives a VM, and the only name it will ever destroy (G4).
pub fn vm_name(vmid: &str) -> String {
    format!("round-{vmid}")
}

/// The tag round-vm puts on every VM it clones and requires before it destroys one.
pub const OWNER_TAG: &str = "spira-round-vm";

/// How long verification and boot waits poll.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub boot_tries: u32,
    pub poll: Duration,
    pub gone_tries: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestroyError {
    /// The VMID exists but is not ours (G4): never touched.
    NotOurs(String),
    /// Ours, and not verifiably gone.
    Failed(String),
}

impl std::fmt::Display for DestroyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DestroyError::NotOurs(m) | DestroyError::Failed(m) => f.write_str(m),
        }
    }
}

/// Stop, destroy, then poll until the VMID is gone (G3). A VMID already gone is success.
pub fn destroy_verified(p: &dyn Provider, vmid: &str, t: Timing) -> Result<(), DestroyError> {
    destroy_fenced(p, vmid, &vm_name(vmid), t)
}

/// [`destroy_verified`] fenced on an exact `expected` name (G4): anything else is refused.
pub fn destroy_fenced(
    p: &dyn Provider,
    vmid: &str,
    expected: &str,
    t: Timing,
) -> Result<(), DestroyError> {
    let name = p.name_of(vmid).map_err(|e| {
        DestroyError::Failed(format!("round-vm: destroy {vmid}: cannot list VMs: {e}"))
    })?;
    let Some(name) = name else { return Ok(()) };
    let tags = p.tags_of(vmid).map_err(|e| {
        DestroyError::Failed(format!("round-vm: destroy {vmid}: cannot read tags: {e}"))
    })?;
    if !tags.iter().any(|t| t == OWNER_TAG) {
        return Err(DestroyError::NotOurs(format!(
            "round-vm: refusing to destroy VM {vmid}: tagged {tags:?}, lacks {OWNER_TAG:?}"
        )));
    }
    if name != expected {
        return Err(DestroyError::NotOurs(format!(
            "round-vm: refusing to destroy VM {vmid}: it is named {name:?}, not {expected:?}"
        )));
    }
    let caller = crate::schema::ProcId::current();
    if p.alive(vmid).unwrap_or(true) {
        eprintln!("round-vm: stop VM {vmid} (caller run {caller})");
        // A stop that fails is not final: destroy below reports the real refusal.
        let _ = p.stop(vmid);
    }
    eprintln!("round-vm: destroy VM {vmid} (caller run {caller})");
    let destroy_err = p.destroy(vmid).err();
    for i in 0..t.gone_tries.max(1) {
        if let Ok(None) = p.name_of(vmid) {
            return Ok(());
        }
        if i + 1 < t.gone_tries {
            std::thread::sleep(t.poll);
        }
    }
    Err(DestroyError::Failed(match destroy_err {
        Some(e) => format!("round-vm: destroy {vmid} failed: {e}"),
        None => format!("round-vm: destroy {vmid}: still present after destroy"),
    }))
}

/// The ssh user's home, absolute — the guest agent's working directory is not it, so a
/// relative path lands where sshd never reads (live bug 1).
pub fn user_home(user: &str) -> String {
    if user == "root" {
        system_paths::ROOT_HOME.to_string()
    } else {
        format!("{}/{user}", system_paths::HOME)
    }
}

pub fn authorized_keys_path(user: &str) -> String {
    format!("{}/.ssh/authorized_keys", user_home(user))
}

fn exec_ok(p: &dyn Provider, vmid: &str, argv: &[&str]) -> Result<(), String> {
    match p.guest_exec(vmid, argv)? {
        0 => Ok(()),
        rc => Err(format!("`{}` exited {rc}", argv.join(" "))),
    }
}

/// Puts `pubkey` in `user`'s authorized_keys through the guest agent (DESIGN.md §2.4).
pub fn deliver_key(p: &dyn Provider, vmid: &str, user: &str, pubkey: &str) -> Result<(), String> {
    let ssh_dir = format!("{}/.ssh", user_home(user));
    let keys = authorized_keys_path(user);
    exec_ok(p, vmid, &["mkdir", "-p", "-m", "700", &ssh_dir])?;
    exec_ok(p, vmid, &["chmod", "700", &ssh_dir])?;
    let mut content = pubkey.trim_end().to_string();
    content.push('\n');
    p.guest_file_write(vmid, &keys, &content)?;
    exec_ok(p, vmid, &["chmod", "600", &keys])?;
    if user != "root" {
        let owner = format!("{user}:{user}");
        exec_ok(p, vmid, &["chown", "-R", &owner, &ssh_dir])?;
    }
    Ok(())
}

/// A provision that failed. `doomed` is a VM of ours this attempt could not verifiably
/// destroy; the caller records it so the next acquire retries the destroy (G2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionFailure {
    pub reason: String,
    /// How the clone failed to come up; `None` when no clone was asked for.
    pub clone: Option<CloneFailure>,
    pub doomed: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneFailure {
    /// Booted and never got an address.
    NoNetwork,
    Other,
}

pub struct ProvisionSpec<'a> {
    pub iface: &'a str,
    pub ssh_user: &'a str,
    pub pubkey: &'a str,
    pub timing: Timing,
}

fn cleanup(
    p: &dyn Provider,
    vmid: &str,
    t: Timing,
    clone: CloneFailure,
    reason: String,
) -> ProvisionFailure {
    let clone = Some(clone);
    match destroy_verified(p, vmid, t) {
        Ok(()) | Err(DestroyError::NotOurs(_)) => ProvisionFailure {
            reason,
            clone,
            doomed: None,
        },
        Err(DestroyError::Failed(e)) => ProvisionFailure {
            reason: format!("{reason}; and {e}"),
            clone,
            doomed: Some(vmid.to_string()),
        },
    }
}

/// Another provisioner can take an id between `nextid` and our clone; a fresh id cures that.
pub const CLONE_ID_ATTEMPTS: u32 = 5;

fn id_was_taken(clone_error: &str) -> bool {
    clone_error.contains("already exists")
}

/// Clone → start → address → key. `on_vmid` is told the VMID before the clone is asked
/// for, so a process that dies mid-provision leaves a record the next acquire can reap.
/// Every failure after that point destroys the VM before returning (G2).
pub fn provision(
    p: &dyn Provider,
    spec: &ProvisionSpec,
    on_vmid: &mut dyn FnMut(&str),
) -> Result<Vm, ProvisionFailure> {
    let fail = |reason: String| ProvisionFailure {
        reason,
        clone: None,
        doomed: None,
    };
    let t = spec.timing;
    let mut attempt = 1;
    let vmid = loop {
        let vmid = p
            .next_id()
            .map_err(|e| fail(format!("API unreachable (nextid): {e}")))?;
        on_vmid(&vmid);
        p.hold_for_ci();
        match p.clone_to(&vmid, &vm_name(&vmid)) {
            Ok(()) => break vmid,
            Err(e) if id_was_taken(&e) && attempt < CLONE_ID_ATTEMPTS => {
                eprintln!("round-vm: VM id {vmid} was taken before the clone landed ({e}); asking nextid again (attempt {attempt}/{CLONE_ID_ATTEMPTS})");
                attempt += 1;
            }
            Err(e) => {
                let why = format!("clone refused: {e}");
                return Err(cleanup(p, &vmid, t, CloneFailure::Other, why));
            }
        }
    };
    match boot_classified(p, &vmid, spec) {
        Ok(addr) => Ok(Vm { handle: vmid, addr }),
        Err((how, reason)) => Err(cleanup(p, &vmid, t, how, reason)),
    }
}

/// Start → address → key, for a VM already cloned. The caller destroys it on Err.
pub fn boot(p: &dyn Provider, vmid: &str, spec: &ProvisionSpec) -> Result<String, String> {
    boot_classified(p, vmid, spec).map_err(|(_, reason)| reason)
}

fn boot_classified(
    p: &dyn Provider,
    vmid: &str,
    spec: &ProvisionSpec,
) -> Result<String, (CloneFailure, String)> {
    let t = spec.timing;
    let other = |reason: String| (CloneFailure::Other, reason);
    p.start(vmid)
        .map_err(|e| other(format!("VM {vmid} did not start: {e}")))?;
    let mut addr = None;
    for i in 0..t.boot_tries.max(1) {
        if let Ok(Some(a)) = p.guest_addr(vmid, spec.iface) {
            addr = Some(a);
            break;
        }
        if i + 1 < t.boot_tries {
            std::thread::sleep(t.poll);
        }
    }
    let addr = addr.ok_or_else(|| {
        let why = format!("VM {vmid} did not come up on the network ({})", spec.iface);
        (CloneFailure::NoNetwork, why)
    })?;
    deliver_key(p, vmid, spec.ssh_user, spec.pubkey)
        .map_err(|e| other(format!("guest-agent key delivery failed on VM {vmid}: {e}")))?;
    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{FakeProvider, Step};

    fn spec(pubkey: &str) -> ProvisionSpec<'_> {
        ProvisionSpec {
            iface: "ens18",
            ssh_user: "root",
            pubkey,
            timing: Timing {
                boot_tries: 3,
                poll: Duration::ZERO,
                gone_tries: 3,
            },
        }
    }

    #[test_id(ta9etw4)]
    #[test]
    fn key_path_is_absolute_for_root_and_other_users() {
        assert_eq!(
            authorized_keys_path("root"),
            format!("{}/.ssh/authorized_keys", system_paths::ROOT_HOME)
        );
        let ci = user_home("ci");
        assert!(
            ci.starts_with("/home") && ci.ends_with("/ci") && ci.matches('/').count() == 2,
            "{ci}"
        );
        assert_eq!(
            authorized_keys_path("ci"),
            format!("{ci}/.ssh/authorized_keys")
        );
    }

    #[test_id(tfwt8es)]
    #[test]
    fn key_delivery_creates_ssh_dir_700_then_writes_the_absolute_path() {
        let p = FakeProvider::new();
        let vm = provision(&p, &spec("ssh-ed25519 AAAA host"), &mut |_| {}).unwrap();
        let calls = p.calls();
        let mkdir = calls
            .iter()
            .position(|c| c == &format!("exec {} mkdir -p -m 700 /root/.ssh", vm.handle))
            .expect("mkdir");
        let write = calls
            .iter()
            .position(|c| c == &format!("write {} /root/.ssh/authorized_keys", vm.handle))
            .expect("write to /root/.ssh/authorized_keys");
        assert!(mkdir < write, "{calls:?}");
        assert!(calls.contains(&format!(
            "exec {} chmod 600 /root/.ssh/authorized_keys",
            vm.handle
        )));
        assert_eq!(
            p.file(
                &vm.handle,
                &format!("{}/.ssh/authorized_keys", system_paths::ROOT_HOME)
            )
            .as_deref(),
            Some("ssh-ed25519 AAAA host\n")
        );
    }

    #[test_id(t73xbcj)]
    #[test]
    fn provision_returns_the_guest_address_and_names_the_vm_round_id() {
        let p = FakeProvider::new();
        let mut seen = None;
        let vm = provision(&p, &spec("k"), &mut |id| seen = Some(id.to_string())).unwrap();
        assert_eq!(seen.as_deref(), Some(vm.handle.as_str()));
        assert_eq!(p.name(&vm.handle), Some(vm_name(&vm.handle)));
        assert_eq!(vm.addr, format!("10.0.0.{}", vm.handle));
    }

    #[test_id(tbhd13l)]
    #[test]
    fn every_failure_after_clone_destroys_the_vm() {
        for step in [
            Step::Clone,
            Step::Start,
            Step::Addr,
            Step::Exec,
            Step::FileWrite,
        ] {
            let p = FakeProvider::new();
            p.fail(step);
            let e = provision(&p, &spec("k"), &mut |_| {}).unwrap_err();
            assert!(e.doomed.is_none(), "{step:?}: {e:?}");
            assert!(
                p.live_vms().is_empty(),
                "{step:?} leaked {:?}",
                p.live_vms()
            );
            assert!(!e.reason.is_empty());
        }
    }

    #[test_id(t6rd5pu)]
    #[test]
    fn a_vm_that_will_not_die_is_reported_doomed_not_forgotten() {
        let p = FakeProvider::new();
        p.fail(Step::Start);
        p.fail(Step::Destroy);
        let e = provision(&p, &spec("k"), &mut |_| {}).unwrap_err();
        assert_eq!(e.doomed.as_deref(), Some("100"));
        assert!(e.reason.contains("did not start"), "{}", e.reason);
    }

    #[test_id(tyzx5c9)]
    #[test]
    fn nextid_failure_names_the_api() {
        let p = FakeProvider::new();
        p.fail(Step::NextId);
        let e = provision(&p, &spec("k"), &mut |_| {}).unwrap_err();
        assert!(e.reason.contains("API unreachable"), "{}", e.reason);
    }

    #[test_id(tpmnqtt)]
    #[test]
    fn destroy_is_verified_and_a_gone_vmid_is_success() {
        let p = FakeProvider::new();
        let vm = provision(&p, &spec("k"), &mut |_| {}).unwrap();
        let t = spec("k").timing;
        destroy_verified(&p, &vm.handle, t).unwrap();
        assert!(p.live_vms().is_empty());
        destroy_verified(&p, &vm.handle, t).unwrap();
    }

    #[test_id(tjshze8)]
    #[test]
    fn destroy_that_leaves_the_vm_listed_is_an_error() {
        let p = FakeProvider::new();
        let vm = provision(&p, &spec("k"), &mut |_| {}).unwrap();
        p.fail(Step::DestroySilently);
        let e = destroy_verified(&p, &vm.handle, spec("k").timing).unwrap_err();
        assert!(
            matches!(e, DestroyError::Failed(ref m) if m.contains("still present")),
            "{e:?}"
        );
    }

    #[test_id(tba4rs3)]
    #[test]
    fn destroy_refuses_a_vm_without_our_tag_under_a_round_name() {
        let p = FakeProvider::new();
        p.plant_tagged("112", "round-112", "repo-x-ephemeral-ci");
        let e = destroy_verified(&p, "112", spec("k").timing).unwrap_err();
        assert!(matches!(e, DestroyError::NotOurs(_)), "{e:?}");
        assert_eq!(p.count("destroy"), 0);
        p.plant_tagged("113", "round-113", "");
        let e = destroy_verified(&p, "113", spec("k").timing).unwrap_err();
        assert!(matches!(e, DestroyError::NotOurs(_)), "{e:?}");
        assert_eq!(p.count("destroy"), 0);
    }

    #[test_id(tfq8qyg)]
    #[test]
    fn destroy_refuses_a_vm_not_named_round_id() {
        let p = FakeProvider::new();
        p.plant("9000", "ci-template");
        let e = destroy_verified(&p, "9000", spec("k").timing).unwrap_err();
        assert!(matches!(e, DestroyError::NotOurs(_)), "{e:?}");
        assert_eq!(p.name("9000").as_deref(), Some("ci-template"));
    }

    #[test_id(tpfrwer)]
    #[test]
    fn a_clone_that_lost_the_nextid_race_retries_on_a_fresh_id_and_spares_the_winner() {
        let p = FakeProvider::new();
        p.plant("100", "someone-else");
        let mut seen = vec![];
        let vm = provision(&p, &spec("k"), &mut |id| seen.push(id.to_string())).unwrap();
        assert_eq!(vm.handle, "101");
        assert_eq!(seen, ["100", "101"]);
        assert_eq!(p.count("nextid"), 2);
        assert_eq!(p.name("100").as_deref(), Some("someone-else"));
    }

    #[test_id(t569mit)]
    #[test]
    fn a_clone_that_keeps_losing_the_race_gives_up_after_a_bounded_number_of_ids() {
        let p = FakeProvider::new();
        for id in 100..100 + CLONE_ID_ATTEMPTS + 1 {
            p.plant(&id.to_string(), "someone-else");
        }
        let e = provision(&p, &spec("k"), &mut |_| {}).unwrap_err();
        assert!(e.reason.contains("clone refused"), "{}", e.reason);
        assert_eq!(p.count("nextid") as u32, CLONE_ID_ATTEMPTS);
        assert_eq!(p.name("100").as_deref(), Some("someone-else"));
    }

    #[test_id(tre5fc5)]
    #[test]
    fn a_clone_refused_for_another_reason_is_not_retried() {
        let p = FakeProvider::new();
        p.fail(Step::Clone);
        provision(&p, &spec("k"), &mut |_| {}).unwrap_err();
        assert_eq!(p.count("nextid"), 1);
    }
}

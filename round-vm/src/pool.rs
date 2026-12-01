//! The pool of one (DESIGN.md §2.3): acquire, release, the background provision, reaping
//! and the outage alarm. Every read-modify-write of the pool state happens under one flock
//! and is written back atomically.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::alarm::Alarm;
use crate::machine::VmState;
use crate::procs::FileLock;
use crate::provider::{destroy_verified, provision, DestroyError, Provider, ProvisionSpec, Timing};
use crate::schema::{now, AcquireMode, Lease, Outage, PoolState, ProcId, Provisioning, Vm};

/// Everything one attempt needs, built fresh from config and pve.env each time (G7).
pub struct Attempt {
    pub provider: Box<dyn Provider>,
    pub iface: String,
    pub ssh_user: String,
    pub pubkey: String,
    pub timing: Timing,
}

impl Attempt {
    fn spec(&self) -> ProvisionSpec<'_> {
        ProvisionSpec {
            iface: &self.iface,
            ssh_user: &self.ssh_user,
            pubkey: &self.pubkey,
            timing: self.timing,
        }
    }
}

/// Starts the one background provision of the next VM; returns its process identity.
pub trait Spawner {
    fn spawn_next(&self) -> Result<ProcId, String>;
}

pub struct Deps<'a> {
    pub factory: &'a dyn Fn() -> Result<Attempt, String>,
    pub alarm: &'a dyn Alarm,
    pub spawner: &'a dyn Spawner,
}

/// Clears the pull marker on drop, only if it is still this process's.
pub struct PullPin<'a> {
    pool: &'a Pool,
    handle: String,
    me: ProcId,
}

impl Drop for PullPin<'_> {
    fn drop(&mut self) {
        let _ = self.pool.with_state(|s| {
            for l in s
                .leases
                .iter_mut()
                .filter(|l| l.vm.handle == self.handle && l.pulling == Some(self.me))
            {
                l.pulling = None;
            }
        });
    }
}

pub struct Pool {
    pub state_dir: PathBuf,
    pub retry_interval: Duration,
    pub max_retries: u32,
    pub wait_poll: Duration,
    /// Zero waits forever.
    pub acquire_deadline: Duration,
}

#[derive(Debug, PartialEq, Eq)]
enum Woke {
    Changed,
    Capped,
}

enum Next {
    Got(Vm),
    Wait,
    Provision,
}

pub fn read_state(path: &Path) -> Result<PoolState, String> {
    match std::fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(PoolState::default()),
        Ok(t) => serde_json::from_str(&t)
            .map_err(|e| format!("round-vm: {} unreadable: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PoolState::default()),
        Err(e) => Err(format!("round-vm: {}: {e}", path.display())),
    }
}

fn write_state(path: &Path, s: &PoolState) -> Result<(), String> {
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let body = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

impl Pool {
    pub fn state_file(&self) -> PathBuf {
        self.state_dir.join("pool.json")
    }

    /// Runs `f` on the pool state under the lock and writes the result back.
    pub fn with_state<R>(&self, f: impl FnOnce(&mut PoolState) -> R) -> Result<R, String> {
        std::fs::create_dir_all(&self.state_dir)
            .map_err(|e| format!("{}: {e}", self.state_dir.display()))?;
        let _lock = FileLock::exclusive(&self.state_dir.join("lock"))?;
        let path = self.state_file();
        let mut s = read_state(&path)?;
        let before = s.clone();
        s.adopt_untracked();
        let r = f(&mut s);
        if s != before {
            write_state(&path, &s)?;
        }
        Ok(r)
    }

    /// Destroys what nobody owns any more (G2): every `doomed` VM, a provision whose owner
    /// died, and every lease held by a process that is gone.
    fn reap(s: &mut PoolState, p: &dyn Provider, t: Timing) {
        if let Some(prov) = s.provisioning.clone() {
            if !prov.owner.alive() {
                if let Some(id) = &prov.vmid {
                    s.note(id, VmState::Doomed, "its provisioner died");
                    s.doomed.push(id.clone());
                }
                s.provisioning = None;
            }
        }
        let t_now = now();
        let (dead, live): (Vec<Lease>, Vec<Lease>) = s
            .leases
            .drain(..)
            .partition(|l| l.stale() || l.held_end(t_now).is_some());
        s.leases = live;
        for l in &dead {
            let why = l
                .held_end(t_now)
                .map_or("its lease holder is gone".to_string(), |w| {
                    format!("held lease ends: {w}")
                });
            eprintln!(
                "round-vm: reaping VM {} for {} (leased since {}): {why}",
                l.vm.handle,
                l.run.as_deref().unwrap_or("?"),
                l.since
            );
            s.note(&l.vm.handle, VmState::Doomed, &why);
        }
        s.doomed.extend(dead.into_iter().map(|l| l.vm.handle));
        let doomed = std::mem::take(&mut s.doomed);
        for id in doomed {
            match destroy_verified(p, &id, t) {
                Ok(()) => s.settle(&id, "destroy verified"),
                Err(DestroyError::NotOurs(e)) => {
                    eprintln!("{e}");
                    s.settle(&id, "not ours; nothing to destroy");
                }
                Err(DestroyError::Failed(e)) => {
                    eprintln!("{e}");
                    if !s.doomed.contains(&id) {
                        s.doomed.push(id);
                    }
                }
            }
        }
    }

    /// Records the VMID `me` was just issued as its provision in flight.
    fn began(s: &mut PoolState, me: ProcId, id: &str) {
        if let Some(pr) = s.provisioning.as_mut().filter(|pr| pr.owner == me) {
            pr.vmid = Some(id.to_string());
            s.note(id, VmState::Provisioning, "provision started");
        }
    }

    /// A provision of `me` that failed: its VM is doomed if it could not be destroyed, else gone.
    fn ended_failed(s: &mut PoolState, me: ProcId, doomed: Option<&str>, reason: &str) {
        let Some(id) = s
            .provisioning
            .as_ref()
            .filter(|pr| pr.owner == me)
            .and_then(|pr| pr.vmid.clone())
        else {
            return;
        };
        if s.state_of(&id) != Some(VmState::Provisioning) {
            return;
        }
        if doomed == Some(id.as_str()) {
            s.note(&id, VmState::Doomed, reason);
        } else {
            s.note(&id, VmState::Destroyed, reason);
        }
    }

    /// Leases `vm` and ends any outage. The warm spare is provisioned only while no VM
    /// is leased: the hypervisor has room for one round VM, the spare included (G1).
    fn hand_out(
        s: &mut PoolState,
        vm: &Vm,
        owner: Option<ProcId>,
        holder: Option<ProcId>,
        spawner: &dyn Spawner,
        why: &str,
    ) {
        s.note(&vm.handle, VmState::Leased, why);
        s.leases.push(Lease {
            vm: vm.clone(),
            owner,
            since: now(),
            holder,
            held: false,
            kept_at: 0,
            pulling: None,
            run: None,
            pulled: false,
        });
        s.outage = None;
        if s.ready.is_none() && s.provisioning.is_none() && s.leases.is_empty() {
            match spawner.spawn_next() {
                Ok(pid) => {
                    s.provisioning = Some(Provisioning {
                        owner: pid,
                        vmid: None,
                        since: now(),
                    })
                }
                Err(e) => eprintln!("round-vm: could not start the background provision: {e}"),
            }
        }
    }

    /// Records a failed attempt: alarms if this is the first failure of an outage (G6),
    /// then either gives up (bounded retries) or waits the retry interval.
    fn failed(&self, reason: &str, alarm: &dyn Alarm, attempts: &mut u32) -> Result<(), String> {
        let first = self.with_state(|s| {
            if s.outage.is_none() {
                s.outage = Some(Outage {
                    reason: reason.to_string(),
                    since: now(),
                });
                true
            } else {
                false
            }
        })?;
        if first {
            alarm.raise(reason);
        } else {
            eprintln!("round-vm: still failing: {reason}");
        }
        *attempts += 1;
        let signature = self.slot_signature()?;
        if self.max_retries > 0 && *attempts >= self.max_retries {
            return Err(format!(
                "round-vm: acquire: giving up after {attempts} attempt(s): {reason}"
            ));
        }
        self.wait_for_freed_slot(signature).map(|_| ())
    }

    fn slot_signature(&self) -> Result<Vec<String>, String> {
        self.with_state(|s| {
            let mut sig: Vec<String> = s
                .leases
                .iter()
                .map(|l| format!("lease:{}", l.vm.handle))
                .collect();
            sig.extend(s.ready.iter().map(|v| format!("ready:{}", v.handle)));
            sig.push(format!("provisioning:{}", s.provisioning.is_some()));
            sig.sort();
            sig
        })
    }

    /// Waits for the pool to change (a lease released, a VM made ready), capped at `retry_interval`.
    fn wait_for_freed_slot(&self, before: Vec<String>) -> Result<Woke, String> {
        let started = std::time::Instant::now();
        loop {
            let left = self.retry_interval.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Ok(Woke::Capped);
            }
            std::thread::sleep(self.wait_poll.min(left));
            if self.slot_signature()? != before {
                return Ok(Woke::Changed);
            }
        }
    }

    /// Hands out a VM, leased to `owner` (None: an external caller who will `release` it).
    /// Waits and retries for as long as it takes (or `max_retries`); never runs anything
    /// anywhere else (G5).
    pub fn acquire(&self, deps: &Deps, owner: Option<ProcId>) -> Result<(Vm, AcquireMode), String> {
        self.acquire_held(deps, owner, None)
    }

    /// As `acquire`, recording `holder` in the lease in the same write that creates it.
    pub fn acquire_held(
        &self,
        deps: &Deps,
        owner: Option<ProcId>,
        holder: Option<ProcId>,
    ) -> Result<(Vm, AcquireMode), String> {
        let me = ProcId::current();
        let mut attempts = 0u32;
        let mut waited = false;
        let started = std::time::Instant::now();
        let mut waiting_on = String::from("the first attempt");
        loop {
            if !self.acquire_deadline.is_zero() && started.elapsed() >= self.acquire_deadline {
                return Err(format!(
                    "round-vm: acquire: no VM within the {}s deadline (SPIRA_ROUND_VM_ACQUIRE_DEADLINE); last waiting on {waiting_on}",
                    self.acquire_deadline.as_secs()
                ));
            }
            let attempt = match (deps.factory)() {
                Ok(a) => a,
                Err(reason) => {
                    waiting_on = format!("the provider: {reason}");
                    self.failed(&reason, deps.alarm, &mut attempts)?;
                    continue;
                }
            };
            let p = attempt.provider.as_ref();
            let next = self.with_state(|s| {
                Self::reap(s, p, attempt.timing);
                if s.refreshing.map(|r| !r.alive()).unwrap_or(false) {
                    s.refreshing = None;
                }
                if let Some(vm) = s.ready.take() {
                    if p.alive(&vm.handle).unwrap_or(false) {
                        Self::hand_out(
                            s,
                            &vm,
                            owner,
                            holder,
                            deps.spawner,
                            "warm VM handed out (provider: proxmox)",
                        );
                        return Next::Got(vm);
                    }
                    s.note(&vm.handle, VmState::Doomed, "died while ready");
                    s.doomed.push(vm.handle);
                    Self::reap(s, p, attempt.timing);
                }
                if s.provisioning.is_some()
                    || s.refreshing.map(|r| r.alive()).unwrap_or(false)
                    || !s.leases.is_empty()
                {
                    return Next::Wait;
                }
                s.provisioning = Some(Provisioning {
                    owner: me,
                    vmid: None,
                    since: now(),
                });
                Next::Provision
            })?;
            match next {
                Next::Got(vm) => {
                    return Ok((
                        vm,
                        if waited {
                            AcquireMode::Cold
                        } else {
                            AcquireMode::Warm
                        },
                    ))
                }
                Next::Wait => {
                    waited = true;
                    waiting_on = "the provision in flight to finish".into();
                    std::thread::sleep(self.wait_poll);
                }
                Next::Provision => {
                    let result = provision(p, &attempt.spec(), &mut |id| {
                        let _ = self.with_state(|s| Self::began(s, me, id));
                    });
                    let clear_mine = |s: &mut PoolState| {
                        if s.provisioning
                            .as_ref()
                            .map(|pr| pr.owner == me)
                            .unwrap_or(false)
                        {
                            s.provisioning = None;
                        }
                    };
                    match result {
                        Ok(vm) => {
                            self.with_state(|s| {
                                clear_mine(s);
                                Self::hand_out(s, &vm, owner, holder, deps.spawner, "provisioned for this acquire (provider: proxmox)");
                            })?;
                            return Ok((vm, AcquireMode::Cold));
                        }
                        Err(f) => {
                            self.with_state(|s| {
                                Self::ended_failed(s, me, f.doomed.as_deref(), &f.reason);
                                clear_mine(s);
                                s.doomed.extend(f.doomed.clone());
                            })?;
                            waiting_on = format!("a provision that failed: {}", f.reason);
                            self.failed(&f.reason, deps.alarm, &mut attempts)?;
                        }
                    }
                }
            }
        }
    }

    /// The background provision: provisions one VM and makes it the ready one. Runs only if
    /// this process is the recorded provisioner; a VM finished while another is somehow
    /// already ready is destroyed rather than kept (G1).
    pub fn provision_background(
        &self,
        factory: &dyn Fn() -> Result<Attempt, String>,
    ) -> Result<(), String> {
        let me = ProcId::current();
        let mine = |s: &PoolState| {
            s.provisioning
                .as_ref()
                .map(|pr| pr.owner == me)
                .unwrap_or(false)
        };
        if !self.with_state(|s| mine(s))? {
            return Err(
                "round-vm: _provision-bg: not the recorded provisioner; nothing to do".into(),
            );
        }
        let attempt = match factory() {
            Ok(a) => a,
            Err(e) => {
                self.with_state(|s| {
                    if mine(s) {
                        s.provisioning = None;
                    }
                })?;
                return Err(e);
            }
        };
        let p = attempt.provider.as_ref();
        let result = provision(p, &attempt.spec(), &mut |id| {
            let _ = self.with_state(|s| Self::began(s, me, id));
        });
        self.with_state(|s| {
            if let Err(f) = &result {
                Self::ended_failed(s, me, f.doomed.as_deref(), &f.reason);
            }
            if mine(s) {
                s.provisioning = None;
            }
            match result {
                Ok(vm) if s.ready.is_none() => {
                    s.note(&vm.handle, VmState::Ready, "background provision finished");
                    s.ready = Some(vm);
                    Ok(())
                }
                Ok(vm) => {
                    s.note(&vm.handle, VmState::Doomed, "a VM was already ready");
                    s.doomed.push(vm.handle);
                    Self::reap(s, p, attempt.timing);
                    Err(
                        "round-vm: _provision-bg: a VM was already ready; destroyed the extra one"
                            .to_string(),
                    )
                }
                Err(f) => {
                    s.doomed.extend(f.doomed);
                    Err(format!("round-vm: _provision-bg: {}", f.reason))
                }
            }
        })?
    }

    /// Destroys `handle` and verifies it is gone. It is recorded as doomed first, so a
    /// crash mid-destroy is finished by the next acquire.
    /// Refused, naming the holder, while a live process other than `caller` holds the lease.
    pub fn release(
        &self,
        handle: &str,
        caller: ProcId,
        factory: &dyn Fn() -> Result<Attempt, String>,
    ) -> Result<(), String> {
        self.release_inner(handle, caller, false, factory)
    }

    /// Destroys the VMs of leases whose owner or holder is gone, logging each; how many leases went.
    pub fn reap_dead_holders(&self, attempt: &Attempt) -> usize {
        self.with_state(|s| {
            let before = s.leases.len();
            Self::forget_vanished(s, attempt.provider.as_ref());
            Self::reap(s, attempt.provider.as_ref(), attempt.timing);
            before.saturating_sub(s.leases.len())
        })
        .unwrap_or(0)
    }

    /// Drops every lease whose machine is gone or whose handle now names a machine round-vm
    /// does not own. Nothing is destroyed: a reused handle belongs to someone else (G4). A
    /// provider that cannot answer leaves the lease alone.
    fn forget_vanished(s: &mut PoolState, p: &dyn Provider) {
        let mut dropped: Vec<(String, String)> = Vec::new();
        for l in &s.leases {
            let h = &l.vm.handle;
            let why = match p.name_of(h) {
                Err(_) => continue,
                Ok(None) => "its machine no longer exists".to_string(),
                Ok(Some(name)) => match p.tags_of(h) {
                    Err(_) => continue,
                    Ok(tags) if !tags.iter().any(|t| t == crate::provider::OWNER_TAG) => {
                        format!("its handle now names a machine tagged {tags:?}, not ours")
                    }
                    Ok(_) if name != crate::provider::vm_name(h) => {
                        format!("its handle now names a machine called {name:?}, not ours")
                    }
                    Ok(_) => continue,
                },
            };
            dropped.push((h.clone(), why));
        }
        for (h, why) in dropped {
            eprintln!("round-vm: dropping the lease on {h}: {why}");
            s.leases.retain(|l| l.vm.handle != h);
            s.note(&h, VmState::Doomed, &why);
            s.note(&h, VmState::Destroyed, &why);
        }
    }

    /// Keeps `handle` out of the process reapers: its lease belongs to no process and ends
    /// when its results are pulled (`mark_pulled`) or `HELD_BOUND_SECS` after the hold.
    pub fn hold(&self, handle: &str) -> Result<(), String> {
        self.with_state(|s| {
            for l in s.leases.iter_mut().filter(|l| l.vm.handle == handle) {
                l.owner = None;
                l.holder = None;
                l.held = true;
                l.kept_at = now();
            }
        })
    }

    /// Names the round or run `handle`'s lease serves.
    pub fn label(&self, handle: &str, run: &str) {
        let _ = self.with_state(|s| {
            for l in s.leases.iter_mut().filter(|l| l.vm.handle == handle) {
                l.run = Some(run.to_string());
            }
        });
    }

    /// Records that a held `handle`'s results are in; the next pool operation releases it.
    pub fn mark_pulled(&self, handle: &str) {
        let _ = self.with_state(|s| {
            for l in s
                .leases
                .iter_mut()
                .filter(|l| l.vm.handle == handle && l.held)
            {
                l.pulled = true;
            }
        });
    }

    /// Marks `handle`'s lease as being pulled by this process until the returned pin drops.
    pub fn pin_pull(&self, handle: &str) -> PullPin<'_> {
        let me = ProcId::current();
        let _ = self.with_state(|s| {
            for l in s.leases.iter_mut().filter(|l| l.vm.handle == handle) {
                l.pulling = Some(me);
            }
        });
        PullPin {
            pool: self,
            handle: handle.to_string(),
            me,
        }
    }

    fn release_inner(
        &self,
        handle: &str,
        caller: ProcId,
        any_lease_holds: bool,
        factory: &dyn Fn() -> Result<Attempt, String>,
    ) -> Result<(), String> {
        let attempt = factory()?;
        self.with_state(|s| {
            if let Some(l) = s.leases.iter().find(|l| l.vm.handle == handle) {
                if any_lease_holds {
                    return Err(format!("round-vm: refusing to destroy VM {handle}: leased since {}", l.since));
                }
                if let Some(h) = l.owner.filter(|o| *o != caller && o.alive()) {
                    return Err(format!(
                        "round-vm: refusing to release VM {handle}: leased since {} to live run {h} (caller run {caller})",
                        l.since
                    ));
                }
            }
            s.leases.retain(|l| l.vm.handle != handle);
            if s.ready.as_ref().map(|v| v.handle == handle).unwrap_or(false) {
                s.ready = None;
            }
            match s.state_of(handle) {
                Some(VmState::Ready | VmState::Leased) => s.note(handle, VmState::Released, if any_lease_holds { "recycled" } else { "released" }),
                Some(VmState::Provisioning) => s.note(handle, VmState::Doomed, "released while provisioning"),
                _ => {}
            }
            if !s.doomed.iter().any(|d| d == handle) {
                s.doomed.push(handle.to_string());
            }
            Ok(())
        })??;
        let r = destroy_verified(attempt.provider.as_ref(), handle, attempt.timing);
        match r {
            Ok(()) | Err(DestroyError::NotOurs(_)) => {
                self.with_state(|s| {
                    s.doomed.retain(|d| d != handle);
                    s.settle(handle, "destroy verified");
                })?;
            }
            Err(DestroyError::Failed(ref e)) => {
                self.with_state(|s| {
                    if s.state_of(handle) == Some(VmState::Released) {
                        s.note(handle, VmState::Doomed, &format!("destroy failed: {e}"));
                    }
                })?;
            }
        }
        r.map_err(|e| e.to_string())
    }

    /// Destroys the warm VM and any provision in flight: both were cloned from a template that
    /// is no longer current. Leases are left to finish. Returns how many VMs it released.
    pub fn recycle(&self, factory: &dyn Fn() -> Result<Attempt, String>) -> Result<usize, String> {
        let handles = self.with_state(|s| {
            let mut h: Vec<String> = s.ready.take().map(|v| v.handle).into_iter().collect();
            if let Some(pr) = s.provisioning.take() {
                h.extend(pr.vmid);
            }
            h.retain(|id| !s.leases.iter().any(|l| &l.vm.handle == id));
            h
        })?;
        let mut released = 0;
        for h in &handles {
            match self.release_inner(h, ProcId::current(), true, factory) {
                Ok(()) => released += 1,
                Err(e) => eprintln!("{e}"),
            }
        }
        Ok(released)
    }

    /// What a drain decides on, read under the pool's lock.
    pub fn drain_view(&self) -> Result<DrainView, String> {
        self.with_state(|s| drain_view_of(s))
    }

    /// Releases `handle` as a drain does: refused while any lease holds it (re-checked under
    /// the lock), then destroyed and verified.
    pub fn release_idle(&self, handle: &str, factory: &dyn Fn() -> Result<Attempt, String>) -> Result<(), String> {
        self.release_inner(handle, ProcId::current(), true, factory)
    }

    /// Releases the warm VM once it has sat ready for `idle`. A leased VM is never touched.
    /// Returns how many it released.
    pub fn drain_idle(&self, idle: Duration, factory: &dyn Fn() -> Result<Attempt, String>) -> Result<usize, String> {
        let Some((handle, why)) = self.with_state(|s| drain_choice(&drain_view_of(s), idle.as_secs(), now()))? else {
            return Ok(0);
        };
        eprintln!("round-vm: releasing warm VM {handle}: {why}");
        self.release_inner(&handle, ProcId::current(), true, factory)?;
        Ok(1)
    }

    /// Claims the pool for a template refresh: refused (with the reason) while a round holds
    /// a lease, a provision is in flight, or another refresh runs. While claimed, `acquire`
    /// waits, so no round starts on a VM the refresh is about to recycle.
    pub fn begin_refresh(&self, me: ProcId) -> Result<Result<(), String>, String> {
        self.with_state(|s| {
            if let Some(r) = s.refreshing.filter(|r| r.alive()) {
                return Err(format!("another refresh (pid {}) holds the pool", r.pid));
            }
            let (dead, live): (Vec<Lease>, Vec<Lease>) =
                s.leases.drain(..).partition(|l| l.stale());
            s.leases = live;
            for l in dead {
                eprintln!(
                    "round-vm: reaping VM {} (leased since {}): its lease holder is gone",
                    l.vm.handle, l.since
                );
                s.note(&l.vm.handle, VmState::Doomed, "its lease holder is gone");
                s.doomed.push(l.vm.handle);
            }
            if let Some(l) = s.leases.first() {
                return Err(format!(
                    "a round holds VM {} (leased since {})",
                    l.vm.handle, l.since
                ));
            }
            if s.provisioning
                .as_ref()
                .map(|p| p.owner.alive())
                .unwrap_or(false)
            {
                return Err("a VM is being provisioned for a round".into());
            }
            s.refreshing = Some(me);
            Ok(())
        })
    }

    pub fn end_refresh(&self, me: ProcId) {
        let _ = self.with_state(|s| {
            if s.refreshing == Some(me) {
                s.refreshing = None;
            }
        });
    }

    /// The VMs `owner` holds leases on, without releasing them.
    pub fn leased_to(&self, owner: ProcId) -> Vec<Vm> {
        self.with_state(|s| {
            s.leases
                .iter()
                .filter(|l| l.owner == Some(owner))
                .map(|l| l.vm.clone())
                .collect()
        })
        .unwrap_or_default()
    }

    /// Releases every VM `owner` holds: its leases and a provision it had in flight (a `run`
    /// being interrupted).
    pub fn release_owned_by(&self, owner: ProcId, factory: &dyn Fn() -> Result<Attempt, String>) {
        let handles = self
            .with_state(|s| {
                let mut h: Vec<String> = s
                    .leases
                    .iter()
                    .filter(|l| l.owner == Some(owner))
                    .map(|l| l.vm.handle.clone())
                    .collect();
                if let Some(pr) = s.provisioning.as_ref().filter(|pr| pr.owner == owner) {
                    h.extend(pr.vmid.clone());
                    s.provisioning = None;
                }
                h
            })
            .unwrap_or_default();
        for h in handles {
            if let Err(e) = self.release(&h, owner, factory) {
                eprintln!("{e}");
            }
        }
    }

    /// Starts the one background provision when nothing is ready, in flight or being refreshed:
    /// the warm spare a due pass finds waiting. Returns whether it started one.
    pub fn ensure_spare(&self, spawner: &dyn Spawner) -> Result<bool, String> {
        self.with_state(|s| {
            let busy = s.ready.is_some()
                || !s.leases.is_empty()
                || s.provisioning
                    .as_ref()
                    .map(|p| p.owner.alive())
                    .unwrap_or(false)
                || s.refreshing.map(|r| r.alive()).unwrap_or(false);
            if busy {
                return Ok(false);
            }
            let owner = spawner.spawn_next()?;
            s.provisioning = Some(Provisioning {
                owner,
                vmid: None,
                since: now(),
            });
            Ok(true)
        })?
    }

    /// `status --json`: the pool as the event log records it.
    pub fn status_json(&self) -> Result<String, String> {
        let mut s = read_state(&self.state_file())?;
        s.adopt_untracked();
        let t = now();
        let age = |since: u64| t.saturating_sub(since);
        let vms: Vec<_> = s
            .vms()
            .into_iter()
            .map(|(vm, state, since, reason)| {
                let addr = s.ready.iter().map(|v| (&v.handle, &v.addr)).chain(s.leases.iter().map(|l| (&l.vm.handle, &l.vm.addr))).find(|(h, _)| **h == vm).map(|(_, a)| a.clone());
                serde_json::json!({"vm": vm, "state": state.as_str(), "since": since, "age_secs": age(since), "reason": reason, "addr": addr})
            })
            .collect();
        let leases: Vec<_> = s
            .leases
            .iter()
            .map(|l| serde_json::json!({"vm": l.vm.handle, "addr": l.vm.addr, "owner": l.owner.map(|o| o.to_string()), "cmd": l.owner.map(|o| owner_cmd(o.pid)), "since": l.since, "age_secs": age(l.since), "run": l.run, "held": l.held, "held_since": l.held.then_some(if l.kept_at > 0 { l.kept_at } else { l.since }), "held_age_secs": l.held.then(|| age(if l.kept_at > 0 { l.kept_at } else { l.since })), "why": l.held.then_some("held for results")}))
            .collect();
        let doomed: Vec<_> = s
            .doomed
            .iter()
            .map(|h| {
                let since = s
                    .events
                    .iter()
                    .rev()
                    .find(|e| &e.vm == h)
                    .map_or(0, |e| e.at);
                serde_json::json!({"vm": h, "since": since, "age_secs": age(since)})
            })
            .collect();
        let tail = s.events.len().saturating_sub(50);
        let v = serde_json::json!({
            "ready": s.ready.as_ref().map(|v| serde_json::json!({"vm": v.handle, "addr": v.addr})),
            "provisioning": s.provisioning.as_ref().filter(|p| p.owner.alive()).map(|p| serde_json::json!({"owner": p.owner.to_string(), "vm": p.vmid, "since": p.since, "age_secs": age(p.since)})),
            "refreshing": s.refreshing.filter(|r| r.alive()).map(|r| r.to_string()),
            "outage": s.outage.as_ref().map(|o| serde_json::json!({"reason": o.reason, "since": o.since, "age_secs": age(o.since)})),
            "template": crate::template::Record::read(&self.state_dir).map(|r| serde_json::json!({"vmid": r.vmid, "image": r.image, "recipe_sha": r.recipe_sha})),
            "leases": leases,
            "doomed": doomed,
            "vms": vms,
            "events": &s.events[tail..],
        });
        serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
    }

    /// The three `status` lines.
    pub fn status(&self) -> Result<String, String> {
        let s = read_state(&self.state_file())?;
        let ready = s
            .ready
            .map(|v| format!("{} {}", v.handle, v.addr))
            .unwrap_or_else(|| "none".into());
        let prov = s
            .provisioning
            .filter(|p| p.owner.alive())
            .map(|p| format!("pid {}", p.owner.pid))
            .unwrap_or_else(|| "none".into());
        let outage = s.outage.map(|o| o.reason).unwrap_or_else(|| "none".into());
        Ok(format!(
            "ready: {ready}\nprovisioning: {prov}\noutage: {outage}\n"
        ))
    }
}

fn owner_cmd(pid: u32) -> Vec<String> {
    let raw = std::fs::read(format!("{}/{pid}/cmdline", system_paths::PROC)).unwrap_or_default();
    raw.split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

/// The facts a drain decides on: the ready VM and the epoch seconds it became ready, the
/// handles a lease holds, and whether a template refresh is alive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrainView {
    pub ready: Option<(String, u64)>,
    pub leased: Vec<String>,
    pub refreshing_alive: bool,
}

fn drain_view_of(s: &PoolState) -> DrainView {
    let ready = s.ready.as_ref().map(|v| {
        let since = s.vms().into_iter().find(|(h, st, _, _)| *h == v.handle && *st == VmState::Ready).map_or(now(), |(_, _, at, _)| at);
        (v.handle.clone(), since)
    });
    DrainView { ready, leased: s.leases.iter().map(|l| l.vm.handle.clone()).collect(), refreshing_alive: s.refreshing.is_some_and(|r| r.alive()) }
}

/// The drain's decision, pure: the handle to release and why, or nothing. Nothing when no VM
/// is ready, a lease holds it, or a refresh is alive; otherwise once it has sat ready `idle_secs`.
pub fn drain_choice(v: &DrainView, idle_secs: u64, now_secs: u64) -> Option<(String, String)> {
    let (handle, since) = v.ready.as_ref()?;
    if v.leased.iter().any(|l| l == handle) || v.refreshing_alive {
        return None;
    }
    let age = now_secs.saturating_sub(*since);
    (age >= idle_secs).then(|| (handle.clone(), format!("idle {age}s past the {idle_secs}s bound")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{FakeAlarm, FakeProvider, Step, TempDir};
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};

    const T: Timing = Timing {
        boot_tries: 2,
        poll: Duration::ZERO,
        gone_tries: 2,
    };

    fn pool(d: &TempDir, max_retries: u32) -> Pool {
        Pool {
            state_dir: d.path().join("state"),
            retry_interval: Duration::ZERO,
            max_retries,
            wait_poll: Duration::from_millis(10),
            acquire_deadline: Duration::ZERO,
        }
    }

    fn attempt(p: &FakeProvider) -> Attempt {
        Attempt {
            provider: Box::new(p.clone()),
            iface: "ens18".into(),
            ssh_user: "root".into(),
            pubkey: "k".into(),
            timing: T,
        }
    }

    /// Records spawns; hands back the test process's own identity as the "background"
    /// provisioner, so a later `provision_background` in the test is the recorded owner.
    #[derive(Default)]
    struct FakeSpawner(Mutex<u32>);
    impl Spawner for FakeSpawner {
        fn spawn_next(&self) -> Result<ProcId, String> {
            *self.0.lock().unwrap() += 1;
            Ok(ProcId::current())
        }
    }
    impl FakeSpawner {
        fn count(&self) -> u32 {
            *self.0.lock().unwrap()
        }
    }

    fn dead_proc() -> ProcId {
        let me = ProcId::current();
        ProcId {
            pid: me.pid,
            start: me.start + 12345,
        }
    }

    #[test_id(tn02qim)]
    #[test]
    fn a_failed_attempt_wakes_on_a_freed_slot_not_the_retry_interval() {
        let d = TempDir::new();
        let mut pl = pool(&d, 1);
        pl.retry_interval = Duration::from_secs(60);
        let before = pl.slot_signature().unwrap();
        pl.with_state(|s| {
            s.provisioning = Some(Provisioning {
                owner: ProcId::current(),
                vmid: None,
                since: now(),
            })
        })
        .unwrap();
        assert_eq!(pl.wait_for_freed_slot(before).unwrap(), Woke::Changed);
    }

    #[test_id(t1vhwc3)]
    #[test]
    fn an_unchanged_pool_waits_out_the_retry_interval_cap() {
        let d = TempDir::new();
        let mut pl = pool(&d, 1);
        pl.retry_interval = Duration::from_millis(60);
        let before = pl.slot_signature().unwrap();
        let started = std::time::Instant::now();
        assert_eq!(pl.wait_for_freed_slot(before).unwrap(), Woke::Capped);
        // clock-safe: cap on a wait for the counter or the Capped wake the pool under test produces
        assert!(started.elapsed() >= Duration::from_millis(60));
    }

    #[test_id(t8ke65o)]
    #[test]
    fn cold_acquire_provisions_and_leases_with_no_spare_beside_it() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let (vm, mode) = pl
            .acquire(
                &Deps {
                    factory: &f,
                    alarm: &alarm,
                    spawner: &sp,
                },
                None,
            )
            .unwrap();
        assert_eq!(mode, AcquireMode::Cold);
        assert_eq!(
            sp.count(),
            0,
            "the leased VM is the hypervisor's one round VM: no spare beside it"
        );
        let s = read_state(&pl.state_file()).unwrap();
        assert_eq!(s.leases.len(), 1);
        assert_eq!(s.leases[0].vm, vm);
        assert!(
            s.provisioning.is_none(),
            "no background provision beside a leased VM"
        );
        assert!(alarm.sent().is_empty());
    }

    #[test_id(t4f0m7d)]
    #[test]
    fn warm_acquire_returns_the_ready_vm_and_starts_exactly_one_more_provision() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
            spawner: &sp,
        };
        let (first, _) = pl.acquire(&deps, None).unwrap();
        pl.release(&first.handle, ProcId::current(), &f).unwrap();
        assert!(
            pl.ensure_spare(&sp).unwrap(),
            "with nothing leased the spare starts"
        );
        pl.provision_background(&f).unwrap();
        let ready = read_state(&pl.state_file())
            .unwrap()
            .ready
            .expect("background provision left a ready VM");
        assert_ne!(ready.handle, first.handle);

        let (second, mode) = pl.acquire(&deps, None).unwrap();
        assert_eq!(mode, AcquireMode::Warm);
        assert_eq!(second, ready);
        assert_eq!(
            sp.count(),
            1,
            "only the spare started after the release; none beside a leased VM"
        );
        assert_eq!(
            fp.count("clone"),
            2,
            "the warm acquire cloned nothing itself"
        );
        assert!(read_state(&pl.state_file()).unwrap().ready.is_none());
    }

    #[test_id(tsoaf7d)]
    #[test]
    fn a_ready_vm_that_died_is_destroyed_and_replaced_cold() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
            spawner: &sp,
        };
        let (first, _) = pl.acquire(&deps, None).unwrap();
        pl.release(&first.handle, ProcId::current(), &f).unwrap();
        assert!(
            pl.ensure_spare(&sp).unwrap(),
            "with nothing leased the spare starts"
        );
        pl.provision_background(&f).unwrap();
        let ready = read_state(&pl.state_file()).unwrap().ready.unwrap();
        fp.kill(&ready.handle);
        let (vm, mode) = pl.acquire(&deps, None).unwrap();
        assert_eq!(mode, AcquireMode::Cold);
        assert_ne!(vm.handle, ready.handle);
        assert!(
            fp.name(&ready.handle).is_none(),
            "the dead ready VM was destroyed"
        );
    }

    #[test_id(tjyeveo)]
    #[test]
    fn background_provision_never_makes_a_second_ready_vm() {
        let d = TempDir::new();
        let fp = FakeProvider::new();
        let pl = pool(&d, 1);
        pl.with_state(|s| {
            s.ready = Some(Vm {
                handle: "7".into(),
                addr: "a".into(),
            });
            s.provisioning = Some(Provisioning {
                owner: ProcId::current(),
                vmid: None,
                since: 0,
            });
        })
        .unwrap();
        let f = || Ok(attempt(&fp));
        assert!(pl.provision_background(&f).is_err());
        let s = read_state(&pl.state_file()).unwrap();
        assert_eq!(s.ready.unwrap().handle, "7");
        assert!(s.provisioning.is_none());
        assert!(
            fp.live_vms().is_empty(),
            "the extra VM was destroyed: {:?}",
            fp.live_vms()
        );
    }

    #[test_id(tgnzysk)]
    #[test]
    fn background_provision_runs_only_as_the_recorded_provisioner() {
        let d = TempDir::new();
        let fp = FakeProvider::new();
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        assert!(pl.provision_background(&f).is_err());
        assert_eq!(fp.count("clone"), 0);
    }

    #[test_id(ta5gopd)]
    #[test]
    fn acquire_waits_on_the_provision_in_flight_instead_of_starting_a_second() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = Arc::new(pool(&d, 1));
        pl.with_state(|s| {
            s.provisioning = Some(Provisioning {
                owner: ProcId::current(),
                vmid: None,
                since: 0,
            })
        })
        .unwrap();
        fp.plant("555", "round-555");
        let pl2 = Arc::clone(&pl);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let t = std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            while seen.load(std::sync::atomic::Ordering::SeqCst) < 2 {
                // clock-safe: cap on a wait for the counter or the Capped wake the pool under test produces
                assert!(t0.elapsed() < Duration::from_secs(30), "acquire never looped");
                std::thread::yield_now();
            }
            pl2.with_state(|s| {
                s.provisioning = None;
                s.ready = Some(Vm {
                    handle: "555".into(),
                    addr: "10.0.0.555".into(),
                });
            })
            .unwrap();
        });
        let f = || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(attempt(&fp))
        };
        let (vm, mode) = pl
            .acquire(
                &Deps {
                    factory: &f,
                    alarm: &alarm,
                    spawner: &sp,
                },
                None,
            )
            .unwrap();
        t.join().unwrap();
        assert_eq!(vm.handle, "555");
        assert_eq!(
            mode,
            AcquireMode::Cold,
            "it had to wait, so it was not warm"
        );
        assert_eq!(fp.count("clone"), 0, "no second provision was started");
    }

    #[test_id(tta7kf1)]
    #[test]
    fn a_dead_provisioner_s_vm_is_destroyed_by_the_next_acquire() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        fp.plant("444", "round-444");
        pl.with_state(|s| {
            s.provisioning = Some(Provisioning {
                owner: dead_proc(),
                vmid: Some("444".into()),
                since: 0,
            })
        })
        .unwrap();
        let f = || Ok(attempt(&fp));
        pl.acquire(
            &Deps {
                factory: &f,
                alarm: &alarm,
                spawner: &sp,
            },
            None,
        )
        .unwrap();
        assert!(fp.name("444").is_none());
    }

    #[test_id(tv3fcjx)]
    #[test]
    fn an_acquire_with_a_holder_writes_the_holder_with_the_lease() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let me = ProcId::current();
        let (vm, _) = pl
            .acquire_held(
                &Deps {
                    factory: &f,
                    alarm: &alarm,
                    spawner: &sp,
                },
                None,
                Some(me),
            )
            .unwrap();
        let s = read_state(&pl.state_file()).unwrap();
        let l = s.leases.iter().find(|l| l.vm == vm).unwrap();
        assert_eq!(l.holder, Some(me));
    }

    #[test_id(tquhv5p)]
    #[test]
    fn outage_alarms_once_and_never_fabricates_a_vm() {
        let d = TempDir::new();
        let (alarm, sp) = (FakeAlarm::default(), FakeSpawner::default());
        let pl = pool(&d, 3);
        let calls = Cell::new(0);
        let f = || {
            calls.set(calls.get() + 1);
            Err::<Attempt, _>("round-vm: PVE_TEMPLATE_VMID not set".to_string())
        };
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
            spawner: &sp,
        };
        let e = pl.acquire(&deps, None).unwrap_err();
        assert!(e.contains("giving up after 3"), "{e}");
        assert_eq!(calls.get(), 3, "config re-read on every attempt");
        assert_eq!(
            alarm.sent(),
            vec!["round-vm: PVE_TEMPLATE_VMID not set".to_string()]
        );
        assert!(read_state(&pl.state_file()).unwrap().leases.is_empty());

        // A later acquire in the same outage stays silent, even for a different reason.
        let fp = FakeProvider::new();
        fp.fail(Step::NextId);
        let g = || Ok(attempt(&fp));
        pl.acquire(
            &Deps {
                factory: &g,
                alarm: &alarm,
                spawner: &sp,
            },
            None,
        )
        .unwrap_err();
        assert_eq!(alarm.sent().len(), 1);
        assert!(pl
            .status()
            .unwrap()
            .contains("outage: round-vm: PVE_TEMPLATE_VMID not set"));

        // Success ends the outage; the next one alarms anew.
        fp.heal();
        let (healed, _) = pl
            .acquire(
                &Deps {
                    factory: &g,
                    alarm: &alarm,
                    spawner: &sp,
                },
                None,
            )
            .unwrap();
        assert!(pl.status().unwrap().contains("outage: none"));
        pl.release(&healed.handle, ProcId::current(), &g).unwrap();
        fp.fail(Step::Clone);
        pl.with_state(|s| s.provisioning = None).unwrap();
        pl.acquire(
            &Deps {
                factory: &g,
                alarm: &alarm,
                spawner: &sp,
            },
            None,
        )
        .unwrap_err();
        assert_eq!(alarm.sent().len(), 2);
        assert!(
            alarm.sent()[1].contains("clone refused"),
            "{:?}",
            alarm.sent()
        );
    }

    #[test_id(tk00dqn)]
    #[test]
    fn a_failure_is_never_cached_the_next_retry_rereads_and_succeeds() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 0);
        let calls = Cell::new(0);
        let f = || {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err("pve.env missing".to_string())
            } else {
                Ok(attempt(&fp))
            }
        };
        let (_, mode) = pl
            .acquire(
                &Deps {
                    factory: &f,
                    alarm: &alarm,
                    spawner: &sp,
                },
                None,
            )
            .unwrap();
        assert_eq!(mode, AcquireMode::Cold);
        assert_eq!(calls.get(), 3);
        assert_eq!(alarm.sent().len(), 1);
    }

    #[test_id(tr7d3qm)]
    #[test]
    fn failed_provisions_leak_nothing_across_retries() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        fp.fail(Step::FileWrite);
        let pl = pool(&d, 4);
        let f = || Ok(attempt(&fp));
        pl.acquire(
            &Deps {
                factory: &f,
                alarm: &alarm,
                spawner: &sp,
            },
            None,
        )
        .unwrap_err();
        assert_eq!(fp.count("clone"), 4);
        assert!(fp.live_vms().is_empty(), "{:?}", fp.live_vms());
        let s = read_state(&pl.state_file()).unwrap();
        assert!(s.provisioning.is_none() && s.doomed.is_empty() && s.leases.is_empty());
    }

    #[test_id(tjhjrcd)]
    #[test]
    fn an_undestroyable_vm_stays_doomed_and_is_retried() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        fp.fail(Step::Start);
        fp.fail(Step::Destroy);
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        pl.acquire(
            &Deps {
                factory: &f,
                alarm: &alarm,
                spawner: &sp,
            },
            None,
        )
        .unwrap_err();
        assert_eq!(
            read_state(&pl.state_file()).unwrap().doomed,
            vec!["100".to_string()]
        );
        fp.heal();
        pl.acquire(
            &Deps {
                factory: &f,
                alarm: &alarm,
                spawner: &sp,
            },
            None,
        )
        .unwrap();
        assert!(fp.name("100").is_none());
        assert!(read_state(&pl.state_file()).unwrap().doomed.is_empty());
    }

    #[test_id(tjr5p4y)]
    #[test]
    fn release_destroys_verifies_and_forgets_the_lease() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let (vm, _) = pl
            .acquire(
                &Deps {
                    factory: &f,
                    alarm: &alarm,
                    spawner: &sp,
                },
                None,
            )
            .unwrap();
        pl.release(&vm.handle, ProcId::current(), &f).unwrap();
        assert!(fp.name(&vm.handle).is_none());
        let s = read_state(&pl.state_file()).unwrap();
        assert!(s.leases.is_empty() && s.doomed.is_empty());
    }

    #[test_id(tnc94fn)]
    #[test]
    fn release_refuses_a_vm_leased_to_another_live_run_and_names_it() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let holder = ProcId::current();
        let (vm, _) = pl
            .acquire(
                &Deps {
                    factory: &f,
                    alarm: &alarm,
                    spawner: &sp,
                },
                Some(holder),
            )
            .unwrap();
        let stranger = ProcId {
            pid: holder.pid,
            start: holder.start + 1,
        };
        let e = pl.release(&vm.handle, stranger, &f).unwrap_err();
        assert!(
            e.contains("refusing") && e.contains(&holder.to_string()),
            "{e}"
        );
        assert!(fp.name(&vm.handle).is_some());
        assert_eq!(fp.count("stop"), 0);
        assert_eq!(fp.count("destroy"), 0);
        assert_eq!(read_state(&pl.state_file()).unwrap().leases.len(), 1);
        pl.release(&vm.handle, holder, &f).unwrap();
        assert!(fp.name(&vm.handle).is_none());
    }

    #[test_id(txdg5gi)]
    #[test]
    fn a_lease_whose_acquiring_process_died_is_reaped_and_refresh_proceeds() {
        let d = TempDir::new();
        let fp = FakeProvider::new();
        fp.plant("321", "round-321");
        let pl = pool(&d, 1);
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: Vm {
                    handle: "321".into(),
                    addr: "x".into(),
                },
                owner: None,
                since: 0,
                holder: Some(dead_proc()),
                held: false,
                kept_at: 0,
                pulling: None,
                run: None,
                pulled: false,
            });
        })
        .unwrap();
        pl.begin_refresh(ProcId::current()).unwrap().unwrap();
        let att = attempt(&fp);
        pl.reap_dead_holders(&att);
        assert!(fp.name("321").is_none());
        assert!(read_state(&pl.state_file()).unwrap().leases.is_empty());
    }

    #[test_id(t5wrs61)]
    #[test]
    fn a_lease_held_by_a_live_acquirer_blocks_refresh() {
        let d = TempDir::new();
        let pl = pool(&d, 1);
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: Vm {
                    handle: "322".into(),
                    addr: "x".into(),
                },
                owner: None,
                since: 0,
                holder: Some(ProcId::current()),
                held: false,
                kept_at: 0,
                pulling: None,
                run: None,
                pulled: false,
            });
        })
        .unwrap();
        assert!(pl.begin_refresh(ProcId::current()).unwrap().is_err());
    }

    #[test_id(tcv38sq)]
    #[test]
    fn a_stale_lease_is_released_by_anyone() {
        let d = TempDir::new();
        let fp = FakeProvider::new();
        fp.plant("311", "round-311");
        let pl = pool(&d, 1);
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: Vm {
                    handle: "311".into(),
                    addr: "x".into(),
                },
                owner: Some(dead_proc()),
                since: 0,
                holder: None,
                held: false,
                kept_at: 0,
                pulling: None,
                run: None,
                pulled: false,
            })
        })
        .unwrap();
        let f = || Ok(attempt(&fp));
        pl.release("311", ProcId::current(), &f).unwrap();
        assert!(fp.name("311").is_none());
    }

    #[test_id(tpre85w)]
    #[test]
    fn release_refuses_a_vm_that_is_not_ours() {
        let d = TempDir::new();
        let fp = FakeProvider::new();
        fp.plant("9000", "ci-template");
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let e = pl.release("9000", ProcId::current(), &f).unwrap_err();
        assert!(e.contains("refusing"), "{e}");
        assert!(fp.name("9000").is_some());
        assert!(read_state(&pl.state_file()).unwrap().doomed.is_empty());
    }

    #[test_id(tjailuy)]
    #[test]
    fn release_owned_by_frees_only_that_owner_s_vms() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
            spawner: &sp,
        };
        let me = ProcId::current();
        let (mine, _) = pl.acquire(&deps, Some(me)).unwrap();
        pl.with_state(|s| s.provisioning = None).unwrap();
        let theirs = Vm {
            handle: "888".into(),
            addr: "10.0.0.88".into(),
        };
        fp.plant("888", "round-888");
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: theirs.clone(),
                owner: None,
                since: 0,
                holder: None,
                held: false,
                kept_at: 0,
                pulling: None,
                run: None,
                pulled: false,
            })
        })
        .unwrap();
        fp.plant("777", "round-777");
        pl.with_state(|s| {
            s.provisioning = Some(Provisioning {
                owner: me,
                vmid: Some("777".into()),
                since: 0,
            })
        })
        .unwrap();
        pl.release_owned_by(me, &f);
        assert!(fp.name(&mine.handle).is_none());
        assert!(
            fp.name("777").is_none(),
            "its provision in flight is destroyed too"
        );
        assert!(fp.name(&theirs.handle).is_some());
        assert!(read_state(&pl.state_file()).unwrap().provisioning.is_none());
    }

    #[test_id(tqconcd)]
    #[test]
    fn recycle_destroys_the_warm_vm_and_the_provision_but_not_a_lease() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
            spawner: &sp,
        };
        let (leased, _) = pl.acquire(&deps, None).unwrap();
        fp.plant("201", "round-201");
        fp.plant("202", "round-202");
        pl.with_state(|s| {
            s.ready = Some(Vm {
                handle: "201".into(),
                addr: "10.0.0.1".into(),
            });
            s.provisioning = Some(Provisioning {
                owner: ProcId::current(),
                vmid: Some("202".into()),
                since: 0,
            });
        })
        .unwrap();
        assert_eq!(pl.recycle(&f).unwrap(), 2);
        assert!(fp.name("201").is_none() && fp.name("202").is_none());
        assert!(
            fp.name(&leased.handle).is_some(),
            "a run in progress keeps its VM"
        );
        let s = read_state(&pl.state_file()).unwrap();
        assert!(s.ready.is_none() && s.provisioning.is_none() && s.doomed.is_empty());
    }

    #[test_id(tc9wglj)]
    #[test]
    fn a_refresh_is_refused_while_a_round_holds_a_vm_and_blocks_acquire_while_it_runs() {
        let d = TempDir::new();
        let pl = pool(&d, 3);
        let me = ProcId::current();
        let fp = FakeProvider::new();
        let f = || Ok(attempt(&fp));
        let sp = FakeSpawner::default();
        let al = FakeAlarm::default();
        let deps = Deps {
            factory: &f,
            alarm: &al,
            spawner: &sp,
        };
        pl.acquire(&deps, Some(me)).unwrap();
        let why = pl.begin_refresh(me).unwrap().unwrap_err();
        assert!(why.contains("a round holds VM"), "{why}");
        pl.with_state(|s| s.leases.clear()).unwrap();
        pl.with_state(|s| s.provisioning = None).unwrap();
        pl.begin_refresh(me).unwrap().unwrap();
        assert!(pl
            .begin_refresh(me)
            .unwrap()
            .unwrap_err()
            .contains("another refresh"));
        pl.end_refresh(me);
        assert!(pl.with_state(|s| s.refreshing).unwrap().is_none());
    }

    fn warm(pl: &Pool, fp: &FakeProvider, age: u64) {
        fp.plant("201", "round-201");
        pl.with_state(|s| {
            s.note("201", VmState::Provisioning, "test");
            s.note("201", VmState::Ready, "test");
            s.ready = Some(Vm {
                handle: "201".into(),
                addr: "10.0.0.1".into(),
            });
            for e in s.events.iter_mut().filter(|e| e.vm == "201") {
                e.at = now() - age;
            }
        })
        .unwrap();
    }

    #[test_id(to7lowe)]
    #[test]
    fn in_local_mode_a_warm_vm_is_released_only_past_the_idle_bound() {
        let d = TempDir::new();
        let (fp, pl) = (FakeProvider::new(), pool(&d, 1));
        let f = || Ok(attempt(&fp));
        warm(&pl, &fp, 100);
        assert_eq!(
            pl.drain_idle(Duration::from_secs(1800), &f).unwrap(),
            0
        );
        assert!(fp.name("201").is_some());
        warm(&pl, &fp, 1801);
        assert_eq!(
            pl.drain_idle(Duration::from_secs(1800), &f).unwrap(),
            1
        );
        assert!(fp.name("201").is_none());
    }

    #[test_id(t5pbpm1)]
    #[test]
    fn draining_never_touches_a_vm_a_live_round_holds() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
            spawner: &sp,
        };
        let (leased, _) = pl.acquire(&deps, Some(ProcId::current())).unwrap();
        warm(&pl, &fp, 99999);
        pl.drain_idle(Duration::ZERO, &f).unwrap();
        assert!(fp.name(&leased.handle).is_some(), "the leased VM survives");
        assert!(read_state(&pl.state_file())
            .unwrap()
            .leases
            .iter()
            .any(|l| l.vm.handle == leased.handle));
    }

    #[test_id(ttun8ed)]
    #[test]
    fn a_recycle_never_destroys_a_vm_another_caller_leases() {
        let d = TempDir::new();
        let pl = pool(&d, 3);
        let fp = FakeProvider::new();
        let f = || Ok(attempt(&fp));
        let sp = FakeSpawner::default();
        let al = FakeAlarm::default();
        let deps = Deps {
            factory: &f,
            alarm: &al,
            spawner: &sp,
        };
        let (leased, _) = pl.acquire(&deps, None).unwrap();
        pl.with_state(|s| {
            s.ready = Some(leased.clone());
            s.provisioning = Some(Provisioning {
                owner: ProcId::current(),
                vmid: Some(leased.handle.clone()),
                since: 0,
            });
        })
        .unwrap();
        assert_eq!(pl.recycle(&f).unwrap(), 0);
        assert!(
            fp.name(&leased.handle).is_some(),
            "the leased VM is untouched"
        );
        assert!(pl.with_state(|s| s.leases.len()).unwrap() == 1);
    }

    #[test_id(t290sml)]
    #[test]
    fn status_reports_ready_provisioning_and_outage() {
        let d = TempDir::new();
        let pl = pool(&d, 1);
        assert_eq!(
            pl.status().unwrap(),
            "ready: none\nprovisioning: none\noutage: none\n"
        );
        pl.with_state(|s| {
            s.ready = Some(Vm {
                handle: "123".into(),
                addr: "192.168.1.149".into(),
            });
            s.provisioning = Some(Provisioning {
                owner: ProcId::current(),
                vmid: None,
                since: 0,
            });
            s.outage = Some(Outage {
                reason: "clone refused".into(),
                since: 0,
            });
        })
        .unwrap();
        assert_eq!(
            pl.status().unwrap(),
            format!(
                "ready: 123 192.168.1.149\nprovisioning: pid {}\noutage: clone refused\n",
                std::process::id()
            )
        );
        pl.with_state(|s| {
            s.provisioning = Some(Provisioning {
                owner: dead_proc(),
                vmid: None,
                since: 0,
            })
        })
        .unwrap();
        assert!(pl.status().unwrap().contains("provisioning: none"));
    }

    #[test_id(tjmgdll)]
    #[test]
    fn status_json_returns_exactly_the_recorded_state() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let (vm, _) = pl
            .acquire(
                &Deps {
                    factory: &f,
                    alarm: &alarm,
                    spawner: &sp,
                },
                None,
            )
            .unwrap();
        let j: serde_json::Value = serde_json::from_str(&pl.status_json().unwrap()).unwrap();
        assert_eq!(j["leases"][0]["vm"], vm.handle.as_str());
        assert_eq!(j["vms"][0]["state"], "leased");
        assert_eq!(j["vms"][0]["vm"], vm.handle.as_str());
        assert!(
            j["ready"].is_null()
                && j["template"].is_null()
                && j["doomed"].as_array().unwrap().is_empty()
        );
        assert!(
            j["provisioning"].is_null(),
            "no spare is provisioned beside a leased VM"
        );
        pl.release(&vm.handle, ProcId::current(), &f).unwrap();
        let j: serde_json::Value = serde_json::from_str(&pl.status_json().unwrap()).unwrap();
        assert!(
            j["leases"].as_array().unwrap().is_empty() && j["vms"].as_array().unwrap().is_empty()
        );
        assert_eq!(
            j["events"].as_array().unwrap().last().unwrap()["to"],
            "destroyed"
        );
    }

    #[test_id(tob0t6n)]
    #[test]
    fn status_json_names_when_a_lease_began_and_when_it_was_held_and_not_how_old_they_are_alone() {
        let d = TempDir::new();
        let pl = pool(&d, 1);
        let lease = |vm: &str, since: u64, held: bool, kept_at: u64| {
            serde_json::from_value::<crate::schema::Lease>(serde_json::json!({"vm": {"handle": vm, "addr": "10.0.0.9"}, "owner": null, "since": since, "held": held, "kept_at": kept_at, "run": "r-1"})).unwrap()
        };
        pl.with_state(|s| s.leases = vec![lease("109", 100, false, 0), lease("113", 200, true, 250), lease("114", 300, true, 0)]).unwrap();
        let j: serde_json::Value = serde_json::from_str(&pl.status_json().unwrap()).unwrap();
        let held_since: Vec<&serde_json::Value> = j["leases"].as_array().unwrap().iter().map(|l| &l["held_since"]).collect();
        assert_eq!(held_since, [&serde_json::Value::Null, &serde_json::json!(250), &serde_json::json!(300)], "a held lease is held since its keeping, else since it began");
        assert_eq!(j["leases"][0]["since"], 100);
    }

    #[test_id(tab4bva)]
    #[test]
    fn status_json_shows_a_doomed_vm_and_the_template() {
        let d = TempDir::new();
        let pl = pool(&d, 1);
        crate::template::Record {
            vmid: "900".into(),
            image: "reg:tag".into(),
            recipe_sha: None,
        }
        .write(&pl.state_dir)
        .unwrap_or_else(|_| {
            std::fs::create_dir_all(&pl.state_dir).unwrap();
            crate::template::Record {
                vmid: "900".into(),
                image: "reg:tag".into(),
                recipe_sha: None,
            }
            .write(&pl.state_dir)
            .unwrap();
        });
        pl.with_state(|s| s.doomed.push("77".into())).unwrap();
        let j: serde_json::Value = serde_json::from_str(&pl.status_json().unwrap()).unwrap();
        assert_eq!(
            (
                j["doomed"][0]["vm"].as_str(),
                j["template"]["vmid"].as_str()
            ),
            (Some("77"), Some("900"))
        );
        assert_eq!(j["vms"][0]["state"], "doomed");
    }

    #[test_id(t9a8gri)]
    #[test]
    fn a_warm_spare_is_started_only_when_nothing_is_ready_or_in_flight() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        assert!(pl.ensure_spare(&sp).unwrap());
        assert!(
            !pl.ensure_spare(&sp).unwrap(),
            "one provision in flight is the spare"
        );
        assert_eq!(sp.count(), 1);
        let f = || Ok(attempt(&fp));
        let _ = &alarm;
        pl.provision_background(&f).unwrap();
        assert!(!pl.ensure_spare(&sp).unwrap(), "a ready VM is the spare");
        assert_eq!(sp.count(), 1);
    }

    #[test_id(thatqcw)]
    #[test]
    fn no_warm_spare_is_started_while_a_local_round_vm_is_leased() {
        let d = TempDir::new();
        let (fp, alarm, sp) = (
            FakeProvider::new(),
            FakeAlarm::default(),
            FakeSpawner::default(),
        );
        let pl = pool(&d, 1);
        let f = || Ok(attempt(&fp));
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
            spawner: &sp,
        };
        let (vm, _) = pl.acquire(&deps, None).unwrap();
        assert_eq!(
            sp.count(),
            0,
            "a leased local VM must not get a warm spare beside it"
        );
        assert!(
            !pl.ensure_spare(&sp).unwrap(),
            "the leased VM is the hypervisor's one round VM"
        );
        pl.release(&vm.handle, ProcId::current(), &f).unwrap();
        assert!(
            pl.ensure_spare(&sp).unwrap(),
            "with nothing leased the spare may start"
        );
    }

    #[test_id(tbe7sl6)]
    #[test]
    fn a_vm_whose_results_are_being_pulled_outlives_the_held_bound_until_the_pin_drops() {
        let d = TempDir::new();
        let (fp, pl) = (FakeProvider::new(), pool(&d, 1));
        fp.plant("504", "round-504");
        let old = now() - crate::schema::HELD_BOUND_SECS - 5;
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: Vm {
                    handle: "504".into(),
                    addr: "x".into(),
                },
                owner: None,
                since: old,
                holder: None,
                held: true,
                kept_at: old,
                pulling: None,
                run: None,
                pulled: false,
            })
        })
        .unwrap();
        {
            let _pin = pl.pin_pull("504");
            pl.reap_dead_holders(&attempt(&fp));
            assert!(fp.name("504").is_some(), "destroyed while its results were still being pulled");
        }
        pl.reap_dead_holders(&attempt(&fp));
        assert!(fp.name("504").is_none(), "the pin must not outlive the pull");
    }

    #[test_id(ttuxsff)]
    #[test]
    fn a_sweep_drops_leases_on_vanished_or_reused_handles_and_keeps_ours() {
        let d = TempDir::new();
        let fp = FakeProvider::new();
        fp.plant("111", "round-111");
        fp.plant("112", "round-112");
        fp.plant_tagged("113", "round-113", "");
        let pl = pool(&d, 1);
        let kept = |h: &str| Lease {
            vm: Vm {
                handle: h.into(),
                addr: "x".into(),
            },
            owner: None,
            since: now(),
            holder: None,
            held: true,
            kept_at: 0,
            pulling: None,
            run: None,
            pulled: false,
        };
        pl.with_state(|s| {
            for h in ["110", "113", "112", "111"] {
                s.leases.push(kept(h));
                s.note(h, VmState::Leased, "test");
            }
        })
        .unwrap();
        pl.reap_dead_holders(&attempt(&fp));
        let s = read_state(&pl.state_file()).unwrap();
        let left: Vec<&str> = s.leases.iter().map(|l| l.vm.handle.as_str()).collect();
        assert_eq!(left, ["112", "111"]);
        assert_eq!(s.state_of("110"), Some(VmState::Destroyed));
        assert_eq!(s.state_of("113"), Some(VmState::Destroyed));
        assert!(s.doomed.is_empty());
        assert_eq!(
            fp.name("113").as_deref(),
            Some("round-113"),
            "the machine now holding the reused handle must survive"
        );
        assert_eq!(fp.count("destroy"), 0);
    }

    #[test_id(tj3x0tm)]
    #[test]
    fn a_held_lease_whose_pull_completed_is_gone_at_the_next_pool_operation() {
        let d = TempDir::new();
        let (fp, pl) = (FakeProvider::new(), pool(&d, 1));
        fp.plant("501", "round-501");
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: Vm {
                    handle: "501".into(),
                    addr: "x".into(),
                },
                owner: None,
                since: now(),
                holder: None,
                held: true,
                kept_at: now(),
                pulling: None,
                run: Some("r-auto-7".into()),
                pulled: false,
            })
        })
        .unwrap();
        pl.reap_dead_holders(&attempt(&fp));
        assert_eq!(
            read_state(&pl.state_file()).unwrap().leases.len(),
            1,
            "a held lease whose results are wanted stays"
        );
        pl.mark_pulled("501");
        pl.reap_dead_holders(&attempt(&fp));
        assert!(read_state(&pl.state_file()).unwrap().leases.is_empty());
    }

    #[test_id(t3m90k3)]
    #[test]
    fn a_held_lease_never_pulled_ends_at_the_bound_with_an_event() {
        let d = TempDir::new();
        let (fp, pl) = (FakeProvider::new(), pool(&d, 1));
        fp.plant("502", "round-502");
        let old = now() - crate::schema::HELD_BOUND_SECS - 5;
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: Vm {
                    handle: "502".into(),
                    addr: "x".into(),
                },
                owner: None,
                since: old,
                holder: None,
                held: true,
                kept_at: old,
                pulling: None,
                run: Some("r-auto-8".into()),
                pulled: false,
            })
        })
        .unwrap();
        pl.reap_dead_holders(&attempt(&fp));
        let s = read_state(&pl.state_file()).unwrap();
        assert!(s.leases.is_empty());
        assert!(
            s.events
                .iter()
                .any(|e| e.vm == "502" && e.reason.contains("held past the bound")),
            "{:?}",
            s.events
        );
    }

    #[test_id(tkiexid)]
    #[test]
    fn the_status_names_the_run_a_lease_is_held_for() {
        let d = TempDir::new();
        let pl = pool(&d, 1);
        pl.with_state(|s| {
            s.leases.push(Lease {
                vm: Vm {
                    handle: "503".into(),
                    addr: "x".into(),
                },
                owner: None,
                since: now(),
                holder: None,
                held: true,
                kept_at: now(),
                pulling: None,
                run: Some("r-auto-9".into()),
                pulled: false,
            })
        })
        .unwrap();
        let j: serde_json::Value = serde_json::from_str(&pl.status_json().unwrap()).unwrap();
        assert_eq!(
            (
                j["leases"][0]["run"].as_str(),
                j["leases"][0]["held"].as_bool()
            ),
            (Some("r-auto-9"), Some(true))
        );
    }
}

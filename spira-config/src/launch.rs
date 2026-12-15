//! Launch profiles and the weighted policy that assigns a bead one: the declared profiles, their
//! refusal when a policy cannot be honoured, and the pure pick from a bead id and the policy.

use crate::{LaunchProfileSection, PersonaSection, SpiraToml, LOCAL_EXECUTOR};
use lifecycle::bead::LaunchAssignment;
use std::collections::BTreeMap;

/// One profile as a bead is assigned it: the executor resolved to a name, nothing left unset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub executor: String,
    pub agent: String,
    pub model: String,
}

/// A persona's `launch_policy` with each named profile resolved against the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub version: String,
    pub weights: BTreeMap<String, u32>,
    pub profiles: BTreeMap<String, Profile>,
}

impl Policy {
    /// The profile this bead gets: a pure function of the bead id and the policy's content.
    pub fn assign(&self, bead: &str) -> LaunchAssignment {
        let name = pick(bead, &self.weights).expect("a read policy has a positive total weight");
        self.assignment_of(&self.profiles[name])
    }

    pub fn assignment_of(&self, p: &Profile) -> LaunchAssignment {
        LaunchAssignment {
            profile: p.name.clone(),
            executor: p.executor.clone(),
            agent: p.agent.clone(),
            model: p.model.clone(),
            policy_version: self.version.clone(),
        }
    }
}

/// The digest of a policy's content: its profile names and weights.
pub fn policy_version(weights: &BTreeMap<String, u32>) -> String {
    let mut text = String::new();
    for (name, w) in weights {
        text.push_str(&format!("{name}={w}\n"));
    }
    crate::input_hash::sha256_hex(text.as_bytes())
}

/// The profile `bead` is assigned under `weights`: the same one for the same bead and policy
/// content, in proportion to the weights across beads, never one of weight 0.
pub fn pick<'a>(bead: &str, weights: &'a BTreeMap<String, u32>) -> Option<&'a str> {
    let total: u64 = weights.values().map(|w| u64::from(*w)).sum();
    if total == 0 {
        return None;
    }
    let digest =
        crate::input_hash::sha256_hex(format!("{}\n{bead}", policy_version(weights)).as_bytes());
    let mut at = u64::from_str_radix(&digest[..16], 16).ok()? % total;
    for (name, w) in weights {
        let w = u64::from(*w);
        if at < w {
            return Some(name);
        }
        at -= w;
    }
    None
}

/// `persona`'s policy in `doc`: `None` when it sets none. Refuses, naming the key, one that names
/// an undeclared profile, sums to 0, or names a profile whose executor is not registered.
pub fn policy_of(doc: &SpiraToml, persona: &str) -> Result<Option<Policy>, String> {
    let Some(p) = doc.persona.get(persona) else {
        return Ok(None);
    };
    policy_in(doc, persona, p)
}

fn policy_in(doc: &SpiraToml, persona: &str, p: &PersonaSection) -> Result<Option<Policy>, String> {
    if p.launch_policy.is_empty() {
        return Ok(None);
    }
    let key = format!("persona.{persona}.launch_policy");
    let mut profiles = BTreeMap::new();
    for name in p.launch_policy.keys() {
        let s = doc
            .launch_profile
            .get(name)
            .ok_or_else(|| undeclared(&key, name))?;
        profiles.insert(name.clone(), profile_of(doc, name, s)?);
    }
    if p.launch_policy.values().all(|w| *w == 0) {
        return Err(zero_total(&key));
    }
    Ok(Some(Policy {
        version: policy_version(&p.launch_policy),
        weights: p.launch_policy.clone(),
        profiles,
    }))
}

/// Whether `persona` runs on at least one registered executor: a profile its `launch_policy`
/// weights above 0, else its own `executor`. An executor or profile the document does not
/// register counts as none.
pub fn runs_on_registered(doc: &SpiraToml, persona: &str) -> bool {
    let Some(p) = doc.persona.get(persona) else {
        return false;
    };
    let registered =
        |executor: &str| executor != LOCAL_EXECUTOR && doc.executor.contains_key(executor);
    if p.launch_policy.is_empty() {
        return p.executor.as_deref().is_some_and(registered);
    }
    p.launch_policy.iter().any(|(name, w)| {
        *w > 0
            && doc
                .launch_profile
                .get(name)
                .and_then(|s| s.executor.as_deref())
                .is_some_and(registered)
    })
}

/// `[launch_profile.<name>]` as a [`Profile`], its executor `local` or registered.
pub fn profile_of(
    doc: &SpiraToml,
    name: &str,
    s: &LaunchProfileSection,
) -> Result<Profile, String> {
    let executor = s
        .executor
        .clone()
        .unwrap_or_else(|| LOCAL_EXECUTOR.to_string());
    if executor != LOCAL_EXECUTOR && !doc.executor.contains_key(&executor) {
        return Err(unregistered(name, &executor));
    }
    Ok(Profile {
        name: name.to_string(),
        executor,
        agent: s.agent.clone(),
        model: s.model.clone(),
    })
}

fn undeclared(key: &str, profile: &str) -> String {
    format!(
        "{key} names profile {profile:?}, which is not declared: add [launch_profile.{profile}]"
    )
}

fn zero_total(key: &str) -> String {
    format!("{key} weights sum to 0: a policy needs at least one profile with a positive weight")
}

fn unregistered(profile: &str, executor: &str) -> String {
    format!("launch_profile.{profile}.executor names executor {executor:?}, which is not registered: add [executor.{executor}] with its command, or use {LOCAL_EXECUTOR:?}")
}

/// The document-level checks, on the raw TOML so a refusal names what the author wrote.
pub(crate) fn require_policies_resolve(root: &toml::Value) -> Result<(), String> {
    let registered = |name: &str| root.get("executor").and_then(|v| v.get(name)).is_some();
    let profiles = root.get("launch_profile").and_then(|v| v.as_table());
    for (name, s) in profiles.into_iter().flatten() {
        let key = format!("launch_profile.{name}");
        for field in ["agent", "model"] {
            if s.get(field)
                .and_then(|v| v.as_str())
                .is_none_or(str::is_empty)
            {
                return Err(format!("{key}.{field} must be a non-empty string"));
            }
        }
        if let Some(e) = s.get("executor").and_then(|v| v.as_str()) {
            if e != LOCAL_EXECUTOR && !registered(e) {
                return Err(unregistered(name, e));
            }
        }
    }
    let personas = root.get("persona").and_then(|v| v.as_table());
    for (name, p) in personas.into_iter().flatten() {
        let Some(policy) = p.get("launch_policy") else {
            continue;
        };
        let key = format!("persona.{name}.launch_policy");
        if crate::PERSONAS_NOT_STARTED_BY_DWARF.contains(&name.as_str()) {
            return Err(format!(
                "{key} is refused: {name} sessions are not started by dwarf and would ignore it"
            ));
        }
        let table = policy
            .as_table()
            .ok_or_else(|| format!("{key} must be a table of profile name to weight"))?;
        let mut total = 0i64;
        for (profile, w) in table {
            let w = w
                .as_integer()
                .filter(|w| *w >= 0)
                .ok_or_else(|| format!("{key}.{profile} must be a non-negative integer weight"))?;
            if profiles.is_none_or(|ps| !ps.contains_key(profile)) {
                return Err(undeclared(&key, profile));
            }
            total += w;
        }
        if total == 0 {
            return Err(zero_total(&key));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(personas: &str) -> SpiraToml {
        let text = format!(
            "[executor.remote]\ncommand = [\"/adapter\"]\n\n\
             [launch_profile.near]\nagent = \"a\"\n\n\
             [launch_profile.far]\nexecutor = \"remote\"\nagent = \"b\"\n\n\
             [launch_profile.ghost]\nexecutor = \"nowhere\"\nagent = \"c\"\n\n{personas}"
        );
        toml::from_str(&text).unwrap()
    }

    #[test_id(tr9rg01)]
    #[test]
    fn only_a_registered_executor_counts_and_an_unregistered_one_or_a_missing_profile_never_does() {
        let d = doc("[persona.reg]\nexecutor = \"remote\"\n\
             [persona.loc]\nexecutor = \"local\"\n\
             [persona.unreg]\nexecutor = \"nowhere\"\n\
             [persona.mixed]\nlaunch_policy = { near = 1, far = 1 }\n\
             [persona.zero]\nlaunch_policy = { near = 1, far = 0 }\n\
             [persona.ghost]\nlaunch_policy = { near = 1, ghost = 1 }\n\
             [persona.undeclared]\nlaunch_policy = { near = 1, nope = 1 }\n\
             [persona.plain]\nmodel = \"m\"\n");
        let got = |p: &str| runs_on_registered(&d, p);
        assert!(got("reg") && got("mixed"));
        for p in [
            "loc",
            "unreg",
            "zero",
            "ghost",
            "undeclared",
            "plain",
            "absent",
        ] {
            assert!(!got(p), "{p}");
        }
    }
}

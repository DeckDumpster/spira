//! The IO the scheduler's `sentinel-pass` reaches for through the sentinel library: CHECK 2b's
//! strand classification and its act (the strand library, in-process), and the incident event
//! line lib.sh's `spira_event` wrote (strand's in-process port of it).

/// strand's configuration from the one config door.
fn strand_cfg() -> Result<strand::config::Config, String> {
    strand::config::Config::resolve(&strand::config::Live::load())
}

/// The claimable set under one partition's predicate, from spira-claim in this process; a non-zero code is `Err`.
fn ready_in_process(
    labels: &str,
    exclude: &[String],
) -> Result<std::collections::HashSet<String>, String> {
    let argv = [
        "ready-count".to_string(),
        labels.to_string(),
        exclude.join(","),
        "--json".to_string(),
    ];
    let o = crate::claim::dispatch_in(&argv, &mut std::io::empty(), &|k| std::env::var(k).ok());
    if o.code != 0 {
        return Err(format!(
            "spira-claim ready-count {labels}: exit {}: {}",
            o.code,
            o.err.trim()
        ));
    }
    strand::probe::ready_ids(&o.out).map_err(|e| format!("spira-claim ready-count {labels}: {e}"))
}

static STRAND_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The strand classifications this process has read.
pub fn strand_reads() -> u64 {
    STRAND_READS.load(std::sync::atomic::Ordering::SeqCst)
}

/// CHECK 2b's read: every stranded item strand would act on or escalate, and every ended alarm it
/// has yet to clear, `<part>\t<kind>\t<id>\t<detail>`.
/// `Err` is an input strand could not read: no "nothing stranded" is concluded from it.
pub fn strand_observe() -> Result<Vec<String>, String> {
    STRAND_READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let cfg = strand_cfg()?;
    let c = strand::check::classify_live(&cfg, &ready_in_process)?;
    Ok(strand::check::observed(&cfg, &c))
}

/// CHECK 2b's act: `strand check`, in-process — the episode state, the mechanical fixes and the
/// escalations, under strand's own lock.
pub fn strand_act() -> Result<String, String> {
    let cfg = strand_cfg()?;
    let c = strand::check::classify_live(&cfg, &ready_in_process)?;
    match strand::check::check(&cfg, c, false) {
        0 => Ok("strand check ran".into()),
        rc => Err(format!("strand check exited {rc}")),
    }
}

/// lib.sh `spira_event <kind> <target> <title> <detail>`: one `events.log` line, or `Err` if unwritten.
pub fn incident_event(
    kind: &str,
    target: &str,
    title: &str,
    detail: &str,
) -> Result<String, String> {
    let cfg = strand_cfg()?;
    strand::check::spira_event(&cfg, kind, target, title, detail)?;
    Ok(format!("{kind} {target}"))
}


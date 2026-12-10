use crate::cr_cadence;
use crate::world::Watched;

/// The epoch of `hour`:00 in zone `tz`, `days_after` local days after the local day of epoch `at`.
/// The zone conversion is the `date` program's. The answer is held for the
/// local day `at` falls in, bounded by the epochs `date` gave for that day's start and the next's.
pub fn cr_open_epoch(tz: &str, hour: u32, at: u64, days_after: u32) -> Result<u64, String> {
    static HELD: std::sync::OnceLock<HeldEpochs> = std::sync::OnceLock::new();
    open_epoch_held(
        HELD.get_or_init(Default::default),
        tz,
        hour,
        at,
        days_after,
        &|args| {
            let out = spira_config::bounded::bounded("date")
                .env("TZ", tz)
                .args(args)
                .output()
                .map_err(|e| format!("date: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "date {}: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        },
    )
}

type HeldEpochs = std::sync::Mutex<std::collections::HashMap<(String, u32, u32), (i64, i64, u64)>>;

fn open_epoch_held(
    held: &HeldEpochs,
    tz: &str,
    hour: u32,
    at: u64,
    days_after: u32,
    date: &dyn Fn(&[&str]) -> Result<String, String>,
) -> Result<u64, String> {
    let key = (tz.to_string(), hour, days_after);
    if let Some(&(_, _, epoch)) = held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|(from, to, _)| (*from..*to).contains(&(at as i64)))
    {
        return Ok(epoch);
    }
    let epoch_of = |when: String| -> Result<i64, String> {
        date(&["-d", &when, "+%s"])?
            .parse()
            .map_err(|_| format!("date gave no epoch for TZ={tz}"))
    };
    let day = date(&["-d", &format!("@{at}"), "+%F"])?;
    let (from, to) = (
        epoch_of(format!("{day} 00:00"))?,
        epoch_of(format!("{day} 00:00 1 day"))?,
    );
    let epoch = u64::try_from(epoch_of(format!("{day} {hour:02}:00 {days_after} day"))?)
        .map_err(|_| format!("date gave a negative epoch for TZ={tz}"))?;
    held.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (from, to, epoch));
    Ok(epoch)
}

/// The review records as the decider reads them, with the blocker as `cr` names it.
fn snapshot(records: &[cr::record::Review], due_at: u64) -> cr_cadence::Snapshot {
    use cr::record::{Kind, State};
    let state = |s: State| match s {
        State::Staged => cr_cadence::State::Staged,
        State::Open => cr_cadence::State::Open,
        State::Published => cr_cadence::State::Published,
        State::Closed => cr_cadence::State::Closed,
    };
    cr_cadence::Snapshot {
        reviews: records
            .iter()
            .map(|r| cr_cadence::ReviewObs {
                number: r.number,
                kind: match r.kind {
                    Kind::Scheduled => cr_cadence::Kind::Scheduled,
                    Kind::OnDemand => cr_cadence::Kind::OnDemand,
                },
                state: state(r.state),
                staged_at: r.staged_at,
                closed_at: r.closed_at,
            })
            .collect(),
        due_at,
        blocker: cr::record::scheduled_blocker(records).map(|(n, s)| (n, state(s))),
    }
}

impl Watched<'_> {
    /// Every review and the epoch the next scheduled one is due. An unset or malformed zone or hour is an
    /// `Err` naming its key.
    pub fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String> {
        let carry: cr_cadence::Carry = serde_json::from_str(input).unwrap_or_default();
        let (tz, hour) = (self.cr_tz.trim(), self.cr_open_hour.trim());
        if tz.is_empty() {
            return Err("SPIRA_CR_TZ is not set; the review cadence has no zone".into());
        }
        let hour: u32 =
            hour.parse().ok().filter(|h| *h < 24).ok_or_else(|| {
                format!("SPIRA_CR_OPEN_HOUR must be an hour 0 to 23, got {hour:?}")
            })?;
        let reviews = cr::record::all(&self.run_dir)?;
        let newest_closed = reviews
            .iter()
            .filter(|r| r.kind == cr::record::Kind::Scheduled)
            .max_by_key(|r| r.number)
            .and_then(|r| r.closed_at);
        let due_at = match newest_closed {
            Some(closed) => cr_open_epoch(tz, hour, closed / 1000, 1)?,
            None => {
                let base = carry.anchor.unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs())
                });
                let today = cr_open_epoch(tz, hour, base, 0)?;
                if today > base {
                    today
                } else {
                    cr_open_epoch(tz, hour, base, 1)?
                }
            }
        };
        serde_json::to_string(&snapshot(&reviews, due_at))
            .map_err(|e| e.to_string())
    }

    /// Stages the next scheduled review with `cr`; its stdout is the answer and its stderr the failure.
    pub fn cr_open(&self) -> Result<String, String> {
        let cr = spira_config::release_env::tool("cr")?;
        let out = spira_config::bounded::bounded_for(cr, &cr_cadence::OPEN_CALL_SECS.to_string())
            .args(["open", "--count", "1", "--scheduled"])
            .output()
            .map_err(|e| format!("cr: {e}"))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("cr exited {}: {}", out.status, err.trim()))
    }
}

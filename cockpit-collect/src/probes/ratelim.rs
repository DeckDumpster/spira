//! `ratelim_keys` — every builder sign-in in list order: a Claude one read from its own reading
//! file under `<run>/account-reading.d`, another tool's from that tool's usage reading. An ETA is extrapolated from the
//! readings the probe has itself seen for the account over the last day, held in memory.

use super::windowed::Windowed;
use super::{push, Kv};
use crate::io;
use spira_config::claude_usage::{self, Held};
use spira_config::tool_usage;
use spira_config::SignInEntry;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DAY: i64 = 86_400;
/// Readings are whole percents; half a point keeps float error from hiding a step.
const HALF_POINT: f64 = 0.005;

/// `(observed_at, seven-day util)`.
type Reading = (i64, Option<f64>);
/// One window's `(ts, value)` readings, oldest first: the `length` seconds ending at the newest
/// row, none once that row is older than `length`. The history gains a row only on change, so a
/// window ending at `now` would shed rows, and move the estimate, on an idle box.
fn window(
    rows: &VecDeque<Reading>,
    length: i64,
    now: i64,
    value: impl Fn(&Reading) -> Option<f64>,
) -> Vec<(i64, f64)> {
    let Some(newest) = rows
        .iter()
        .map(|r| r.0)
        .max()
        .filter(|n| *n >= now - length)
    else {
        return Vec::new();
    };
    let mut out: Vec<(i64, f64)> = rows
        .iter()
        .filter(|r| r.0 >= newest - length)
        .filter_map(|r| Some((r.0, value(r)?)))
        .collect();
    out.sort_by_key(|r| r.0);
    out
}

/// Seconds until `util` reaches 1.0 at the slope from the first reading to the last: `?` for
/// under ten minutes or a move under `min_move`, `-` if the window resets first.
fn extrapolate(
    readings: &[(i64, f64)],
    min_move: f64,
    util: f64,
    reset: Option<i64>,
    now: i64,
) -> String {
    let (Some(first), Some(last)) = (readings.first(), readings.last()) else {
        return "?".to_string();
    };
    let span = last.0 - first.0;
    let mv = last.1 - first.1;
    if span < 600 || mv < min_move {
        return "?".to_string();
    }
    let eta_secs = ((1.0 - util) / (mv / span as f64)) as i64;
    if reset.is_some_and(|r| (r - now).max(0) < eta_secs) {
        return "-".to_string();
    }
    eta_secs.to_string()
}

/// The 7-day estimate: the last 24 h, or from the latest reading lower than the one before it
/// (the window reset), so a reset is never read as negative burn. Any one-point step counts.
fn eta_7d(rows: &VecDeque<Reading>, util: Option<f64>, reset: Option<i64>, now: i64) -> String {
    match util {
        None => "?".to_string(),
        Some(u) if u >= 1.0 => "0".to_string(),
        Some(u) => {
            let day = window(rows, DAY, now, |r| r.1);
            let start = day
                .windows(2)
                .rposition(|w| w[1].1 < w[0].1)
                .map_or(0, |i| i + 1);
            extrapolate(&day[start..], HALF_POINT, u, reset, now)
        }
    }
}

/// What an ETA is extrapolated from: the window's `(utilization, reset)` and the rows held.
#[derive(PartialEq)]
struct EtaInput {
    window: Option<(f64, i64)>,
    rows: (usize, Option<i64>),
}

/// One account's readings as seen so far.
#[derive(Default)]
struct Account {
    rows: VecDeque<Reading>,
    eta: Windowed<EtaInput>,
}

#[derive(Default)]
struct Accounts {
    run: PathBuf,
    by_dir: HashMap<PathBuf, Account>,
}

/// One account's live windows, its seven-day estimate and the stamp its age counts from.
struct Published {
    five: Option<Held>,
    seven: Option<Held>,
    eta: String,
    age: i64,
}

impl Account {
    /// `None` for an account with no reading.
    fn publish(&mut self, run: &Path, dir: &Path, now: i64) -> Option<Published> {
        let reading = claude_usage::read(run, dir)?;
        let live = |h: Option<Held>| h.filter(|h| h.reset > now);
        let (five, seven) = (live(reading.five_hour), live(reading.seven_day));
        let (seen, age) = (reading.seen()?, reading.age_stamp()?);

        if self.rows.back().map(|r| r.0) != Some(seen) {
            self.rows.push_back((seen, seven.map(|h| h.util)));
        }
        let newest = self.rows.back().map_or(seen, |r| r.0);
        while self
            .rows
            .front()
            .is_some_and(|r| r.0 < newest.min(now) - DAY)
        {
            self.rows.pop_front();
        }

        let input = EtaInput {
            window: seven.map(|h| (h.util, h.reset)),
            rows: (self.rows.len(), self.rows.back().map(|r| r.0)),
        };
        let rows = &self.rows;
        let held = self.eta.answer(
            input,
            |was, is| was != is,
            None,
            now,
            || {
                let eta = eta_7d(rows, seven.map(|h| h.util), seven.map(|h| h.reset), now);
                vec![("eta".to_string(), eta)]
            },
        );
        let eta = held.into_iter().next().map_or("?".to_string(), |(_, v)| v);
        Some(Published {
            five,
            seven,
            eta,
            age,
        })
    }
}

/// The sign-in's last path component names the account.
fn account_name(dir: &Path) -> String {
    dir.file_name()
        .unwrap_or(dir.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// `SP_RATELIM<i>_*`: `-` for a window with no live value, `?` for an account with no reading.
fn push_account(kv: &mut Kv, i: usize, name: String, published: Option<Published>) {
    let window = |h: Option<Held>| match h {
        Some(h) => ((h.util * 100.0).round().to_string(), h.reset.to_string()),
        None => ("-".to_string(), "-".to_string()),
    };
    let [five_pct, five_min, seven_pct, seven_min, eta, age] = match published {
        Some(p) => {
            let (five, seven) = (window(p.five), window(p.seven));
            [five.0, five.1, seven.0, seven.1, p.eta, p.age.to_string()]
        }
        None => std::array::from_fn(|_| "?".to_string()),
    };
    for (suffix, value) in [
        ("NAME", name),
        ("5H_PCT", five_pct),
        ("5H_MIN", five_min),
        ("7D_PCT", seven_pct),
        ("7D_MIN", seven_min),
        ("7D_ETA", eta),
        ("AGE", age),
    ] {
        push(kv, &format!("SP_RATELIM{i}_{suffix}"), value);
    }
}

/// What a session has been seen to use, in words; `-` until seen.
fn costs_words(c: &dwarf::builder_load::Costs) -> String {
    let part = |share: Option<f64>, of: &str| share.map(|s| format!("{:.1}% of {of}", s * 100.0));
    let seen: Vec<String> = [part(c.five, "5h"), part(c.week, "week")]
        .into_iter()
        .flatten()
        .collect();
    if seen.is_empty() {
        "-".to_string()
    } else {
        format!("a session uses {}", seen.join(", "))
    }
}

/// A roster that names no account: the count itself is unknown.
fn no_accounts() -> Kv {
    let mut kv = Kv::new();
    push(&mut kv, "SP_RATELIM_N", "?".to_string());
    kv
}

static ACCOUNTS: Mutex<Option<Accounts>> = Mutex::new(None);

/// The builder's sign-ins in list order, each with whether its kind's usage is read; a config that
/// cannot be read names none, so the count is `?` rather than a guess.
fn builder_sign_ins(spec: Result<String, String>) -> Vec<(SignInEntry, bool)> {
    let Ok(spec) = spec else { return Vec::new() };
    let Ok(doc) = spira_config::load(Path::new(&spec)) else {
        return Vec::new();
    };
    let entries = doc
        .persona
        .get("builder")
        .map(|p| p.sign_in_entries())
        .unwrap_or_default();
    entries
        .into_iter()
        .map(|e| {
            let reads = e.is_claude()
                || doc
                    .tool
                    .get(&e.tool)
                    .is_some_and(|t| !t.usage_command.is_empty());
            (e, reads)
        })
        .collect()
}

pub fn ratelim_keys() -> Kv {
    let run = io::run_dir();
    ratelim_in(
        &ACCOUNTS,
        &run,
        &builder_sign_ins(spira_config::process::spec()),
        &super::capacity_pause_file(&run),
        io::now(),
    )
}

/// A tool's account as the other accounts are published, its age counting from the call.
fn tool_published(run: &Path, entry: &SignInEntry, now: i64) -> (Option<Published>, bool) {
    let Some(t) = tool_usage::read(run, &tool_usage::key(entry)) else {
        return (None, false);
    };
    let live = |h: Option<Held>| h.filter(|h| h.reset > now);
    let published = t.reading.seen().map(|age| Published {
        five: live(t.reading.five_hour),
        seven: live(t.reading.seven_day),
        eta: "?".to_string(),
        age,
    });
    (published, t.failed.is_some())
}

fn ratelim_in(
    held: &Mutex<Option<Accounts>>,
    run: &Path,
    sign_ins: &[(SignInEntry, bool)],
    default_pause: &Path,
    now: i64,
) -> Kv {
    let mut held = held.lock().unwrap_or_else(|p| p.into_inner());
    if held.as_ref().is_some_and(|a| a.run != run) {
        *held = None;
    }
    let accounts = held.get_or_insert_with(|| Accounts {
        run: run.to_path_buf(),
        ..Accounts::default()
    });
    if sign_ins.is_empty() {
        return no_accounts();
    }
    let mut kv = Kv::new();
    push(&mut kv, "SP_RATELIM_N", sign_ins.len().to_string());
    for (i, (entry, reads)) in sign_ins.iter().enumerate() {
        let (published, failed) = if entry.is_claude() {
            let account = accounts.by_dir.entry(entry.path.clone()).or_default();
            (account.publish(run, &entry.path, now), false)
        } else if *reads {
            tool_published(run, entry, now)
        } else {
            let account = accounts.by_dir.entry(entry.path.clone()).or_default();
            (account.publish(run, &entry.path, now), false)
        };
        let published_any = published.is_some();
        push_account(&mut kv, i, account_name(&entry.path), published);
        push(
            &mut kv,
            &format!("SP_RATELIM{i}_COSTS"),
            costs_words(&dwarf::builder_load::costs(run, &entry.to_string())),
        );
        push(
            &mut kv,
            &format!("SP_RATELIM{i}_KIND"),
            entry.kind_word().to_string(),
        );
        for (suffix, set) in [
            ("FAILED", failed),
            ("OUT", dwarf::signed_out::is_out(default_pause, entry)),
            ("NOUSAGE", !reads && !published_any),
        ] {
            if set {
                push(&mut kv, &format!("SP_RATELIM{i}_{suffix}"), "1".to_string());
            }
        }
    }
    kv
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_config::claude_usage::{event_windows, record, win_vals};

    fn get<'a>(k: &'a Kv, key: &str) -> &'a str {
        k.iter()
            .find(|(n, _)| n == key)
            .map_or("<absent>", |(_, v)| v.as_str())
    }

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    /// Rows at 5 s spacing over `from..to`.
    fn series(from: i64, to: i64, seven: Option<f64>) -> Vec<Reading> {
        (from..to).step_by(5).map(|ts| (ts, seven)).collect()
    }

    fn rows(parts: &[Vec<Reading>]) -> VecDeque<Reading> {
        parts.concat().into()
    }

    fn eta_7d_at(rows: &VecDeque<Reading>, util: f64, reset: i64) -> String {
        eta_7d(rows, Some(util), Some(reset), NOW)
    }

    fn assert_eta(got: &str, util: f64, moved: f64, span: i64) {
        let want = (1.0 - util) / (moved / span as f64);
        let secs: i64 = got
            .parse()
            .unwrap_or_else(|_| panic!("ETA {got:?}, want about {want:.0}"));
        assert!(
            secs > 0 && (secs as f64 - want).abs() <= 1.0,
            "ETA {secs}, want about {want:.0}"
        );
    }

    /// Writes `dir`'s reading as a session's usage tail does: a trace line through
    /// `event_windows`, then `record`.
    fn put(run: &Path, dir: &Path, five: Option<(f64, i64)>, seven: Option<(f64, i64)>, at: i64) {
        let w = |x: Option<(f64, i64)>| {
            x.map(|(u, r)| serde_json::json!({"utilization": u, "resetsAt": r}))
        };
        let line = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": {"five_hour": w(five), "seven_day": w(seven)}}});
        let (_, windows) = event_windows(line.to_string().as_bytes()).unwrap();
        record(run, dir, &windows, at, at).unwrap();
    }

    fn claude(dir: &Path) -> (SignInEntry, bool) {
        let entry = SignInEntry {
            tool: "claude".into(),
            path: dir.to_path_buf(),
        };
        (entry, true)
    }

    fn pass(held: &Mutex<Option<Accounts>>, run: &Path, dirs: &[&Path], now: i64) -> Kv {
        let listed: Vec<_> = dirs.iter().map(|d| claude(d)).collect();
        ratelim_in(held, run, &listed, &run.join("capacity-pause"), now)
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tv221dy)]
    #[test]
    fn every_roster_account_is_published_in_roster_order_with_both_windows() {
        let run = testkit::TempDir::new("ratelim-roster");
        let (a, b, c) = (
            Path::new("acc/builder"),
            Path::new("acc/builder2"),
            Path::new("acc/builder3"),
        );
        let (five, seven) = (NOW + 3600, NOW + 2 * DAY);
        put(
            run.path(),
            a,
            Some((0.40, five)),
            Some((0.99, seven)),
            NOW - 600,
        );
        put(run.path(), b, None, Some((0.93, seven + DAY)), NOW - 60);
        let k = pass(&Mutex::new(None), run.path(), &[a, b, c], NOW);
        let row = |i: usize| {
            [
                "NAME", "5H_PCT", "5H_MIN", "7D_PCT", "7D_MIN", "7D_ETA", "AGE",
            ]
            .map(|s| get(&k, &format!("SP_RATELIM{i}_{s}")).to_string())
        };
        assert_eq!(get(&k, "SP_RATELIM_N"), "3");
        let text = |i: i64| i.to_string();
        assert_eq!(
            row(0),
            [
                "builder".to_string(),
                "40".into(),
                text(five),
                "99".into(),
                text(seven),
                "?".into(),
                text(NOW - 600)
            ]
        );
        assert_eq!(
            row(1),
            [
                "builder2".to_string(),
                "-".into(),
                "-".into(),
                "93".into(),
                text(seven + DAY),
                "?".into(),
                text(NOW - 60)
            ]
        );
        assert_eq!(row(2), ["builder3", "?", "?", "?", "?", "?", "?"]);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tuzagwm)]
    #[test]
    fn an_account_with_no_reading_file_is_unknown_and_the_other_account_is_unaffected() {
        let run = testkit::TempDir::new("ratelim-missing");
        let (a, b) = (Path::new("acc/builder"), Path::new("acc/builder2"));
        put(
            run.path(),
            b,
            Some((0.40, NOW + 3600)),
            Some((0.11, NOW + DAY)),
            NOW - 30,
        );
        let k = pass(&Mutex::new(None), run.path(), &[a, b], NOW);
        assert_eq!(get(&k, "SP_RATELIM0_7D_PCT"), "?");
        assert_eq!(get(&k, "SP_RATELIM0_AGE"), "?");
        assert_eq!(get(&k, "SP_RATELIM1_7D_PCT"), "11");
    }

    #[test_id(thzdxb3)]
    #[test]
    fn a_window_past_its_reset_is_a_dash_not_a_question_mark() {
        let run = testkit::TempDir::new("ratelim-reset");
        let a = Path::new("acc/builder");
        put(
            run.path(),
            a,
            Some((0.40, NOW + DAY)),
            Some((0.11, NOW + 60)),
            NOW - 30,
        );
        let k = pass(&Mutex::new(None), run.path(), &[a], NOW + 60);
        assert_eq!(
            (get(&k, "SP_RATELIM0_7D_PCT"), get(&k, "SP_RATELIM0_7D_MIN")),
            ("-", "-")
        );
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tzd3aez)]
    #[test]
    fn the_eta_of_account_b_uses_only_b_s_rows() {
        let run = testkit::TempDir::new("ratelim-eta-own");
        let (a, b) = (Path::new("acc/builder"), Path::new("acc/builder2"));
        let held = Mutex::new(None);
        let reset = NOW + 30 * DAY;
        let mut k = Kv::new();
        for (t, ua, ub) in [(NOW - 7200, 0.10, 0.10), (NOW - 3600, 0.30, 0.12)] {
            put(run.path(), a, None, Some((ua, reset)), t);
            put(run.path(), b, None, Some((ub, reset)), t + 10);
            k = pass(&held, run.path(), &[a, b], t + 10);
        }
        assert_eta(get(&k, "SP_RATELIM1_7D_ETA"), 0.12, 0.02, 3600);
    }

    #[test_id(tu9m0u8)]
    #[test]
    fn a_held_eta_stands_until_a_reading_moves_and_is_unknown_after_a_restart() {
        let run = testkit::TempDir::new("ratelim-eta-held");
        let a = Path::new("acc/builder");
        let reset = NOW + 30 * DAY;
        let held = Mutex::new(None);
        put(run.path(), a, None, Some((0.10, reset)), NOW - 7200);
        pass(&held, run.path(), &[a], NOW - 7200);
        put(run.path(), a, None, Some((0.12, reset)), NOW - 3600);
        let first = pass(&held, run.path(), &[a], NOW - 3600);
        assert_eta(get(&first, "SP_RATELIM0_7D_ETA"), 0.12, 0.02, 3600);
        let later = pass(&held, run.path(), &[a], NOW);
        assert_eq!(
            get(&later, "SP_RATELIM0_7D_ETA"),
            get(&first, "SP_RATELIM0_7D_ETA")
        );
        let restarted = pass(&Mutex::new(None), run.path(), &[a], NOW);
        assert_eq!(get(&restarted, "SP_RATELIM0_7D_ETA"), "?");
    }

    #[test_id(tim46mu)]
    #[test]
    fn no_listed_account_publishes_nothing_but_question_marks() {
        let k = pass(
            &Mutex::new(None),
            testkit::TempDir::new("ratelim-none").path(),
            &[],
            NOW,
        );
        assert_eq!(k.len(), 1);
        assert!(k.iter().all(|(_, v)| v == "?"), "{k:?}");
    }

    #[test_id(tr8e2xk)]
    #[test]
    fn the_probe_entry_reads_the_config_it_is_given_and_a_config_naming_no_builder_account_publishes_only_question_marks(
    ) {
        let dir = testkit::TempDir::new("ratelim-entry");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let run = dir.path().join("run");
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let _env = testkit::env(&[
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_RUN", run.to_str()),
        ]);
        let k = ratelim_keys();
        assert_eq!(get(&k, "SP_RATELIM_N"), "?");
        assert_eq!(k.len(), 1);
    }

    #[test_id(t57noeq)]
    #[test]
    fn the_age_counts_from_the_hold_when_a_live_session_held_the_reading_after_its_last_event() {
        let run = testkit::TempDir::new("ratelim-held-at");
        let a = Path::new("acc/builder");
        put(run.path(), a, None, Some((0.17, NOW + DAY)), NOW - 3000);
        let age = || {
            get(
                &pass(&Mutex::new(None), run.path(), &[a], NOW),
                "SP_RATELIM0_AGE",
            )
            .to_string()
        };
        assert_eq!(age(), (NOW - 3000).to_string());
        claude_usage::hold(run.path(), a, NOW - 100).unwrap();
        assert_eq!(age(), (NOW - 100).to_string());
        claude_usage::hold(run.path(), a, NOW - 4000).unwrap();
        assert_eq!(
            age(),
            (NOW - 3000).to_string(),
            "a hold older than the last event dates nothing"
        );
    }

    #[test_id(tewh2vu)]
    #[test]
    fn a_fall_under_one_reset_is_published_and_aged_from_its_own_event() {
        let run = testkit::TempDir::new("ratelim-fall");
        let a = Path::new("acc/builder");
        let reset = NOW + DAY;
        put(run.path(), a, None, Some((0.62, reset)), NOW - 7200);
        put(run.path(), a, None, Some((0.0, reset)), NOW - 100);
        let k = pass(&Mutex::new(None), run.path(), &[a], NOW);
        assert_eq!(
            (get(&k, "SP_RATELIM0_7D_PCT"), get(&k, "SP_RATELIM0_AGE")),
            ("0", (NOW - 100).to_string().as_str())
        );
    }

    #[test_id(tqhvlju)]
    #[test]
    fn the_sign_ins_are_the_builders_listed_ones_of_any_kind_and_an_unreadable_config_lists_none() {
        let dir = testkit::TempDir::new("ratelim-config");
        let base = spira_config::process::fixture_toml(dir.path(), &[]);
        let over = dir.path().join("override.toml");
        let (one, two, other) = (
            dir.path().join("acc/one"),
            dir.path().join("acc/two"),
            dir.path().join("acc/other"),
        );
        std::fs::write(&over, format!("[persona.builder]\nsign_ins = [\"claude:{}\", \"agy:agy-home\", \"later:{}\"]\n[persona.reviewer]\nsign_ins = \"claude:{}\"\n[tool.agy]\ncommand = [\"agy\"]\nhook = \"agy\"\n[tool.later]\ncommand = [\"later\"]\nusage_command = [\"usage\"]\n", one.display(), two.display(), other.display())).unwrap();
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let _env = testkit::env(&[("SPIRA_HOME", home.to_str())]);
        let spec = |files: &[&Path]| {
            files
                .iter()
                .map(|f| f.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(":")
        };
        let listed: Vec<_> = builder_sign_ins(Ok(spec(&[&base, &over])))
            .into_iter()
            .map(|(e, reads)| (e.to_string(), e.kind_word().to_string(), reads))
            .collect();
        assert_eq!(
            listed,
            [
                (format!("claude:{}", one.display()), "Claude".into(), true),
                ("agy:agy-home".into(), "Gemini".into(), false),
                (format!("later:{}", two.display()), "later".into(), true),
            ]
        );
        assert!(builder_sign_ins(Ok(dir
            .path()
            .join("absent.toml")
            .to_string_lossy()
            .into_owned()))
        .is_empty());
        assert!(builder_sign_ins(Err("SPIRA_TOML is not set".into())).is_empty());
    }

    // covers: UC-cockpit-observability-16
    #[test_id(t7gpwth)]
    #[test]
    fn weekly_eta_has_a_value_after_one_whole_point_step_in_six_hours() {
        let start = NOW - 6 * 3600;
        let r = rows(&[
            series(start, NOW - 3 * 3600, Some(0.150)),
            series(NOW - 3 * 3600, NOW, Some(0.160)),
        ]);
        assert_eta(
            &eta_7d_at(&r, 0.16, NOW + 30 * DAY),
            0.16,
            0.01,
            NOW - 5 - start,
        );
        assert_eq!(
            eta_7d_at(&r, 0.16, NOW + 6 * DAY),
            "-",
            "a window that resets first is never filled"
        );
    }

    // covers: UC-cockpit-observability-16
    #[test_id(thworg1)]
    #[test]
    fn weekly_eta_counts_two_points_taken_two_hours_apart() {
        let start = NOW - 7200;
        let r = rows(&[
            series(start, NOW - 4800, Some(0.130)),
            series(NOW - 4800, NOW - 2400, Some(0.140)),
            series(NOW - 2400, NOW, Some(0.150)),
        ]);
        assert_eta(
            &eta_7d_at(&r, 0.15, NOW + 6 * DAY),
            0.15,
            0.02,
            NOW - 5 - start,
        );
    }

    // covers: UC-cockpit-observability-16
    #[test_id(ttmeqii)]
    #[test]
    fn weekly_eta_starts_at_the_last_reset_instead_of_reading_negative_burn() {
        let reset_at = NOW - 4 * 3600;
        let r = rows(&[
            series(NOW - 14 * 3600, reset_at, Some(0.400)),
            series(reset_at, NOW - 2 * 3600, Some(0.020)),
            series(NOW - 2 * 3600, NOW, Some(0.030)),
        ]);
        assert_eta(
            &eta_7d_at(&r, 0.03, NOW + 30 * DAY),
            0.03,
            0.01,
            NOW - 5 - reset_at,
        );
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tmig31l)]
    #[test]
    fn weekly_eta_is_unknown_without_a_step_dash_past_the_reset_and_zero_when_full() {
        let flat = rows(&[series(NOW - DAY, NOW, Some(0.160))]);
        assert_eq!(eta_7d_at(&flat, 0.16, NOW + 6 * DAY), "?", "flat");
        assert_eq!(
            eta_7d_at(&VecDeque::new(), 0.16, NOW + 6 * DAY),
            "?",
            "no rows"
        );
        let step = rows(&[
            series(NOW - 1800, NOW - 900, Some(0.150)),
            series(NOW - 900, NOW, Some(0.160)),
        ]);
        assert_eq!(eta_7d_at(&step, 0.16, NOW + 600), "-", "resets first");
        assert_eq!(eta_7d_at(&step, 1.0, NOW + 6 * DAY), "0", "full");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tff491f)]
    #[test]
    fn weekly_eta_looks_back_exactly_one_day() {
        let old = |v: f64| series(NOW - 30 * 3600, NOW - 25 * 3600, Some(v));
        let r = rows(&[old(0.150), series(NOW - 25 * 3600, NOW, Some(0.160))]);
        assert_eq!(
            eta_7d_at(&r, 0.16, NOW + 365 * DAY),
            "?",
            "the only step is over a day old"
        );
        let r = rows(&[
            old(0.140),
            series(NOW - 25 * 3600, NOW - 7200, Some(0.150)),
            series(NOW - 7200, NOW, Some(0.160)),
        ]);
        assert_eta(&eta_7d_at(&r, 0.16, NOW + 365 * DAY), 0.16, 0.01, DAY);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tkdcpvp)]
    #[test]
    fn weekly_eta_is_unknown_for_a_step_seen_over_under_ten_minutes() {
        let r = rows(&[
            series(NOW - 500, NOW - 250, Some(0.150)),
            series(NOW - 250, NOW, Some(0.160)),
        ]);
        assert_eq!(eta_7d_at(&r, 0.16, NOW + 90 * DAY), "?");
    }

    #[test_id(tcs0001)]
    #[test]
    fn what_a_session_uses_is_published_in_words_and_a_dash_until_seen() {
        let seen: dwarf::builder_load::Costs =
            serde_json::from_str(r#"{"five":0.07,"week":0.012}"#).unwrap();
        assert_eq!(
            costs_words(&seen),
            "a session uses 7.0% of 5h, 1.2% of week"
        );
        assert_eq!(costs_words(&Default::default()), "-");
    }

    #[test_id(t4pqp0k)]
    #[test]
    fn win_vals_rejects_bool_and_out_of_range() {
        let w = win_vals(
            &serde_json::json!({"utilization": true, "resetsAt": 100}),
            50,
        );
        assert!(w.util.is_none());
        let w = win_vals(
            &serde_json::json!({"utilization": 1.5, "resetsAt": 100}),
            50,
        );
        assert!(w.util.is_none());
        let w = win_vals(
            &serde_json::json!({"utilization": 0.42, "resetsAt": 100}),
            50,
        );
        assert_eq!(w.util, Some(0.42));
        assert_eq!(w.reset, Some(100));
    }

    #[test_id(tixmj0t)]
    #[test]
    fn win_vals_rejects_a_window_that_already_reset() {
        let w = win_vals(
            &serde_json::json!({"utilization": 0.96, "resetsAt": 100}),
            100,
        );
        assert!(w.util.is_none() && w.reset.is_none());
        let w = win_vals(
            &serde_json::json!({"utilization": 0.96, "resetsAt": 100}),
            500,
        );
        assert!(w.util.is_none());
    }

    #[test_id(tuq0002)]
    #[test]
    fn a_tool_with_no_usage_command_is_published_once_a_used_up_quota_is_recorded() {
        let run = testkit::TempDir::new("ratelim-used-up");
        let listed = [(
            SignInEntry {
                tool: "quiet".into(),
                path: "quiet-home".into(),
            },
            false,
        )];
        let default = run.path().join("capacity-pause");
        let pass = || ratelim_in(&Mutex::new(None), run.path(), &listed, &default, NOW);
        assert_eq!(get(&pass(), "SP_RATELIM0_NOUSAGE"), "1");
        claude_usage::record_used_up(run.path(), Path::new("quiet-home"), NOW + 600, NOW).unwrap();
        let k = pass();
        assert_eq!(get(&k, "SP_RATELIM0_NOUSAGE"), "<absent>");
        assert_eq!(get(&k, "SP_RATELIM0_5H_PCT"), "100");
        assert_eq!(get(&k, "SP_RATELIM0_5H_MIN"), (NOW + 600).to_string());
    }

    #[test_id(trvqjg8)]
    #[test]
    fn a_tool_sign_in_is_published_in_list_order_with_its_kind_usage_state_and_whether_it_is_out() {
        let run = testkit::TempDir::new("ratelim-tool");
        let sign_in = SignInEntry {
            tool: "agy".into(),
            path: "nonexistent/agy-home".into(),
        };
        let src = tool_usage::Source {
            key: tool_usage::key(&sign_in),
            command: vec![],
            home: PathBuf::from("nonexistent/sign-in"),
            window_secs: 60,
            ..Default::default()
        };
        let answer = format!(
            r#"{{"five_hour":{{"utilization":0.3,"resets_at":{}}},"weekly":{{"utilization":0.5,"resets_at":{}}}}}"#,
            NOW + 3_000,
            NOW + DAY
        );
        assert!(tool_usage::refresh_with(
            run.path(),
            &src,
            NOW - 120,
            || Ok(answer)
        ));
        let entry = |tool: &str, path: &str| SignInEntry {
            tool: tool.into(),
            path: path.into(),
        };
        let listed = [
            (entry("agy", "nonexistent/agy-home"), true),
            (entry("quiet", "quiet-home"), false),
            claude(Path::new("acc/builder")),
        ];
        let default = run.path().join("capacity-pause");
        let pass = |now: i64| ratelim_in(&Mutex::new(None), run.path(), &listed, &default, now);
        let row = |k: &Kv, i: usize| {
            [
                "NAME", "KIND", "5H_PCT", "7D_PCT", "AGE", "FAILED", "NOUSAGE", "OUT",
            ]
            .map(|s| get(k, &format!("SP_RATELIM{i}_{s}")).to_string())
        };
        let seen = (NOW - 120).to_string();
        let k = pass(NOW);
        assert_eq!(get(&k, "SP_RATELIM_N"), "3");
        let no = "<absent>";
        assert_eq!(
            row(&k, 0),
            ["agy-home", "Gemini", "30", "50", &seen, no, no, no]
        );
        assert_eq!(
            row(&k, 1),
            ["quiet-home", "quiet", "?", "?", "?", no, "1", no]
        );
        assert_eq!(row(&k, 2), ["builder", "Claude", "?", "?", "?", no, no, no]);
        assert!(tool_usage::refresh_with(run.path(), &src, NOW, || Err(
            "call failed".into()
        )));
        dwarf::signed_out::set(&default, &listed[1].0, "failed").unwrap();
        let k = pass(NOW + 1);
        assert_eq!(
            row(&k, 0),
            ["agy-home", "Gemini", "30", "50", &seen, "1", no, no]
        );
        assert_eq!(row(&k, 1)[7], "1");
        assert!(!format!("{k:?}").contains("nonexistent"));
    }
}

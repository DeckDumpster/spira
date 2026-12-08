//! Overload holds: typed records under `<run>/holds/`, one per overload slay. A standing hold
//! takes one slot out of the builder pool until a `host/pressure` reading has both cpu and io
//! not-over, or a person lifts it. Nothing here reads time: a hold is never lifted for age.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One published `host/pressure` payload, as watchtower records it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Band {
    pub cpu: f64,
    pub io: f64,
    pub cpu_over: bool,
    pub io_over: bool,
    pub at: u64,
    /// The units consuming the resource that crossed, most pressured first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consumers: Vec<Consumer>,
    /// Units whose pressure file could not be read, so are not in `consumers`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unread: u32,
}

/// One systemd unit's own pressure reading (`some`) from its cgroup.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Consumer {
    pub unit: String,
    pub avg10: f64,
    pub avg60: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Band {
    pub fn clear(&self) -> bool {
        !self.cpu_over && !self.io_over
    }
}

/// What a reader found when it asked for the band: the band, or why there is none.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandRead {
    Band(Band),
    Unreadable(String),
}

pub fn band_path(run: &Path) -> PathBuf {
    run.join("conditions").join("pressure-band.json")
}

/// The band last recorded; an absent or unparseable record is an error naming the file.
pub fn read_band(run: &Path) -> BandRead {
    let path = band_path(run);
    match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str::<Band>(&t).map_err(|e| e.to_string()))
    {
        Ok(b) => BandRead::Band(b),
        Err(e) => BandRead::Unreadable(format!("{}: {e}", path.display())),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Release {
    /// A `host/pressure` reading with cpu and io both not over.
    PressureClear,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: String,
    pub placed_by: String,
    pub placed_at_ms: u64,
    pub bead: String,
    pub release: Release,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiftedBy {
    Pressure(Band),
    Explicit { by: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lift {
    pub hold: Hold,
    pub lifted_at_ms: u64,
    pub by: LiftedBy,
}

pub fn dir(run: &Path) -> PathBuf {
    run.join("holds")
}

fn standing_dir(run: &Path) -> PathBuf {
    dir(run).join("standing")
}

fn lifted_dir(run: &Path) -> PathBuf {
    dir(run).join("lifted")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Who is acting: the agent the process runs as; refused when none is named.
pub fn actor() -> Result<String, String> {
    crate::process::cfg("SPIRA_AGENT")
        .ok()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            "SPIRA_AGENT names no acting agent, so a hold cannot record who acted".to_string()
        })
}

/// The wall clock in milliseconds; a clock before the epoch is refused.
pub fn now_ms() -> Result<u64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .map_err(|e| format!("the clock reads before the epoch: {e}"))
}

impl Hold {
    pub fn overload(placed_by: &str, bead: &str, placed_at_ms: u64) -> Hold {
        Hold {
            id: format!("overload-{bead}-{placed_at_ms}"),
            placed_by: placed_by.into(),
            placed_at_ms,
            bead: bead.into(),
            release: Release::PressureClear,
        }
    }
}

fn write_new(path: &Path, text: &str) -> Result<(), String> {
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    std::io::Write::write_all(&mut f, text.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Records `hold` as standing; refuses an id already in use.
pub fn place(run: &Path, hold: &Hold) -> Result<(), String> {
    if !valid_id(&hold.id) {
        return Err(format!("hold id {:?} is not a plain name", hold.id));
    }
    let text = serde_json::to_string_pretty(hold).map_err(|e| e.to_string())?;
    write_new(&standing_dir(run).join(format!("{}.json", hold.id)), &text)
}

fn read_dir_of<T: for<'de> Deserialize<'de>>(dir: &Path) -> Result<Vec<T>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|p| {
            std::fs::read_to_string(p)
                .map_err(|e| format!("{}: {e}", p.display()))
                .and_then(|t| serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display())))
        })
        .collect()
}

/// Every standing hold, oldest first. A record that cannot be read is an error: a hold that
/// cannot be read still stands, so no caller may count it as absent.
pub fn standing(run: &Path) -> Result<Vec<Hold>, String> {
    let mut holds: Vec<Hold> = read_dir_of(&standing_dir(run))?;
    holds.sort_by(|a, b| {
        a.placed_at_ms
            .cmp(&b.placed_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(holds)
}

pub fn lifted(run: &Path) -> Result<Vec<Lift>, String> {
    let mut lifts: Vec<Lift> = read_dir_of(&lifted_dir(run))?;
    lifts.sort_by(|a, b| {
        a.lifted_at_ms
            .cmp(&b.lifted_at_ms)
            .then_with(|| a.hold.id.cmp(&b.hold.id))
    });
    Ok(lifts)
}

/// Lifts one standing hold, recording when and by what. A hold that is not standing is an error.
pub fn lift(run: &Path, id: &str, by: LiftedBy, at_ms: u64) -> Result<Lift, String> {
    if !valid_id(id) {
        return Err(format!("hold id {id:?} is not a plain name"));
    }
    let path = standing_dir(run).join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("no standing hold {id}: {}: {e}", path.display()))?;
    let hold: Hold = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let lift = Lift {
        hold,
        lifted_at_ms: at_ms,
        by,
    };
    let record = serde_json::to_string_pretty(&lift).map_err(|e| e.to_string())?;
    let recorded = lifted_dir(run).join(format!("{id}.json"));
    if !recorded.exists() {
        write_new(&recorded, &record)?;
    }
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(lift)
}

/// The one-line description of the held slots, for `dwarves.sh status`; `None` with no hold.
pub fn status_line(holds: &[Hold], band: &BandRead) -> Option<String> {
    let oldest = holds.first()?;
    let secs = oldest.placed_at_ms / 1000;
    let hhmm = format!("{:02}:{:02}", secs % 86_400 / 3600, secs % 3600 / 60);
    let tail = match band {
        BandRead::Band(_) => "lifts when host/pressure clears".to_string(),
        BandRead::Unreadable(why) => format!("host/pressure unreadable, holds stand: {why}"),
    };
    Some(format!(
        "  held              {}   (overload slay of {} since {hhmm} UTC — {tail})",
        holds.len(),
        oldest.bead
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> testkit::TempDir {
        testkit::TempDir::new("holds")
    }

    #[test_id(tul0qyj)]
    #[test]
    fn a_hold_id_already_standing_is_refused_and_the_first_record_is_kept() {
        let r = run();
        let first = Hold::overload("a", "sp-x", 5);
        place(r.path(), &first).unwrap();
        assert!(place(
            r.path(),
            &Hold {
                placed_by: "b".into(),
                ..first.clone()
            }
        )
        .is_err());
        assert_eq!(standing(r.path()).unwrap(), [first]);
    }

    #[test_id(t5d2d0p)]
    #[test]
    fn a_lift_that_died_after_recording_it_is_finished_by_the_next_lift() {
        let r = run();
        let h = Hold::overload("a", "sp-x", 5);
        place(r.path(), &h).unwrap();
        let first = lift(r.path(), &h.id, LiftedBy::Explicit { by: "p".into() }, 10).unwrap();
        place(r.path(), &h).unwrap();
        let again = lift(r.path(), &h.id, LiftedBy::Explicit { by: "q".into() }, 20).unwrap();
        assert!(standing(r.path()).unwrap().is_empty());
        assert_eq!(
            lifted(r.path()).unwrap(),
            [first],
            "the first record stands"
        );
        assert_eq!(again.lifted_at_ms, 20);
    }

    #[test_id(tqbzhht)]
    #[test]
    fn a_record_that_cannot_be_read_is_an_error_never_an_absent_hold() {
        let r = run();
        place(r.path(), &Hold::overload("a", "sp-x", 5)).unwrap();
        std::fs::write(standing_dir(r.path()).join("junk.json"), "{").unwrap();
        assert!(standing(r.path()).unwrap_err().contains("junk.json"));
    }

    #[test_id(til61g0)]
    #[test]
    fn the_band_is_clear_only_with_cpu_and_io_both_not_over_and_an_unparsed_file_is_unreadable() {
        let r = run();
        assert!(matches!(read_band(r.path()), BandRead::Unreadable(_)));
        std::fs::create_dir_all(band_path(r.path()).parent().unwrap()).unwrap();
        std::fs::write(band_path(r.path()), "not json").unwrap();
        assert!(matches!(read_band(r.path()), BandRead::Unreadable(_)));
        let band = |cpu_over, io_over| Band {
            cpu_over,
            io_over,
            at: 1,
            ..Band::default()
        };
        assert!(
            band(false, false).clear() && !band(true, false).clear() && !band(false, true).clear()
        );
    }

    #[test_id(t86m4mn)]
    #[test]
    fn a_band_recorded_without_consumers_loads_and_is_judged_as_before() {
        let r = run();
        std::fs::create_dir_all(band_path(r.path()).parent().unwrap()).unwrap();
        std::fs::write(
            band_path(r.path()),
            r#"{"cpu":1.0,"io":45.0,"cpu_over":false,"io_over":true,"at":7}"#,
        )
        .unwrap();
        let BandRead::Band(band) = read_band(r.path()) else {
            panic!("an old record must load")
        };
        assert!(!band.clear() && band.consumers.is_empty() && band.unread == 0);
        let with = Band {
            io_over: true,
            consumers: vec![Consumer {
                unit: "u.service".into(),
                avg10: 1.0,
                avg60: 2.0,
                item: None,
            }],
            unread: 1,
            ..Band::default()
        };
        assert_eq!(
            serde_json::from_str::<Band>(&serde_json::to_string(&with).unwrap()).unwrap(),
            with
        );
    }

    #[test_id(t7rx7ej)]
    #[test]
    fn the_status_line_names_the_count_the_oldest_slay_and_an_unreadable_band() {
        let holds = [
            Hold::overload("a", "sp-old", 11 * 3_600_000 + 18 * 60_000),
            Hold::overload("a", "sp-new", 12 * 3_600_000),
        ];
        let clear = BandRead::Band(Band {
            io_over: true,
            at: 1,
            ..Band::default()
        });
        let line = status_line(&holds, &clear).unwrap();
        assert!(
            line.contains(" 2 ")
                && line.contains("sp-old")
                && line.contains("11:18")
                && line.contains("lifts when host/pressure clears"),
            "{line}"
        );
        assert!(status_line(&holds, &BandRead::Unreadable("gone".into()))
            .unwrap()
            .contains("unreadable"));
        assert_eq!(status_line(&[], &clear), None);
    }
}

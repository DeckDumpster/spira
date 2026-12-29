// What a scheduler pass, a builder's start and end, and a cockpit refresh read of the run folder
// when 100,000 finished items have passed through it.

use std::collections::BTreeMap;
use std::path::Path;

use deciders::sentinel_call as sc;
use file_watch::{Inotify, WatchMask};

use crate::reconcile::{ask, world};

const PREFIX: &str = "zz";
const ITEMS: usize = 100_000;
/// The most listings of the run folder one phase may make.
const LISTINGS: usize = 20;
/// The most names the run folder may hold once history has left it.
const LIVE_NAMES: usize = 30;

/// How often `dir` itself has been opened, which every listing of it does, since the last ask.
struct Listings(Inotify);

impl Listings {
    fn of(dir: &Path) -> Self {
        let watch = Inotify::init().unwrap();
        watch.watches().add(dir, WatchMask::OPEN).unwrap();
        Listings(watch)
    }

    fn take(&mut self) -> usize {
        let mut buf = [0u8; 4096];
        let mut n = 0;
        while let Ok(events) = self.0.read_events(&mut buf) {
            let mut any = false;
            for e in events {
                any = true;
                n += usize::from(e.name.is_none());
            }
            if !any {
                break;
            }
        }
        n
    }
}

fn finished(ids: &[String]) -> Result<BTreeMap<String, dwarf::ship_pass::Job>, String> {
    Ok(ids
        .iter()
        .map(|id| {
            let show = format!(
                r#"{{"bead":{{"bead_id":"{id}","state":"DONE","tip":"abc","persona":"builder","holds":[]}},"delivery":null}}"#
            );
            (id.clone(), dwarf::ship_pass::Job { show, content: None })
        })
        .collect())
}

fn names(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test_id(thist03)]
// covers: UC-dwarf-execution-29
#[test]
fn a_pass_a_start_an_end_and_a_refresh_list_no_file_of_finished_work() {
    let w = world(true);
    let run = w.run.clone();
    let queue = run.join("queue");
    std::fs::create_dir_all(run.join("ship")).unwrap();
    let mut shipped = String::new();
    for n in 0..ITEMS {
        std::fs::write(run.join(format!("{PREFIX}-{n:06}.saga")), "").unwrap();
        shipped += &format!("job {PREFIX}-{n:06}\n");
    }
    std::fs::write(run.join("ship/shipped"), shipped).unwrap();
    assert!(names(&run) > ITEMS);

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let host = || {
        Ok(dwarf::tidy_run::Host {
            run: run.clone(),
            queue,
            prefix: PREFIX.into(),
            now: 1,
        })
    };
    let code = dwarf::tidy_run::run(&[], host, &finished, &mut out, &mut err);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
    assert!(names(&run) <= LIVE_NAMES, "{}", names(&run));

    let history = spira_config::history::dir(&run);
    let mut past = Listings::of(&history);
    let mut live = Listings::of(&run);
    let _ = names(&history);
    assert!(past.take() > 0, "a listing of history is seen");
    live.take();
    let mut bounded = |phase: &str| {
        let n = live.take();
        assert!(n <= LISTINGS, "{phase} listed the run folder {n} times");
        n
    };

    // A live builder, so each reader has something to find.
    let pidfile = run.join("dwarf-builder-zz-live.pid");
    std::fs::write(&pidfile, std::process::id().to_string()).unwrap();
    std::fs::write(pidfile.with_extension("lease"), "99999999999").unwrap();
    std::fs::create_dir_all(run.join("dwarf")).unwrap();
    std::fs::write(
        run.join("dwarf/zz-live.still"),
        r#"{"since":1,"command":"c"}"#,
    )
    .unwrap();

    // The scheduler's pass, through the running program.
    let observed = ask(
        &w,
        sc::OBSERVE,
        &serde_json::json!({ "claimable": r#"{"rev":4,"beads":[]}"# }).to_string(),
    );
    observed.expect("the observe is answered");
    assert!(bounded("the pass") > 0, "the pass lists the run folder");

    // A builder's start.
    dwarf::naming::dwarf_name_take(&run, "builder");
    assert!(dwarf::stop::live_identity(&run, "zz-live", 0).is_some());
    spira_config::history::restore(&run, "zz-new").unwrap();

    bounded("the start");

    // A builder's end.
    let bucket = run.join("bucket");
    let uploader = || state_store_sqlite::durability::put::Uploader {
        dest: state_store_sqlite::durability::put::Dest::File(bucket.clone()),
        creds: None,
        deadline: std::time::Duration::from_secs(5),
    };
    let ship = dwarf::ship_pass::Host {
        run: run.clone(),
        mark: "### try".into(),
        prefix: PREFIX.into(),
        old_per_pass: 1,
        remove_per_pass: 1,
        stop: Default::default(),
        uploader: uploader(),
        home_repo: "home".into(),
        size: Box::new(|_| Ok(None)),
    };
    dwarf::ship_pass::scan(&ship, &finished, &mut Vec::new());

    bounded("the end");

    // The cockpit's refresh, heimdall's stills and the landing's holder witness.
    held_inputs::dwarf_writes(&run, true);
    assert_eq!(heimdall::pass::stills(&run).len(), 1);
    assert!(bead::claimdesc::dwarf_alive(&pidfile.to_string_lossy()));
    assert!(rebase_stale::holder::witness_with(&run, "zz-live", &|_| {
        rebase_stale::seam::BeadStatus::Unreachable
    })
    .is_some());

    bounded("the refresh");

    assert_eq!(past.take(), 0, "history was listed");
    assert!(names(&run) <= LIVE_NAMES, "{}", names(&run));
}

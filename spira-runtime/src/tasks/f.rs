//! Family F, intake and persona: the rows and code live in `tasks_intake`; this is the service's instance of them.

pub use tasks_intake::*;

use super::Task;
use crate::{Effects, Settings};

pub static TASKS: &[Task] = Intake::<Settings, Effects>::TASKS;

impl Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn home_repo_root(&self) -> Result<String, String> {
        super::e::watch_transitions::repo_root(&self.world.repo_map, &self.world.home_repo)
    }

    fn git_read(dir: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String> {
        crate::wiki_git::git_ok(dir, args)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn issue_connect(&self) {
        Effects::issue_connect(self)
    }

    fn issue_publish(&self, input: &str) -> Result<String, String> {
        Effects::issue_publish(self, input)
    }

    fn operator_alert(&self, from: &str, subject: &str, body: &str) -> Result<String, String> {
        Effects::operator_alert(self, from, subject, body)
    }

    fn report_spend(&self) {
        self.forge.report_spend()
    }

    fn count_api_call(caller: &str, status: Option<u16>) {
        use crate::api_budget::{count, CACHED, FAILED, FRESH};
        count(
            caller,
            match status {
                Some(304) => CACHED,
                Some(200..=299) => FRESH,
                _ => FAILED,
            },
        );
    }

    fn held_registry(
        &self,
        run: &std::path::Path,
        who: &str,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry {
        crate::held_inputs::held_registry(run, who, std::env::vars().collect(), home)
    }

    fn stamp_files(files: &[std::path::PathBuf]) -> String {
        crate::held_inputs::stamp(|i| files.iter().for_each(|f| i.file(f)))
    }
}

pub fn declared_duties() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![
        Declared {
            delivers: Delivery::Store {
                write: "marks a duty due",
                read: &["list-duties", "--state", "DUE"],
                holds: "composition-due",
            },
            drive: |hosted, drive| {
                open_and_mark(hosted, drive, duties::MARK_DUE, "composition-due")
            },
        },
        Declared {
            delivers: Delivery::Store {
                write: "marks a duty overdue",
                read: &["list-duties", "--overdue"],
                holds: "composition-overdue",
            },
            drive: |hosted, drive| {
                open_and_mark(hosted, drive, duties::MARK_OVERDUE, "composition-overdue")
            },
        },
    ]
}

/// A duty opened at the store the composition's settings name, then marked by `effect`.
fn open_and_mark(
    hosted: &crate::compose::Hosted,
    drive: &crate::compose::Drive,
    effect: &str,
    owner: &str,
) -> Result<(), String> {
    let store = spira_store::lc_call::LcClient::socket(drive.settings.lc_socket.clone());
    let opened = store
        .call(&[
            "create-duty",
            "--owner",
            owner,
            "--text",
            "a duty to mark",
            "--deadline",
            "1",
        ])
        .map_err(|e| e.to_string())?;
    if opened.code != 0 {
        return Err(opened.why().to_string());
    }
    hosted.run(effect, &opened.out).map(|_| ())
}

/// An issue that changed is retained on `issue/<repo>/<n>`.
pub fn declared_issue_topic() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Topic {
            family: "issue/<repo>/<n>",
            sample: "issue/probe/1",
        },
        drive: |h, _| crate::compose::publish_topic(h, intake_gh::PUBLISH, "issue/probe/1"),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_budget::{calls, CACHED, FAILED, FRESH};

    #[test_id(tkvm79c)]
    #[test]
    fn a_github_answer_is_counted_fresh_cached_or_failed_by_its_status() {
        let caller = "f-count-test";
        for status in [Some(200), Some(304), Some(500), None] {
            <Effects as Host>::count_api_call(caller, status);
        }
        assert_eq!(
            (
                calls(caller, FRESH),
                calls(caller, CACHED),
                calls(caller, FAILED)
            ),
            (1, 1, 2)
        );
    }
}

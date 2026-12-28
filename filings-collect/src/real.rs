use crate::{Filing, Host, World};
use spira_config::bounded::bounded_for;

const PERSONA: &str = "builder";

pub struct Real {
    pub ssh: String,
    client: spira_store::lc_call::LcClient,
}

impl Real {
    /// Store reads through `client`.
    pub fn over(client: spira_store::lc_call::LcClient) -> Real {
        Real {
            ssh: "ssh".into(),
            client,
        }
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn run(mut c: spira_config::bounded::Bounded) -> Result<String, String> {
    let out = c.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

impl Real {
    fn remote(&self, h: &Host, script: &str) -> Result<String, String> {
        let mut c = bounded_for(&self.ssh, "60");
        c.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "--",
            &h.ssh,
            script,
        ]);
        run(c)
    }
}

impl World for Real {
    fn list(&self, h: &Host) -> Result<Vec<String>, String> {
        let home = sh_quote(&h.home);
        let script = format!("test -d {home} || {{ echo 'no such directory' >&2; exit 3; }}; cd {home}/filings/outbox 2>/dev/null || exit 0; ls -1");
        Ok(self
            .remote(h, &script)?
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect())
    }

    fn read(&self, h: &Host, name: &str) -> Result<String, String> {
        self.remote(
            h,
            &format!(
                "cat -- {}",
                sh_quote(&format!("{}/filings/outbox/{name}", h.home))
            ),
        )
    }

    fn ack(&self, h: &Host, name: &str) -> Result<(), String> {
        let (acked, from) = (
            format!("{}/filings/acked", h.home),
            format!("{}/filings/outbox/{name}", h.home),
        );
        self.remote(
            h,
            &format!(
                "mkdir -p -- {0} && mv -- {1} {0}/",
                sh_quote(&acked),
                sh_quote(&from)
            ),
        )
        .map(|_| ())
    }

    fn file(&self, f: &Filing, body: &str) -> Result<String, String> {
        bead::door::file_work(&self.client, PERSONA, &f.repo, &f.title, body)
    }

    fn append(&self, id: &str, body: &str, note: &str) -> Result<(), String> {
        bead::door::amend(
            &self.client,
            id,
            bead::door::Change::Append(body),
            note,
            "filings-collect",
        )
    }
}

#[cfg(test)]
mod no_bead_fork {
    #[test_id(tk5khq4)]
    #[test]
    fn this_crate_files_through_the_content_door_and_forks_no_bead_tool() {
        let found = bead::door::forks_a_bead_tool_under(&testkit::manifest_dir().join("src"));
        assert!(
            found.is_empty(),
            "a bead tool is forked:\n{}",
            found.join("\n")
        );
    }
}

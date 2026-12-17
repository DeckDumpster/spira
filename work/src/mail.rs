//! What Spira has waiting for a session whose tool takes no message mid-turn: any `work` command
//! prints it, then marks it read.

use std::io::Write;
use std::path::Path;

pub fn print(dir: &Path, out: &mut impl Write) {
    let mut waiting: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "msg"))
        .collect();
    waiting.sort();
    for file in waiting {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        // Marked only once it is out: a message `work` could not print still goes to the agent.
        if writeln!(out, "{text}\n\n---\n")
            .and_then(|()| out.flush())
            .is_ok()
        {
            let _ = std::fs::rename(&file, file.with_extension("read"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::print;
    use spira_test_id::test_id;

    // covers: UC-operator-channel-12
    #[test_id(tacpw01)]
    #[test]
    fn waiting_mail_is_printed_once_and_marked_read() {
        let d = testkit::TempDir::new("work-mail");
        std::fs::write(d.join("000001.msg"), "Also the empty case.").unwrap();
        let mut out = Vec::new();
        print(d.path(), &mut out);
        print(d.path(), &mut out);
        let said = String::from_utf8(out).unwrap();
        assert_eq!(said.matches("Also the empty case.").count(), 1);
        assert!(d.join("000001.read").is_file());
    }
}

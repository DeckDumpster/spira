//! `bd-supersede <id> <succ>` and `bd-note <id> <text>` — the store-only writes the
//! supersede-duty handler makes after the lifecycle row has moved. Neither touches the
//! control store: the row is the machine's verbs' to move, bd's side follows it.

use crate::callers::Answer;

const CANNOT_TELL: i32 = 2;
const REFUSED: i32 = 3;

fn refuse(verb: &str, why: &str) -> Answer {
    Answer {
        code: REFUSED,
        stderr: format!("spira-lc {verb}: {why}\n"),
        ..Default::default()
    }
}

use crate::cutover::is_row_key;

/// Whether a caller of the door may declare `writer`: the session's own notes come from `work
/// note`, and only the conversion records an import.
pub fn declarable(writer: &str) -> bool {
    drafts::notes::is_writer_name(writer)
        && writer != drafts::notes::SESSION
        && writer != drafts::notes::IMPORTED
}

fn call(verb: &str, args: &[&str], bd: &dyn Fn(&[&str]) -> Result<String, String>) -> Answer {
    match bd(args) {
        Ok(out) => Answer {
            stdout: out,
            ..Default::default()
        },
        Err(e) => Answer {
            code: 1,
            stderr: format!("spira-lc {verb}: {}\n", e.trim_end()),
            ..Default::default()
        },
    }
}

pub fn supersede(
    prefix: &str,
    args: &[String],
    bd: &dyn Fn(&[&str]) -> Result<String, String>,
) -> Answer {
    let [id, succ] = args else {
        return Answer {
            code: CANNOT_TELL,
            stderr: "usage: spira-lc bd-supersede <bead-id> <successor-id>\n".into(),
            ..Default::default()
        };
    };
    if !is_row_key(prefix, id) || !is_row_key(prefix, succ) {
        return refuse("bd-supersede", "both arguments must be bead ids");
    }
    if id == succ {
        return refuse("bd-supersede", "a bead cannot supersede itself");
    }
    call("bd-supersede", &["supersede", id, "--with", succ], bd)
}

pub fn note(
    prefix: &str,
    args: &[String],
    bd: &dyn Fn(&[&str]) -> Result<String, String>,
) -> Answer {
    let unnamed = || {
        refuse(
            "bd-note",
            "the note names no writer; usage: spira-lc bd-note <bead-id> <text> --writer <who>",
        )
    };
    let (id, text, flag, writer) = match args {
        [id, text, flag, writer] => (id, text, flag, writer),
        [_, _] => return unnamed(),
        _ => {
            return Answer {
                code: CANNOT_TELL,
                stderr: "usage: spira-lc bd-note <bead-id> <text> --writer <who>\n".into(),
                ..Default::default()
            }
        }
    };
    if flag != drafts::notes::WRITER_FLAG || !declarable(writer) {
        return unnamed();
    }
    if !is_row_key(prefix, id) {
        return refuse("bd-note", "the first argument must be a bead id");
    }
    if text.trim().is_empty() {
        return refuse("bd-note", "empty note");
    }
    call("bd-note", &["note", id, text, flag, writer], bd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn recording(calls: &RefCell<Vec<String>>) -> impl Fn(&[&str]) -> Result<String, String> + '_ {
        move |a| {
            calls.borrow_mut().push(a.join(" "));
            Ok(String::new())
        }
    }

    #[test_id(t3v1hmc)]
    #[test]
    fn supersede_calls_bd_with_the_successor() {
        let calls = RefCell::new(vec![]);
        let ans = supersede("sp", &v(&["sp-a", "sp-b"]), &recording(&calls));
        assert_eq!(ans.code, 0);
        assert_eq!(*calls.borrow(), ["supersede sp-a --with sp-b"]);
    }

    #[test_id(t6qp33d)]
    #[test]
    fn supersede_refuses_bad_ids_and_self_before_calling_bd() {
        let never = |_: &[&str]| -> Result<String, String> { panic!("bd must not run") };
        for bad in [
            &["sp-a", "sp-a"][..],
            &["-x", "sp-b"],
            &["sp-a", ""],
            &["sp-a", "--force"],
            &["sp a", "sp-b"],
            &[system_paths::ETC_PASSWD, "sp-b"],
        ] {
            assert_eq!(supersede("sp", &v(bad), &never).code, REFUSED, "{bad:?}");
        }
        assert_eq!(supersede("sp", &v(&["sp-a"]), &never).code, CANNOT_TELL);
    }

    #[test_id(t1lrscj)]
    #[test]
    fn note_passes_the_text_as_one_argument() {
        let calls = RefCell::new(vec![]);
        let ans = note(
            "sp",
            &v(&[
                "sp-a",
                "supersede-request confirmed: sp-b is LANDED",
                "--writer",
                "sift",
            ]),
            &recording(&calls),
        );
        assert_eq!(ans.code, 0);
        assert_eq!(
            *calls.borrow(),
            ["note sp-a supersede-request confirmed: sp-b is LANDED --writer sift"]
        );
    }

    #[test_id(tzg6161)]
    #[test]
    fn note_refuses_empty_text_and_option_ids_before_calling_bd() {
        let never = |_: &[&str]| -> Result<String, String> { panic!("bd must not run") };
        let writer = ["--writer", "sift"];
        let with = |a: &[&str]| v(&[a, &writer[..]].concat());
        assert_eq!(note("sp", &with(&["sp-a", "  "]), &never).code, REFUSED);
        assert_eq!(note("sp", &with(&["--x", "t"]), &never).code, REFUSED);
        assert_eq!(note("sp", &v(&["sp-a"]), &never).code, CANNOT_TELL);
    }

    #[test_id(tmsvgo9)]
    #[test]
    fn a_failing_bd_is_exit_1_with_its_message() {
        let down = |_: &[&str]| -> Result<String, String> { Err("bd down\n".into()) };
        let ans = supersede("sp", &v(&["sp-a", "sp-b"]), &down);
        assert_eq!(
            (ans.code, ans.stderr.as_str()),
            (1, "spira-lc bd-supersede: bd down\n")
        );
        assert_eq!(
            note("sp", &v(&["sp-a", "t", "--writer", "sift"]), &down).code,
            1
        );
    }
}

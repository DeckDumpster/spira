//! A gate step that judged from something outside its tree says so on one line: the command
//! that reads it again and the hash of what that command answered. A kept verdict is repeated
//! only while every such command still answers the same.

use crate::input_hash::sha256_hex;

const LINE: &str = "gate-input\t";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub hash: String,
    /// A program found on the gate's PATH, never a path into a tree, and its arguments.
    pub argv: Vec<String>,
}

fn hash_of(answer: &str) -> String {
    sha256_hex(answer.trim_end_matches('\n').as_bytes())
}

impl Input {
    pub fn answered(answer: &str, argv: Vec<String>) -> Input {
        Input {
            hash: hash_of(answer),
            argv,
        }
    }

    pub fn matches(&self, answer: &str) -> bool {
        self.hash == hash_of(answer)
    }

    /// The tab-separated form a kept verdict records.
    pub fn fields(&self) -> String {
        format!("{}\t{}", self.hash, self.argv.join("\t"))
    }

    pub fn parse(fields: &str) -> Option<Input> {
        let mut f = fields.split('\t').map(str::to_string);
        let hash = f.next()?;
        let argv: Vec<String> = f.collect();
        let program = argv.first()?;
        (hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && !program.is_empty()
            && !program.contains('/'))
        .then_some(Input { hash, argv })
    }

    /// The line a step prints.
    pub fn line(&self) -> String {
        format!("{LINE}{}", self.fields())
    }
}

/// The inputs the steps of `out` said they read.
pub fn declared(out: &str) -> Vec<Input> {
    out.lines()
        .filter_map(|l| Input::parse(l.strip_prefix(LINE)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tgi4w8n)]
    #[test]
    fn a_declared_input_reads_back_and_a_path_is_not_a_program() {
        let i = Input::answered("v1\n", vec!["git".into(), "tag".into()]);
        assert_eq!(
            declared(&format!("noise\n{}\nmore", i.line())),
            std::slice::from_ref(&i)
        );
        assert!(i.matches("v1"));
        assert!(!i.matches("v2"));
        assert!(Input::parse(&i.fields().replace("git", "./git")).is_none());
        assert!(Input::parse("short\tgit").is_none());
    }
}

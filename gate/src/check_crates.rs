//! `gate check-crates [--repo <path>] < changed-paths`: the scope `spira/build-fence.sh`
//! gives `cargo check` (`spira_config::reach::check_crates`). It reads no harness config.

use std::path::PathBuf;

const EXIT_USAGE: i32 = 2;
const EXIT_REFUSED: i32 = 75;

pub fn main(args: &[String]) -> i32 {
    let repo = match args {
        [] => PathBuf::from("."),
        [flag, repo] if flag == "--repo" => PathBuf::from(repo),
        [one] if one.starts_with("--repo=") => PathBuf::from(&one["--repo=".len()..]),
        _ => {
            eprintln!(
                "gate check-crates: usage: gate check-crates [--repo <path>] < changed-paths"
            );
            return EXIT_USAGE;
        }
    };
    let answer = std::io::read_to_string(std::io::stdin())
        .map_err(|e| format!("cannot read the changed paths on stdin: {e}"))
        .and_then(|changed| spira_config::reach::check_crates(&repo, &changed));
    match answer {
        Ok(out) => {
            print!("{out}");
            0
        }
        Err(e) => {
            eprintln!("gate check-crates: REFUSED — {e}");
            EXIT_REFUSED
        }
    }
}

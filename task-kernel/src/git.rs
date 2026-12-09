//! One `git -C <repo>` call through the process port.

/// Stdout when it exited 0.
pub fn git(repo: &std::path::Path, args: &[&str], deadline_secs: u64) -> Option<String> {
    git_out(repo, args, deadline_secs)
        .ok()
        .filter(|(code, _, _)| *code == Some(0))
        .map(|(_, out, _)| out)
}

/// (exit code, stdout, stderr), or why it could not run.
pub fn git_out(
    repo: &std::path::Path,
    args: &[&str],
    deadline_secs: u64,
) -> Result<(Option<i32>, String, String), String> {
    use runtime::ports::Proc;
    let mut all = vec!["-C".to_string(), repo.display().to_string()];
    all.extend(args.iter().map(|a| a.to_string()));
    let out = runtime::ports::SysProc.run(&runtime::ports::ProcSpec {
        prog: "git".into(),
        args: all,
        stdin: vec![],
        deadline: std::time::Duration::from_secs(deadline_secs),
    })?;
    Ok((
        out.code,
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

use crate::ports::{
    Bd, Closeouts, Gh, Git, Http, LcBead, Lifecycle, Mail, Matched, Pending, Repo, Seen, Stamp,
};
use spira_config::bounded::Counted as _;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Mints the credential for one run; the Http port itself carries none (law-beads-is-never-public).
pub type Mint = Box<dyn Fn() -> Result<String, String>>;

pub struct RealHttp {
    mint: Mint,
    bearer: std::cell::OnceCell<Result<String, String>>,
}

impl RealHttp {
    pub fn new(mint: Mint) -> Self {
        RealHttp {
            mint,
            bearer: std::cell::OnceCell::new(),
        }
    }

    /// The forge's App installation token, from `broker token`.
    pub fn from_broker() -> Self {
        Self::new(Box::new(|| {
            let bin = spira_config::release_env::tool("broker")?;
            let o = spira_config::bounded::bounded(&bin)
                .arg("token")
                .stdin(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .map_err(|e| format!("{bin}: {e}"))?;
            let tok = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if o.status.success() && !tok.is_empty() {
                Ok(tok)
            } else {
                Err(format!(
                    "{bin} token exited {:?}: {}",
                    o.status.code(),
                    String::from_utf8_lossy(&o.stderr).trim()
                ))
            }
        }))
    }

    fn bearer(&self) -> Result<&str, String> {
        self.bearer
            .get_or_init(|| (self.mint)())
            .as_deref()
            .map_err(|e| format!("no App token: {e}"))
    }
}

impl Http for RealHttp {
    fn get(&self, url: &str, timeout_secs: u64) -> Result<(u16, Vec<u8>), String> {
        self.get_validated(url, timeout_secs, None)
            .map(|a| (a.status, a.body))
    }

    fn get_validated(
        &self,
        url: &str,
        timeout_secs: u64,
        etag: Option<&str>,
    ) -> Result<crate::ports::Answer, String> {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(timeout_secs))
            .build();
        let bearer = self.bearer()?;
        let mut req = agent
            .get(url)
            .set("Authorization", &format!("Bearer {bearer}"));
        if let Some(etag) = etag {
            req = req.set("If-None-Match", etag);
        }
        let (status, resp) = match req.call() {
            Ok(resp) => (resp.status(), resp),
            Err(ureq::Error::Status(code, resp)) => (code, resp),
            Err(ureq::Error::Transport(t)) => return Err(t.to_string()),
        };
        let etag = resp.header("etag").map(str::to_string);
        let mut body = Vec::new();
        if let Err(e) = resp.into_reader().read_to_end(&mut body) {
            if status < 400 {
                return Err(e.to_string());
            }
        }
        Ok(crate::ports::Answer { status, body, etag })
    }
}

use std::io::Read;

/// The last-success epoch, kept in one file under the run dir.
pub struct FileStamp(pub std::path::PathBuf);

impl Stamp for FileStamp {
    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
    fn last_ok(&self) -> Option<i64> {
        std::fs::read_to_string(&self.0).ok()?.trim().parse().ok()
    }
    fn mark_ok(&self, at: i64) {
        let tmp = self.0.with_extension("tmp");
        if std::fs::write(&tmp, at.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.0);
        }
    }
}

/// One file per repository under `dir`, one issue number per line.
pub struct FileSeen(pub std::path::PathBuf);

impl FileSeen {
    fn path(&self, slug: &str) -> std::path::PathBuf {
        self.0.join(slug.replace('/', "__"))
    }
}

impl Seen for FileSeen {
    fn load(&self, slug: &str) -> Option<Vec<u64>> {
        let text = std::fs::read_to_string(self.path(slug)).ok()?;
        Some(text.lines().filter_map(|l| l.trim().parse().ok()).collect())
    }
    fn save(&self, slug: &str, numbers: &[u64]) {
        let path = self.path(slug);
        let tmp = path.with_extension("tmp");
        let body: String = numbers.iter().map(|n| format!("{n}\n")).collect();
        if std::fs::create_dir_all(&self.0).is_ok() && std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    fn last_filed(&self, slug: &str) -> Option<(String, String)> {
        let text = std::fs::read_to_string(self.last_path(slug)).ok()?;
        let (r, id) = text.trim().split_once(' ')?;
        Some((r.to_string(), id.to_string()))
    }
    fn save_last_filed(&self, slug: &str, external_ref: &str, id: &str) {
        let path = self.last_path(slug);
        let tmp = path.with_extension("tmp");
        if std::fs::create_dir_all(self.0.join("last")).is_ok()
            && std::fs::write(&tmp, format!("{external_ref} {id}\n")).is_ok()
        {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

impl FileSeen {
    fn last_path(&self, slug: &str) -> std::path::PathBuf {
        self.0.join("last").join(slug.replace('/', "__"))
    }
}

pub struct RealLifecycle {
    lc: spira_store::lc_call::LcClient,
}

impl RealLifecycle {
    pub fn new() -> Result<Self, String> {
        Ok(RealLifecycle {
            lc: spira_store::lc_call::LcClient::configured()?,
        })
    }

    /// Every read through `lc`.
    pub fn over(lc: spira_store::lc_call::LcClient) -> Self {
        RealLifecycle { lc }
    }
}

impl Lifecycle for RealLifecycle {
    fn bead(&self, id: &str) -> Result<Option<LcBead>, String> {
        let r = self.lc.call(&["show", id]).map_err(String::from)?;
        parse_show(Some(r.code), r.out.as_bytes())
    }
}

/// The pending closeouts, through `spira-lc gh-closeout`.
pub struct RealCloseouts {
    lc: spira_store::lc_call::LcClient,
}

impl RealCloseouts {
    pub fn new() -> Result<Self, String> {
        Ok(RealCloseouts {
            lc: spira_store::lc_call::LcClient::configured()?,
        })
    }

    pub fn over(lc: spira_store::lc_call::LcClient) -> Self {
        RealCloseouts { lc }
    }

    fn write(&self, argv: &[&str]) -> bool {
        matches!(self.lc.call(argv), Ok(r) if r.code == 0)
    }
}

/// `spira-lc gh-closeout pending`'s rows.
pub fn parse_pending(out: &str) -> Result<Vec<Pending>, String> {
    let rows: serde_json::Value = serde_json::from_str(out)
        .map_err(|e| format!("gh-closeout pending: unparsed reply: {e}"))?;
    let rows = rows.as_array().ok_or("gh-closeout pending: not an array")?;
    let text = |r: &serde_json::Value, k: &str| {
        r.get(k).and_then(|t| t.as_str()).unwrap_or("").to_string()
    };
    Ok(rows
        .iter()
        .map(|r| Pending {
            bead_id: text(r, "bead_id"),
            external_ref: text(r, "external_ref"),
            outcome_state: text(r, "outcome_state"),
            sha: text(r, "sha"),
            ask_id: Some(text(r, "ask_id")).filter(|a| !a.is_empty()),
            attempts: r.get("attempts").and_then(|n| n.as_u64()).unwrap_or(0),
        })
        .collect())
}

impl Closeouts for RealCloseouts {
    fn pending(&self) -> Result<Vec<Pending>, String> {
        parse_pending(&self.lc.answer(&["gh-closeout", "pending"])?)
    }
    fn done(&self, bead: &str) -> bool {
        self.write(&["gh-closeout", "done", bead])
    }
    fn asked(&self, bead: &str, ask: &str) -> bool {
        self.write(&["gh-closeout", "asked", bead, ask])
    }
    fn failed(&self, bead: &str) -> bool {
        self.write(&["gh-closeout", "failed", bead])
    }
}

/// `spira-lc show`: exit 0 with the row, exit 1 with `{}` when the machine has no such bead,
/// anything else is no answer.
pub fn parse_show(code: Option<i32>, stdout: &[u8]) -> Result<Option<LcBead>, String> {
    match code {
        Some(1) => return Ok(None),
        Some(0) => {}
        other => return Err(format!("spira-lc show exited {other:?}")),
    }
    let v: serde_json::Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("spira-lc show: unparsed reply: {e}"))?;
    let Some(bead) = v.get("bead") else {
        return Ok(None);
    };
    let text = |x: Option<&serde_json::Value>| x.and_then(|t| t.as_str()).unwrap_or("").to_string();
    let merge = text(v.get("delivery").and_then(|d| d.get("merge_sha")));
    let sha = if merge.is_empty() {
        text(bead.get("tip"))
    } else {
        merge
    };
    // An unreadable stamp reads as the latest possible, so no reopen is ever newer than it.
    let updated_at = text(bead.get("updated_at")).parse().unwrap_or(u64::MAX);
    Ok(Some(LcBead {
        state: text(bead.get("state")),
        sha,
        reason: text(bead.get("reason")),
        updated_at,
        tip: text(bead.get("tip")),
        matched: matched_of(bead.get("issue_match")),
    }))
}

fn matched_of(record: Option<&serde_json::Value>) -> Matched {
    match record {
        None | Some(serde_json::Value::Null) => Matched::Unrecorded,
        Some(r) => match r.get("passed") {
            None | Some(serde_json::Value::Null) => Matched::Unrecorded,
            Some(serde_json::Value::String(tip)) => Matched::Passed(tip.clone()),
            Some(_) => Matched::Unreadable("issue_match.passed is no tip".into()),
        },
    }
}

/// How the content door answered a create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filed {
    Id(String),
    /// The door answered `bead::guard::REFUSED`; its own text.
    Refused(String),
}

#[derive(Default)]
pub struct RealBd {
    /// The door's client; `None` is the configured one.
    pub lc: Option<spira_store::lc_call::LcClient>,
}

/// The beads carrying exactly `external_ref`, through the store's `content ref` verb. Err
/// carries the store's own text.
pub fn by_ref_on(
    lc: &spira_store::lc_call::LcClient,
    external_ref: &str,
) -> Result<Vec<crate::store::KnownRef>, String> {
    let out = lc.answer(&["content", "ref", external_ref, "--json"])?;
    let v: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| format!("content ref: unparsed reply: {e}"))?;
    crate::store::known_refs(&v).ok_or_else(|| {
        format!(
            "content ref: reply is no list: {}",
            out.chars().take(200).collect::<String>()
        )
    })
}

/// The work beads' external-reference prefix: `github-untrusted:` records do not contain it.
pub const WORK_REF_PREFIX: &str = "github:";

/// The beads whose external reference contains `needle`, as the rows `store::ingested` reads.
/// Err carries the store's own text: a refusal, a deadline or a reply that is no item list.
pub fn github_refs_on(
    lc: &spira_store::lc_call::LcClient,
    needle: &str,
) -> Result<serde_json::Value, String> {
    let out = lc.answer(&["plan", "items", "--external-prefix", needle, "--full"])?;
    let mut v: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| format!("plan items: unparsed reply: {e}"))?;
    match v.get_mut("items").map(serde_json::Value::take) {
        Some(items @ serde_json::Value::Array(_)) => Ok(items),
        _ => Err(format!(
            "plan items: no items in {}",
            out.chars().take(200).collect::<String>()
        )),
    }
}

fn said_nothing(code: i32) -> String {
    format!("store replied rc={code} and said nothing")
}

/// A reply's stderr, else that it had none.
fn said(r: &spira_store::lc_call::Reply) -> String {
    match r.err.trim() {
        "" => said_nothing(r.code),
        why => why.to_string(),
    }
}

impl RealBd {
    fn client(&self) -> Result<spira_store::lc_call::LcClient, String> {
        match &self.lc {
            Some(lc) => Ok(lc.clone()),
            None => spira_store::lc_call::LcClient::configured(),
        }
    }

    /// One call through the store's content door, which writes a create's lifecycle row
    /// itself: its stdout when it applied; `Err` the store's stderr, else why no answer came.
    fn content<S: AsRef<str>>(&self, argv: &[S], body: Option<&str>) -> Result<String, String> {
        let r = self.answered(argv, body)?;
        match r.code {
            0 => Ok(r.out),
            _ => Err(said(&r)),
        }
    }

    fn answered<S: AsRef<str>>(
        &self,
        argv: &[S],
        body: Option<&str>,
    ) -> Result<spira_store::lc_call::Reply, String> {
        let lc = self.client()?;
        match body {
            Some(b) => lc.call_stdin(argv, b),
            None => lc.call(argv),
        }
        .map_err(String::from)
    }

    /// [`Bd::create`] with the door's refusal apart from every other failure.
    pub fn create_or_refused(
        &self,
        title: &str,
        external_ref: &str,
        labels: &str,
        priority: &str,
        body: &[u8],
    ) -> Result<Filed, String> {
        let argv = [
            "content",
            "create",
            title,
            "--external-ref",
            external_ref,
            "--labels",
            labels,
            "-t",
            "bug",
            "-p",
            priority,
            "--body-file",
            "-",
            "--silent",
        ];
        let r = self.answered(&argv, Some(&String::from_utf8_lossy(body)))?;
        match r.code {
            0 => {
                let id = r.out.trim().to_string();
                (!id.is_empty())
                    .then_some(Filed::Id(id))
                    .ok_or_else(|| said_nothing(0))
            }
            bead::guard::REFUSED => Ok(Filed::Refused(said(&r))),
            _ => Err(said(&r)),
        }
    }
}

impl Bd for RealBd {
    fn by_ref(&self, external_ref: &str) -> Result<Vec<crate::store::KnownRef>, String> {
        by_ref_on(&self.client()?, external_ref)
    }

    fn create(
        &self,
        title: &str,
        external_ref: &str,
        labels: &str,
        priority: &str,
        body: &[u8],
    ) -> Result<String, String> {
        match self.create_or_refused(title, external_ref, labels, priority, body)? {
            Filed::Id(id) => Ok(id),
            Filed::Refused(why) => Err(why),
        }
    }

    fn note(&self, id: &str, text: &str) -> bool {
        self.content(
            &["content", "note", id, "--stdin", "--writer", "gh-intake"],
            Some(text),
        )
        .is_ok()
    }

    // Through the lifecycle machine (sp-3fue0j), never a raw bd close.
    fn close(&self, id: &str, reason: &str) -> bool {
        spira_store::lifecycle_row::close(id, reason, "gh-intake", None).is_ok()
    }

    fn show_json(&self, id: &str) -> Option<serde_json::Value> {
        serde_json::from_str(
            &self
                .content(&["content", "show", id, "--json"], None)
                .ok()?,
        )
        .ok()
    }

    fn dep_remove(&self, id: &str, other: &str) -> bool {
        self.content(&["content", "dep", "remove", id, other], None)
            .is_ok()
    }

    fn dep_relate(&self, from: &str, to: &str) -> bool {
        self.content(&["content", "dep", "relate", from, to], None)
            .is_ok()
    }
}

/// `repo_root` (family U), in-process through one `Registry` built when the value is.
pub struct RealRepo {
    pub spira_home: String,
    registry: spira_config::repos::Registry,
}

impl RealRepo {
    pub fn new(spira_home: String) -> RealRepo {
        let registry = spira_config::repos::Registry::from_env(
            std::env::vars().collect(),
            std::path::Path::new(&spira_home),
        );
        RealRepo {
            spira_home,
            registry,
        }
    }

    pub fn over(spira_home: String, registry: spira_config::repos::Registry) -> RealRepo {
        RealRepo {
            spira_home,
            registry,
        }
    }
}

impl Repo for RealRepo {
    fn root_with_git(&self, name: &str) -> Option<String> {
        let root = self.registry.root(name)?;
        std::path::Path::new(&root)
            .join(".git")
            .exists()
            .then_some(root)
    }

    fn forge_slug(&self, name: &str) -> Option<String> {
        let root = self.root_with_git(name)?;
        spira_config::git_refs::forge_slug_of_checkout(std::path::Path::new(&root))
    }

    fn all_names(&self) -> Vec<String> {
        self.registry.all()
    }

    fn existing_issues(&self, name: &str) -> Result<Option<crate::ports::ExistingIssues>, String> {
        spira_config::repos::existing_issues_of(
            std::env::vars().collect(),
            std::path::Path::new(&self.spira_home),
            name,
        )
    }
}

/// One operator mail, sent in-process through the `mail` library.
/// `Ok` carries the id of the ask bead the send created, empty when it made none.
pub type SendFn = Box<dyn Fn(&mail::cmds::SendArgs, String) -> Result<String, String>>;

pub struct RealMail {
    stand_in: Option<String>,
    send: SendFn,
}

impl RealMail {
    /// Production: `stand_in` (a fixture's `SPIRA_MAIL_BIN`) runs that program; with none, the
    /// `mail` library sends in-process exactly as `mail send` would.
    pub fn new(stand_in: Option<String>) -> Self {
        Self::with(stand_in, Box::new(send_in_process))
    }

    pub fn with(stand_in: Option<String>, send: SendFn) -> Self {
        RealMail { stand_in, send }
    }
}

/// `mail send`'s own path: the config, the bead store's door, then the recorded send.
fn send_in_process(args: &mail::cmds::SendArgs, body: String) -> Result<String, String> {
    let env = mail::env::Env::load().map_err(|e| format!("mail: {e}"))?;
    mail::maildir::mailbox_valid(args.mailbox).map_err(|e| format!("mail: send: {e}"))?;
    let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
    let sent =
        mail::cmds::send_recorded(&bd, &env, args, body).map_err(|e| format!("mail: send: {e}"))?;
    Ok(sent.x_bead.unwrap_or_default())
}

impl RealMail {
    /// `mail send operator <flags>` with `body` on stdin, through the fixture's stand-in
    /// program: stdout discarded, stderr the error text.
    fn stand_in_send(
        bin: &str,
        mailbox: &str,
        flags: &[&str],
        body: &[u8],
    ) -> Result<String, String> {
        // FORK-EDGE: a fixture's SPIRA_MAIL_BIN stand-in only; production sends in-process
        let mut child = spira_config::bounded::bounded(bin)
            .arg("send")
            .arg(mailbox)
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body);
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    fn deliver(
        &self,
        args: &mail::cmds::SendArgs,
        flags: &[&str],
        body: &[u8],
    ) -> Result<String, String> {
        match &self.stand_in {
            Some(bin) => Self::stand_in_send(bin, args.mailbox, flags, body),
            None => (self.send)(args, String::from_utf8_lossy(body).into_owned()),
        }
    }
}

fn operator_args<'a>(
    from: &'a str,
    subject: &'a str,
    kind: &'a str,
    default: &'a str,
    class: &'a str,
    bead: &'a str,
) -> mail::cmds::SendArgs<'a> {
    mail::cmds::SendArgs {
        mailbox: "operator",
        from: Some(from),
        subject,
        kind,
        default,
        class,
        bead,
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    }
}

impl Mail for RealMail {
    fn send_operator_note(&self, subject: &str, body: &[u8]) -> bool {
        let from = "gh-intake <intake@spira>";
        let flags = ["--from", from, "--subject", subject, "--kind", "note"];
        self.deliver(
            &operator_args(from, subject, "note", "", "", ""),
            &flags,
            body,
        )
        .is_ok()
    }

    /// lib.sh `gh_issue_ask_unlanded`'s mail call (sp-j3fim): the error text is what
    /// `mail send` says on stderr when it refuses.
    fn send_question(
        &self,
        from: &str,
        subject: &str,
        default: &str,
        bead_id: &str,
        body: &[u8],
    ) -> Result<String, String> {
        let flags = [
            "--from",
            from,
            "--subject",
            subject,
            "--kind",
            "question",
            "--default",
            default,
            "--bead",
            bead_id,
        ];
        self.deliver(
            &operator_args(from, subject, "question", default, "policy", bead_id),
            &flags,
            body,
        )
    }

    fn send_concierge_question(
        &self,
        from: &str,
        subject: &str,
        default: &str,
        bead_id: &str,
        body: &[u8],
    ) -> Result<String, String> {
        let flags = [
            "--from",
            from,
            "--subject",
            subject,
            "--kind",
            "question",
            "--default",
            default,
            "--bead",
            bead_id,
        ];
        let mut args = operator_args(from, subject, "question", default, "", bead_id);
        args.mailbox = "concierge";
        self.deliver(&args, &flags, body)
    }
}

/// gh itself, as `forge::real` runs it: `timeout $GH_TIMEOUT $SPIRA_GH <args>`; an empty
/// `SPIRA_GH` is the system gh.
pub struct RealGh;

impl RealGh {
    fn cmd(&self) -> Command {
        let gh = spira_config::process::cfg("SPIRA_GH")
            .ok()
            .filter(|g| !g.is_empty())
            .unwrap_or_else(|| "gh".into());
        let secs = std::env::var("GH_TIMEOUT")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "120".into());
        // FORK-EDGE: gh stays the child, under timeout
        let mut c = Command::new("timeout");
        c.arg(secs).arg(gh);
        c
    }
}

impl Gh for RealGh {
    fn issue_state(&self, repo: &str, issue_n: &str) -> String {
        let out = self
            .cmd()
            .args([
                "issue", "view", issue_n, "--repo", repo, "--json", "state", "-q", ".state",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            _ => String::new(),
        }
    }
    fn issue_comment(&self, repo: &str, issue_n: &str, body: &str) -> bool {
        let status = self
            .cmd()
            .args(["issue", "comment", issue_n, "--repo", repo, "--body", body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status();
        matches!(status, Ok(s) if s.success())
    }
    fn issue_close(&self, repo: &str, issue_n: &str) -> bool {
        let status = self
            .cmd()
            .args(["issue", "close", issue_n, "--repo", repo])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status();
        matches!(status, Ok(s) if s.success())
    }
}

/// Plain git (sp-j3fim) — every call reads a checkout already on disk; no credential.
pub struct RealGit;

impl RealGit {
    fn cmd(repo: &Path) -> Command {
        let mut c = Command::new("git");
        c.arg("-C").arg(repo);
        c
    }
}

impl Git for RealGit {
    fn rev_parse_short(&self, repo: &Path, sha: &str) -> Option<String> {
        let o = Self::cmd(repo)
            .args(["rev-parse", "--short", sha])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .output()
            .ok()?;
        if !o.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    fn subject_of(&self, repo: &Path, sha: &str) -> Option<String> {
        let o = Self::cmd(repo)
            .args(["log", "--format=%s", "-1", sha])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test_id(teso3k8)]
    #[test]
    fn show_reads_state_and_the_deliverys_merge_sha_else_the_tip() {
        let landed = br#"{"bead":{"state":"LANDED","tip":"tt"},"delivery":{"merge_sha":"mm"}}"#;
        let b = parse_show(Some(0), landed).unwrap().unwrap();
        assert_eq!((b.state.as_str(), b.sha.as_str()), ("LANDED", "mm"));
        let certified = br#"{"bead":{"state":"CERTIFIED","tip":"tt"},"delivery":null}"#;
        assert_eq!(parse_show(Some(0), certified).unwrap().unwrap().sha, "tt");
    }

    #[test_id(t9h7l8a)]
    #[test]
    fn show_reads_the_rows_last_write_and_an_unreadable_one_is_never_older_than_a_reopen() {
        let stamped = |u: &str| {
            parse_show(
                Some(0),
                format!(r#"{{"bead":{{"state":"LANDED"{u}}}}}"#).as_bytes(),
            )
            .unwrap()
            .unwrap()
            .updated_at
        };
        assert_eq!(stamped(r#","updated_at":"1796003240""#), 1_796_003_240);
        assert_eq!(stamped(""), u64::MAX);
        assert_eq!(stamped(r#","updated_at":"soon""#), u64::MAX);
    }

    #[test_id(trcerxl)]
    #[test]
    fn show_reads_the_verdict_recorded_for_a_tip_and_refuses_a_record_that_is_none() {
        let read = |record: &str| {
            parse_show(
                Some(0),
                format!(r#"{{"bead":{{"state":"LANDED","tip":"tt"{record}}}}}"#).as_bytes(),
            )
            .unwrap()
            .unwrap()
            .matched
        };
        assert_eq!(read(""), Matched::Unrecorded);
        assert_eq!(
            read(r#","issue_match":{"passed":null}"#),
            Matched::Unrecorded
        );
        assert_eq!(
            read(r#","issue_match":{"passed":"tt"}"#),
            Matched::Passed("tt".into())
        );
        assert!(matches!(
            read(r#","issue_match":{"passed":7}"#),
            Matched::Unreadable(_)
        ));
    }

    #[test_id(tnfcfdj)]
    #[test]
    fn pending_rows_read_with_their_ask_and_attempts() {
        let rows = parse_pending(r#"[{"bead_id":"sp-a","external_ref":"github:o/r#7","outcome_state":"DROPPED","sha":"","ask_id":null,"attempts":2},{"bead_id":"sp-b","external_ref":"github:o/r#8","outcome_state":"LANDED","sha":"ab","ask_id":"sp-ask","attempts":0}]"#).unwrap();
        assert_eq!((rows[0].ask_id.clone(), rows[0].attempts), (None, 2));
        assert_eq!(rows[1].ask_id.as_deref(), Some("sp-ask"));
        assert!(parse_pending("{}").is_err());
    }

    #[test_id(tr3wnae)]
    #[test]
    fn no_row_is_none_and_no_answer_is_an_error() {
        assert_eq!(parse_show(Some(1), b"{}"), Ok(None));
        assert!(parse_show(Some(2), b"").is_err());
        assert!(parse_show(None, b"").is_err());
        assert!(parse_show(Some(0), b"not json").is_err());
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::sync::{Arc, Mutex};

    struct Scripted(Mutex<Vec<Vec<String>>>);

    impl Transport for Scripted {
        fn exchange(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
            _d: Duration,
        ) -> Result<Reply, String> {
            self.0.lock().unwrap().push(argv.to_vec());
            let out = match (argv[0].as_str(), argv.get(1).map(String::as_str)) {
                ("show", Some("sp-1")) => {
                    r#"{"bead":{"state":"LANDED","tip":"tt"},"delivery":{"merge_sha":"mm"}}"#
                }
                ("show", _) => {
                    return Ok(Reply {
                        code: 1,
                        out: "{}".into(),
                        err: String::new(),
                        read_ended: false,
                    })
                }
                _ => return Err("unscripted".into()),
            };
            Ok(Reply {
                code: 0,
                out: out.into(),
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(t1pw527)]
    #[test]
    fn the_lifecycle_reads_go_through_the_store_client_not_a_program() {
        let t = Arc::new(Scripted(Mutex::default()));
        let lc = RealLifecycle::over(LcClient::over(t.clone(), true));
        assert_eq!(lc.bead("sp-1").unwrap().unwrap().sha, "mm");
        assert_eq!(lc.bead("sp-2").unwrap(), None);
        assert_eq!(t.0.lock().unwrap().len(), 2);
    }

    struct Content(Mutex<Vec<Vec<String>>>, i32);

    impl Transport for Content {
        fn exchange(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
            _d: std::time::Duration,
        ) -> Result<Reply, String> {
            self.0.lock().unwrap().push(argv.to_vec());
            Ok(Reply {
                code: self.1,
                out: r#"[{"id":"sp-1"}]"#.into(),
                err: String::new(),
                read_ended: false,
            })
        }
    }

    struct Door(i32, &'static str, &'static str);

    impl Transport for Door {
        fn exchange(&self, _: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            Ok(Reply {
                code: self.0,
                out: self.1.into(),
                err: self.2.into(),
                read_ended: false,
            })
        }
    }

    fn filed(code: i32, out: &'static str, err: &'static str) -> Result<Filed, String> {
        let bd = RealBd {
            lc: Some(LcClient::over(Arc::new(Door(code, out, err)), true)),
        };
        bd.create_or_refused("t", "github:o/r#9", "spira", "1", b"body")
    }

    #[test_id(tq1s96o)]
    #[test]
    fn only_the_doors_refusal_code_is_a_refused_filing_and_any_other_failure_is_an_error() {
        let why = "bead: refusing: r does not meet the landing contract";
        assert_eq!(
            filed(
                bead::guard::REFUSED,
                "",
                "bead: refusing: r does not meet the landing contract\n"
            ),
            Ok(Filed::Refused(why.into()))
        );
        assert_eq!(filed(0, "sp-new\n", ""), Ok(Filed::Id("sp-new".into())));
        for code in [2, 3, 4, 124] {
            assert_eq!(
                filed(code, "", "store not running"),
                Err("store not running".into()),
                "{code}"
            );
        }
        assert!(
            filed(0, "", "").is_err(),
            "an applied create names its bead"
        );
    }

    #[test_id(t2m3sm3)]
    #[test]
    fn last_filed_lines_round_trip_per_repository_including_dotted_slugs() {
        let dir = testkit::TempDir::new("gh-intake-last");
        let seen = FileSeen(dir.path().to_path_buf());
        assert_eq!(seen.last_filed("acme/widgets"), None);
        seen.save_last_filed("acme/widgets", "github:acme/widgets#4", "sp-a");
        seen.save_last_filed("acme/widgets.js", "github:acme/widgets.js#9", "sp-b");
        assert_eq!(
            seen.last_filed("acme/widgets"),
            Some(("github:acme/widgets#4".into(), "sp-a".into()))
        );
        assert_eq!(
            seen.last_filed("acme/widgets.js"),
            Some(("github:acme/widgets.js#9".into(), "sp-b".into()))
        );
    }

    #[test_id(tz5gkid)]
    #[test]
    fn a_reference_lookup_is_one_content_ref_read_and_a_failed_read_is_no_answer() {
        let t = Arc::new(Content(Mutex::default(), 0));
        let got = by_ref_on(&LcClient::over(t.clone(), true), "github:o/r#1").unwrap();
        assert_eq!(got[0].id, "sp-1");
        assert_eq!(
            t.0.lock().unwrap()[0],
            ["content", "ref", "github:o/r#1", "--json"]
        );
        assert!(
            by_ref_on(
                &LcClient::over(Arc::new(Content(Mutex::default(), 1)), true),
                "github:o/r#1"
            )
            .is_err(),
            "a failed read is not none"
        );
    }

    #[test_id(tc2m48s)]
    #[test]
    fn a_reference_lookup_through_the_store_port_uses_its_client() {
        let t = Arc::new(Content(Mutex::default(), 0));
        let bd = RealBd {
            lc: Some(LcClient::over(t.clone(), true)),
        };
        assert_eq!(bd.by_ref("github:o/r#1").unwrap()[0].id, "sp-1");
        assert_eq!(
            *t.0.lock().unwrap(),
            [["content", "ref", "github:o/r#1", "--json"]]
        );
    }

    #[test_id(tbwzddw)]
    #[test]
    fn closeout_dep_writes_go_through_the_door() {
        let t = Arc::new(Content(Mutex::default(), 0));
        let bd = RealBd {
            lc: Some(LcClient::over(t.clone(), true)),
        };
        assert!(bd.dep_remove("sp-a", "sp-b"));
        assert!(bd.dep_relate("sp-a", "sp-c"));
        assert_eq!(
            *t.0.lock().unwrap(),
            [
                ["content", "dep", "remove", "sp-a", "sp-b"],
                ["content", "dep", "relate", "sp-a", "sp-c"]
            ]
        );
        let refused = RealBd {
            lc: Some(LcClient::over(Arc::new(Content(Mutex::default(), 3)), true)),
        };
        assert!(
            !refused.dep_remove("sp-a", "sp-b"),
            "a refused write is not done"
        );
    }

    struct Bounded(Mutex<Vec<Vec<String>>>, i32);

    impl Transport for Bounded {
        fn exchange(
            &self,
            argv: &[String],
            _stdin: Option<&str>,
            _d: std::time::Duration,
        ) -> Result<Reply, String> {
            self.0.lock().unwrap().push(argv.to_vec());
            if spira_store::lc_call::reads_whole_history(argv) || self.1 != 0 {
                return Ok(Reply {
                    code: if self.1 != 0 { self.1 } else { 3 },
                    out: "refused: reads every bead ever filed".into(),
                    err: String::new(),
                    read_ended: false,
                });
            }
            let out = r#"{"watermark":1,"items":[{"id":"sp-1","external_ref":"github:o/r#1","labels":["x"]}]}"#;
            Ok(Reply {
                code: 0,
                out: out.into(),
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(tviit5d)]
    #[test]
    fn the_github_refs_are_a_bounded_plan_read_the_store_serves_to_a_scheduler_task() {
        let t = Arc::new(Bounded(Mutex::default(), 0));
        let got = github_refs_on(&LcClient::over(t.clone(), true), "github:o/r#").unwrap();
        assert!(t
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|a| !spira_store::lc_call::reads_whole_history(a)));
        assert_eq!(crate::store::ingested(&got)[0].id, "sp-1");
        let refused = github_refs_on(
            &LcClient::over(Arc::new(Bounded(Mutex::default(), 3)), true),
            "github:o/r#",
        )
        .unwrap_err();
        assert!(refused.contains("reads every bead"), "{refused}");
    }

    struct Answers(Result<(i32, &'static str), &'static str>);

    impl Transport for Answers {
        fn exchange(&self, _: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            let (code, err) = self.0.map_err(str::to_string)?;
            Ok(Reply {
                code,
                out: String::new(),
                err: err.into(),
                read_ended: false,
            })
        }
    }

    #[test_id(tepk14e)]
    #[test]
    fn a_create_that_files_nothing_says_why() {
        for (answer, why) in [
            (
                Ok((1, "bead: refusing: no `## Build`\n")),
                "bead: refusing: no `## Build`",
            ),
            (Err("deadline passed"), "deadline passed"),
            (Ok((3, " \n")), "store replied rc=3 and said nothing"),
            (Ok((0, "")), "store replied rc=0 and said nothing"),
        ] {
            let bd = RealBd {
                lc: Some(LcClient::over(Arc::new(Answers(answer)), true)),
            };
            let got = bd
                .create("t", "github:o/r#1", "a", "1", b"body")
                .unwrap_err();
            assert_eq!(got, why, "{answer:?}");
        }
    }

    type Sent = Arc<Mutex<Vec<(String, String, String, String, String, String)>>>;

    fn recording(fail: bool) -> (RealMail, Sent) {
        let sent: Sent = Arc::default();
        let s = sent.clone();
        let send: SendFn = Box::new(move |a: &mail::cmds::SendArgs, body: String| {
            s.lock().unwrap().push((
                a.mailbox.into(),
                a.from.unwrap_or("").into(),
                a.kind.into(),
                a.default.into(),
                a.bead.into(),
                body,
            ));
            if fail {
                Err("mail: send: refused".into())
            } else {
                Ok("sp-ask9".into())
            }
        });
        (RealMail::with(None, send), sent)
    }

    #[test_id(tusm33d)]
    #[test]
    fn operator_mail_is_sent_in_process_with_the_cli_flags() {
        let (m, sent) = recording(false);
        assert!(m.send_operator_note("digest", b"new untrusted"));
        assert_eq!(
            m.send_question("gh <g@s>", "unlanded?", "wait", "sp-9", b"why"),
            Ok("sp-ask9".into())
        );
        let got = sent.lock().unwrap().clone();
        assert_eq!(
            got[0],
            (
                "operator".into(),
                "gh-intake <intake@spira>".into(),
                "note".into(),
                "".into(),
                "".into(),
                "new untrusted".into()
            )
        );
        assert_eq!(
            got[1],
            (
                "operator".into(),
                "gh <g@s>".into(),
                "question".into(),
                "wait".into(),
                "sp-9".into(),
                "why".into()
            )
        );
        let (m, _) = recording(true);
        assert!(!m.send_operator_note("digest", b"x"));
        assert_eq!(
            m.send_question("f", "s", "d", "b", b"x"),
            Err("mail: send: refused".into())
        );
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn serve(n: usize) -> (String, std::thread::JoinHandle<Vec<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            (0..n)
                .map(|_| {
                    let (mut c, _) = l.accept().unwrap();
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut head = Vec::new();
                    loop {
                        let mut line = String::new();
                        r.read_line(&mut line).unwrap();
                        if line.trim().is_empty() {
                            break;
                        }
                        head.push(line.trim().to_string());
                    }
                    c.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                    head
                })
                .collect()
        });
        (url, h)
    }

    #[test_id(tr7v2i0)]
    #[test]
    fn every_get_carries_the_minted_token_as_a_bearer() {
        let (url, h) = serve(3);
        let minted = std::rc::Rc::new(std::cell::Cell::new(0));
        let m = minted.clone();
        let http = RealHttp::new(Box::new(move || {
            m.set(m.get() + 1);
            Ok("tok-123".into())
        }));
        for _ in 0..3 {
            assert_eq!(http.get(&url, 5).unwrap().0, 200);
        }
        for head in h.join().unwrap() {
            assert!(
                head.iter()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Bearer tok-123")),
                "{head:?}"
            );
        }
        assert_eq!(minted.get(), 1, "one mint per run");
    }

    #[test_id(t1ocn5q)]
    #[test]
    fn a_failed_mint_refuses_the_poll_rather_than_going_unauthenticated() {
        let http = RealHttp::new(Box::new(|| Err("no creds".into())));
        let err = http.get("http://127.0.0.1:1/x", 5).unwrap_err();
        assert!(
            err.contains("no App token") && err.contains("no creds"),
            "{err}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail::bead::{Bd, BdOut};
    use std::path::PathBuf;

    struct NoStore;

    impl Bd for NoStore {
        fn run(&self, _args: &[String], _stdin: Option<&str>) -> BdOut {
            BdOut::ok("")
        }
        fn close(&self, _id: &str, _reason: &str) -> Result<(), spira_store::lc_call::LcError> {
            Ok(())
        }
        fn ensure_ask(&self, _id: &str, _work_bead: &str, _subject: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn env(root: &Path) -> mail::env::Env {
        mail::env::Env {
            mail_root: root.join("mail"),
            kinds_dir: testkit::manifest_dir().join("../spira/mail/kinds"),
            index_file: root.join("index"),
            mute: false,
            loom_budget_ms: 1000,
            repeat_window_s: 0,
            tidy_fresh_s: 0,
            id_prefix: "sp".into(),
            ask_label: String::new(),
            db: String::new(),
            bd_conn_retries: 1,
            operator_actor: "operator".into(),
            run_dir: root.join("run"),
            home: PathBuf::from(root),
            mail_from: None,
            lint_considered: None,
            repeat_considered: None,
            operator_considered: None,
            statute_guards: String::new(),
            statute_considered: None,
            allow_blocking: false,
            bead_id: None,
            lock_timeout_ms: 1000,
            condition: None,
        }
    }

    #[test_id(t7u3y5m)]
    #[test]
    fn the_unlanded_issue_ask_is_delivered_to_the_operator() {
        let tmp = testkit::TempDir::new("gh-intake-ask");
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("run")).unwrap();
        let env = env(&root);
        let send: SendFn = Box::new(move |args, body| {
            let sent = mail::cmds::send_recorded(&NoStore, &env, args, body)
                .map_err(|e| format!("mail: send: {e}"))?;
            Ok(sent.x_bead.unwrap_or_default())
        });
        let mail = RealMail::with(None, send);
        let body = crate::closeout::ask_unlanded_body(
            "Reply on the issue?",
            "close it with a note",
            "sp-x",
            "gh:o/r#1",
        );
        assert!(body.contains("## What was read\n"), "{body}");
        mail.send_question(
            "gh-intake <intake@spira>",
            "Reply on the issue?",
            "close it with a note",
            "sp-x",
            body.as_bytes(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_dir(root.join("mail/operator/new"))
                .unwrap()
                .count(),
            1
        );
    }
}

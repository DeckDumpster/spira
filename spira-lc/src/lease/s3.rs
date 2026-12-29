//! The lease object in S3, `s3://<bucket>/<key>`, reached with a credential of its own.

use std::path::PathBuf;
use std::time::Duration;

use state_store_sqlite::durability::put::{object_request, ObjectReply, S3Creds};

use super::{Bucket, Cond, Fault, Head};

/// One exchange of the lease; it runs on the lease's own threads.
const DEADLINE: Duration = Duration::from_secs(5); // batch-job: a small object, off the request path

pub(crate) struct S3 {
    bucket: String,
    key: String,
    /// `KEY=VALUE` lines; read on every exchange, so a replaced key needs no restart.
    key_file: PathBuf,
}

impl S3 {
    pub(crate) fn new(url: &str, key_file: &str) -> Result<S3, String> {
        let (bucket, key) = url
            .strip_prefix("s3://")
            .and_then(|r| r.split_once('/'))
            .filter(|(b, k)| !b.is_empty() && !k.is_empty() && !k.ends_with('/'))
            .ok_or_else(|| {
                format!("lease_url is {url:?}: it names the one object, s3://<bucket>/<key>")
            })?;
        if key_file.is_empty() {
            return Err("lease_key_file is empty: the lease has a credential of its own".into());
        }
        Ok(S3 {
            bucket: bucket.into(),
            key: key.into(),
            key_file: key_file.into(),
        })
    }

    fn creds(&self) -> Result<S3Creds, Fault> {
        let fault = |e: String| Fault::Unanswered(format!("the lease credential: {e}"));
        let text = std::fs::read_to_string(&self.key_file)
            .map_err(|e| fault(format!("{}: {e}", self.key_file.display())))?;
        S3Creds::from_vars(|name| {
            text.lines().find_map(|line| {
                let line = line.trim();
                let (k, v) = line
                    .strip_prefix("export ")
                    .unwrap_or(line)
                    .split_once('=')?;
                (k.trim() == name).then(|| v.trim().trim_matches(['"', '\'']).to_string())
            })
        })
        .map_err(fault)
    }

    fn send(
        &self,
        method: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<ObjectReply, Fault> {
        let reply = object_request(
            &self.creds()?,
            method,
            &self.bucket,
            &self.key,
            headers,
            body,
            DEADLINE,
        )
        .map_err(Fault::Unanswered)?;
        match reply.status {
            200 => Ok(reply),
            403 => Err(Fault::Denied),
            404 => Err(Fault::Missing),
            409 | 412 => Err(Fault::Changed),
            n => Err(Fault::Unanswered(format!("{method}: HTTP {n}"))),
        }
    }
}

fn etag(reply: &ObjectReply) -> Result<String, Fault> {
    reply
        .etag
        .clone()
        .ok_or_else(|| Fault::Unanswered("the answer carries no ETag".into()))
}

/// `Sun, 06 Nov 1994 08:49:37 GMT` as seconds since the epoch.
pub(super) fn http_date(text: &str) -> Option<u64> {
    let mut words = text.split_once(", ")?.1.split(' ');
    let day: i64 = words.next()?.parse().ok()?;
    let month = words.next()?;
    let month = 1 + [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == month)? as i64;
    let year: i64 = words.next()?.parse().ok()?;
    let mut clock = words.next()?.split(':').map(|n| n.parse::<i64>().ok());
    let (h, m, s) = (clock.next()??, clock.next()??, clock.next()??);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + m * 60 + s).ok()
}

impl Bucket for S3 {
    fn head(&self) -> Result<Head, Fault> {
        let reply = self.send("HEAD", &[], b"")?;
        let at = |h: &Option<String>| h.as_deref().and_then(http_date);
        Ok(Head {
            etag: etag(&reply)?,
            age: at(&reply.date)
                .zip(at(&reply.last_modified))
                .map(|(now, then)| Duration::from_secs(now.saturating_sub(then))),
        })
    }

    fn get(&self) -> Result<(String, Vec<u8>), Fault> {
        let reply = self.send("GET", &[], b"")?;
        Ok((etag(&reply)?, reply.body))
    }

    fn put(&self, body: &[u8], cond: Cond) -> Result<String, Fault> {
        let header = match cond {
            Cond::Match(tag) => ("if-match", tag),
            Cond::Absent => ("if-none-match", "*"),
        };
        etag(&self.send("PUT", &[header], body)?)
    }
}

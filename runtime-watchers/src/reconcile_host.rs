//! The reconciler's reads, in this process: the store over the lc socket. A read with no in-process form is not here.

use std::path::Path;
use std::sync::Arc;

use reconciler::{Host, Mail, Ref};
use spira_config::git_refs::read_ref_in;
use task_kernel::world::{lc_call, World};

/// One lifecycle request for the reconciler: a read the view holds is answered from it (a stale
/// view refuses, it never reaches the store); anything else goes to the store's socket.
pub fn lc_read(socket: &Path, argv: &[&str]) -> Result<String, String> {
    match store_view::held_read(argv) {
        Some(held) => held.map_err(|e| e.to_string()),
        None => lc_call(socket, argv).map_err(|e| e.to_string()),
    }
}

pub struct RuntimeHost {
    pub world: World,
    pub mail: Option<SendMail>,
}

impl RuntimeHost {
    pub fn new(world: World, mail: Option<SendMail>) -> RuntimeHost {
        RuntimeHost { world, mail }
    }
}

/// The effect a reconciler mail is delivered by, in the program that delivers mail.
pub const MAIL: &str = "reconciler.mail";
pub const MAIL_DEADLINE_MS: u64 = 10_000;

/// Delivers one reconciler mail; the scheduler hands one that asks the program that delivers it.
pub type SendMail = Arc<dyn Fn(&Mail) -> Result<(), String> + Send + Sync>;

impl Host for RuntimeHost {
    fn lc(&self, argv: &[&str]) -> Result<String, String> {
        lc_read(&self.world.lc_socket, argv)
    }

    fn send_mail(&self, mail: &Mail) -> Result<(), String> {
        let send = self.mail.as_ref().ok_or("no mail sender configured")?;
        send(mail)
    }

    fn ref_sha(&self, repo: &Path, name: &str) -> Ref {
        read_ref_in(repo, name)
    }
}

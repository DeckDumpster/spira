use crate::Effects;

impl tasks_reconcile::mail_reconcile::Needs for Effects {
    fn mail_root(&self) -> &std::path::Path {
        &self.world.mail
    }

    fn watch_publish(&self, input: &str) -> Result<String, String> {
        Effects::watch_publish(self, input)
    }
}

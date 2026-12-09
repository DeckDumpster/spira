use crate::Effects;

impl tasks_sweeps::sweep_archive::Needs for Effects {
    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }
}

use crate::Effects;
use tasks_sweeps::sweep_reclaim;

impl tasks_sweeps::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn repos(&self) -> Vec<sweep_reclaim::Repo> {
        tasks_sweeps::world::repos(&self.world)
    }

    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn held_registry(
        &self,
        run: &std::path::Path,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry {
        tasks_sentinel::held_inputs::held_registry(run, "hel", std::env::vars().collect(), home)
    }
}

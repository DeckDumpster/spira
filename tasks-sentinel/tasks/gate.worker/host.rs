use crate::Effects;

impl tasks_sentinel::gate_worker::Needs for Effects {
    fn vm_state_dir(&self) -> Option<&std::path::Path> {
        self.vm_pool.as_ref().map(|p| p.state_dir.as_path())
    }

    fn gate_say(&self) -> landing_pass::gateq::Say {
        Effects::gate_say(self)
    }
}

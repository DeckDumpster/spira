use crate::Effects;
use tasks_sweeps::sweep_reclaim;

impl sweep_reclaim::Needs for Effects {
    fn repos(&self) -> Vec<sweep_reclaim::Repo> {
        sweep_reclaim::repos(&self.world)
    }
}

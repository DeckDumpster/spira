use crate::Effects;
use tasks_sweeps::sweep_reclaim;

impl sweep_reclaim::Needs for Effects {
    fn repos(&self) -> Vec<sweep_reclaim::Repo> {
        tasks_sweeps::world::repos(&self.world)
    }
}

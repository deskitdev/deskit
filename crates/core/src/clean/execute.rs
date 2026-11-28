//! Carrying out a clean: the plan's items, and the limits a clean brings to
//! the shared move engine in [`crate::held`].

use std::time::SystemTime;

use super::guard::Guard;
use super::{Group, Item, Plan};
use crate::Result;
use crate::env::Env;
use crate::held::{Hold, Outcome, Store, Target, execute_checked, unmoved};

impl Group {
    pub fn target(&self, item: &Item) -> Target {
        Target {
            rule_id: self.rule_id.clone(),
            path: item.path.clone(),
            bytes: item.bytes,
            is_dir: item.is_dir,
            recovery: self.recovery,
        }
    }
}

impl Plan {
    /// The items of every selected rule, ready to hand to [`execute`].
    pub fn selected_targets(&self) -> Vec<Target> {
        self.groups
            .iter()
            .filter(|group| group.selected)
            .flat_map(|group| group.items.iter().map(|item| group.target(item)))
            .collect()
    }

    /// Bytes of the selected rules that `hold` would free at once, and bytes
    /// it would keep for undo.
    pub fn split(&self, hold: Hold) -> (u64, u64) {
        let (mut freed, mut held) = (0, 0);
        for group in self.groups.iter().filter(|group| group.selected) {
            if hold.holds(group.recovery) {
                held += group.bytes;
            } else {
                freed += group.bytes;
            }
        }
        (freed, held)
    }
}

/// Moves `targets` into a new run in `store`, then deletes from the run the
/// ones `hold` does not keep. The rest stay there, restorable, until the run
/// is released.
///
/// Every item takes the same checked move first, whatever happens to it
/// next, so deleting only ever happens inside Deskit's own folder.
pub fn execute(
    targets: &[Target],
    env: &Env,
    store: &Store,
    hold: Hold,
    now: SystemTime,
) -> Result<Outcome> {
    let guard = Guard::new(env);
    execute_checked(targets, store, hold, now, &|path| {
        unmoved(path)?;
        guard.check(path)?;
        env.kept(path).map_or(Ok(()), |reason| Err(reason.into()))
    })
}

//! The ready queue: one list per priority, and a bitmap of the priorities in use.

use core::ptr;

use crate::{
    config::PRIORITY_LEVELS,
    critical::{Cs, CsCell},
    list::{List, Queued},
    tcb::TaskRef,
};

pub(crate) struct ReadyQueue {
    /// The most significant bit of the first word stands for priority 0, so that counting
    /// leading zeros (one `CLZ` instruction) yields the most urgent priority.
    occupied: [CsCell<u32>; PRIORITY_LEVELS.div_ceil(32)],
    levels: [List<Queued>; PRIORITY_LEVELS],
}

impl ReadyQueue {
    pub const fn new() -> Self {
        ReadyQueue {
            occupied: [const { CsCell::new(0) }; PRIORITY_LEVELS.div_ceil(32)],
            levels: [const { List::new() }; PRIORITY_LEVELS],
        }
    }

    /// The first task of the most urgent priority.
    #[inline]
    pub fn front(&self, cs: Cs<'_>) -> Option<TaskRef> {
        for (index, word) in self.occupied.iter().enumerate() {
            let word = word.get(cs);
            if word != 0 {
                let priority = index * 32 + word.leading_zeros() as usize;
                return self.levels.get(priority)?.front(cs);
            }
        }
        None
    }

    pub fn push_back(&self, cs: Cs<'_>, task: TaskRef) {
        let Some((level, word, bit)) = self.slot(cs, task) else { return };
        level.push_back(cs, task);
        word.set(cs, word.get(cs) | bit);
    }

    pub fn push_front(&self, cs: Cs<'_>, task: TaskRef) {
        let Some((level, word, bit)) = self.slot(cs, task) else { return };
        level.push_front(cs, task);
        word.set(cs, word.get(cs) | bit);
    }

    pub fn remove(&self, cs: Cs<'_>, task: TaskRef) {
        let Some((level, word, bit)) = self.slot(cs, task) else { return };
        level.remove(cs, task);
        if level.front(cs).is_none() {
            word.set(cs, word.get(cs) & !bit);
        }
    }

    /// Moves `task` behind the others of its priority, if it is the first of them.
    pub fn rotate(&self, cs: Cs<'_>, task: TaskRef) {
        let Some((level, ..)) = self.slot(cs, task) else { return };
        if level.front(cs).is_some_and(|front| ptr::eq(front, task)) {
            level.rotate(cs);
        }
    }

    /// Returns the list for the priority of `task`, and the word and bit that stand for it.
    /// Priorities are validated when a task is spawned, so this is never `None`.
    #[inline(always)]
    fn slot(&self, cs: Cs<'_>, task: TaskRef) -> Option<(&List<Queued>, &CsCell<u32>, u32)> {
        let priority = usize::from(task.priority.get(cs));
        let level = self.levels.get(priority)?;
        let word = self.occupied.get(priority / 32)?;
        Some((level, word, 0x8000_0000 >> (priority % 32)))
    }

    /// Calls `f` for each task and the priority it is queued under, after checking the bitmap.
    #[cfg(not(target_os = "none"))]
    pub fn audit(&self, cs: Cs<'_>, mut f: impl FnMut(TaskRef, usize)) {
        for (priority, level) in self.levels.iter().enumerate() {
            let bit = self.occupied[priority / 32].get(cs) & (0x8000_0000 >> (priority % 32));
            assert_eq!(bit != 0, level.front(cs).is_some(), "bitmap is wrong for {priority}");
            level.audit(cs, |task| f(task, priority));
        }
    }
}

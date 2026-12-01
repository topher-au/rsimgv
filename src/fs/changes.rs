//! Changes to files, as a folder monitor reports them, in the way Nautilus handles them: each event becomes a typed
//! change on one queue, and the queue is later emptied in runs of the same kind, in the order the changes came. A run
//! of additions is then handled together, and so on, without a deletion ever being reordered past an addition.

use std::cell::RefCell;
use std::collections::VecDeque;

use crate::vfs::Change;

/// The kinds of change that are handled together: an unmount is a removal that is told why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Added,
    Changed,
    Moved,
    Removed,
}

fn kind(change: &Change) -> Kind {
    match change {
        Change::Added(_) => Kind::Added,
        Change::Changed(_) => Kind::Changed,
        Change::Moved { .. } => Kind::Moved,
        Change::Removed(_) | Change::Unmounted(_) => Kind::Removed,
    }
}

thread_local! {
    static QUEUE: RefCell<VecDeque<Change>> = const { RefCell::new(VecDeque::new()) };
}

/// Puts `change` on the queue.
pub fn push(change: Change) {
    QUEUE.with(|queue| queue.borrow_mut().push_back(change));
}

/// Empties the queue, oldest change first.
pub fn take_all() -> Vec<Change> {
    QUEUE.with(|queue| queue.borrow_mut().drain(..).collect())
}

/// `changes` cut into runs of one kind, in the order they came: a run ends where the next change is of another kind.
pub fn batches(changes: Vec<Change>) -> Vec<Vec<Change>> {
    let mut runs: Vec<Vec<Change>> = Vec::new();
    for change in changes {
        match runs.last_mut() {
            Some(run) if kind(&run[0]) == kind(&change) => run.push(change),
            _ => runs.push(vec![change]),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::Location;

    fn added(name: &str) -> Change {
        Change::Added(Location::local(name))
    }

    fn removed(name: &str) -> Change {
        Change::Removed(Location::local(name))
    }

    #[test]
    fn runs_of_one_kind_stay_together_and_in_order() {
        let runs = batches(vec![
            added("/a"),
            added("/b"),
            removed("/a"),
            Change::Unmounted(Location::local("/m")),
            added("/c"),
            Change::Changed(Location::local("/c")),
        ]);
        assert_eq!(
            runs,
            vec![
                vec![added("/a"), added("/b")],
                vec![removed("/a"), Change::Unmounted(Location::local("/m"))],
                vec![added("/c")],
                vec![Change::Changed(Location::local("/c"))],
            ]
        );
    }

    #[test]
    fn nothing_makes_no_runs() {
        assert!(batches(Vec::new()).is_empty());
    }

    #[test]
    fn the_queue_is_emptied_in_the_order_it_was_filled() {
        take_all();
        push(added("/one"));
        push(removed("/two"));
        assert_eq!(take_all(), vec![added("/one"), removed("/two")]);
        assert!(take_all().is_empty());
    }

}

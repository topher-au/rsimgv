//! Watches one folder for changes, the way Nautilus's `nautilus-monitor.c` does: the folder's events are turned into
//! changes on the shared queue, and one idle call on the main loop empties the queue and hands the changes to the
//! `FileStore`, which updates the listings they touch. A monitor does not know who is interested: the store looks up
//! the listing a change belongs to. The folder's provider does the watching.

use std::cell::Cell;
use std::rc::Rc;

use gtk::glib;

use super::changes;
use super::FileStore;
use crate::vfs::{self, Location, WatchGuard};

thread_local! {
    /// Whether an idle call to empty the queue is waiting, so that a burst of events is one call.
    static CONSUME_SCHEDULED: Cell<bool> = const { Cell::new(false) };
}

/// Empties the queue on the main loop's next idle moment, unless that is already arranged.
fn schedule_consume() {
    if !CONSUME_SCHEDULED.with(|scheduled| scheduled.replace(true)) {
        // At idle priority, so the interface is served first. On the thread's own main context, whichever that is.
        glib::MainContext::ref_thread_default().spawn_local_with_priority(glib::Priority::DEFAULT_IDLE, async {
            CONSUME_SCHEDULED.with(|scheduled| scheduled.set(false));
            consume();
        });
    }
}

/// Hands every queued change to the shared store, in runs of one kind.
fn consume() {
    let store = FileStore::shared();
    for run in changes::batches(changes::take_all()) {
        store.notify(run);
    }
}

/// A watch on one folder. Dropping it stops the watch.
pub struct DirMonitor {
    /// `None` if the folder cannot be watched. The monitor is still made, so that nobody tries again.
    _guard: Option<WatchGuard>,
}

impl DirMonitor {
    pub fn new(dir: &Location) -> Self {
        let guard = vfs::provider_for(dir).ok().and_then(|provider| {
            provider.watch(
                dir,
                Rc::new(|change| {
                    changes::push(change);
                    schedule_consume();
                }),
            )
        });
        Self { _guard: guard }
    }

    /// Whether the folder is being watched.
    #[cfg(test)]
    pub fn is_watching(&self) -> bool {
        self._guard.is_some()
    }
}

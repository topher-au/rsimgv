//! The performer editor: the tag editor's dialog, for the performers a file has and could be given. See
//! `tag_editor` for how the choosing itself works.

use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::vfs::{self, Location};

use super::tag_editor::{show_string_editor, StringListEditor};
use super::window::Window;

/// The performers the item at `location` has and could be given, ready to be edited over `parent`. Asking the
/// filesystem for them happens in the background, as a server may be slow to answer.
pub fn present(parent: &Window, location: Location) {
    let (weak, parent_weak) = (parent.downgrade(), parent.downgrade());
    glib::spawn_future_local(async move {
        let stat = vfs::stat(&location).await;
        let available = vfs::available_performers(&location).await;
        // A file its own filesystem knows no performers of may have some elsewhere, found by what it is.
        let enriched = vfs::enrich(&location).await;
        let Some(window) = weak.upgrade() else { return };
        match (stat, available) {
            (Ok(stat), Ok(available)) => {
                let current = if stat.performers.is_empty() {
                    enriched.map_or_else(Vec::new, |enriched| enriched.performers)
                } else {
                    stat.performers
                };
                let save = {
                    let (location, parent) = (location.clone(), parent_weak.clone());
                    Rc::new(move |performers: Vec<String>, done: Rc<dyn Fn(Result<(), String>)>| {
                        let (location, parent) = (location.clone(), parent.clone());
                        glib::spawn_future_local(async move {
                            match vfs::set_performers(&location, &performers).await {
                                Ok(()) => {
                                    if let Some(window) = parent.upgrade() {
                                        window.performers_changed(&location, performers);
                                    }
                                    done(Ok(()));
                                }
                                Err(err) => done(Err(err.to_string())),
                            }
                        });
                    }) as Rc<dyn Fn(Vec<String>, Rc<dyn Fn(Result<(), String>)>)>
                };
                show_string_editor(
                    &window,
                    location,
                    current,
                    available,
                    StringListEditor {
                        title: "Edit Performers",
                        current_label: "Performers on this item",
                        available_label: "All performers",
                        search_placeholder: "Search performers",
                        add_text: |name| format!("Add performer \"{name}\""),
                        saved_message: "Performers updated",
                        error_prefix: "Could not update the performers",
                        save,
                    },
                )
            }
            (Err(err), _) | (_, Err(err)) => {
                window.notify_error(&format!("Could not read the performers of this item: {err}"))
            }
        }
    });
}

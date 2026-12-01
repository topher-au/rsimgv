//! Next and previous folder, in the depth-first order of the folder tree: a folder's first subfolder comes after
//! it, and its last subfolder's deepest last descendant comes before it. Pure apart from `child_directories`, which
//! reads the disk; the traversal takes the child lookup as a parameter so it can be tested on a made-up tree.

use super::natural_cmp;
use crate::vfs::{blocking, Child, FileKind, Location};

/// The subfolders of `folder`, in the order the tree shows them. Hidden folders are left out unless `show_hidden`.
pub fn child_directories(folder: &Location, show_hidden: bool) -> Vec<Location> {
    let mut children: Vec<(String, Location)> = blocking::children(folder)
        .unwrap_or_default()
        .into_iter()
        // A symbolic link is not followed, so a link back up the tree cannot make the walk endless.
        .filter(|child| child.kind == FileKind::Directory)
        .map(|child| (child.name.to_string_lossy().into_owned(), folder.join(&child.name)))
        .filter(|(name, _)| show_hidden || !name.starts_with('.'))
        .collect();
    children.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
    children.into_iter().map(|(_, location)| location).collect()
}

/// Whether `child` of `folder` is a file, or a link to one.
fn is_file(folder: &Location, child: &Child) -> bool {
    match child.kind {
        FileKind::File => true,
        FileKind::Symlink => blocking::stat(&folder.join(&child.name)).is_ok_and(|target| target.is_file()),
        FileKind::Directory | FileKind::Other => false,
    }
}

/// The folder after `current` in depth-first order: its first subfolder if it has one, otherwise the next sibling of
/// it or of the nearest ancestor that has one. `None` when the traversal is at its end.
pub fn next_folder(current: &Location, children: &dyn Fn(&Location) -> Vec<Location>) -> Option<Location> {
    if let Some(first) = children(current).into_iter().next() {
        return Some(first);
    }
    let mut current = current.clone();
    while let Some(parent) = current.parent() {
        let siblings = children(&parent);
        let index = siblings.iter().position(|sibling| *sibling == current)?;
        if let Some(next) = siblings.get(index + 1) {
            return Some(next.clone());
        }
        current = parent;
    }
    None
}

/// The folder before `current` in depth-first order: the deepest last descendant of its previous sibling, or the
/// parent when it is the first sibling. `None` at the root.
pub fn previous_folder(current: &Location, children: &dyn Fn(&Location) -> Vec<Location>) -> Option<Location> {
    let parent = current.parent()?;
    let siblings = children(&parent);
    let index = siblings.iter().position(|sibling| sibling == current)?;
    if index == 0 {
        return Some(parent);
    }
    let mut folder = siblings[index - 1].clone();
    while let Some(last) = children(&folder).pop() {
        folder = last;
    }
    Some(folder)
}

/// Whether a file name is a picture or a video, judged by its content type as the browse view judges it.
pub fn is_media_name(name: &str) -> bool {
    let (kind, _) = gtk::gio::content_type_guess(Some(name), None::<&[u8]>);
    kind.starts_with("image/") || kind.starts_with("video/")
}

/// Which files count as media when walking from folder to folder: the same ones the browse view lists, so a step never
/// lands in a folder that would show nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaFilter {
    pub show_hidden: bool,
    pub images: bool,
    pub videos: bool,
}

impl MediaFilter {
    /// Whether a file called `name` counts: a picture or video that is wanted, and not hidden unless hidden files are.
    pub fn accepts(&self, name: &str) -> bool {
        if !self.show_hidden && name.starts_with('.') {
            return false;
        }
        let (kind, _) = gtk::gio::content_type_guess(Some(name), None::<&[u8]>);
        (self.images && kind.starts_with("image/")) || (self.videos && kind.starts_with("video/"))
    }
}

/// Whether `folder` holds at least one picture or video that `filter` accepts. Folders in it do not count.
pub fn has_media(folder: &Location, filter: MediaFilter) -> bool {
    let Ok(children) = blocking::children(folder) else { return false };
    children.iter().any(|child| filter.accepts(&child.name.to_string_lossy()) && is_file(folder, child))
}

/// The pictures and videos in `folder` and the folders under it, depth first, each folder's in name order. Hidden files
/// and folders are left out unless `show_hidden`. This reads the disk, so it runs on a worker thread.
pub fn media_files(folder: &Location, show_hidden: bool) -> Vec<Location> {
    let mut files: Vec<(String, Location)> = blocking::children(folder)
        .unwrap_or_default()
        .into_iter()
        .filter(|child| {
            let name = child.name.to_string_lossy();
            (show_hidden || !name.starts_with('.')) && is_media_name(&name) && is_file(folder, child)
        })
        .map(|child| (child.name.to_string_lossy().into_owned(), folder.join(&child.name)))
        .collect();
    files.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
    let mut found: Vec<Location> = files.into_iter().map(|(_, location)| location).collect();
    for child in child_directories(folder, show_hidden) {
        found.extend(media_files(&child, show_hidden));
    }
    found
}

/// The next folder in depth-first order that holds media. Folders without any are passed over.
pub fn next_media_folder(
    current: &Location,
    children: &dyn Fn(&Location) -> Vec<Location>,
    has_media: &dyn Fn(&Location) -> bool,
) -> Option<Location> {
    let mut folder = current.clone();
    loop {
        folder = next_folder(&folder, children)?;
        if has_media(&folder) {
            return Some(folder);
        }
    }
}

/// The previous folder in depth-first order that holds media. Folders without any are passed over.
pub fn previous_media_folder(
    current: &Location,
    children: &dyn Fn(&Location) -> Vec<Location>,
    has_media: &dyn Fn(&Location) -> bool,
) -> Option<Location> {
    let mut folder = current.clone();
    loop {
        folder = previous_folder(&folder, children)?;
        if has_media(&folder) {
            return Some(folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// The example tree from the specification.
    fn example_tree() -> HashMap<Location, Vec<Location>> {
        let home = Location::local("/home");
        let user1 = home.join("user1");
        let user2 = home.join("user2");
        let user3 = home.join("user3");
        let mut tree = HashMap::new();
        tree.insert(Location::local("/"), vec![home.clone()]);
        tree.insert(home, vec![user1.clone(), user2.clone(), user3]);
        tree.insert(
            user1.clone(),
            ["Desktop", "Documents", "Downloads", "Music", "Pictures", "Videos"].iter().map(|name| user1.join(name)).collect(),
        );
        tree
    }

    fn lookup(tree: &HashMap<Location, Vec<Location>>) -> impl Fn(&Location) -> Vec<Location> + '_ {
        move |folder: &Location| tree.get(folder).cloned().unwrap_or_default()
    }

    #[test]
    fn the_filter_accepts_what_the_browse_view_would_list() {
        let all = MediaFilter { show_hidden: false, images: true, videos: true };
        assert!(all.accepts("a.png") && all.accepts("b.mp4"));
        assert!(!all.accepts("notes.txt"));
        assert!(!all.accepts(".hidden.png"));
        assert!(MediaFilter { show_hidden: true, ..all }.accepts(".hidden.png"));
        let pictures = MediaFilter { videos: false, ..all };
        assert!(pictures.accepts("a.png") && !pictures.accepts("b.mp4"));
        let videos = MediaFilter { images: false, ..all };
        assert!(!videos.accepts("a.png") && videos.accepts("b.mp4"));
    }

    #[test]
    fn next_walks_the_tree_in_depth_first_order() {
        let tree = example_tree();
        let children = lookup(&tree);
        let mut folder = Location::local("/home");
        let mut order = Vec::new();
        while let Some(next) = next_folder(&folder, &children) {
            order.push(next.clone());
            folder = next;
        }
        let expected: Vec<Location> = [
            "/home/user1",
            "/home/user1/Desktop",
            "/home/user1/Documents",
            "/home/user1/Downloads",
            "/home/user1/Music",
            "/home/user1/Pictures",
            "/home/user1/Videos",
            "/home/user2",
            "/home/user3",
        ]
        .iter()
        .map(Location::local)
        .collect();
        assert_eq!(order, expected);
    }

    #[test]
    fn previous_reverses_the_next_order() {
        let tree = example_tree();
        let children = lookup(&tree);
        assert_eq!(previous_folder(&Location::local("/home/user2"), &children), Some(Location::local("/home/user1/Videos")));
        assert_eq!(previous_folder(&Location::local("/home/user1/Desktop"), &children), Some(Location::local("/home/user1")));
        assert_eq!(previous_folder(&Location::local("/home/user1"), &children), Some(Location::local("/home")));
        assert_eq!(previous_folder(&Location::local("/"), &children), None);
        assert_eq!(next_folder(&Location::local("/home/user3"), &children), None);
    }
}

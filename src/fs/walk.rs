//! Next and previous folder, in the depth-first order of the folder tree: a folder's first subfolder comes after
//! it, and its last subfolder's deepest last descendant comes before it. Pure apart from `child_directories`, which
//! reads the disk; the traversal takes the child lookup as a parameter so it can be tested on a made-up tree.

use std::collections::HashSet;

use super::natural_cmp;
use crate::vfs::{blocking, Child, FileKind, Location};

/// How far below the folder a walk goes. A real tree is far shallower; the cap is what stops a tree that loops back
/// on itself (through a link a provider follows, say) or is absurdly deep from being walked for ever, and recursion
/// in `media_files` is iterative so the stack is not the limit either way.
const MAX_DEPTH: usize = 128;

/// The subfolders of `folder`, in the order the tree shows them. Hidden folders are left out unless `show_hidden`.
pub fn child_directories(folder: &Location, show_hidden: bool) -> Vec<Location> {
    let children = blocking::children(folder).unwrap_or_default();
    subdirectories(folder, &children, show_hidden)
}

/// The subfolders among one snapshot of `folder`'s children, in the order the tree shows them, hidden ones left
/// out unless `show_hidden`. Taking the snapshot once means the files and subfolders a walk sees in a folder are
/// the same moment's listing, however the folder changes while it is being read.
fn subdirectories(folder: &Location, children: &[Child], show_hidden: bool) -> Vec<Location> {
    let mut directories: Vec<(String, Location)> = children
        .iter()
        // A symbolic link is not followed, so a link back up the tree cannot make the walk endless.
        .filter(|child| child.kind == FileKind::Directory)
        .map(|child| (child.name.to_string_lossy().into_owned(), folder.join(&child.name)))
        .filter(|(name, _)| show_hidden || !name.starts_with('.'))
        .collect();
    directories.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
    directories.into_iter().map(|(_, location)| location).collect()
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
    // Descend to the deepest last descendant, but stop at the depth cap or where the descent comes back to a
    // folder already seen: a tree (or a provider) that loops cannot make this go on for ever.
    let mut seen: HashSet<Location> = HashSet::from([current.clone(), folder.clone()]);
    for _ in 0..MAX_DEPTH {
        let Some(last) = children(&folder).pop() else { break };
        if !seen.insert(last.clone()) {
            break;
        }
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
    // The same depth-first order the recursive walk gave: a folder's own files (in name order) first, then each
    // subfolder's files in turn. An explicit stack keeps a deep tree off the call stack, the visited set keeps a
    // folder reached twice (a loop, or a name listed twice) to one visit, and `MAX_DEPTH` bounds the descent.
    let mut found: Vec<Location> = Vec::new();
    let mut visited: HashSet<Location> = HashSet::from([folder.clone()]);
    let mut stack: Vec<(Location, usize)> = vec![(folder.clone(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        // One snapshot of the folder feeds both its files and its subfolders.
        let children = blocking::children(&dir).unwrap_or_default();
        let mut files: Vec<(String, Location)> = children
            .iter()
            .filter(|child| {
                let child = *child;
                let name = child.name.to_string_lossy();
                (show_hidden || !name.starts_with('.')) && is_media_name(&name) && is_file(&dir, child)
            })
            .map(|child| (child.name.to_string_lossy().into_owned(), dir.join(&child.name)))
            .collect();
        files.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
        found.extend(files.into_iter().map(|(_, location)| location));
        if depth >= MAX_DEPTH {
            continue;
        }
        // Reversed, so the first subfolder is on top of the stack and visited next.
        for subfolder in subdirectories(&dir, &children, show_hidden).into_iter().rev() {
            if visited.insert(subfolder.clone()) {
                stack.push((subfolder, depth + 1));
            }
        }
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
    let mut seen: HashSet<Location> = HashSet::from([current.clone()]);
    loop {
        folder = next_folder(&folder, children)?;
        // In a looping tree a folder could be stepped to twice; that is the end of the walk, not a new visit.
        if !seen.insert(folder.clone()) {
            return None;
        }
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
    let mut seen: HashSet<Location> = HashSet::from([current.clone()]);
    loop {
        folder = previous_folder(&folder, children)?;
        if !seen.insert(folder.clone()) {
            return None;
        }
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

    #[test]
    fn a_tree_that_loops_back_on_itself_does_not_descend_for_ever() {
        // `/x/y`'s last subfolder is `/x` again: the descent stops where it would revisit a folder.
        let root = Location::local("/");
        let x = Location::local("/x");
        let y = Location::local("/x/y");
        let current = Location::local("/current");
        let mut tree = HashMap::new();
        tree.insert(root, vec![x.clone(), current.clone()]);
        tree.insert(x.clone(), vec![y.clone()]);
        tree.insert(y, vec![x]);
        let children = lookup(&tree);
        assert_eq!(previous_folder(&current, &children), Some(Location::local("/x/y")));
        // Stepping for media over the same loop ends instead of going round it.
        assert_eq!(previous_media_folder(&current, &children, &|_| false), None);
        assert_eq!(next_media_folder(&current, &children, &|_| false), None);
    }

    #[test]
    fn the_descent_down_a_deep_tree_is_bounded() {
        // A chain of `MAX_DEPTH + 10` folders under the previous sibling: the descent stops at the cap.
        let root = Location::local("/");
        let start = Location::local("/start");
        let current = Location::local("/current");
        let mut tree = HashMap::new();
        tree.insert(root, vec![start.clone(), current.clone()]);
        let mut folder = start.clone();
        let mut deepest = start.clone();
        for _ in 0..(MAX_DEPTH + 10) {
            let next = folder.join("d");
            tree.insert(folder, vec![next.clone()]);
            folder = next;
            deepest = folder.clone();
        }
        let children = lookup(&tree);
        let stopped = previous_folder(&current, &children).expect("a folder before current");
        assert_eq!(stopped.ancestors().count(), deepest.ancestors().count() - 10, "stopped {MAX_DEPTH} descents down, short of the deepest folder");
    }
}

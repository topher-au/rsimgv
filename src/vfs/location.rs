//! Where a file or folder is. A `Location` is a URI in one spelling, so two names for the same place compare equal. A
//! local file is a `file:` URI and also keeps its path. A file inside a container (an archive, say) is written
//! `<scheme>:<container's location>!/<path inside>`, as in `zip:file:///home/u/a.zip!/ch1/p01.jpg`, and containers
//! nest. Every `!` that is part of a name is written `%21`, so the last `!/` always starts the innermost path.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The scheme of local files.
pub const LOCAL_SCHEME: &str = "file";

/// What separates a container's location from the path inside it.
const BOUNDARY: &str = "!/";

/// How many containers may nest inside one another in a URI. Archives nest a handful deep in practice; a URI
/// claiming more is refused rather than parsed by recursing without bound.
const MAX_CONTAINER_DEPTH: usize = 32;

#[derive(Clone)]
pub struct Location(Arc<Inner>);

struct Inner {
    uri: String,
    /// The path, for a local file.
    local: Option<PathBuf>,
}

impl Location {
    /// The location of the local file at `path`. Repeated and trailing separators are dropped, as comparing paths
    /// drops them.
    pub fn local(path: impl AsRef<Path>) -> Self {
        let path: PathBuf = path.as_ref().components().collect();
        let bytes = path.as_os_str().as_bytes();
        let mut uri = String::from("file:");
        if path.is_absolute() {
            uri.push_str("//");
        }
        for (index, segment) in bytes.split(|&byte| byte == b'/').enumerate() {
            if index > 0 {
                uri.push('/');
            }
            encode_into(&mut uri, segment);
        }
        Self(Arc::new(Inner { uri, local: Some(path) }))
    }

    fn remote(uri: String) -> Self {
        Self(Arc::new(Inner { uri, local: None }))
    }

    /// Reads what a person or a file may write for a location: an absolute path, a path starting with `~`, or a URI.
    /// `None` for anything else, a relative path included.
    pub fn parse(text: &str) -> Option<Self> {
        if text.starts_with('/') {
            return Some(Self::local(text));
        }
        if text == "~" || text.starts_with("~/") {
            let home = gtk::glib::home_dir();
            return Some(Self::local(home.join(text.trim_start_matches('~').trim_start_matches('/'))));
        }
        Self::from_uri(text)
    }

    /// The location that text written by `to_stored` names. Text that is no location at all is taken as a local path.
    pub fn from_stored(text: &str) -> Self {
        Self::parse(text).unwrap_or_else(|| Self::local(text))
    }

    /// The location a URI names, or `None` if it is not a URI that can name one.
    pub fn from_uri(text: &str) -> Option<Self> {
        // Container URIs nest (`zip:zip:file:///a.zip!/b.cbz!/x.jpg`): peel each layer off from the outside in,
        // remembering its scheme and the path inside it, parse the innermost location, then wrap the layers back
        // on in reverse. Iteratively, and no deeper than `MAX_CONTAINER_DEPTH`.
        let mut layers: Vec<(String, String)> = Vec::new();
        let mut current = text;
        let base = loop {
            let (scheme, rest) = split_scheme(current)?;
            if scheme == LOCAL_SCHEME {
                let path = match rest.strip_prefix("//") {
                    Some(rest) => {
                        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
                        rest.starts_with('/').then_some(rest)?
                    }
                    None => rest.starts_with('/').then_some(rest)?,
                };
                break Self::local(OsString::from_vec(decode(path)));
            }
            if let Some(rest) = rest.strip_prefix("//") {
                let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
                break Self::remote(format!("{scheme}://{authority}/{}", normalise(path)));
            }
            if let Some(boundary) = rest.rfind(BOUNDARY) {
                if layers.len() >= MAX_CONTAINER_DEPTH {
                    return None;
                }
                let inner = normalise(&rest[boundary + BOUNDARY.len()..]);
                layers.push((scheme, inner));
                current = &rest[..boundary];
                continue;
            }
            // A bare scheme, or one slash after it, is the root of what the scheme names.
            if rest.is_empty() || rest.starts_with('/') {
                break Self::remote(format!("{scheme}:///{}", normalise(rest)));
            }
            return None;
        };
        Some(layers.into_iter().rev().fold(base, |location, (scheme, inner)| {
            Self::remote(format!("{scheme}:{}{BOUNDARY}{inner}", location.uri()))
        }))
    }

    /// The root of the inside of the container at `outer`, as the provider of `scheme` sees it.
    pub fn container(scheme: &str, outer: &Location) -> Self {
        Self::remote(format!("{}:{}{BOUNDARY}", scheme.to_ascii_lowercase(), outer.uri()))
    }

    pub fn uri(&self) -> &str {
        &self.0.uri
    }

    pub fn scheme(&self) -> &str {
        self.0.uri.split_once(':').map_or(LOCAL_SCHEME, |(scheme, _)| scheme)
    }

    /// The path of a local file. `None` for anything else, even if it can be reached through some path.
    pub fn as_local_path(&self) -> Option<&Path> {
        self.0.local.as_deref()
    }

    pub fn is_local(&self) -> bool {
        self.0.local.is_some()
    }

    /// For a location inside a container: the container's own location, and the decoded path inside it, which is empty
    /// at the container's root.
    pub fn split_container(&self) -> Option<(Location, String)> {
        let (outer, inner) = self.container_parts()?;
        Some((Location::from_uri(outer)?, String::from_utf8_lossy(&decode(inner)).into_owned()))
    }

    fn container_parts(&self) -> Option<(&str, &str)> {
        if self.is_local() {
            return None;
        }
        let (_, rest) = self.0.uri.split_once(':')?;
        if rest.starts_with("//") {
            return None;
        }
        let boundary = rest.rfind(BOUNDARY)?;
        Some((&rest[..boundary], &rest[boundary + BOUNDARY.len()..]))
    }

    /// The part of a remote URI that is not its path, and the path without its leading slash.
    fn base_and_path(&self) -> (&str, &str) {
        let uri = self.uri();
        let path_start = match self.container_parts() {
            Some((_, inner)) => uri.len() - inner.len(),
            None => {
                let authority = uri.find("//").map_or(uri.len(), |at| at + 2);
                uri[authority..].find('/').map_or(uri.len(), |at| authority + at + 1)
            }
        };
        uri.split_at(path_start)
    }

    /// The folder this is in. The root of a container is in the folder the container is in, so going up from inside an
    /// archive leads out of it. `None` at the root of a filesystem.
    pub fn parent(&self) -> Option<Location> {
        if let Some(path) = self.as_local_path() {
            return path.parent().filter(|parent| !parent.as_os_str().is_empty()).map(Location::local);
        }
        let (base, path) = self.base_and_path();
        if path.is_empty() {
            return self.split_container()?.0.parent();
        }
        let parent = path.rfind('/').map_or("", |at| &path[..at]);
        Some(Self::remote(format!("{base}{parent}")))
    }

    /// The file called `name` in this folder.
    pub fn join(&self, name: impl AsRef<OsStr>) -> Location {
        let name = name.as_ref();
        if let Some(path) = self.as_local_path() {
            return Location::local(path.join(name));
        }
        let (base, path) = self.base_and_path();
        let mut uri = format!("{base}{path}");
        for segment in name.as_bytes().split(|&byte| byte == b'/').filter(|segment| !segment.is_empty()) {
            if !uri.ends_with('/') {
                uri.push('/');
            }
            encode_into(&mut uri, segment);
        }
        Self::remote(uri)
    }

    /// The last component, as the filesystem spells it. The root of a container goes by the container's name; the root
    /// of a filesystem has none.
    pub fn file_name(&self) -> Option<OsString> {
        if let Some(path) = self.as_local_path() {
            return path.file_name().map(OsStr::to_os_string);
        }
        let (_, path) = self.base_and_path();
        if path.is_empty() {
            return self.split_container()?.0.file_name();
        }
        let last = path.rsplit('/').next().unwrap_or(path);
        Some(OsString::from_vec(decode(last)))
    }

    /// What to call this: its file name, or all of it if it has none.
    pub fn name(&self) -> String {
        self.file_name().map_or_else(|| self.display(), |name| name.to_string_lossy().into_owned())
    }

    /// The file name's extension, in lower case.
    pub fn extension(&self) -> Option<String> {
        Path::new(&self.file_name()?).extension().map(|extension| extension.to_string_lossy().to_ascii_lowercase())
    }

    /// This and the folders it is in, innermost first.
    pub fn ancestors(&self) -> impl Iterator<Item = Location> {
        std::iter::successors(Some(self.clone()), Location::parent)
    }

    /// This and everything that holds it, innermost first: its folders, and for what is inside a container, the
    /// container's file and the folders that is in.
    pub fn enclosing(&self) -> impl Iterator<Item = Location> {
        std::iter::successors(Some(self.clone()), |at| match at.split_container() {
            Some((outer, inner)) if inner.is_empty() => Some(outer),
            _ => at.parent(),
        })
    }

    /// Whether this is `base`, or is under it. What is inside a container is under the container's file.
    pub fn starts_with(&self, base: &Location) -> bool {
        self.enclosing().any(|at| at == *base)
    }

    /// The location as people read it: a local file's path, a container's contents as though it were a folder, and
    /// otherwise the URI with its escapes undone.
    pub fn display(&self) -> String {
        if let Some(path) = self.as_local_path() {
            return path.to_string_lossy().into_owned();
        }
        if let Some((outer, inner)) = self.split_container() {
            return if inner.is_empty() { outer.display() } else { format!("{}/{inner}", outer.display()) };
        }
        String::from_utf8_lossy(&decode(self.uri())).into_owned()
    }

    /// The text that stands for this location in settings and other files, which `parse` reads back: a local file's
    /// path, as it has always been written, and a URI for anything else. A path that is not UTF-8 is written as a URI,
    /// so nothing of it is lost.
    pub fn to_stored(&self) -> String {
        match self.as_local_path().and_then(Path::to_str) {
            Some(path) => path.to_owned(),
            None => self.uri().to_owned(),
        }
    }

    /// Bytes that stand for this location as a key: a local path's own bytes, and otherwise the URI's.
    pub fn key_bytes(&self) -> &[u8] {
        match self.as_local_path() {
            Some(path) => path.as_os_str().as_bytes(),
            None => self.uri().as_bytes(),
        }
    }

    /// The location that `key_bytes` gave `bytes` for.
    pub fn from_key_bytes(bytes: &[u8]) -> Location {
        if bytes.first() != Some(&b'/') {
            if let Some(location) = std::str::from_utf8(bytes).ok().and_then(Location::from_uri) {
                return location;
            }
        }
        Location::local(OsStr::from_bytes(bytes))
    }
}

/// The scheme of `text` in lower case, and what follows its colon.
fn split_scheme(text: &str) -> Option<(String, &str)> {
    let (scheme, rest) = text.split_once(':')?;
    let mut bytes = scheme.bytes();
    let valid = bytes.next().is_some_and(|first| first.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'));
    valid.then(|| (scheme.to_ascii_lowercase(), rest))
}

/// A path with each segment written in the one spelling, without empty segments or `.`, and with `..` applied.
fn normalise(path: &str) -> String {
    let mut segments: Vec<String> = Vec::new();
    for segment in path.split('/') {
        let bytes = decode(segment);
        match bytes.as_slice() {
            b"" | b"." => {}
            b".." => {
                segments.pop();
            }
            _ => {
                let mut encoded = String::new();
                encode_into(&mut encoded, &bytes);
                segments.push(encoded);
            }
        }
    }
    segments.join("/")
}

/// Appends one path segment to `uri`, escaping every byte a URI path cannot hold as it is, and `!`, which separates a
/// container from its contents.
fn encode_into(uri: &mut String, segment: &[u8]) {
    for &byte in segment {
        if byte.is_ascii_alphanumeric() || b"-._~$&'()*+,;=:@".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
}

/// `text` with its `%XX` escapes undone. A `%` that does not start an escape stays.
fn decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let hex = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    decoded
}

impl PartialEq for Location {
    fn eq(&self, other: &Self) -> bool {
        self.0.uri == other.0.uri
    }
}

impl Eq for Location {}

/// Tests compare locations with the local paths they made.
#[cfg(test)]
impl PartialEq<PathBuf> for Location {
    fn eq(&self, other: &PathBuf) -> bool {
        *self == Location::local(other)
    }
}

#[cfg(test)]
impl PartialEq<Location> for PathBuf {
    fn eq(&self, other: &Location) -> bool {
        other == self
    }
}

impl Hash for Location {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.uri.hash(state);
    }
}

impl PartialOrd for Location {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Local files are ordered as their paths are, and come before everything else.
impl Ord for Location {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.as_local_path(), other.as_local_path()) {
            (Some(a), Some(b)) => a.cmp(b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => self.uri().cmp(other.uri()),
        }
    }
}

/// An empty local path, for values that are filled in later.
impl Default for Location {
    fn default() -> Self {
        Location::local("")
    }
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Location({})", self.uri())
    }
}

impl From<PathBuf> for Location {
    fn from(path: PathBuf) -> Self {
        Location::local(path)
    }
}

impl From<&Path> for Location {
    fn from(path: &Path) -> Self {
        Location::local(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(text: &str) -> Location {
        Location::from_uri(text).unwrap_or_else(|| panic!("{text} is a location"))
    }

    #[test]
    fn a_path_and_its_file_uri_are_the_same_location() {
        let path = Location::local("/home/u/My Photos/a!b%.jpg");
        assert_eq!(path.uri(), "file:///home/u/My%20Photos/a%21b%25.jpg");
        assert_eq!(uri(path.uri()), path);
        assert_eq!(uri("file://localhost/home/u/My%20Photos/a!b%25.jpg"), path);
        assert_eq!(Location::parse("/home/u//My Photos/a!b%.jpg/"), Some(path.clone()));
        assert_eq!(path.as_local_path(), Some(Path::new("/home/u/My Photos/a!b%.jpg")));
        assert_eq!(path.display(), "/home/u/My Photos/a!b%.jpg");
    }

    #[test]
    fn a_path_that_is_not_utf8_survives_being_stored() {
        let path = Location::local(OsStr::from_bytes(b"/tmp/\xff.png"));
        assert_eq!(Location::parse(&path.to_stored()), Some(path.clone()));
        assert_eq!(Location::from_key_bytes(path.key_bytes()), path);
    }

    #[test]
    fn text_that_is_no_location_is_refused() {
        for text in ["", "photos/a.jpg", "file://elsewhere/a", "C:thing", "1ab://x"] {
            assert_eq!(Location::parse(text), None, "{text}");
        }
    }

    #[test]
    fn remote_uris_are_spelt_one_way() {
        assert_eq!(uri("SFTP://host/a//b/./c/../d d/"), uri("sftp://host/a/b/d%20d"));
        assert_eq!(uri("sftp://host"), uri("sftp://host/"));
        assert_eq!(uri("trash:"), uri("trash:///"));
        assert_eq!(uri("sftp://host/a%20b").display(), "sftp://host/a b");
    }

    #[test]
    fn parents_and_children_of_remote_locations() {
        let file = uri("sftp://user@host/a/b.jpg");
        let folder = uri("sftp://user@host/a");
        let root = uri("sftp://user@host/");
        assert_eq!(file.parent(), Some(folder.clone()));
        assert_eq!(folder.parent(), Some(root.clone()));
        assert_eq!(root.parent(), None);
        assert_eq!(folder.join("b.jpg"), file);
        assert_eq!(root.join("a"), folder);
        assert_eq!(file.name(), "b.jpg");
        assert_eq!(file.extension().as_deref(), Some("jpg"));
        assert_eq!(root.file_name(), None);
        assert!(file.starts_with(&root) && file.starts_with(&file) && !folder.starts_with(&file));
    }

    #[test]
    fn a_container_is_gone_into_and_out_of_like_a_folder() {
        let archive = Location::local("/home/u/a.zip");
        let root = Location::container("zip", &archive);
        let page = root.join("ch1").join("p 01!.jpg");
        assert_eq!(page.uri(), "zip:file:///home/u/a.zip!/ch1/p%2001%21.jpg");
        assert_eq!(uri(page.uri()), page);
        assert_eq!(page.split_container(), Some((archive.clone(), "ch1/p 01!.jpg".to_owned())));
        assert_eq!(page.parent(), Some(root.join("ch1")));
        assert_eq!(root.join("ch1").parent(), Some(root.clone()));
        assert_eq!(root.parent(), Some(Location::local("/home/u")));
        assert_eq!(root.name(), "a.zip");
        assert_eq!(root.display(), "/home/u/a.zip");
        assert_eq!(page.display(), "/home/u/a.zip/ch1/p 01!.jpg");
        assert!(page.starts_with(&archive) && page.starts_with(&root));
        assert_eq!(page.as_local_path(), None);
    }

    #[test]
    fn containers_nest() {
        let outer = Location::container("zip", &Location::local("/a.zip"));
        let inner = Location::container("zip", &outer.join("b.cbz"));
        let file = inner.join("x.jpg");
        assert_eq!(file.uri(), "zip:zip:file:///a.zip!/b.cbz!/x.jpg");
        assert_eq!(uri(file.uri()), file);
        assert_eq!(file.split_container(), Some((outer.join("b.cbz"), "x.jpg".to_owned())));
        assert_eq!(inner.parent(), Some(outer.clone()));
        assert_eq!(file.display(), "/a.zip/b.cbz/x.jpg");
        let chain: Vec<String> = file.ancestors().map(|at| at.name()).collect();
        assert_eq!(chain, ["x.jpg", "b.cbz", "a.zip", "/"]);
        assert!(file.starts_with(&Location::local("/a.zip")));
    }

    #[test]
    fn containers_nested_past_the_cap_are_refused() {
        let nest = |depth: usize| {
            let mut text = "file:///a.zip".to_owned();
            for _ in 0..depth {
                text = format!("zip:{text}!/x");
            }
            text
        };
        assert_eq!(uri(&nest(MAX_CONTAINER_DEPTH)).uri(), nest(MAX_CONTAINER_DEPTH), "nesting up to the cap parses");
        assert_eq!(Location::from_uri(&nest(MAX_CONTAINER_DEPTH + 1)), None, "past the cap is refused, not recursed into");
        assert_eq!(Location::from_uri(&nest(4 * MAX_CONTAINER_DEPTH)), None);
    }

    #[test]
    fn stored_text_and_key_bytes_read_back() {
        for location in [Location::local("/a/b"), uri("sftp://h/a b"), Location::container("zip", &Location::local("/a.zip"))] {
            assert_eq!(Location::parse(&location.to_stored()), Some(location.clone()));
            assert_eq!(Location::from_key_bytes(location.key_bytes()), location);
        }
    }
}

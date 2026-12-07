//! Where a screenshot of the viewer is saved, and what it is called, from the `screenshot` settings.

use std::path::{Path, PathBuf};

use gtk::glib;

use crate::overlay::template::Template;

/// What the file name template falls back to when it makes no name.
const FALLBACK_NAME: &str = "screenshot";

/// The name, without the extension, that `template` makes for a screenshot of the item called `name` taken at `now`.
///
/// The properties are `name`, `date` (`2026-12-07`), `time` (`14-05-09`) and `timestamp` (both, `2026-12-07_14-05-09`).
/// A `/` in the result is replaced, as it would make a folder.
pub fn file_stem(template: &str, name: &str, now: &glib::DateTime) -> String {
    let format = |pattern: &str| now.format(pattern).ok().map(|text| text.to_string());
    let rendered = Template::parse(template).render(&|property| match property {
        "name" => Some(name.to_owned()),
        "date" => format("%Y-%m-%d"),
        "time" => format("%H-%M-%S"),
        "timestamp" => format("%Y-%m-%d_%H-%M-%S"),
        _ => None,
    });
    let stem = rendered.replace('/', "_");
    let stem = stem.trim();
    if stem.is_empty() { FALLBACK_NAME.to_owned() } else { stem.to_owned() }
}

/// The folder screenshots go in: `directory` with a leading `~` as the home folder, or the Pictures folder while it is
/// empty.
pub fn folder(directory: &str) -> PathBuf {
    let directory = directory.trim();
    if directory.is_empty() {
        return glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(glib::home_dir);
    }
    match directory.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => glib::home_dir().join(rest.trim_start_matches('/')),
        _ => PathBuf::from(directory),
    }
}

/// `folder/stem.png`, or `folder/stem-2.png`, `-3` and so on when that file is already there.
pub fn free_path(folder: &Path, stem: &str) -> PathBuf {
    let first = folder.join(format!("{stem}.png"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| folder.join(format!("{stem}-{n}.png"))).find(|path| !path.exists()).expect("an unused number")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moment() -> glib::DateTime {
        glib::DateTime::from_local(2026, 12, 7, 14, 5, 9.0).expect("a valid time")
    }

    #[test]
    fn template_properties_are_filled_in() {
        assert_eq!(file_stem("${name}_${date}_${time}", "cat", &moment()), "cat_2026-12-07_14-05-09");
        assert_eq!(file_stem("shot ${timestamp}", "cat", &moment()), "shot 2026-12-07_14-05-09");
    }

    #[test]
    fn slashes_are_replaced_and_an_empty_name_falls_back() {
        assert_eq!(file_stem("a/${name}", "b/c", &moment()), "a_b_c");
        assert_eq!(file_stem("${nothing}", "cat", &moment()), "screenshot");
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let dir = std::env::temp_dir().join(format!("rsimgv-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_path(&dir, "x"), dir.join("x.png"));
        std::fs::write(dir.join("x.png"), b"").unwrap();
        assert_eq!(free_path(&dir, "x"), dir.join("x-2.png"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

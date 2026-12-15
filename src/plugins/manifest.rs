//! Plugin manifests: the YAML file that describes a plugin and what it contributes.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The API version this build understands.
pub const API_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    #[default]
    Native,
    Python,
}

impl Runtime {
    pub fn name(self) -> &'static str {
        match self {
            Runtime::Native => "native",
            Runtime::Python => "python",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Startup {
    #[default]
    OnDemand,
    Always,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Manifest {
    pub api: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub runtime: Runtime,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub library: Option<String>,
    #[serde(default)]
    pub startup: Startup,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub contributes: Contributions,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Contributions {
    #[serde(default)]
    pub actions: Vec<ActionContribution>,
    #[serde(default)]
    pub menus: Vec<MenuContribution>,
    #[serde(default)]
    pub panels: Vec<PanelContribution>,
    #[serde(default)]
    pub settings: Vec<SettingContribution>,
    #[serde(default)]
    pub filesystems: Vec<FilesystemContribution>,
}

/// A URI scheme the plugin serves files under.
#[derive(Clone, Debug, Deserialize)]
pub struct FilesystemContribution {
    pub scheme: String,
    pub label: String,
    /// The files that open as folders of this scheme.
    #[serde(default)]
    pub containers: Option<ContainerContribution>,
    /// Places listed in the sidebar to start browsing from.
    #[serde(default)]
    pub mounts: Vec<MountContribution>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ContainerContribution {
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default, rename = "content-types")]
    pub content_types: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MountContribution {
    pub label: String,
    pub root: String,
    /// A themed icon's name.
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ActionContribution {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default)]
    pub default_keys: Vec<String>,
}

fn default_scope() -> String {
    "global".to_owned()
}

#[derive(Clone, Debug, Deserialize)]
pub struct MenuContribution {
    #[serde(default = "default_menu")]
    pub menu: String,
    pub label: String,
    pub action: String,
}

fn default_menu() -> String {
    "main".to_owned()
}

#[derive(Clone, Debug, Deserialize)]
pub struct PanelContribution {
    pub id: String,
    pub slot: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub position: String,
}

/// A setting a plugin exposes in the Plugins preferences page. The value is kept in the plugin's own
/// `config.json`, so a plugin can read it with the same format it would use on its own. A `button` setting has no
/// value: its row carries a button that runs the plugin action `action` names, labelled `button_label` (or "Run").
#[derive(Clone, Debug, Deserialize)]
pub struct SettingContribution {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_setting_kind")]
    pub kind: String,
    #[serde(default)]
    pub default: serde_json::Value,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    /// For a `button` setting: the id of one of this plugin's actions, which the button runs.
    #[serde(default)]
    pub action: Option<String>,
    /// For a `button` setting: what its button says.
    #[serde(default)]
    pub button_label: Option<String>,
}

fn default_setting_kind() -> String {
    "string".to_owned()
}

impl Manifest {
    /// Reads and validates the manifest at `path`. `dir` is the plugin directory.
    pub fn load(path: &Path, dir: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        let mut manifest: Self = serde_yaml_ng::from_str(&text)
            .map_err(|err| format!("{} is not valid: {err}", path.display()))?;
        manifest.validate(dir)?;
        Ok(manifest)
    }

    pub fn validate(&mut self, dir: &Path) -> Result<(), String> {
        if self.api != API_VERSION {
            return Err(format!("plugin API {} is not supported (this build expects {API_VERSION})", self.api));
        }
        if !valid_id(&self.id) {
            return Err(format!(
                "the plugin id {:?} must contain only lowercase letters, digits and hyphens, and not start or end with a hyphen",
                self.id
            ));
        }
        if self.name.trim().is_empty() {
            return Err("the plugin has no name".to_owned());
        }
        let mut action_ids = std::collections::HashSet::new();
        for action in &mut self.contributes.actions {
            if !valid_id(&action.id) {
                return Err(format!("the action id {:?} is not valid", action.id));
            }
            if !action_ids.insert(action.id.clone()) {
                return Err(format!("the action id {:?} is repeated", action.id));
            }
            if action.label.trim().is_empty() {
                return Err(format!("the action {:?} has no label", action.id));
            }
            if crate::keybindings::actions::Scope::from_id(&action.scope).is_none() {
                return Err(format!("the action {:?} names an unknown scope {:?}", action.id, action.scope));
            }
            // Default keys are stored in the canonical chord form the binding table consumes
            // (`Ctrl+P`-style spellings resolve to `ctrl+p`); an unparseable chord is refused.
            let mut canonical_keys = Vec::new();
            for chord in &action.default_keys {
                let Some(chord) = crate::keybindings::chord::canonical(chord) else {
                    return Err(format!("the action {:?} has an invalid default key {:?}", action.id, chord));
                };
                if !canonical_keys.contains(&chord) {
                    canonical_keys.push(chord);
                }
            }
            action.default_keys = canonical_keys;
        }
        for menu in &self.contributes.menus {
            if !matches!(menu.menu.as_str(), "main" | "item-context") {
                return Err(format!("the menu {:?} is not known", menu.menu));
            }
            if !self.contributes.actions.iter().any(|action| action.id == menu.action) {
                return Err(format!("the menu item {:?} names no action of this plugin", menu.label));
            }
        }
        for panel in &self.contributes.panels {
            if !matches!(panel.slot.as_str(), "sidebar.bottom" | "browse.sidebar" | "browse.header" | "viewer.overlay" | "preferences.plugins") {
                return Err(format!("the panel slot {:?} is not known", panel.slot));
            }
            if !panel.position.is_empty()
                && !matches!(panel.position.as_str(), "top-left" | "top-right" | "bottom-left" | "bottom-right")
            {
                return Err(format!("the panel position {:?} is not known", panel.position));
            }
        }
        let mut keys = std::collections::HashSet::new();
        for setting in &self.contributes.settings {
            if setting.key.trim().is_empty() || !keys.insert(setting.key.clone()) {
                return Err(format!("the setting key {:?} is empty or repeated", setting.key));
            }
            if !matches!(setting.kind.as_str(), "string" | "text" | "int" | "bool" | "choice" | "button") {
                return Err(format!("the setting {:?} has an unknown kind {:?}", setting.key, setting.kind));
            }
            if setting.kind == "button" {
                let action = setting.action.as_deref().filter(|action| !action.is_empty());
                if !action.is_some_and(|action| self.contributes.actions.iter().any(|candidate| candidate.id == action)) {
                    return Err(format!(
                        "the button setting {:?} must name an action of this plugin",
                        setting.key
                    ));
                }
            } else if setting.action.is_some() {
                return Err(format!("the setting {:?} names an action but is not a button", setting.key));
            }
            if setting.kind == "choice" {
                if setting.choices.is_empty() {
                    return Err(format!("the choice setting {:?} has no choices", setting.key));
                }
                let default = setting.default.as_str().unwrap_or_default();
                if !setting.choices.iter().any(|choice| choice == default) {
                    return Err(format!("the setting {:?} has a default outside its choices", setting.key));
                }
            }
            if setting.kind == "int" && !setting.default.is_null() && !setting.default.is_i64() {
                return Err(format!("the setting {:?} needs an integer default", setting.key));
            }
            if setting.kind == "bool" && !setting.default.is_null() && !setting.default.is_boolean() {
                return Err(format!("the setting {:?} needs a true or false default", setting.key));
            }
        }
        self.validate_filesystems()?;
        match self.runtime {
            Runtime::Python => {
                let entry = self.entry.clone().ok_or_else(|| "a Python plugin needs an entry file".to_owned())?;
                let normalized = canonical_entry(&entry)?;
                self.entry = Some(normalized.to_string_lossy().into_owned());
                let path = dir.join(&normalized);
                if !path.is_file() {
                    return Err(format!("the entry file {} does not exist", path.display()));
                }
                // A symlinked entry must not lead outside the plugin directory.
                if let (Ok(base), Ok(target)) = (dir.canonicalize(), path.canonicalize()) {
                    if !target.starts_with(&base) {
                        return Err(format!("the entry file {} is outside the plugin directory", path.display()));
                    }
                }
            }
            Runtime::Native => {
                if self.library.as_deref().is_none_or(str::is_empty) {
                    return Err("a native plugin needs a library".to_owned());
                }
            }
        }
        Ok(())
    }

    fn validate_filesystems(&self) -> Result<(), String> {
        let taken = crate::vfs::built_in_schemes();
        let mut schemes = std::collections::HashSet::new();
        for filesystem in &self.contributes.filesystems {
            let scheme = filesystem.scheme.as_str();
            // One letter would read as a drive, and a URI's scheme starts with a letter.
            let valid = scheme.len() > 1
                && scheme.starts_with(|c: char| c.is_ascii_lowercase())
                && scheme.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'));
            if !valid {
                return Err(format!("the filesystem scheme {scheme:?} is not valid"));
            }
            if taken.iter().any(|taken| taken == scheme) {
                return Err(format!("the filesystem scheme {scheme:?} is already the app's or the system's"));
            }
            if !schemes.insert(scheme) {
                return Err(format!("the filesystem scheme {scheme:?} is repeated"));
            }
            if filesystem.label.trim().is_empty() {
                return Err(format!("the filesystem {scheme:?} has no label"));
            }
            if let Some(containers) = &filesystem.containers {
                if containers.extensions.iter().any(|e| e.is_empty() || e.contains('.') || e.to_ascii_lowercase() != *e) {
                    return Err(format!(
                        "the container extensions of {scheme:?} must be in lower case and without dots"
                    ));
                }
            }
            for mount in &filesystem.mounts {
                let root = crate::vfs::Location::from_uri(&mount.root);
                if mount.label.trim().is_empty() || !root.is_some_and(|root| root.scheme() == scheme) {
                    return Err(format!("the mount {:?} needs a label and a {scheme}: location", mount.root));
                }
            }
        }
        if !self.contributes.filesystems.is_empty() && self.runtime != Runtime::Python {
            return Err("only a Python plugin can provide filesystems".to_owned());
        }
        Ok(())
    }

    /// The full action name the keybindings and IPC use.
    pub fn action_name(&self, action: &str) -> String {
        format!("plugin.{}.{}", self.id, action)
    }

    pub fn entry_path(&self, dir: &Path) -> PathBuf {
        dir.join(self.entry.as_deref().unwrap_or_default())
    }
}

/// The entry path with `.` components dropped, refused if it is absolute or climbs out of the plugin
/// directory (`..`, a root or a prefix). The normalised form is stored back on the manifest.
fn canonical_entry(entry: &str) -> Result<PathBuf, String> {
    let path = Path::new(entry);
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part.to_owned()),
            std::path::Component::CurDir => {}
            _ => return Err(format!("the entry file {entry:?} must stay inside the plugin directory")),
        }
    }
    if parts.is_empty() {
        return Err("a Python plugin needs an entry file".to_owned());
    }
    Ok(parts.iter().collect())
}

/// The schemes `manifest` serves that are already in `taken`, if any: filesystem schemes are unique across
/// every plugin (and the app's built-ins, which `validate_filesystems` checks), decided by the manager at
/// discovery and at reload.
pub(crate) fn scheme_collision<'a>(taken: &std::collections::HashSet<String>, manifest: &'a Manifest) -> Option<&'a str> {
    manifest
        .contributes
        .filesystems
        .iter()
        .map(|filesystem| filesystem.scheme.as_str())
        .find(|scheme| taken.contains(*scheme))
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a manifest contributing `filesystems` is refused for, if it is.
    fn refused(filesystems: &str) -> Option<String> {
        let text = format!(
            "api: 1\nid: test.files\nname: Files\nruntime: python\nentry: Cargo.toml\ncontributes:\n  filesystems:\n{filesystems}"
        );
        let mut manifest: Manifest = serde_yaml_ng::from_str(&text).unwrap();
        manifest.validate(Path::new(env!("CARGO_MANIFEST_DIR"))).err()
    }

    fn manifest(text: &str) -> Manifest {
        serde_yaml_ng::from_str(text).unwrap()
    }

    #[test]
    fn duplicate_action_ids_are_rejected() {
        let mut manifest = manifest(
            "api: 1\nid: test.actions\nname: Actions\nruntime: python\nentry: Cargo.toml\ncontributes:\n  actions:\n    - id: run\n      label: Run\n    - id: run\n      label: Run again\n",
        );
        let error = manifest.validate(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap_err();
        assert!(error.contains("repeated"), "{error}");
    }

    #[test]
    fn default_keys_are_canonicalised_and_invalid_ones_rejected() {
        let mut manifest = manifest(
            "api: 1\nid: test.keys\nname: Keys\nruntime: python\nentry: Cargo.toml\ncontributes:\n  actions:\n    - id: run\n      label: Run\n      default_keys: ['Ctrl+P', 'shift+Ctrl+p', 'hyper+q']\n",
        );
        let error = manifest.validate(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap_err();
        assert!(error.contains("invalid default key"), "{error}");

        let mut manifest = manifest(
            "api: 1\nid: test.keys\nname: Keys\nruntime: python\nentry: Cargo.toml\ncontributes:\n  actions:\n    - id: run\n      label: Run\n      default_keys: ['Ctrl+P', 'ctrl+p']\n",
        );
        manifest.validate(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(manifest.contributes.actions[0].default_keys, ["ctrl+p"]);
    }

    #[test]
    fn an_entry_must_stay_inside_the_plugin_directory() {
        for entry in ["../outside.py", "/etc/passwd", "sub/../../outside.py", "./../outside.py"] {
            let mut manifest = manifest(&format!(
                "api: 1\nid: test.entry\nname: Entry\nruntime: python\nentry: {entry}\n"
            ));
            let error = manifest.validate(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap_err();
            assert!(error.contains("inside the plugin directory"), "{entry}: {error}");
        }
        let mut manifest = manifest("api: 1\nid: test.entry\nname: Entry\nruntime: python\nentry: ./Cargo.toml\n");
        manifest.validate(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(manifest.entry.as_deref(), Some("Cargo.toml"));
    }

    #[test]
    fn filesystem_scheme_collisions_across_plugins_are_found() {
        let taken: std::collections::HashSet<String> = ["zip2".to_owned(), "other".to_owned()].into_iter().collect();
        let clashing = manifest(
            "api: 1\nid: test.files\nname: Files\nruntime: python\nentry: Cargo.toml\ncontributes:\n  filesystems:\n    - scheme: zip2\n      label: Archives\n",
        );
        assert_eq!(scheme_collision(&taken, &clashing), Some("zip2"));
        let fine = manifest(
            "api: 1\nid: test.files\nname: Files\nruntime: python\nentry: Cargo.toml\ncontributes:\n  filesystems:\n    - scheme: fresh\n      label: Fresh\n",
        );
        assert_eq!(scheme_collision(&taken, &fine), None);
    }

    #[test]
    fn filesystems_are_checked() {
        let archive = "    - scheme: zip2\n      label: Archives\n      containers:\n        extensions: [zip]\n        content-types: [application/zip]\n      mounts:\n        - label: Root\n          root: 'zip2:///'\n";
        assert_eq!(refused(archive), None);
        for (wrong, why) in [
            ("    - scheme: file\n      label: L\n", "already"),
            ("    - scheme: Zip\n      label: L\n", "not valid"),
            ("    - scheme: z\n      label: L\n", "not valid"),
            ("    - scheme: ab\n      label: ''\n", "no label"),
            ("    - scheme: ab\n      label: L\n    - scheme: ab\n      label: L\n", "repeated"),
            ("    - scheme: ab\n      label: L\n      containers:\n        extensions: ['.zip']\n", "extensions"),
            ("    - scheme: ab\n      label: L\n      mounts:\n        - label: M\n          root: 'cd:///'\n", "mount"),
        ] {
            let error = refused(wrong).unwrap_or_else(|| panic!("{wrong} is accepted"));
            assert!(error.contains(why), "{error}");
        }
    }
}

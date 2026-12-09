//! The scripts listed on the Scripts page: a name, a command, and whether to wait for it to finish. A command is run
//! by the shell. Parameters such as `%file%` in it stand for the item it is run on: the path, and what is known of the
//! item. Each is also an environment variable, `RSIMGV_FILE` and so on.

use crate::settings::Settings;

use std::path::Path;
use std::process::{Child, Command};

/// What `%file%` in a command becomes: the shell's first argument, which is the item's path.
const FILE_ARGUMENT: &str = "\"$1\"";

/// The parameters a command can use, as `%name%`, with what each stands for. An item that has no value for one, such
/// as a picture's `%duration%`, gives it an empty one. A parameter is passed as an argument or an environment variable
/// and never pasted into the command line, so a value with spaces or quotes in it is safe.
pub const PARAMETERS: &[(&str, &str)] = &[
    ("file", "The path of the item"),
    ("dir", "The folder the item is in"),
    ("name", "The file name of the item"),
    ("stem", "The file name without its extension"),
    ("rating", "The rating from 1 to 100, or nothing if it has none"),
    ("favourite", "1 if the item is a favourite, otherwise 0"),
    ("views", "How many times the item has been viewed"),
    ("watched", "Seconds spent watching the item"),
    ("position", "Where a video shown in the viewer is, in seconds"),
    ("duration", "How long a video shown in the viewer is, in seconds"),
    ("speed", "The speed a video shown in the viewer plays at, 1 being normal"),
    ("width", "The width in pixels of the item shown in the viewer"),
    ("height", "The height in pixels of the item shown in the viewer"),
];

/// The environment variable that holds the parameter `name`.
fn variable(name: &str) -> String {
    format!("RSIMGV_{}", name.to_uppercase())
}

/// One script: what it is called, the command it runs, and whether to wait for it to finish.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    pub name: String,
    pub command: String,
    pub wait: bool,
}

impl Script {
    /// The entry this script takes in the `scripts` setting, a JSON object.
    pub fn to_setting(&self) -> String {
        serde_json::json!({ "name": self.name, "command": self.command, "wait": self.wait }).to_string()
    }

    /// The script an entry of the `scripts` setting holds, or `None` if the entry is not one.
    pub fn from_setting(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        Some(Self {
            name: value.get("name")?.as_str()?.to_owned(),
            command: value.get("command")?.as_str()?.to_owned(),
            wait: value.get("wait")?.as_bool()?,
        })
    }

    /// Whether the command is run on an item, rather than on nothing: it uses a parameter, or reads one of the
    /// environment variables.
    pub fn uses_file(&self) -> bool {
        self.command.contains("RSIMGV_") || PARAMETERS.iter().any(|(name, _)| self.command.contains(&format!("%{name}%")))
    }

    /// The command as the shell runs it. A parameter is not pasted into it but passed as an argument or a variable,
    /// so a value with spaces, quotes or other characters the shell treats specially is still one word.
    fn program(&self) -> String {
        let mut program = self.command.clone();
        for (name, _) in PARAMETERS {
            let reference = if *name == "file" { FILE_ARGUMENT.to_owned() } else { format!("\"${}\"", variable(name)) };
            program = program.replace(&format!("%{name}%"), &reference);
        }
        program
    }

    /// Starts the script on `file`, if it uses one, without waiting for it. `values` are the parameters that are not
    /// found in the path, as the item's rating is; the path's own are worked out here. Each is a variable in the
    /// script's environment.
    pub fn spawn(&self, file: Option<&Path>, values: &[(&str, String)]) -> std::io::Result<Child> {
        let mut command = Command::new("sh");
        command.arg("-c").arg(self.program()).arg("sh");
        if let Some(file) = file {
            command.arg(file);
            let text = |part: Option<&std::ffi::OsStr>| part.map(|part| part.to_string_lossy().into_owned()).unwrap_or_default();
            command.env(variable("file"), file);
            command.env(variable("dir"), text(file.parent().map(Path::as_os_str)));
            command.env(variable("name"), text(file.file_name()));
            command.env(variable("stem"), text(file.file_stem()));
            for (name, value) in values {
                command.env(variable(name), value);
            }
        }
        command.spawn()
    }
}

/// The parameters in `command`, written as `%name%`, that are not ones, such as a misspelt `%flie%`. Each is given once.
pub fn unknown_parameters(command: &str) -> Vec<String> {
    let mut unknown: Vec<String> = Vec::new();
    let mut rest = command;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else { break };
        let name = &after[..end];
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase()) {
            if !PARAMETERS.iter().any(|(known, _)| *known == name) && !unknown.iter().any(|seen| seen == name) {
                unknown.push(name.to_owned());
            }
            rest = &after[end + 1..];
        } else {
            // Not a parameter, so the second percent sign may begin one.
            rest = after;
        }
    }
    unknown
}

/// The scripts in the `scripts` setting, in order. Entries that are not scripts are skipped.
pub fn read_scripts(settings: &Settings) -> Vec<Script> {
    settings.strv("scripts.list").iter().filter_map(|text| Script::from_setting(text)).collect()
}

/// Saves `scripts` as the `scripts` setting.
pub fn write_scripts(settings: &Settings, scripts: &[Script]) {
    let entries: Vec<String> = scripts.iter().map(Script::to_setting).collect();
    let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
    let _ = settings.set_strv("scripts.list", entries.as_slice());
}

/// The script called `name`, the first if several share it.
pub fn find_script(settings: &Settings, name: &str) -> Option<Script> {
    read_scripts(settings).into_iter().find(|script| script.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_survives_a_round_trip_through_the_setting() {
        let script = Script { name: "Open in GIMP".into(), command: "gimp %file%".into(), wait: true };
        assert_eq!(Script::from_setting(&script.to_setting()), Some(script));
    }

    #[test]
    fn entries_that_are_not_scripts_are_skipped() {
        assert_eq!(Script::from_setting("not json"), None);
        assert_eq!(Script::from_setting(r#"{"name": "x"}"#), None);
    }

    #[test]
    fn the_path_is_an_argument_and_not_part_of_the_command() {
        let script = Script { name: "Edit".into(), command: "gimp %file% && echo %file%".into(), wait: false };
        assert!(script.uses_file());
        assert_eq!(script.program(), "gimp \"$1\" && echo \"$1\"");
        assert!(!Script { command: "notify-send done".into(), ..Script::default() }.uses_file());
    }

    #[test]
    fn every_parameter_is_passed_as_a_word_of_its_own() {
        let script = Script { name: "Show".into(), command: "echo %dir% %name% %rating%".into(), wait: false };
        assert!(script.uses_file());
        assert_eq!(script.program(), "echo \"$RSIMGV_DIR\" \"$RSIMGV_NAME\" \"$RSIMGV_RATING\"");
        assert!(Script { command: "echo $RSIMGV_FILE".into(), ..Script::default() }.uses_file());
    }

    #[test]
    fn misspelt_parameters_are_found() {
        assert_eq!(unknown_parameters("echo %file% %flie% %flie% 100%"), vec!["flie".to_owned()]);
        assert!(unknown_parameters("date +%Y-%m-%d %file%").is_empty());
    }

    #[test]
    fn the_item_reaches_the_script_as_variables_too() {
        let directory = std::env::temp_dir().join(format!("rsimgv-script-env-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("holiday photo.tar.png");
        let output = directory.join("out");
        let command = format!("printf '%s|%s|%s|%s' %dir% %name% %stem% %rating% > '{}'", output.display());
        let script = Script { name: "Env".into(), command, wait: true };
        script.spawn(Some(&file), &[("rating", "80".to_owned())]).unwrap().wait().unwrap();
        let expected = format!("{}|holiday photo.tar.png|holiday photo.tar|80", directory.display());
        assert_eq!(std::fs::read_to_string(&output).unwrap(), expected);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_path_the_shell_would_split_reaches_the_script_whole() {
        let directory = std::env::temp_dir().join(format!("rsimgv-scripts-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("a b; $(echo x).png");
        let output = directory.join("out");
        let script = Script { name: "Copy".into(), command: format!("printf '%s' %file% > '{}'", output.display()), wait: true };
        script.spawn(Some(&file), &[]).unwrap().wait().unwrap();
        assert_eq!(std::fs::read_to_string(&output).unwrap(), file.to_string_lossy());
        let _ = std::fs::remove_dir_all(&directory);
    }
}

//! The live bindings: each catalogue action's chords, each with the context it is active in and the value it
//! passes if the action takes one, which the editor changes and the window resolves key presses against. Pure:
//! no GTK.

use serde_yaml_ng::{Mapping, Value};

use super::actions::{
    all, find, renamed_from, ActionInfo, DefaultKey, Renamed, Scope, DEFAULT_NOTIFICATION_SECONDS, MAX_NOTIFICATION_SECONDS,
    NOTIFICATION_LEVELS,
};
use super::chord::canonical;

/// The schema the bindings file is written in. Schema 1 named the actions of the earlier catalogue, which
/// `actions::RENAMED` maps to the actions of this one.
const SCHEMA: u64 = 2;

/// A notification to show over the window: its message, its level (one of `NOTIFICATION_LEVELS`) and how many seconds it
/// stays up.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub message: String,
    pub level: String,
    pub seconds: f64,
}

/// A chord bound to an action, the context it is active in, the value it passes, for an action that takes one
/// (`None` uses the action's default), the target it chooses, for an action that takes one (`None` uses the action's
/// default), the script it runs, for the action that runs one, and the notification it shows, for the action that
/// shows one. An action has at most one binding of a chord in each context.
#[derive(Debug, Clone, PartialEq)]
pub struct Binding {
    pub chord: String,
    pub context: Scope,
    pub value: Option<f64>,
    pub target: Option<String>,
    pub script: Option<String>,
    pub notification: Option<Notification>,
}

impl Binding {
    fn new(chord: String, context: Scope) -> Self {
        Self { chord, context, value: None, target: None, script: None, notification: None }
    }

    /// The binding a default key of `action` makes.
    fn from_default(action: &ActionInfo, key: &DefaultKey) -> Self {
        let mut binding = Binding::new(key.chord.to_owned(), key.context.unwrap_or(action.default_context()));
        binding.target = key.target.map(str::to_owned);
        binding.value = key.value;
        normalized(action, binding)
    }

    /// The target the binding chooses for `action`, the action's default when it names none.
    fn target_of(&self, action: &ActionInfo) -> Option<&'static str> {
        action.target.map(|info| info.name(self.target.as_deref()))
    }
}

/// `binding` as the table keeps it: a target that is the action's default is kept as if it named none.
fn normalized(action: &ActionInfo, mut binding: Binding) -> Binding {
    if action.target.is_some_and(|info| binding.target.as_deref() == Some(info.default)) {
        binding.target = None;
    }
    binding
}

/// Whether `binding` of the action `renamed.new` is the part of it that the earlier action `renamed.old` stood for: bound
/// in the old action's context, with its target and value.
fn stands_for(renamed: &Renamed, action: &ActionInfo, binding: &Binding) -> bool {
    binding.context == renamed.old_context()
        && renamed.target.is_none_or(|target| binding.target_of(action) == Some(target))
        && renamed.value.is_none_or(|value| binding.value == Some(value))
}

/// The notification a bindings file entry describes: a `message`, a `level` that is `info` unless it says another, and
/// the `seconds` it stays, a default number unless it says another. `Err` is what is wrong with the entry.
fn notification_of(entry: &Value) -> Result<Notification, String> {
    let message = entry.get("message").and_then(Value::as_str).filter(|message| !message.trim().is_empty());
    let Some(message) = message else { return Err("has no message".to_owned()) };
    let level = match entry.get("level") {
        None => "info",
        Some(level) => level.as_str().filter(|level| NOTIFICATION_LEVELS.contains(level)).ok_or_else(|| "has an unknown level".to_owned())?,
    };
    let seconds = match entry.get("seconds") {
        None => DEFAULT_NOTIFICATION_SECONDS,
        Some(seconds) => seconds
            .as_f64()
            .filter(|seconds| *seconds > 0.0 && *seconds <= MAX_NOTIFICATION_SECONDS)
            .ok_or_else(|| format!("must stay between 0 and {MAX_NOTIFICATION_SECONDS} seconds"))?,
    };
    Ok(Notification { message: message.to_owned(), level: level.to_owned(), seconds })
}

/// The binding a bindings file entry of `action` describes: a chord, or a mapping of a chord (`key`), the value it
/// passes (`value`), the target it chooses (`target`), the context it is active in (`context`, `home` when it is left
/// out), the script it runs (`script`) and the notification it shows. `Err` for an entry that is neither a chord nor
/// a mapping naming one, and for one that does not fit the action.
fn binding_of(action: &ActionInfo, entry: &Value, home: Scope) -> Result<Binding, String> {
    let (chord, context, passed, target, script) = match entry {
        Value::String(chord) => (chord.as_str(), home, None, None, None),
        Value::Mapping(_) => {
            let Some(chord) = entry.get("key").and_then(Value::as_str) else { return Err("an entry with no key".to_owned()) };
            let context = match entry.get("context") {
                None => home,
                Some(context) => context.as_str().and_then(Scope::from_id).ok_or_else(|| format!("{chord} has an unknown context"))?,
            };
            let target = entry.get("target").and_then(Value::as_str).map(str::to_owned);
            let script = entry.get("script").and_then(Value::as_str).map(str::to_owned);
            (chord, context, entry.get("value").and_then(Value::as_f64), target, script)
        }
        _ => return Err("an entry that is not a chord".to_owned()),
    };
    let Some(chord) = canonical(chord) else { return Err(format!("{chord} is not a valid key")) };
    if !action.contexts().contains(&context) {
        return Err(format!("{chord} cannot be bound in {}", context.title()));
    }
    if action.takes_script() && script.is_none() {
        return Err(format!("{chord} names no script"));
    }
    if let Some(target) = &target {
        match action.target {
            Some(info) if info.has(target) => {}
            Some(info) => return Err(format!("{chord} has an unknown target {target}, not {}", info.default)),
            None => return Err(format!("{chord} does not take a target")),
        }
    }
    let notification = if action.takes_notification() {
        Some(notification_of(entry).map_err(|problem| format!("{chord} {problem}"))?)
    } else {
        None
    };
    Ok(Binding { chord, context, value: passed, target, script: script.filter(|_| action.takes_script()), notification })
}

#[derive(Clone, PartialEq)]
pub struct BindingTable {
    /// The bindings of each action, in the catalogue's order.
    chords: Vec<Vec<Binding>>,
}

impl BindingTable {
    /// The table with every action on its default keys.
    pub fn defaults() -> Self {
        let chords = all().iter().map(|action| Self::default_bindings(action)).collect();
        Self { chords }
    }

    /// The bindings `action` has by default.
    fn default_bindings(action: &ActionInfo) -> Vec<Binding> {
        action.defaults.iter().map(|key| Binding::from_default(action, key)).collect()
    }

    fn index(name: &str) -> Option<usize> {
        all().iter().position(|action| action.name == name)
    }

    /// The bindings of `name`, empty if there is no such action.
    pub fn bindings(&self, name: &str) -> &[Binding] {
        Self::index(name).map_or(&[], |index| self.chords[index].as_slice())
    }

    /// The chords bound to `name`, empty if there is no such action.
    #[cfg(test)]
    pub fn chords(&self, name: &str) -> Vec<String> {
        self.bindings(name).iter().map(|binding| binding.chord.clone()).collect()
    }

    /// The binding a menu shows beside `name` choosing `target` (`None` for the action's default target): of those, its
    /// binding in the action's own context if it has one, else its first. `None` if no binding makes that choice.
    pub fn shortcut(&self, name: &str, target: Option<&str>) -> Option<&Binding> {
        let action = find(name)?;
        let wanted = action.target.map(|info| info.name(target));
        let bindings: Vec<&Binding> = self.bindings(name).iter().filter(|binding| binding.target_of(action) == wanted).collect();
        bindings.iter().find(|binding| binding.context == action.default_context()).or(bindings.first()).copied()
    }

    /// Binds `chord` to `name` in `context`, passing `value`, if the action can be bound in that context, the chord
    /// is valid, and the chord is not already bound to the action there. Returns whether it was added.
    #[cfg(test)]
    pub fn add(&mut self, name: &str, chord: &str, context: Scope, value: Option<f64>) -> bool {
        self.insert(name, Binding { value, ..Binding::new(chord.to_owned(), context) })
    }

    /// Binds `chord` to the action that runs scripts, in `context`, to run the script called `script`. Returns whether
    /// it was added, as `add` does.
    #[cfg(test)]
    pub fn add_script(&mut self, chord: &str, context: Scope, script: &str) -> bool {
        self.insert(super::actions::SCRIPT_ACTION, Binding { script: Some(script.to_owned()), ..Binding::new(chord.to_owned(), context) })
    }

    /// Binds the chord of `binding` to `name`, with the rest of the binding, if the action can be bound in its context,
    /// the chord is valid, and the chord is not already bound to the action in that context. Returns whether it was
    /// added.
    pub fn insert(&mut self, name: &str, binding: Binding) -> bool {
        let (Some(index), Some(chord)) = (Self::index(name), canonical(&binding.chord)) else { return false };
        let actions = all();
        let Some(action) = actions.get(index) else { return false };
        if !action.contexts().contains(&binding.context)
            || self.chords[index].iter().any(|bound| bound.chord == chord && bound.context == binding.context)
        {
            return false;
        }
        self.chords[index].push(normalized(action, Binding { chord, ..binding }));
        true
    }

    /// Unbinds `chord` from `name` in `context`.
    pub fn remove(&mut self, name: &str, chord: &str, context: Scope) {
        if let (Some(index), Some(chord)) = (Self::index(name), canonical(chord)) {
            self.chords[index].retain(|bound| bound.chord != chord || bound.context != context);
        }
    }

    pub fn reset_all(&mut self) {
        *self = Self::defaults();
    }

    /// The action `chord` runs in the active contexts, and the value it passes. Global applies everywhere; of the
    /// others, the deepest context wins, and among equals the catalogue's first.
    #[cfg(test)]
    pub fn resolve(&self, chord: &str, active: &[Scope]) -> Option<(&'static ActionInfo, Option<f64>)> {
        self.resolve_binding(chord, active).map(|(action, binding)| (action, binding.value))
    }

    /// The action `chord` runs, as `resolve` finds it, with the binding that runs it.
    pub fn resolve_binding(&self, chord: &str, active: &[Scope]) -> Option<(&'static ActionInfo, &Binding)> {
        let actions = all();
        let mut best: Option<(&'static ActionInfo, &Binding)> = None;
        for (action, bindings) in actions.iter().copied().zip(&self.chords) {
            for binding in bindings.iter().filter(|bound| bound.chord == chord) {
                let context = binding.context;
                if context != Scope::Global && !active.contains(&context) {
                    continue;
                }
                if best.is_none_or(|(_, current)| context.depth() > current.context.depth()) {
                    best = Some((action, binding));
                }
            }
        }
        best
    }

    /// Every binding in force in the active contexts, with its action, in the catalogue's order: those in Global and in
    /// the active contexts, less any a deeper context takes the chord from.
    pub fn active_bindings(&self, active: &[Scope]) -> Vec<(&'static ActionInfo, &Binding)> {
        let mut found = Vec::new();
        let actions = all();
        for (action, bindings) in actions.iter().copied().zip(&self.chords) {
            for binding in bindings {
                let in_force = self.resolve_binding(&binding.chord, active).is_some_and(|(_, winner)| std::ptr::eq(winner, binding));
                if in_force {
                    found.push((action, binding));
                }
            }
        }
        found
    }

    /// The other actions with a binding to `chord` whose context overlaps `context`, each with the context of that
    /// binding: what binding it to `name` in `context` would clash with. The same action bound to the chord in another
    /// context is no clash: it acts in each context on what that context holds.
    pub fn conflicts(&self, name: &str, chord: &str, context: Scope) -> Vec<(&'static ActionInfo, Scope)> {
        all()
            .into_iter()
            .zip(&self.chords)
            .filter(|(action, _)| action.name != name)
            .flat_map(|(action, bindings)| {
                bindings
                    .iter()
                    .filter(move |bound| bound.chord == chord && bound.context.overlaps(context))
                    .map(move |bound| (action, bound.context))
            })
            .collect()
    }

    /// What a clash means, in Pango markup, for a binding in `context` when the action `other` already has the chord in
    /// `other_context`: which of the two the key runs, and where. With `last_key`, `other` has no other key, which is
    /// said too when it loses this one.
    pub fn describe_conflict(context: Scope, other: &ActionInfo, other_context: Scope, last_key: bool) -> String {
        let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let (label, title, other_title) = (escape(other.label), context.title(), other_context.title());
        match context.depth().cmp(&other_context.depth()) {
            std::cmp::Ordering::Greater => {
                format!("When <b>{title}</b> is active, this binding will override the <b>{other_title}</b> binding for <b>{label}</b>.")
            }
            std::cmp::Ordering::Less => {
                format!("When <b>{other_title}</b> is active, the <b>{other_title}</b> binding for <b>{label}</b> will override this binding.")
            }
            std::cmp::Ordering::Equal => {
                let ending = if last_key { format!(" <b>{label}</b> will have no key left.") } else { String::new() };
                format!("This binding will replace the <b>{other_title}</b> binding for <b>{label}</b>.{ending}")
            }
        }
    }

    /// Binds the chord of `binding` to the action `name`, as `insert` does, and takes the chord away from the other
    /// actions it is bound to in the same context, which it replaces. Returns whether it was added, and if not, nothing
    /// is taken away.
    pub fn insert_replacing(&mut self, name: &str, binding: Binding) -> bool {
        let (context, Some(chord)) = (binding.context, canonical(&binding.chord)) else { return false };
        let replaced: Vec<&'static str> =
            self.conflicts(name, &chord, context).into_iter().filter(|(_, other)| *other == context).map(|(other, _)| other.name).collect();
        if !self.insert(name, binding) {
            return false;
        }
        for other in replaced {
            self.remove(other, &chord, context);
        }
        true
    }

    /// How many bindings the action `name` has.
    pub fn binding_count(&self, name: &str) -> usize {
        self.bindings(name).len()
    }

    /// The YAML file text for the bindings that differ from the defaults. A binding with a value, a target, a script or
    /// a context other than the action's own is a mapping of `key`, and `value`, `target`, `script` and `context` when
    /// it has them (a notification is `message`, `level` and `seconds`); any other is just its chord.
    pub fn to_yaml(&self) -> String {
        let mut mapped = Mapping::new();
        let catalogue = all();
        for (action, bindings) in catalogue.iter().copied().zip(&self.chords) {
            if *bindings == Self::default_bindings(action) {
                continue;
            }
            let sequence = bindings
                .iter()
                .map(|binding| {
                    let own_context = binding.context == action.default_context();
                    if binding.value.is_none() && binding.target.is_none() && binding.script.is_none() && binding.notification.is_none() && own_context {
                        return Value::String(binding.chord.clone());
                    }
                    let mut entry = Mapping::new();
                    entry.insert(Value::String("key".to_owned()), Value::String(binding.chord.clone()));
                    if let Some(value) = binding.value {
                        entry.insert(Value::String("value".to_owned()), Value::Number(value.into()));
                    }
                    if let Some(target) = &binding.target {
                        entry.insert(Value::String("target".to_owned()), Value::String(target.clone()));
                    }
                    if let Some(script) = &binding.script {
                        entry.insert(Value::String("script".to_owned()), Value::String(script.clone()));
                    }
                    if let Some(notification) = &binding.notification {
                        entry.insert(Value::String("message".to_owned()), Value::String(notification.message.clone()));
                        entry.insert(Value::String("level".to_owned()), Value::String(notification.level.clone()));
                        entry.insert(Value::String("seconds".to_owned()), Value::Number(notification.seconds.into()));
                    }
                    if !own_context {
                        entry.insert(Value::String("context".to_owned()), Value::String(binding.context.id().to_owned()));
                    }
                    Value::Mapping(entry)
                })
                .collect();
            mapped.insert(Value::String(action.name.to_owned()), Value::Sequence(sequence));
        }
        let mut root = Mapping::new();
        root.insert(Value::String("schema".to_owned()), Value::Number(SCHEMA.into()));
        root.insert(Value::String("actions".to_owned()), Value::Mapping(mapped));
        serde_yaml_ng::to_string(&Value::Mapping(root)).unwrap_or_default()
    }

    /// Applies the actions in a YAML file over the table: each listed action gets the bindings the file gives it.
    /// An action of the earlier catalogue that is now part of another, such as `browse.cursor-up`, which is now
    /// `cursor.move` with `up` while browsing, replaces only that part of it. Returns what could not be applied: unknown
    /// actions, invalid chords, unknown contexts, contexts the action cannot be bound in, a target the action does not
    /// take, a script binding that names no script, a notification with no message or with a level or a duration that
    /// does not fit, an entry that is neither a chord nor a mapping naming one, two actions bound to the same chord
    /// in the same context, or a file that cannot be read. A file whose `schema` is not this one's, or whose top
    /// level is not a mapping, applies nothing. An action any of whose entries failed keeps the bindings it had, so
    /// one mistyped entry cannot leave it with fewer keys than the file's good entries alone would give it.
    pub fn apply_yaml(&mut self, text: &str) -> Vec<String> {
        let root: Value = match serde_yaml_ng::from_str(text) {
            Ok(root) => root,
            Err(err) => return vec![format!("the file could not be read: {err}")],
        };
        let Some(root) = root.as_mapping() else { return vec!["the file's top level is not a mapping".to_owned()] };
        if root.get("schema").and_then(Value::as_u64) != Some(SCHEMA) {
            return vec![format!("the file's schema is not {SCHEMA}; nothing was applied")];
        }
        let Some(actions) = root.get("actions").and_then(Value::as_mapping) else {
            return vec!["the file has no actions mapping".to_owned()];
        };
        let catalogue = all();
        let mut problems = Vec::new();
        // (action index, chord, context) of the bindings this file put in place, for the clash check below.
        let mut applied: Vec<(usize, String, Scope)> = Vec::new();
        for (key, value) in actions {
            let Some(name) = key.as_str() else {
                problems.push("an action name that is not a string".to_owned());
                continue;
            };
            let renamed = if find(name).is_none() { renamed_from(name) } else { None };
            let Some(index) = Self::index(renamed.map_or(name, |renamed| renamed.new)) else {
                problems.push(format!("unknown action {name}"));
                continue;
            };
            let action = catalogue[index];
            // A renamed action's entries are in its old context unless they say another, and pass the target and value
            // that stand for it now.
            let home = renamed.map_or(action.default_context(), Renamed::old_context);
            let mut bindings: Vec<Binding> = Vec::new();
            let mut failed = false;
            match value.as_sequence() {
                Some(entries) => {
                    for entry in entries {
                        match binding_of(action, entry, home) {
                            Ok(mut binding) => {
                                if let Some(renamed) = renamed {
                                    binding.target = renamed.target.map(str::to_owned).or(binding.target);
                                    binding.value = renamed.value.or(binding.value);
                                }
                                let binding = normalized(action, binding);
                                if !bindings.iter().any(|bound| bound.chord == binding.chord && bound.context == binding.context) {
                                    bindings.push(binding);
                                }
                            }
                            Err(problem) => {
                                problems.push(format!("{name}: {problem}"));
                                failed = true;
                            }
                        }
                    }
                }
                None => {
                    problems.push(format!("{name}: its bindings are not a list"));
                    failed = true;
                }
            }
            if failed {
                continue;
            }
            match renamed {
                None => {
                    applied.extend(bindings.iter().map(|binding| (index, binding.chord.clone(), binding.context)));
                    self.chords[index] = bindings;
                }
                Some(renamed) => {
                    let current = &mut self.chords[index];
                    current.retain(|binding| !stands_for(renamed, action, binding));
                    for binding in bindings {
                        if !current.iter().any(|bound| bound.chord == binding.chord && bound.context == binding.context) {
                            applied.push((index, binding.chord.clone(), binding.context));
                            current.push(binding);
                        }
                    }
                }
            }
        }
        // Report a chord this file bound to two actions in the same context, as `insert_replacing` computes what
        // it would replace: the other actions `conflicts` finds in that very context. Checked on the finished
        // table, so a binding another entry of the file moved away is no clash; the bindings stay as the file
        // puts them (resolving a chord still takes the catalogue's first of them), and fixing the file is left
        // to whoever made it.
        let mut reported: Vec<(usize, usize, String, Scope)> = Vec::new();
        for (index, chord, context) in &applied {
            for (other, other_context) in self.conflicts(catalogue[*index].name, chord, *context) {
                if other_context != *context {
                    continue;
                }
                let Some(other_index) = Self::index(other.name) else { continue };
                let pair = (usize::min(*index, other_index), usize::max(*index, other_index), chord.clone(), *context);
                if reported.contains(&pair) {
                    continue;
                }
                reported.push(pair);
                problems.push(format!("{}: {chord} is also bound to {} in the {} context", catalogue[*index].name, other.name, context.title()));
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target_at<'a>(table: &'a BindingTable, chord: &str, active: &[Scope]) -> Option<(&'static str, Option<&'a str>)> {
        table.resolve_binding(chord, active).map(|(action, binding)| (action.name, binding.target.as_deref()))
    }

    #[test]
    fn a_menu_shows_the_binding_of_its_action_and_target() {
        let table = BindingTable::defaults();
        assert_eq!(table.shortcut("video.play-pause", None).map(|binding| binding.chord.as_str()), Some("space"));
        assert_eq!(table.shortcut("cursor.move", Some("up")).map(|binding| binding.chord.as_str()), Some("up"));
        assert_eq!(table.shortcut("win.settings", None).map(|binding| binding.chord.as_str()), Some("ctrl+comma"));
        assert_eq!(table.shortcut("win.settings", Some("keybindings")).map(|binding| binding.chord.as_str()), Some("ctrl+shift+comma"));
        assert_eq!(table.shortcut("playlist.step", Some("previous")).map(|binding| binding.chord.as_str()), Some("bracketleft"));
        assert!(table.shortcut("browse.show-tooltip", None).is_none(), "an action with no chords shows none");
        assert!(table.shortcut("no.such-action", None).is_none());
    }

    #[test]
    fn the_deepest_scope_wins_a_chord() {
        let table = BindingTable::defaults();
        // Space is only bound in the video scope.
        assert_eq!(table.resolve("space", &[Scope::Global, Scope::Browse]).map(|(a, _)| a.name), None);
        assert_eq!(table.resolve("space", &[Scope::Global, Scope::View, Scope::Video]).map(|(a, _)| a.name), Some("video.play-pause"));
        // Escape is the viewer's, and only applies while the viewer is open.
        assert_eq!(table.resolve("escape", &[Scope::Global, Scope::Browse]).map(|(a, _)| a.name), None);
        assert_eq!(table.resolve("escape", &[Scope::Global, Scope::View, Scope::Image]).map(|(a, _)| a.name), Some("view.close"));
        // Settings is global, so it applies in any scope.
        assert_eq!(table.resolve("ctrl+comma", &[]).map(|(a, _)| a.name), Some("win.settings"));
        // The viewer toggle is global too, so the same key works in browsing and in the viewer.
        assert_eq!(table.resolve("b", &[Scope::Global, Scope::Browse]).map(|(a, _)| a.name), Some("win.toggle-viewer"));
        assert_eq!(table.resolve("b", &[Scope::Global, Scope::View, Scope::Image]).map(|(a, _)| a.name), Some("win.toggle-viewer"));
    }

    #[test]
    fn one_action_moves_whichever_list_has_its_binding() {
        let table = BindingTable::defaults();
        let (action, binding) = table.resolve_binding("up", &[Scope::Browse]).unwrap();
        assert_eq!((action.name, binding.context, binding.target.as_deref()), ("cursor.move", Scope::Browse, Some("up")));
        let (action, binding) = table.resolve_binding("up", &[Scope::Browse, Scope::Playlist]).unwrap();
        assert_eq!((action.name, binding.context), ("cursor.move", Scope::Playlist), "the focused playlist takes the key");
        let (action, binding) = table.resolve_binding("up", &[Scope::View, Scope::Image, Scope::Tree]).unwrap();
        assert_eq!((action.name, binding.context), ("cursor.move", Scope::Tree));
        // In the viewer the arrows pan a picture and change a video's volume.
        assert_eq!(target_at(&table, "up", &[Scope::View, Scope::Image]), Some(("view.pan", None)));
        assert_eq!(table.resolve("up", &[Scope::View, Scope::Video]).map(|(a, value)| (a.name, value)), Some(("video.volume", Some(5.0))));
        // Return opens in the browse view and plays in the playlist, rather than opening the browse item.
        let (action, binding) = table.resolve_binding("return", &[Scope::Browse, Scope::Playlist]).unwrap();
        assert_eq!((action.name, binding.context), ("cursor.activate", Scope::Playlist));
    }

    #[test]
    fn a_rebound_chord_clashes_only_with_overlapping_contexts() {
        let mut table = BindingTable::defaults();
        // Binding space to a viewer action clashes with the video action, which is inside the viewer.
        assert!(table.add("view.step", "space", Scope::View, None));
        assert_eq!(table.conflicts("view.step", "space", Scope::View).iter().map(|(a, _)| a.name).collect::<Vec<_>>(), vec!["video.play-pause"]);
        // Browsing and the viewer never overlap, so the viewer's comma is not a conflict with browsing's.
        assert!(table.conflicts("view.step", "left", Scope::View).iter().all(|(_, context)| *context != Scope::Browse));
        // The same action bound to the key in another context is no clash: it acts on what each context holds.
        assert!(table.conflicts("zoom.in", "equal", Scope::View).is_empty());
        assert!(table.conflicts("cursor.move", "up", Scope::Browse).is_empty(), "the playlist's and tree's up are the same action");
    }

    #[test]
    fn a_clash_says_which_binding_wins_and_where() {
        let fullscreen = all().into_iter().find(|action| action.name == "win.toggle-fullscreen").unwrap();
        let higher = BindingTable::describe_conflict(Scope::Browse, fullscreen, Scope::Global, false);
        assert_eq!(higher, "When <b>Browsing</b> is active, this binding will override the <b>Global</b> binding for <b>Fullscreen</b>.");
        let same = BindingTable::describe_conflict(Scope::Global, fullscreen, Scope::Global, true);
        assert!(same.starts_with("This binding will replace the <b>Global</b> binding for <b>Fullscreen</b>."));
        assert!(same.ends_with("<b>Fullscreen</b> will have no key left."));
        let lower = BindingTable::describe_conflict(Scope::Global, fullscreen, Scope::Browse, false);
        assert!(lower.contains("the <b>Browsing</b> binding for <b>Fullscreen</b> will override this binding."));
    }

    #[test]
    fn a_binding_replaces_the_other_actions_in_its_own_context_only() {
        let mut table = BindingTable::defaults();
        assert!(table.add("cursor.move", "f9", Scope::Browse, None));
        assert!(table.add("cursor.move", "f9", Scope::Playlist, None));
        assert!(table.add("win.toggle-fullscreen", "f9", Scope::Global, None));
        assert!(table.insert_replacing("cursor.activate", Binding::new("f9".to_owned(), Scope::Browse)));
        let contexts = |name: &str| table.bindings(name).iter().filter(|bound| bound.chord == "f9").map(|bound| bound.context).collect::<Vec<_>>();
        assert!(contexts("cursor.move") == [Scope::Playlist], "the playlist's binding and not browsing's stays");
        assert_eq!(contexts("win.toggle-fullscreen"), [Scope::Global], "the global binding is only overridden");
        assert_eq!(contexts("cursor.activate"), [Scope::Browse]);
        assert!(!table.insert_replacing("cursor.activate", Binding::new("f9".to_owned(), Scope::Tree)), "the action cannot be bound there");
    }

    #[test]
    fn contexts_that_are_never_active_together_do_not_clash() {
        let mut table = BindingTable::defaults();
        // The folder tree, the playlist and browsing take one key for different actions without clashing, as only one
        // of them has the focus.
        assert!(table.add("cursor.move", "f9", Scope::Tree, None));
        assert!(table.add("cursor.move", "f9", Scope::Playlist, None));
        assert!(table.add("cursor.activate", "f9", Scope::Browse, None));
        assert!(table.conflicts("cursor.activate", "f9", Scope::Browse).is_empty());
        // Global is active with them, so a key bound there does clash.
        assert!(table.add("cursor.activate", "f9", Scope::Global, None));
        assert!(!table.conflicts("cursor.activate", "f9", Scope::Global).is_empty());
        assert!(!Scope::Tree.overlaps(Scope::Browse) && !Scope::Playlist.overlaps(Scope::View) && !Scope::Tree.overlaps(Scope::Playlist));
        // Global is active with every one of them, and the viewer with the picture and video inside it.
        assert!(Scope::Global.overlaps(Scope::Tree) && Scope::View.overlaps(Scope::Image) && !Scope::Image.overlaps(Scope::Video));
    }

    #[test]
    fn the_default_keys_clash_only_where_a_deeper_context_takes_them_on_purpose() {
        let table = BindingTable::defaults();
        for action in all() {
            for binding in table.bindings(action.name) {
                for (other, context) in table.conflicts(action.name, &binding.chord, binding.context) {
                    // The playlist and the folder tree have the focus on top of browsing or the viewer, so their keys
                    // take over the browse view's while they do.
                    let focused = |scope: Scope| matches!(scope, Scope::Playlist | Scope::Tree);
                    assert!(
                        focused(context) || focused(binding.context) || context.depth() != binding.context.depth(),
                        "{} and {} both bind {} at the same depth",
                        action.name,
                        other.name,
                        binding.chord
                    );
                }
            }
        }
    }

    #[test]
    fn an_action_takes_a_chord_once_in_each_context() {
        let mut table = BindingTable::defaults();
        assert!(!table.add("cursor.move", "up", Scope::Browse, None), "already bound there");
        assert!(table.add("cursor.move", "k", Scope::Browse, None));
        assert!(table.add("cursor.move", "k", Scope::Playlist, None));
        table.remove("cursor.move", "k", Scope::Browse);
        let on_k: Vec<Scope> = table.bindings("cursor.move").iter().filter(|binding| binding.chord == "k").map(|binding| binding.context).collect();
        assert_eq!(on_k, [Scope::Playlist]);
    }

    #[test]
    fn a_global_binding_is_active_in_every_context() {
        let mut table = BindingTable::defaults();
        // Binding the viewer's step action globally makes it run while browsing too.
        assert!(table.add("view.step", "ctrl+n", Scope::Global, None));
        assert_eq!(table.resolve("ctrl+n", &[Scope::Global, Scope::Browse]).map(|(a, _)| a.name), Some("view.step"));
        // A binding can only be made in one of its action's contexts.
        assert!(!table.add("view.step", "ctrl+m", Scope::Browse, None));
    }

    #[test]
    fn arrow_and_page_keys_move_the_browse_cursor() {
        let table = BindingTable::defaults();
        let browsing = [Scope::Browse];
        assert_eq!(target_at(&table, "up", &browsing), Some(("cursor.move", Some("up"))));
        assert_eq!(target_at(&table, "page_down", &browsing), Some(("cursor.move", Some("page-down"))));
        assert_eq!(target_at(&table, "shift+end", &browsing), Some(("cursor.extend", Some("last"))));
        // In the viewer the comma and period keys step between items, and the right arrow seeks a video.
        assert_eq!(target_at(&table, "period", &[Scope::View, Scope::Image]), Some(("view.step", None)));
        assert_eq!(table.resolve("right", &[Scope::View, Scope::Video]).map(|(a, value)| (a.name, value)), Some(("video.seek", Some(5.0))));
    }

    #[test]
    fn overrides_round_trip_through_the_yaml_file() {
        let mut table = BindingTable::defaults();
        table.remove("view.step", "period", Scope::View);
        assert!(table.add("view.step", "d", Scope::View, None));
        assert!(table.add("view.step", "ctrl+right", Scope::View, None));
        let text = table.to_yaml();
        assert!(text.contains("schema: 2"));
        assert!(text.contains("view.step"));
        assert!(!text.contains("view.close"), "defaults are not written");

        let mut loaded = BindingTable::defaults();
        assert!(loaded.apply_yaml(&text).is_empty());
        assert_eq!(loaded.chords("view.step"), ["comma", "shift+comma", "shift+period", "d", "ctrl+right"]);
        assert!(loaded == table);
    }

    #[test]
    fn values_round_trip_through_the_yaml_file() {
        let mut table = BindingTable::defaults();
        assert!(table.add("video.seek", "ctrl+right", Scope::Video, Some(30.0)));
        let text = table.to_yaml();
        let mut loaded = BindingTable::defaults();
        assert!(loaded.apply_yaml(&text).is_empty());
        assert_eq!(
            loaded.bindings("video.seek").last(),
            Some(&Binding { chord: "ctrl+right".to_owned(), context: Scope::Video, value: Some(30.0), target: None, script: None, notification: None })
        );
        assert_eq!(loaded.resolve("ctrl+right", &[Scope::View, Scope::Video]).map(|(a, value)| (a.name, value)), Some(("video.seek", Some(30.0))));
    }

    #[test]
    fn targets_round_trip_through_the_yaml_file() {
        let mut table = BindingTable::defaults();
        assert!(table.insert(
            "video.volume",
            Binding { target: Some("application".to_owned()), value: Some(10.0), ..Binding::new("ctrl+up".to_owned(), Scope::Video) }
        ));
        // A binding of the default target is written as if it named none.
        assert!(table.insert(
            "video.volume",
            Binding { target: Some("video".to_owned()), value: Some(-10.0), ..Binding::new("ctrl+down".to_owned(), Scope::Video) }
        ));
        assert!(table.insert(
            "video.set-aspect",
            Binding { target: Some("16:9".to_owned()), ..Binding::new("ctrl+9".to_owned(), Scope::Video) }
        ));
        let text = table.to_yaml();
        assert!(text.contains("target: application"));
        assert!(!text.contains("target: video"));
        let mut loaded = BindingTable::defaults();
        assert!(loaded.apply_yaml(&text).is_empty());
        assert_eq!(loaded.bindings("video.volume"), table.bindings("video.volume"));
        assert_eq!(loaded.bindings("video.set-aspect"), table.bindings("video.set-aspect"));
        assert_eq!(target_at(&loaded, "ctrl+up", &[Scope::View, Scope::Video]), Some(("video.volume", Some("application"))));
        assert_eq!(target_at(&loaded, "ctrl+9", &[Scope::View, Scope::Video]), Some(("video.set-aspect", Some("16:9"))));

        // A target an action does not take is reported, and the action keeps the bindings it had.
        let (volume, close) = (loaded.chords("video.volume"), loaded.chords("view.close"));
        let problems = loaded.apply_yaml("schema: 2\nactions:\n  video.volume:\n    - key: ctrl+u\n      target: elsewhere\n  view.close:\n    - key: ctrl+t\n      target: application\n");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(loaded.chords("video.volume"), volume, "a failed entry leaves the action's bindings as they were");
        assert_eq!(loaded.chords("view.close"), close);
    }

    #[test]
    fn contexts_round_trip_through_the_yaml_file() {
        let mut table = BindingTable::defaults();
        assert!(table.add("view.step", "ctrl+n", Scope::Global, None));
        let text = table.to_yaml();
        assert!(text.contains("context: global"));
        let mut loaded = BindingTable::defaults();
        assert!(loaded.apply_yaml(&text).is_empty());
        assert_eq!(loaded.bindings("view.step").last(), Some(&Binding { chord: "ctrl+n".to_owned(), context: Scope::Global, value: None, target: None, script: None, notification: None }));
    }

    #[test]
    fn renamed_actions_replace_only_the_part_they_became() {
        let mut table = BindingTable::defaults();
        let text = "schema: 2\nactions:\n  tree.cursor-up:\n    - k\n  browse.extend-up:\n    - shift+w\n  video.seek-backward:\n    - comma\n  video.volume-up:\n    - key: ctrl+up\n      target: application\n  win.settings-keybindings: []\n  view.next:\n    - key: ctrl+n\n      context: global\n";
        let problems = table.apply_yaml(text);
        assert!(problems.is_empty(), "{problems:?}");
        // The tree's up is now k; the browse view's and the playlist's are as they were.
        assert_eq!(target_at(&table, "k", &[Scope::Browse, Scope::Tree]), Some(("cursor.move", Some("up"))));
        assert!(table.resolve_binding("up", &[Scope::Tree]).is_none_or(|(_, binding)| binding.context != Scope::Tree));
        assert_eq!(target_at(&table, "up", &[Scope::Browse]), Some(("cursor.move", Some("up"))));
        assert_eq!(target_at(&table, "up", &[Scope::Browse, Scope::Playlist]), Some(("cursor.move", Some("up"))));
        // The browse view's shift+up is gone, the playlist's stays.
        assert_eq!(target_at(&table, "shift+w", &[Scope::Browse]), Some(("cursor.extend", Some("up"))));
        assert!(table.resolve_binding("shift+up", &[Scope::Browse]).is_none());
        assert!(table.resolve_binding("shift+up", &[Scope::Playlist]).is_some());
        // Seeking back moved to comma, with the value that stands for it; seeking forward kept the right arrow.
        assert_eq!(table.resolve("comma", &[Scope::View, Scope::Video]).map(|(a, value)| (a.name, value)), Some(("video.seek", Some(-5.0))));
        assert!(table.resolve_binding("left", &[Scope::Video]).is_none());
        assert_eq!(table.resolve("right", &[Scope::View, Scope::Video]).map(|(a, value)| (a.name, value)), Some(("video.seek", Some(5.0))));
        // The old volume action kept its target, and the other one's key is untouched.
        let (_, binding) = table.resolve_binding("ctrl+up", &[Scope::Video]).unwrap();
        assert_eq!((binding.value, binding.target.as_deref()), (Some(5.0), Some("application")));
        assert!(table.resolve_binding("up", &[Scope::Video]).is_none());
        assert_eq!(table.resolve("down", &[Scope::View, Scope::Video]).map(|(a, value)| (a.name, value)), Some(("video.volume", Some(-5.0))));
        // The keybindings page lost its key; the settings kept theirs.
        assert!(table.shortcut("win.settings", Some("keybindings")).is_none());
        assert!(table.shortcut("win.settings", None).is_some());
        // A binding in another context keeps that context.
        assert_eq!(target_at(&table, "ctrl+n", &[Scope::Browse]), Some(("view.step", None)));

        // Saved again, the file names only the actions of this catalogue.
        let text = table.to_yaml();
        assert!(text.contains("schema: 2") && !text.contains("tree.cursor-up") && text.contains("cursor.move"));
        let mut loaded = BindingTable::defaults();
        assert!(loaded.apply_yaml(&text).is_empty());
        assert!(loaded == table);
    }

    #[test]
    fn the_active_bindings_are_those_in_force_in_the_contexts() {
        let table = BindingTable::defaults();
        let names = |active: &[Scope]| table.active_bindings(active).iter().map(|(action, _)| action.name).collect::<Vec<_>>();
        let browsing = names(&[Scope::Browse]);
        assert!(browsing.contains(&"cursor.move") && browsing.contains(&"win.settings"), "browsing and global ones");
        assert!(!browsing.contains(&"video.seek") && !browsing.contains(&"view.step"), "not the viewer's");
        let video = names(&[Scope::View, Scope::Video]);
        assert!(video.contains(&"video.seek") && video.contains(&"view.step") && video.contains(&"win.settings"));
        assert!(!video.contains(&"cursor.move") && !video.contains(&"image.fit"));
    }

    #[test]
    fn a_chord_a_deeper_context_takes_is_not_active_in_the_shallower() {
        let mut table = BindingTable::defaults();
        assert!(table.add("view.step", "ctrl+x", Scope::Global, None));
        assert!(table.add("video.mute", "ctrl+x", Scope::Video, None));
        let active = table.active_bindings(&[Scope::View, Scope::Video]);
        let on_x: Vec<&str> = active.iter().filter(|(_, binding)| binding.chord == "ctrl+x").map(|(action, _)| action.name).collect();
        assert_eq!(on_x, ["video.mute"]);
        let browsing = table.active_bindings(&[Scope::Browse]);
        let on_x: Vec<&str> = browsing.iter().filter(|(_, binding)| binding.chord == "ctrl+x").map(|(action, _)| action.name).collect();
        assert_eq!(on_x, ["view.step"], "the video's binding does not apply while browsing");
    }

    #[test]
    fn a_binding_names_the_script_it_runs() {
        let mut table = BindingTable::defaults();
        assert!(table.add_script("ctrl+g", Scope::Global, "Open in GIMP"));
        assert!(table.add_script("ctrl+shift+g", Scope::Browse, "Resize"));
        assert!(!table.add_script("ctrl+g", Scope::Global, "Other"), "a chord is bound to an action once in a context");
        assert!(table.add_script("ctrl+t", Scope::Video, "Transcode"), "a script can be bound in any context");

        let (action, binding) = table.resolve_binding("ctrl+g", &[Scope::Browse]).unwrap();
        assert_eq!((action.name, binding.script.as_deref()), ("script", Some("Open in GIMP")));
        let (_, binding) = table.resolve_binding("ctrl+shift+g", &[Scope::Browse]).unwrap();
        assert_eq!(binding.script.as_deref(), Some("Resize"));
        assert!(table.resolve_binding("ctrl+shift+g", &[Scope::View]).is_none(), "a browsing script is not run in the viewer");
        let (_, binding) = table.resolve_binding("ctrl+t", &[Scope::View, Scope::Video]).unwrap();
        assert_eq!(binding.script.as_deref(), Some("Transcode"));
        assert!(table.resolve_binding("ctrl+t", &[Scope::Browse]).is_none(), "a video script is not run while browsing");

        let text = table.to_yaml();
        assert!(text.contains("script: Open in GIMP"));
        let mut loaded = BindingTable::defaults();
        assert!(loaded.apply_yaml(&text).is_empty());
        assert_eq!(loaded.bindings("script"), table.bindings("script"));
    }

    #[test]
    fn a_binding_carries_the_notification_it_shows() {
        let mut table = BindingTable::defaults();
        let saved = Notification { message: "Saved".to_owned(), level: "success".to_owned(), seconds: 2.5 };
        assert!(table.insert("win.notify", Binding { notification: Some(saved.clone()), ..Binding::new("ctrl+shift+s".to_owned(), Scope::Global) }));
        assert!(table.insert("win.notify", Binding { notification: Some(saved.clone()), ..Binding::new("ctrl+shift+v".to_owned(), Scope::Video) }));
        let text = table.to_yaml();
        assert!(text.contains("message: Saved") && text.contains("level: success"));
        let mut loaded = BindingTable::defaults();
        assert!(loaded.apply_yaml(&text).is_empty());
        assert_eq!(loaded.bindings("win.notify"), table.bindings("win.notify"));
        let (action, binding) = loaded.resolve_binding("ctrl+shift+s", &[Scope::Browse]).unwrap();
        assert_eq!((action.name, binding.notification.as_ref()), ("win.notify", Some(&saved)));
    }

    #[test]
    fn a_notification_binding_that_does_not_fit_is_reported() {
        let mut table = BindingTable::defaults();
        let text = "schema: 2\nactions:\n  win.notify:\n    - ctrl+a\n    - key: ctrl+b\n      message: ''\n    - key: ctrl+c\n      message: Hi\n      level: loud\n    - key: ctrl+d\n      message: Hi\n      seconds: 0\n    - key: ctrl+e\n      message: Hi\n    - key: ctrl+f\n      message: Hi\n      level: error\n      seconds: 9\n";
        let problems = table.apply_yaml(text);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(
            table.bindings("win.notify").is_empty(),
            "any failed entry keeps the action's previous bindings, the good entries with it (here the defaults: none)"
        );
    }

    #[test]
    fn a_script_binding_with_no_script_is_reported() {
        let mut table = BindingTable::defaults();
        let problems = table.apply_yaml("schema: 2\nactions:\n  script:\n    - ctrl+g\n    - key: ctrl+h\n      script: Resize\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(table.chords("script").is_empty(), "the good entry is not applied either: the action keeps its previous bindings");
    }

    #[test]
    fn bad_entries_are_reported_and_skipped() {
        let mut table = BindingTable::defaults();
        let problems = table.apply_yaml("schema: 2\nactions:\n  no.such-action:\n    - q\n  view.close:\n    - hyper+q\n    - d\n");
        assert_eq!(problems.len(), 2);
        assert_eq!(table.chords("view.close"), ["q", "escape"], "a failed entry keeps the action's previous bindings, good ones included");
        // A context the action cannot be bound in is reported, and the action keeps its bindings again.
        let problems = table.apply_yaml("schema: 2\nactions:\n  view.close:\n    - key: x\n      context: browse\n    - key: y\n      context: nowhere\n");
        assert_eq!(problems.len(), 2);
        assert_eq!(table.chords("view.close"), ["q", "escape"]);
    }

    #[test]
    fn a_file_of_the_wrong_schema_applies_nothing() {
        let defaults = BindingTable::defaults();
        for text in [
            "schema: 99\nactions:\n  view.close:\n    - d\n",
            "schema: 1\nactions:\n  view.close:\n    - d\n",
            "actions:\n  view.close:\n    - d\n",
            "- just\n- a list\n",
            "just a string\n",
            "",
        ] {
            let mut table = BindingTable::defaults();
            let problems = table.apply_yaml(text);
            assert_eq!(problems.len(), 1, "{text:?}: {problems:?}");
            assert_eq!(table, defaults, "{text:?} changed the table");
        }
    }

    #[test]
    fn a_typoed_entry_leaves_the_action_bound_as_it_was() {
        let mut table = BindingTable::defaults();
        // `keey:` is a mapping naming no chord, and `42` is neither a chord nor a mapping: shape failures,
        // reported like any other bad entry, and the good `d` with them does not replace the action's bindings.
        let problems = table.apply_yaml("schema: 2\nactions:\n  view.close:\n    - d\n    - keey: x\n    - 42\n");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(table.chords("view.close"), ["q", "escape"], "the action stays bound as it was");
        assert_eq!(table.resolve("escape", &[Scope::View]).map(|(a, _)| a.name), Some("view.close"));
        // Bindings that are not a list at all are reported the same way.
        let problems = table.apply_yaml("schema: 2\nactions:\n  view.close: d\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(table.chords("view.close"), ["q", "escape"]);
    }

    #[test]
    fn two_actions_bound_to_one_chord_in_one_context_are_reported() {
        let mut table = BindingTable::defaults();
        let problems = table.apply_yaml("schema: 2\nactions:\n  view.step:\n    - ctrl+x\n  view.close:\n    - ctrl+x\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("ctrl+x") && problems[0].contains("view.step") && problems[0].contains("view.close"),
            "{}",
            problems[0]
        );
        assert_eq!(table.chords("view.step"), ["ctrl+x"]);
        assert_eq!(table.chords("view.close"), ["ctrl+x"], "the clash is reported, neither binding silently taken away on load");
        // The same chord in different contexts is the deeper context taking it on purpose, no clash.
        let problems = table.apply_yaml("schema: 2\nactions:\n  view.step:\n    - key: ctrl+x\n      context: global\n  view.close:\n    - ctrl+x\n");
        assert!(problems.is_empty(), "{problems:?}");
    }
}

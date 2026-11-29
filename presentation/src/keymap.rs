//! Configurable key bindings. One table names every bindable command with its default keys
//! and description; it drives config parsing, key matching, and the shortcut help.
//!
//! Users override bindings in `config.lua`, for example:
//!
//! ```lua
//! keys.tab.next = { "n", "j" }
//! keys.prefix.tab = "ctrl-a"
//! keys.box["dashboard.open"] = "g"
//! ```
//!
//! Panel plugins add commands under namespaced ids in their scope's table, such as
//! `keys.box["dashboard.open"]`. Users rebind them exactly like built-in commands. v2
//! plugins' mount-scoped commands sit in `keys.mount`, such as `keys.mount["counter.next"]`,
//! and only fire while that plugin's mount has focus.

use anyhow::{Context as _, Result, bail};
use gpui::{Keystroke, Modifiers};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The config section the keymap reads.
pub const SECTION: &str = infrastructure::config::KEYS_SECTION;

/// An index into the keymap's plugin command registry.
pub type PluginCommandId = u16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    /// A command a panel plugin registered. Look it up with [`Keymap::plugin`].
    Plugin(PluginCommandId),
    BoxPrefix,
    TabPrefix,
    BoxNew,
    BoxPick,
    BoxDetach,
    BoxColorScheme,
    BoxSetup,
    BoxRuns,
    BoxAgents,
    BoxTalk,
    Reload,
    Quit,
    Help,
    Palette,
    TabNew,
    TabWorktree,
    TabPick,
    TabRecover,
    TabEnd,
    TabDetach,
    TabPaths,
    TabNext,
    TabPrevious,
    TabLast,
    PickerUp,
    PickerDown,
    PickerSelect,
    PickerCancel,
    PickerComplete,
    DialogUp,
    DialogDown,
    AgentTalk,
    TalkCompose,
    TalkReply,
    AgentCollapse,
    AgentExpand,
    ToggleFinished,
    EndWorker,
    PauseAgent,
    PauseAllExcept,
    ArchiveRun,
    PauseRun,
    DagUp,
    DagDown,
    DagLeft,
    DagRight,
    DagZoomIn,
    DagZoomOut,
    DagOpen,
    DagArtifact,
    DagStartNow,
    DagClose,
    PanelUp,
    PanelDown,
    PanelClose,
    MountFocusNext,
    MountFocusPrevious,
    TabOpenLink,
    TerminalOpenLink,
    TabPreview,
    TerminalZoomIn,
    TerminalZoomOut,
    TerminalZoomReset,
    TerminalCopy,
    TerminalPaste,
    TerminalScrollLineUp,
    TerminalScrollLineDown,
    TerminalScrollPageUp,
    TerminalScrollPageDown,
    TerminalScrollTop,
    TerminalScrollBottom,
    TerminalSelectAll,
    Find,
    FindNext,
    FindPrev,
    FindClose,
    PreviewPrevious,
    PreviewNext,
    PreviewClose,
    PreviewPlay,
    PreviewBack,
    PreviewForward,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewReload,
    PreviewInteract,
    PreviewExit,
    HintSearch,
    HintCancel,
}

impl Command {
    pub(crate) fn terminal_link(modifiers: Modifiers, requires_control: bool) -> Option<Self> {
        (!modifiers.shift && (!requires_control || terminal_link_modifier(modifiers)))
            .then_some(Self::TerminalOpenLink)
    }
}

pub(crate) fn terminal_link_modifier(modifiers: Modifiers) -> bool {
    modifiers.control && !modifiers.shift && !modifiers.alt && !modifiers.platform
}

/// Where a key press is interpreted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Any time no picker is open: the prefixes.
    Prefix,
    /// After the box prefix.
    Box,
    /// After the tab prefix.
    Tab,
    /// In every picker.
    Picker,
    /// In pickers without a text field, in addition to `Picker`.
    Dialog,
    /// In the searchable agent tree, in addition to `Picker`.
    AgentTree,
    /// In the talk thread list.
    Talk,
    /// In the DAG run picker, in addition to `Picker`.
    Runs,
    /// On the task graph.
    Dag,
    /// In a plugin panel, such as the dashboard.
    Panel,
    /// While a v2 plugin mount has focus. Plugin commands here fire only in their own mount.
    Mount,
    /// While the preview pane has focus.
    Preview,
    /// While links on screen show number hints. Digits 1–9 always open a hint.
    Hints,
    /// While a terminal has focus and no prefix is pending. Other keys go to the program.
    Terminal,
    /// While a terminal's find bar is open. Other keys edit the query.
    Find,
}

impl Scope {
    fn section(self) -> &'static str {
        match self {
            Self::Prefix => "prefix",
            Self::Box => "box",
            Self::Tab => "tab",
            Self::Picker => "picker",
            Self::Dialog => "dialog",
            Self::AgentTree => "agent_tree",
            Self::Talk => "talk",
            Self::Runs => "runs",
            Self::Dag => "dag",
            Self::Panel => "panel",
            Self::Mount => "mount",
            Self::Preview => "preview",
            Self::Hints => "hints",
            Self::Terminal => "terminal",
            Self::Find => "find",
        }
    }
}

struct Entry {
    scope: Scope,
    name: &'static str,
    command: Command,
    keys: &'static [&'static str],
    description: &'static str,
}

const fn entry(
    scope: Scope,
    name: &'static str,
    command: Command,
    keys: &'static [&'static str],
    description: &'static str,
) -> Entry {
    Entry {
        scope,
        name,
        command,
        keys,
        description,
    }
}

use Command as C;
use Scope as S;

/// A bindable command as the command palette lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandEntry<'a> {
    pub scope: Scope,
    pub command: Command,
    /// A stable name such as `box.new`, saved in the recent command list.
    pub name: String,
    pub description: &'a str,
}

/// A command a plugin registered, with its default keys.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginEntry {
    pub scope: Scope,
    /// The namespaced id, such as `dashboard.open`. It is also the config name.
    pub name: String,
    pub description: String,
    pub keys: Vec<String>,
    /// The v2 plugin that handles it, by manifest name. `None` for panel plugins.
    pub plugin: Option<String>,
    /// For [`Scope::Mount`], the mount id within `plugin` that must have focus.
    pub mount: Option<String>,
}

impl PluginEntry {
    pub fn from_command(command: infrastructure::plugins::PluginCommand) -> Self {
        Self {
            scope: match command.scope {
                infrastructure::plugins::CommandScope::Box => Scope::Box,
                infrastructure::plugins::CommandScope::Tab => Scope::Tab,
                infrastructure::plugins::CommandScope::Mount => Scope::Mount,
            },
            name: command.id,
            description: command.description,
            keys: command.default_keys,
            plugin: command.plugin,
            mount: command.mount,
        }
    }

    /// Where the entry's keys must be unique: its scope, or for a mount command, its mount.
    fn slot(&self) -> String {
        match (self.scope, &self.plugin, &self.mount) {
            (Scope::Mount, Some(plugin), Some(mount)) => format!("mount/{plugin}/{mount}"),
            (scope, ..) => scope.section().to_owned(),
        }
    }
}

pub struct Shortcut {
    pub description: String,
    pub binding: String,
}

/// Every bindable command. The defaults follow the tmux-style map in the planning docs.
#[rustfmt::skip]
const TABLE: &[Entry] = &[
    entry(S::Prefix, "box", C::BoxPrefix, &["ctrl-b"], "Box prefix"),
    entry(S::Prefix, "tab", C::TabPrefix, &["ctrl-s"], "Tab prefix"),
    entry(S::Box, "new", C::BoxNew, &["c"], "New box"),
    entry(S::Box, "pick", C::BoxPick, &["s"], "Pick or reopen a box"),
    entry(S::Box, "detach", C::BoxDetach, &["x"], "Detach box"),
    entry(S::Box, "runs", C::BoxRuns, &["d"], "Open DAG runs"),
    entry(S::Box, "agents", C::BoxAgents, &["a"], "Open agent tree"),
    entry(S::Box, "talk", C::BoxTalk, &["m"], "Open your inbox"),
    entry(S::Box, "reload", C::Reload, &["r"], "Reload configuration"),
    entry(S::Box, "color_scheme", C::BoxColorScheme, &["t"], "Choose color scheme"),
    entry(S::Box, "setup", C::BoxSetup, &["i"], "Shell integration setup"),
    entry(S::Box, "quit", C::Quit, &["q"], "Quit"),
    entry(S::Box, "help", C::Help, &["?"], "Keyboard shortcuts"),
    entry(S::Box, "palette", C::Palette, &["p"], "Open command palette"),
    entry(S::Tab, "new", C::TabNew, &["c"], "New tab"),
    entry(
        S::Tab,
        "worktree",
        C::TabWorktree,
        &["t"],
        "New tab in a new worktree",
    ),
    entry(S::Tab, "pick", C::TabPick, &["w"], "Pick tab"),
    entry(S::Tab, "recover", C::TabRecover, &["r"], "Recover session"),
    entry(S::Tab, "end", C::TabEnd, &["x"], "End session"),
    entry(S::Tab, "detach", C::TabDetach, &["d"], "Detach tab and keep session running"),
    entry(
        S::Tab,
        "paths",
        C::TabPaths,
        &["y"],
        "Open the status bar copy menu",
    ),
    entry(S::Tab, "next", C::TabNext, &["n"], "Next tab"),
    entry(S::Tab, "previous", C::TabPrevious, &["p"], "Previous tab"),
    entry(S::Tab, "last", C::TabLast, &["l"], "Previously active tab"),
    entry(S::Tab, "open_link", C::TabOpenLink, &["o"], "Number the links on screen"),
    entry(S::Tab, "preview", C::TabPreview, &["v"], "Focus the preview pane"),
    entry(S::Tab, "zoom_in", C::TerminalZoomIn, &["+", "="], "Bigger terminal text"),
    entry(S::Tab, "zoom_out", C::TerminalZoomOut, &["-"], "Smaller terminal text"),
    entry(S::Tab, "zoom_reset", C::TerminalZoomReset, &["0"], "Terminal text at its configured size"),
    entry(S::Tab, "help", C::Help, &["?"], "Keyboard shortcuts"),
    entry(
        S::Picker,
        "up",
        C::PickerUp,
        &["up", "ctrl-k", "ctrl-p"],
        "Move up",
    ),
    entry(
        S::Picker,
        "down",
        C::PickerDown,
        &["down", "ctrl-j", "ctrl-n"],
        "Move down",
    ),
    entry(S::Picker, "select", C::PickerSelect, &["enter"], "Choose"),
    entry(S::Picker, "cancel", C::PickerCancel, &["escape"], "Close"),
    entry(
        S::Picker,
        "complete",
        C::PickerComplete,
        &["tab"],
        "Complete directory",
    ),
    entry(S::Dialog, "up", C::DialogUp, &["k", "h", "left"], "Move up"),
    entry(
        S::Dialog,
        "down",
        C::DialogDown,
        &["j", "l", "right"],
        "Move down",
    ),
    entry(S::AgentTree, "collapse", C::AgentCollapse, &["ctrl-h"], "Collapse branch or select parent"),
    entry(S::AgentTree, "expand", C::AgentExpand, &["ctrl-l"], "Expand branch or select child"),
    entry(S::AgentTree, "show_finished", C::ToggleFinished, &["ctrl-f"], "Show or hide exited and done agents"),
    entry(S::AgentTree, "talk", C::AgentTalk, &["ctrl-t"], "Open talk for the selected agent"),
    entry(S::Talk, "compose", C::TalkCompose, &["ctrl-n"], "Compose to the selected agent"),
    entry(S::Talk, "reply", C::TalkReply, &["ctrl-r"], "Reply in the selected thread"),
    entry(S::AgentTree, "end", C::EndWorker, &["ctrl-x"], "End the selected worker's terminal session"),
    entry(S::Runs, "show_finished", C::ToggleFinished, &["ctrl-f"], "Show or hide completed and archived runs"),
    entry(S::AgentTree, "pause", C::PauseAgent, &["ctrl-z"], "Pause or resume the selected agent's processes"),
    entry(S::AgentTree, "pause_all_except", C::PauseAllExcept, &["ctrl-shift-z"], "Emergency: pause every other agent, keeping the selected one and this terminal's agent running"),
    entry(S::Runs, "archive", C::ArchiveRun, &["ctrl-x"], "Archive or unarchive the selected run"),
    entry(S::Runs, "pause", C::PauseRun, &["ctrl-z"], "Pause or resume the selected run's workers and dispatching"),
    entry(S::Dag, "up", C::DagUp, &["up", "k"], "Select task above"),
    entry(S::Dag, "down", C::DagDown, &["down", "j"], "Select task below"),
    entry(S::Dag, "left", C::DagLeft, &["left", "h"], "Select task to the left"),
    entry(S::Dag, "right", C::DagRight, &["right", "l"], "Select task to the right"),
    entry(S::Dag, "zoom_in", C::DagZoomIn, &["+"], "Zoom in"),
    entry(S::Dag, "zoom_out", C::DagZoomOut, &["-"], "Zoom out"),
    entry(S::Dag, "open", C::DagOpen, &["enter", "o"], "Open assigned worker terminal"),
    entry(S::Dag, "talk", C::AgentTalk, &["t"], "Open talk for the selected task's agent"),
    entry(S::Dag, "artifact", C::DagArtifact, &["p"], "Preview the selected task's artifact, then 1–9 to pick"),
    entry(S::Dag, "start_now", C::DagStartNow, &["s"], "Start the selected queued task now, over the worker budget"),
    entry(S::Dag, "close", C::DagClose, &["escape"], "Close task graph"),
    entry(S::Panel, "up", C::PanelUp, &["k", "up"], "Scroll the panel up"),
    entry(S::Panel, "down", C::PanelDown, &["j", "down"], "Scroll the panel down"),
    entry(S::Panel, "close", C::PanelClose, &["escape"], "Close the panel"),
    entry(S::Mount, "focus_next", C::MountFocusNext, &["tab"], "Focus the next item in a plugin panel"),
    entry(S::Mount, "focus_previous", C::MountFocusPrevious, &["shift-tab"], "Focus the previous item in a plugin panel"),
    entry(S::Preview, "previous", C::PreviewPrevious, &["h", "left"], "Previous preview"),
    entry(S::Preview, "next", C::PreviewNext, &["l", "right"], "Next preview"),
    entry(S::Preview, "close", C::PreviewClose, &["escape", "x"], "Close preview"),
    entry(S::Preview, "play", C::PreviewPlay, &["space"], "Play or pause video"),
    entry(S::Preview, "back", C::PreviewBack, &[","], "Back 5 seconds"),
    entry(S::Preview, "forward", C::PreviewForward, &["."], "Forward 5 seconds"),
    entry(S::Preview, "scroll_down", C::PreviewScrollDown, &["j", "down"], "Scroll page down"),
    entry(S::Preview, "scroll_up", C::PreviewScrollUp, &["k", "up"], "Scroll page up"),
    entry(S::Preview, "reload", C::PreviewReload, &["r"], "Reload page"),
    entry(S::Preview, "interact", C::PreviewInteract, &["i"], "Type into the page"),
    entry(S::Preview, "exit", C::PreviewExit, &["tab"], "Back to the terminal"),
    entry(S::Hints, "search", C::HintSearch, &["s"], "Search links and published artifacts"),
    entry(S::Hints, "cancel", C::HintCancel, &["escape"], "Hide the numbers"),
    entry(S::Terminal, "copy", C::TerminalCopy, &["ctrl-shift-c"], "Copy the selection"),
    entry(S::Terminal, "paste", C::TerminalPaste, &["ctrl-shift-v"], "Paste, bracketed if the program asks"),
    entry(S::Terminal, "scroll_line_up", C::TerminalScrollLineUp, &["ctrl-shift-up"], "Scroll the scrollback up a line"),
    entry(S::Terminal, "scroll_line_down", C::TerminalScrollLineDown, &["ctrl-shift-down"], "Scroll the scrollback down a line"),
    entry(S::Terminal, "scroll_page_up", C::TerminalScrollPageUp, &["shift-pageup"], "Scroll the scrollback up a page"),
    entry(S::Terminal, "scroll_page_down", C::TerminalScrollPageDown, &["shift-pagedown"], "Scroll the scrollback down a page"),
    entry(S::Terminal, "scroll_top", C::TerminalScrollTop, &["shift-home"], "Scroll to the top of the scrollback"),
    entry(S::Terminal, "scroll_bottom", C::TerminalScrollBottom, &["shift-end"], "Scroll back to the prompt"),
    entry(S::Terminal, "select_all", C::TerminalSelectAll, &["ctrl-shift-a"], "Select the screen and scrollback"),
    entry(S::Terminal, "find", C::Find, &["ctrl-shift-f"], "Find in the terminal and its scrollback"),
    entry(S::Find, "next", C::FindNext, &["enter", "f3"], "Next match, toward older output"),
    entry(S::Find, "previous", C::FindPrev, &["shift-enter", "shift-f3"], "Previous match, toward newer output"),
    entry(S::Find, "close", C::FindClose, &["escape"], "Close the find bar"),
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Key {
    key: String,
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
}

impl Key {
    pub fn parse(text: &str) -> Result<Self> {
        let mut key = Self {
            key: String::new(),
            control: false,
            alt: false,
            shift: false,
            platform: false,
        };
        // A trailing "-" is the minus key itself, as in "ctrl--".
        let (modifiers, name) = match text.strip_suffix('-') {
            Some(rest) if rest.is_empty() || rest.ends_with('-') => {
                (rest.trim_end_matches('-'), "-")
            }
            _ => text.rsplit_once('-').unwrap_or(("", text)),
        };
        for modifier in modifiers.split('-').filter(|part| !part.is_empty()) {
            match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => key.control = true,
                "alt" => key.alt = true,
                "shift" => key.shift = true,
                "super" | "cmd" | "platform" => key.platform = true,
                other => bail!("Unknown modifier {other:?} in key {text:?}"),
            }
        }
        if name.is_empty() {
            bail!("Key {text:?} has no key name");
        }
        key.key = match name.to_ascii_lowercase().as_str() {
            "esc" => "escape".into(),
            "return" => "enter".into(),
            "spacebar" => "space".into(),
            _ if name.chars().count() == 1 => name.into(),
            lower => lower.into(),
        };
        Ok(key)
    }

    pub fn matches(&self, stroke: &Keystroke) -> bool {
        let mods = stroke.modifiers;
        if mods.control != self.control || mods.alt != self.alt || mods.platform != self.platform {
            return false;
        }
        // Symbols such as "?" arrive as shifted keys, so match the typed character directly.
        if !self.control && !self.alt && stroke.key_char.as_deref() == Some(self.key.as_str()) {
            return true;
        }
        mods.shift == self.shift && stroke.key.eq_ignore_ascii_case(&self.key)
    }

    /// A label such as `Ctrl+B`, `↑` or `?`.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        for (on, name) in [
            (self.control, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.platform, "Super"),
        ] {
            if on {
                parts.push(name.to_owned());
            }
        }
        let name = match self.key.as_str() {
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "enter" => "Enter".to_owned(),
            "escape" => "Esc".to_owned(),
            "tab" => "Tab".to_owned(),
            "space" => "Space".to_owned(),
            key if self.control || self.alt || self.platform => key.to_uppercase(),
            key => key.to_owned(),
        };
        parts.push(name);
        parts.join("+")
    }
}

#[derive(Clone, Debug)]
pub struct Keymap {
    bindings: Vec<(Scope, Command, Vec<Key>)>,
    plugins: Vec<PluginEntry>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::from_config(&defaults(), &[]).expect("default key bindings are valid")
    }
}

/// Reads a key value: one key name or a list of them.
fn parse_keys(value: &Value, path: &str) -> Result<Vec<Key>> {
    let keys: Result<Vec<_>> = match value {
        Value::String(key) => vec![Key::parse(key)].into_iter().collect(),
        Value::Array(keys) => keys
            .iter()
            .map(|key| match key {
                Value::String(key) => Key::parse(key),
                _ => bail!("must list key names"),
            })
            .collect(),
        // Lua cannot tell an empty list from an empty table.
        Value::Object(map) if map.is_empty() => Ok(Vec::new()),
        _ => bail!("{path} must be a key name or a list of key names"),
    };
    keys.with_context(|| path.to_owned())
}

/// The default `keys` section, used to seed `config.lua`.
pub fn defaults() -> Value {
    let mut sections = Map::new();
    for entry in TABLE {
        let section = sections
            .entry(entry.scope.section())
            .or_insert_with(|| json!({}));
        section[entry.name] = json!(entry.keys);
    }
    Value::Object(sections)
}

impl Keymap {
    /// Reads `keys` and the plugin commands the plugin host recorded in the sections.
    pub fn from_sections(config: &infrastructure::config::Sections) -> Result<Self> {
        let plugins = infrastructure::plugins::plugin_commands(config)
            .map_err(anyhow::Error::msg)
            .context("Read plugin commands")?
            .into_iter()
            .map(PluginEntry::from_command)
            .collect::<Vec<_>>();
        Self::from_config(config.get(SECTION).unwrap_or(&Value::Null), &plugins)
            .context("Read keys from config.lua")
    }

    /// Resolve a `keys` value. Missing entries keep their defaults; unknown ones are errors.
    /// Plugin commands are named by id in their scope's table.
    ///
    /// A plugin's default key that collides with another command is dropped, so a new
    /// plugin cannot break a working config. A collision set in config.lua is an error.
    pub fn from_config(value: &Value, plugins: &[PluginEntry]) -> Result<Self> {
        if plugins.len() > usize::from(PluginCommandId::MAX) {
            bail!("Too many plugin commands");
        }
        let empty = Map::new();
        let sections = match value {
            Value::Null => &empty,
            Value::Object(sections) => sections,
            _ => bail!("keys must be a table"),
        };
        for (section, names) in sections {
            let Some(names) = names.as_object() else {
                bail!("keys.{section} must be a table");
            };
            for name in names.keys() {
                let builtin = TABLE
                    .iter()
                    .any(|entry| entry.scope.section() == section && entry.name == name);
                let plugin = plugins
                    .iter()
                    .any(|entry| entry.scope.section() == section && entry.name == *name);
                if !builtin && !plugin {
                    bail!("keys.{section}.{name} is not a command");
                }
            }
        }
        let mut bindings = Vec::new();
        let mut seen = BTreeMap::new();
        for entry in TABLE {
            let path = format!("keys.{}.{}", entry.scope.section(), entry.name);
            let keys = match sections
                .get(entry.scope.section())
                .and_then(|section| section.get(entry.name))
            {
                None => entry
                    .keys
                    .iter()
                    .map(|key| Key::parse(key))
                    .collect::<Result<_>>()
                    .with_context(|| path.clone())?,
                Some(value) => parse_keys(value, &path)?,
            };
            for key in &keys {
                let scopes: &[Scope] = match entry.scope {
                    Scope::Picker => &[Scope::Picker, Scope::Dialog, Scope::AgentTree, Scope::Runs],
                    _ => std::slice::from_ref(&entry.scope),
                };
                for scope in scopes {
                    if let Some((other, command)) = seen.insert(
                        (scope.section().to_owned(), key.label()),
                        (path.clone(), entry.command),
                    ) && command != entry.command
                    {
                        bail!("{} is bound to both {other} and {path}", key.label());
                    }
                }
            }
            bindings.push((entry.scope, entry.command, keys));
        }
        for (index, entry) in plugins.iter().enumerate() {
            let command = Command::Plugin(index as PluginCommandId);
            let path = format!("keys.{}[{:?}]", entry.scope.section(), entry.name);
            if TABLE
                .iter()
                .any(|builtin| builtin.scope == entry.scope && builtin.name == entry.name)
                || plugins[..index]
                    .iter()
                    .any(|other| other.scope == entry.scope && other.name == entry.name)
            {
                bail!("{path} is registered twice");
            }
            let defaults = json!(entry.keys);
            let configured = sections
                .get(entry.scope.section())
                .and_then(|section| section.get(&entry.name))
                .filter(|value| **value != defaults);
            let keys = match configured {
                Some(value) => parse_keys(value, &path)?,
                None => entry
                    .keys
                    .iter()
                    // A plugin's invalid default leaves the command without that key.
                    .filter_map(|key| Key::parse(key).ok())
                    .collect(),
            };
            let mut kept = Vec::new();
            for key in keys {
                let slot = (entry.slot(), key.label());
                // A mount command can't take the key that closes panels or a mount built-in.
                let shared = (entry.scope == Scope::Mount)
                    .then(|| {
                        seen.get(&(Scope::Mount.section().to_owned(), key.label()))
                            .or_else(|| {
                                seen.get(&(Scope::Panel.section().to_owned(), key.label()))
                                    .filter(|(_, command)| *command == Command::PanelClose)
                            })
                    })
                    .flatten()
                    .cloned();
                match shared.as_ref().or_else(|| seen.get(&slot)) {
                    Some((_, other)) if *other == command => {}
                    Some((other, _)) if configured.is_some() => {
                        bail!("{} is bound to both {other} and {path}", key.label());
                    }
                    Some(_) => continue,
                    None => {
                        seen.insert(slot, (path.clone(), command));
                    }
                }
                kept.push(key);
            }
            bindings.push((entry.scope, command, kept));
        }
        Ok(Self {
            bindings,
            plugins: plugins.to_vec(),
        })
    }

    /// The plugin command behind a [`Command::Plugin`] id.
    pub fn plugin(&self, id: PluginCommandId) -> Option<&PluginEntry> {
        self.plugins.get(usize::from(id))
    }

    /// The mount-scoped plugin command a key press runs while `plugin`'s `mount` has focus.
    pub fn mount_command(&self, plugin: &str, mount: &str, stroke: &Keystroke) -> Option<Command> {
        self.bindings
            .iter()
            .filter(|(scope, command, _)| {
                *scope == Scope::Mount
                    && matches!(command, Command::Plugin(id) if self.plugin(*id).is_some_and(
                        |entry| entry.plugin.as_deref() == Some(plugin)
                            && entry.mount.as_deref() == Some(mount)
                    ))
            })
            .find(|(.., keys)| keys.iter().any(|key| key.matches(stroke)))
            .map(|(_, command, _)| *command)
    }

    /// The command a key press runs in `scope`, including shared picker bindings. Plugin
    /// commands of [`Scope::Mount`] need their mount; see [`Keymap::mount_command`].
    pub fn command(&self, scope: Scope, stroke: &Keystroke) -> Option<Command> {
        let find = |scope: Scope| {
            self.bindings
                .iter()
                .filter(|(entry, command, _)| {
                    *entry == scope
                        && !(scope == Scope::Mount && matches!(command, Command::Plugin(_)))
                })
                .find(|(.., keys)| keys.iter().any(|key| key.matches(stroke)))
                .map(|(_, command, _)| *command)
        };
        match scope {
            Scope::Dialog | Scope::AgentTree | Scope::Runs => {
                find(Scope::Picker).or_else(|| find(scope))
            }
            Scope::Talk => find(Scope::Talk)
                .or_else(|| find(Scope::Picker))
                .or_else(|| find(Scope::Dialog)),
            scope => find(scope),
        }
    }

    /// Labels for a command's keys, such as `j/↓`.
    pub fn keys(&self, scope: Scope, command: Command) -> String {
        self.bindings
            .iter()
            .filter(|(entry, bound, _)| *entry == scope && *bound == command)
            .flat_map(|(.., keys)| keys.iter().map(Key::label))
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The label of a command's first key, for short hints.
    pub fn first(&self, scope: Scope, command: Command) -> String {
        self.bindings
            .iter()
            .find(|(entry, bound, _)| *entry == scope && *bound == command)
            .and_then(|(.., keys)| keys.first())
            .map_or_else(|| "(unbound)".to_owned(), Key::label)
    }

    /// Every bindable command, in table order, then plugin commands named by their id, such
    /// as `dashboard.open`.
    pub fn entries(&self) -> impl Iterator<Item = CommandEntry<'_>> {
        let builtin = TABLE.iter().map(|entry| CommandEntry {
            scope: entry.scope,
            command: entry.command,
            name: format!("{}.{}", entry.scope.section(), entry.name),
            description: entry.description,
        });
        let plugins = self
            .plugins
            .iter()
            .enumerate()
            .map(|(index, entry)| CommandEntry {
                scope: entry.scope,
                command: Command::Plugin(index as PluginCommandId),
                name: entry.name.clone(),
                description: &entry.description,
            });
        builtin.chain(plugins)
    }

    /// The commands the palette runs: box and tab commands, each once, without the palette.
    pub fn palette_entries(&self) -> Vec<CommandEntry<'_>> {
        let mut entries: Vec<CommandEntry<'_>> = Vec::new();
        for entry in self.entries() {
            if matches!(entry.scope, Scope::Box | Scope::Tab)
                && entry.command != Command::Palette
                && !entries.iter().any(|seen| seen.command == entry.command)
            {
                entries.push(entry);
            }
        }
        entries
    }

    /// The full key sequence for a box or tab command, such as `Ctrl+B then p`. Empty when
    /// the command or its prefix is unbound.
    pub fn binding(&self, scope: Scope, command: Command) -> String {
        let prefix = match scope {
            Scope::Box => self.keys(Scope::Prefix, C::BoxPrefix),
            Scope::Tab => self.keys(Scope::Prefix, C::TabPrefix),
            _ => return self.keys(scope, command),
        };
        let keys = self.keys(scope, command);
        if prefix.is_empty() || keys.is_empty() {
            return String::new();
        }
        format!("{prefix} then {keys}")
    }

    /// Shortcut help generated from the current bindings.
    pub fn help(&self) -> Vec<Shortcut> {
        let prefix = |command| self.keys(Scope::Prefix, command);
        let (box_prefix, tab_prefix) = (prefix(C::BoxPrefix), prefix(C::TabPrefix));
        let open_links = self.keys(Scope::Tab, C::TabOpenLink);
        let hints = format!("{tab_prefix} then {open_links}, then");
        let mut shortcuts = Vec::new();
        let mut add = |description, binding| {
            shortcuts.push(Shortcut {
                description,
                binding,
            })
        };
        if !box_prefix.is_empty() {
            add("Switch box".into(), format!("{box_prefix} then 1–9, 0"));
        }
        if !tab_prefix.is_empty() {
            add("Select tab".into(), format!("{tab_prefix} then 1–9"));
        }
        if !tab_prefix.is_empty() && !open_links.is_empty() {
            add("Open the numbered link".into(), format!("{hints} 1–9"));
        }
        for entry in TABLE {
            let keys = self.keys(entry.scope, entry.command);
            if keys.is_empty() {
                continue;
            }
            let binding = match entry.scope {
                Scope::Box | Scope::Tab => match self.binding(entry.scope, entry.command) {
                    binding if binding.is_empty() => continue,
                    binding => binding,
                },
                Scope::Picker => format!("In pickers: {keys}"),
                Scope::Dialog => format!("In dialogs without search: {keys}"),
                Scope::AgentTree => format!("In the agent tree: {keys}"),
                Scope::Talk => format!("In talk: {keys}"),
                Scope::Runs => format!("In the run picker: {keys}"),
                Scope::Dag => format!("In the task graph: {keys}"),
                Scope::Panel => format!("In panels such as the dashboard: {keys}"),
                Scope::Mount => format!("In plugin panels: {keys}"),
                Scope::Preview => format!("In the preview pane: {keys}"),
                Scope::Terminal => format!("In the terminal: {keys}"),
                Scope::Find => format!("In the find bar: {keys}"),
                Scope::Hints if !tab_prefix.is_empty() && !open_links.is_empty() => {
                    format!("{hints} {keys}")
                }
                _ => continue,
            };
            add(entry.description.to_owned(), binding);
        }
        for (index, entry) in self.plugins.iter().enumerate() {
            let binding = self.binding(entry.scope, Command::Plugin(index as PluginCommandId));
            if binding.is_empty() {
                continue;
            }
            let binding = match (entry.scope, &entry.plugin) {
                (Scope::Mount, Some(plugin)) => format!("In the {plugin} plugin: {binding}"),
                _ => binding,
            };
            add(entry.description.clone(), binding);
        }
        shortcuts
    }
}

/// The kind of value a host command argument takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArgKind {
    Text,
    Path,
}

/// What a v2 plugin can run with `commands.run`: each id stands for a keymap command a user
/// runs, with the choice the user would make in it passed as one typed argument.
#[rustfmt::skip]
const HOST_COMMANDS: &[(&str, Command, &str, ArgKind)] = &[
    // The copy picker behind `tab.paths`, with the chosen text.
    ("clipboard.copy", C::TabPaths, "text", ArgKind::Text),
    // The run picker behind `box.runs`, with the chosen run.
    ("dag.open-run", C::BoxRuns, "run", ArgKind::Text),
    // The box picker behind `box.pick`, with the chosen box.
    ("box.focus", C::BoxPick, "box", ArgKind::Text),
    // A file opened in the preview pane, as `tab.preview` shows it.
    ("preview.open", C::TabPreview, "path", ArgKind::Path),
    // An artifact link, as `tab.open_link` opens it.
    ("artifact.open", C::TabOpenLink, "uri", ArgKind::Text),
];

/// A plugin's `commands.run` request, checked and typed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostCommand {
    Copy(String),
    OpenRun(String),
    FocusBox(String),
    OpenPreview(std::path::PathBuf),
    OpenArtifact(String),
}

impl HostCommand {
    /// Checks the id and its one argument: unknown ids and missing, extra, duplicate or
    /// mistyped arguments fail.
    pub fn parse(request: &domain::plugin::CommandRequest) -> Result<Self> {
        use domain::plugin::ArgValue;
        let Some(&(id, _, name, kind)) = HOST_COMMANDS.iter().find(|(id, ..)| *id == request.id)
        else {
            bail!("`{}` is not a command plugins can run", request.id);
        };
        let [arg] = request.args.as_slice() else {
            bail!("`{id}` takes exactly one argument, `{name}`");
        };
        if arg.name != name {
            bail!("`{id}` takes `{name}`, not `{}`", arg.name);
        }
        let value = match (kind, &arg.value) {
            (ArgKind::Text, ArgValue::Text(text)) if !text.is_empty() => text.clone(),
            (ArgKind::Path, ArgValue::Path(path)) if std::path::Path::new(path).is_absolute() => {
                path.clone()
            }
            (ArgKind::Text, _) => bail!("`{id}` needs `{name}` as non-empty text"),
            (ArgKind::Path, _) => bail!("`{id}` needs `{name}` as an absolute path"),
        };
        Ok(match id {
            "clipboard.copy" => Self::Copy(value),
            "dag.open-run" => Self::OpenRun(value),
            "box.focus" => Self::FocusBox(value),
            "preview.open" => Self::OpenPreview(value.into()),
            _ => Self::OpenArtifact(value),
        })
    }

    /// A check for `DesktopServices`, which runs on the plugin worker.
    pub fn check(request: &domain::plugin::CommandRequest) -> Result<()> {
        Self::parse(request).map(drop)
    }

    /// The keymap command a user runs for the same thing.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn command(&self) -> Command {
        let id = match self {
            Self::Copy(_) => "clipboard.copy",
            Self::OpenRun(_) => "dag.open-run",
            Self::FocusBox(_) => "box.focus",
            Self::OpenPreview(_) => "preview.open",
            Self::OpenArtifact(_) => "artifact.open",
        };
        HOST_COMMANDS
            .iter()
            .find(|(host, ..)| *host == id)
            .map(|&(_, command, ..)| command)
            .expect("every host command is in the table")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(text: &str) -> Keystroke {
        Keystroke::parse(text).unwrap()
    }

    #[test]
    fn terminal_link_click_preserves_selection_and_preview_gestures() {
        for (modifiers, browser, preview) in [
            (Modifiers::default(), None, Some(C::TerminalOpenLink)),
            (
                stroke("ctrl-a").modifiers,
                Some(C::TerminalOpenLink),
                Some(C::TerminalOpenLink),
            ),
            (stroke("shift-a").modifiers, None, None),
            (stroke("ctrl-shift-a").modifiers, None, None),
        ] {
            assert_eq!(Command::terminal_link(modifiers, true), browser);
            assert_eq!(Command::terminal_link(modifiers, false), preview);
        }
    }

    #[test]
    fn defaults_follow_the_documented_map() {
        let keymap = Keymap::default();
        assert_eq!(
            keymap.command(Scope::Prefix, &stroke("ctrl-s")),
            Some(C::TabPrefix)
        );
        assert_eq!(keymap.command(Scope::Tab, &stroke("l")), Some(C::TabLast));
        assert_eq!(keymap.command(Scope::Picker, &stroke("j")), None);
        assert_eq!(
            keymap.command(Scope::Dialog, &stroke("j")),
            Some(C::DialogDown)
        );
        assert_eq!(
            keymap.command(Scope::Dialog, &stroke("down")),
            Some(C::PickerDown)
        );
        assert_eq!(keymap.command(Scope::Prefix, &stroke("ctrl-shift-s")), None);
        for (key, command) in [
            ("escape", C::PreviewClose),
            ("x", C::PreviewClose),
            ("tab", C::PreviewExit),
        ] {
            assert_eq!(keymap.command(Scope::Preview, &stroke(key)), Some(command));
        }
    }

    #[test]
    fn terminal_scrolling_is_commands() {
        let keymap = Keymap::default();
        for (key, command) in [
            ("ctrl-shift-up", C::TerminalScrollLineUp),
            ("ctrl-shift-down", C::TerminalScrollLineDown),
            ("shift-pageup", C::TerminalScrollPageUp),
            ("shift-pagedown", C::TerminalScrollPageDown),
            ("shift-home", C::TerminalScrollTop),
            ("shift-end", C::TerminalScrollBottom),
        ] {
            assert_eq!(keymap.command(Scope::Terminal, &stroke(key)), Some(command));
        }
        // Unshifted paging stays with the program.
        assert_eq!(keymap.command(Scope::Terminal, &stroke("pageup")), None);
    }

    #[test]
    fn terminal_copy_and_paste_are_commands() {
        let keymap = Keymap::default();
        assert_eq!(
            keymap.command(Scope::Terminal, &stroke("ctrl-shift-c")),
            Some(C::TerminalCopy)
        );
        assert_eq!(
            keymap.command(Scope::Terminal, &stroke("ctrl-shift-v")),
            Some(C::TerminalPaste)
        );
        // Plain Ctrl+C and Ctrl+V stay with the program.
        assert_eq!(keymap.command(Scope::Terminal, &stroke("ctrl-c")), None);
        assert_eq!(keymap.command(Scope::Terminal, &stroke("ctrl-v")), None);
        let help = keymap.help();
        assert!(
            help.iter()
                .any(|shortcut| shortcut.description == "Copy the selection"
                    && shortcut.binding == "In the terminal: Ctrl+Shift+C")
        );
        let custom =
            Keymap::from_config(&json!({ "terminal": { "paste": "shift-insert" } }), &[]).unwrap();
        assert_eq!(
            custom.command(Scope::Terminal, &stroke("shift-insert")),
            Some(C::TerminalPaste)
        );
        assert_eq!(
            custom.command(Scope::Terminal, &stroke("ctrl-shift-v")),
            None
        );
    }

    #[test]
    fn talk_bindings_support_keyboard_navigation_and_lua_overrides() -> Result<()> {
        let defaults = [(SECTION.into(), super::defaults())];
        let config = tempfile::NamedTempFile::new()?;
        std::fs::write(config.path(), r#"keys.agent_tree.talk = "ctrl-y""#)?;
        let keymap =
            Keymap::from_sections(&infrastructure::config::load_from(config.path(), defaults)?)?;
        for (scope, key, command) in [
            (Scope::AgentTree, "ctrl-y", C::AgentTalk),
            (Scope::Box, "m", C::BoxTalk),
            (Scope::Dag, "t", C::AgentTalk),
            (Scope::Talk, "ctrl-n", C::TalkCompose),
            (Scope::Talk, "ctrl-r", C::TalkReply),
            (Scope::Talk, "enter", C::PickerSelect),
            (Scope::Talk, "escape", C::PickerCancel),
            (Scope::Talk, "up", C::PickerUp),
            (Scope::Talk, "down", C::PickerDown),
            (Scope::Talk, "ctrl-k", C::PickerUp),
            (Scope::Talk, "ctrl-j", C::PickerDown),
            (Scope::Talk, "h", C::DialogUp),
            (Scope::Talk, "j", C::DialogDown),
            (Scope::Talk, "k", C::DialogUp),
            (Scope::Talk, "l", C::DialogDown),
            (Scope::Talk, "left", C::DialogUp),
            (Scope::Talk, "right", C::DialogDown),
        ] {
            assert_eq!(keymap.command(scope, &stroke(key)), Some(command), "{key}");
        }
        assert_eq!(keymap.command(Scope::AgentTree, &stroke("ctrl-t")), None);
        Ok(())
    }

    #[test]
    fn orchestration_bindings_are_scoped_and_listed_in_help() {
        let keymap = Keymap::default();
        for (scope, key, command) in [
            (Scope::Box, "d", C::BoxRuns),
            (Scope::Box, "a", C::BoxAgents),
            (Scope::Tab, "d", C::TabDetach),
            (Scope::Tab, "+", C::TerminalZoomIn),
            (Scope::Tab, "=", C::TerminalZoomIn),
            (Scope::Tab, "-", C::TerminalZoomOut),
            (Scope::Tab, "0", C::TerminalZoomReset),
            (Scope::AgentTree, "ctrl-h", C::AgentCollapse),
            (Scope::AgentTree, "ctrl-l", C::AgentExpand),
            (Scope::AgentTree, "enter", C::PickerSelect),
            (Scope::AgentTree, "escape", C::PickerCancel),
            (Scope::AgentTree, "ctrl-f", C::ToggleFinished),
            (Scope::AgentTree, "ctrl-x", C::EndWorker),
            (Scope::Runs, "ctrl-f", C::ToggleFinished),
            (Scope::Runs, "ctrl-x", C::ArchiveRun),
            (Scope::AgentTree, "ctrl-z", C::PauseAgent),
            (Scope::AgentTree, "ctrl-shift-z", C::PauseAllExcept),
            (Scope::Runs, "ctrl-z", C::PauseRun),
            (Scope::Runs, "enter", C::PickerSelect),
            (Scope::Dag, "up", C::DagUp),
            (Scope::Dag, "k", C::DagUp),
            (Scope::Dag, "down", C::DagDown),
            (Scope::Dag, "j", C::DagDown),
            (Scope::Dag, "left", C::DagLeft),
            (Scope::Dag, "h", C::DagLeft),
            (Scope::Dag, "right", C::DagRight),
            (Scope::Dag, "l", C::DagRight),
            (Scope::Dag, "+", C::DagZoomIn),
            (Scope::Dag, "-", C::DagZoomOut),
            (Scope::Dag, "enter", C::DagOpen),
            (Scope::Dag, "o", C::DagOpen),
            (Scope::Dag, "p", C::DagArtifact),
            (Scope::Dag, "s", C::DagStartNow),
            (Scope::Dag, "escape", C::DagClose),
        ] {
            assert_eq!(keymap.command(scope, &stroke(key)), Some(command));
        }
        assert_eq!(keymap.command(Scope::AgentTree, &stroke("h")), None);
        assert_eq!(keymap.command(Scope::AgentTree, &stroke("left")), None);
        assert_eq!(keymap.command(Scope::Picker, &stroke("ctrl-f")), None);
        assert_eq!(keymap.command(Scope::Runs, &stroke("f")), None);
        assert_eq!(keymap.command(Scope::Picker, &stroke("ctrl-x")), None);
        assert_eq!(keymap.command(Scope::Runs, &stroke("x")), None);
        let help = keymap.help();
        for (description, binding) in [
            ("Open DAG runs", "Ctrl+B then d"),
            ("Open agent tree", "Ctrl+B then a"),
            ("Detach tab and keep session running", "Ctrl+S then d"),
            ("Bigger terminal text", "Ctrl+S then +/="),
            (
                "Open assigned worker terminal",
                "In the task graph: Enter/o",
            ),
            (
                "Preview the selected task's artifact, then 1–9 to pick",
                "In the task graph: p",
            ),
            (
                "Start the selected queued task now, over the worker budget",
                "In the task graph: s",
            ),
            (
                "Show or hide exited and done agents",
                "In the agent tree: Ctrl+F",
            ),
            (
                "Show or hide completed and archived runs",
                "In the run picker: Ctrl+F",
            ),
            (
                "Archive or unarchive the selected run",
                "In the run picker: Ctrl+X",
            ),
            (
                "End the selected worker's terminal session",
                "In the agent tree: Ctrl+X",
            ),
        ] {
            assert!(
                help.iter()
                    .any(|row| row.description == description && row.binding == binding)
            );
        }
    }

    #[test]
    fn config_overrides_merge_over_defaults() {
        let keymap = Keymap::from_config(
            &json!({
                "tab": { "next": ["n", "j"] },
                "box": { "runs": "g" },
                "dag": { "open": "space", "artifact": "a" },
                "agent_tree": { "expand": "ctrl-e", "end": "ctrl-d" },
                "runs": { "show_finished": "ctrl-g" },
                "prefix": { "tab": "ctrl-a" },
            }),
            &[],
        )
        .unwrap();
        assert_eq!(keymap.command(Scope::Tab, &stroke("j")), Some(C::TabNext));
        assert_eq!(
            keymap.command(Scope::Tab, &stroke("p")),
            Some(C::TabPrevious)
        );
        assert_eq!(
            keymap.command(Scope::Prefix, &stroke("ctrl-a")),
            Some(C::TabPrefix)
        );
        assert_eq!(keymap.command(Scope::Prefix, &stroke("ctrl-s")), None);
        assert_eq!(keymap.command(Scope::Box, &stroke("g")), Some(C::BoxRuns));
        assert_eq!(
            keymap.command(Scope::Dag, &stroke("space")),
            Some(C::DagOpen)
        );
        assert_eq!(keymap.command(Scope::Dag, &stroke("o")), None);
        assert_eq!(
            keymap.command(Scope::Dag, &stroke("a")),
            Some(C::DagArtifact)
        );
        assert_eq!(keymap.command(Scope::Dag, &stroke("p")), None);
        assert_eq!(
            keymap.command(Scope::AgentTree, &stroke("ctrl-e")),
            Some(C::AgentExpand)
        );
        assert_eq!(
            keymap.command(Scope::Runs, &stroke("ctrl-g")),
            Some(C::ToggleFinished)
        );
        assert_eq!(keymap.command(Scope::Runs, &stroke("ctrl-f")), None);
        assert_eq!(
            keymap.command(Scope::AgentTree, &stroke("ctrl-d")),
            Some(C::EndWorker)
        );
        assert_eq!(keymap.command(Scope::AgentTree, &stroke("ctrl-x")), None);
        assert_eq!(
            keymap.command(Scope::AgentTree, &stroke("ctrl-f")),
            Some(C::ToggleFinished)
        );
        assert!(
            keymap
                .help()
                .iter()
                .any(|row| row.description == "Next tab" && row.binding == "Ctrl+A then n/j")
        );
    }

    #[test]
    fn rejects_typos_and_conflicts() {
        for (config, message) in [
            (
                json!({ "tab": { "nxt": "j" } }),
                "keys.tab.nxt is not a command",
            ),
            (json!({ "tab": { "next": "p" } }), "bound to both"),
            (
                json!({ "agent_tree": { "expand": "down" } }),
                "bound to both",
            ),
            (json!({ "dag": { "artifact": "o" } }), "bound to both"),
            (
                json!({ "runs": { "show_finished": "ctrl-n" } }),
                "bound to both",
            ),
            (json!({ "tab": { "next": "hyper-j" } }), "Unknown modifier"),
            (json!({ "tab": { "next": 3 } }), "must be a key name"),
        ] {
            let error = format!("{:#}", Keymap::from_config(&config, &[]).unwrap_err());
            assert!(error.contains(message), "{error}");
        }
    }

    fn dashboard() -> infrastructure::plugins::PluginCommand {
        infrastructure::plugins::PluginCommand {
            id: "dashboard.open".into(),
            title: "Open dashboard".into(),
            description: "Open dashboard".into(),
            scope: infrastructure::plugins::CommandScope::Box,
            default_keys: vec!["o".into()],
            plugin: None,
            mount: None,
        }
    }

    fn plugin_keymap(
        lua: &str,
        commands: &[infrastructure::plugins::PluginCommand],
    ) -> Result<Keymap> {
        let mut keys = super::defaults();
        infrastructure::plugins::merge_command_keys(&mut keys, commands);
        let config = tempfile::NamedTempFile::new()?;
        std::fs::write(config.path(), lua)?;
        let mut sections =
            infrastructure::config::load_from(config.path(), [(SECTION.into(), keys)])?;
        sections.insert(
            infrastructure::plugins::PLUGIN_COMMANDS_SECTION.into(),
            serde_json::to_value(commands)?,
        );
        Keymap::from_sections(&sections)
    }

    #[test]
    fn plugin_commands_bind_by_id_and_remap_from_lua() -> Result<()> {
        let keymap = plugin_keymap("", &[dashboard()])?;
        let Some(C::Plugin(id)) = keymap.command(Scope::Box, &stroke("o")) else {
            panic!("o should run the plugin command");
        };
        assert_eq!(keymap.plugin(id).unwrap().name, "dashboard.open");
        assert!(
            keymap
                .help()
                .iter()
                .any(|row| row.description == "Open dashboard" && row.binding == "Ctrl+B then o")
        );

        let keymap = plugin_keymap(r#"keys.box["dashboard.open"] = "g""#, &[dashboard()])?;
        assert_eq!(keymap.command(Scope::Box, &stroke("o")), None);
        assert_eq!(keymap.command(Scope::Box, &stroke("g")), Some(C::Plugin(0)));
        assert_eq!(keymap.keys(Scope::Box, C::Plugin(0)), "g");
        assert!(
            keymap
                .help()
                .iter()
                .any(|row| row.description == "Open dashboard" && row.binding == "Ctrl+B then g")
        );

        let entry = keymap
            .palette_entries()
            .into_iter()
            .find(|entry| entry.command == C::Plugin(0))
            .expect("the palette lists plugin commands");
        assert_eq!(entry.name, "dashboard.open");
        assert_eq!(entry.description, "Open dashboard");
        assert_eq!(keymap.binding(Scope::Box, C::Plugin(0)), "Ctrl+B then g");

        let unbound = plugin_keymap(r#"keys.box["dashboard.open"] = {}"#, &[dashboard()])?;
        assert_eq!(unbound.command(Scope::Box, &stroke("o")), None);
        Ok(())
    }

    #[test]
    fn plugin_keys_reject_unknown_names_and_configured_conflicts() -> Result<()> {
        // Without the plugin loaded, its name is a typo like any other.
        let error = format!(
            "{:#}",
            plugin_keymap(r#"keys.box["dashboard.open"] = "g""#, &[]).unwrap_err()
        );
        assert!(error.contains("is not a command"), "{error}");
        let error = format!(
            "{:#}",
            plugin_keymap(r#"keys.box["dashboard.open"] = "c""#, &[dashboard()]).unwrap_err()
        );
        assert!(error.contains("bound to both keys.box.new"), "{error}");
        // A built-in rebound onto the plugin's configured key conflicts too.
        let error = format!(
            "{:#}",
            plugin_keymap(
                r#"keys.box.runs = "g"; keys.box["dashboard.open"] = "g""#,
                &[dashboard()]
            )
            .unwrap_err()
        );
        assert!(error.contains("bound to both"), "{error}");
        let mut twice = dashboard();
        twice.default_keys = vec!["z".into()];
        let error = format!(
            "{:#}",
            plugin_keymap("", &[dashboard(), twice]).unwrap_err()
        );
        assert!(error.contains("registered twice"), "{error}");
        Ok(())
    }

    #[test]
    fn mount_commands_bind_per_mount_and_keep_escape_for_closing() -> Result<()> {
        let mount = |plugin: &str, keys: &[&str]| PluginEntry {
            scope: Scope::Mount,
            name: format!("{plugin}.next"),
            description: "Next".into(),
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            plugin: Some(plugin.into()),
            mount: Some("main".into()),
        };
        let plugins = [mount("one", &["j", "escape"]), mount("two", &["j"])];
        let keymap = Keymap::from_config(&Value::Null, &plugins)?;
        assert_eq!(
            keymap.mount_command("one", "main", &stroke("j")),
            Some(C::Plugin(0))
        );
        assert_eq!(
            keymap.mount_command("two", "main", &stroke("j")),
            Some(C::Plugin(1))
        );
        assert_eq!(keymap.mount_command("one", "main", &stroke("escape")), None);
        assert_eq!(keymap.command(Scope::Mount, &stroke("j")), None);
        assert_eq!(
            keymap.command(Scope::Mount, &stroke("tab")),
            Some(C::MountFocusNext)
        );

        let rebound = json!({ "mount": { "one.next": "n" } });
        let keymap = Keymap::from_config(&rebound, &plugins)?;
        assert_eq!(
            keymap.mount_command("one", "main", &stroke("n")),
            Some(C::Plugin(0))
        );
        let clash = json!({ "mount": { "one.next": "escape" } });
        assert!(Keymap::from_config(&clash, &plugins).is_err());
        Ok(())
    }

    #[test]
    fn a_plugin_default_that_collides_is_dropped_not_fatal() -> Result<()> {
        let mut greedy = dashboard();
        greedy.id = "greedy.open".into();
        greedy.default_keys = vec!["c".into(), "z".into()];
        let keymap = plugin_keymap("", &[greedy])?;
        assert_eq!(keymap.command(Scope::Box, &stroke("c")), Some(C::BoxNew));
        assert_eq!(keymap.command(Scope::Box, &stroke("z")), Some(C::Plugin(0)));
        // A user who moves the built-in frees the key for nobody but themselves.
        let keymap = plugin_keymap(r#"keys.box.new = "n""#, &[dashboard()])?;
        assert_eq!(keymap.command(Scope::Box, &stroke("n")), Some(C::BoxNew));
        Ok(())
    }

    #[test]
    fn palette_lists_box_and_tab_commands_once_with_stable_names() {
        let keymap = Keymap::default();
        assert_eq!(keymap.command(Scope::Box, &stroke("p")), Some(C::Palette));
        let entries = keymap.palette_entries();
        assert!(
            entries
                .iter()
                .all(|entry| matches!(entry.scope, Scope::Box | Scope::Tab))
        );
        assert!(!entries.iter().any(|entry| entry.command == C::Palette));
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.command == C::Help)
                .count(),
            1
        );
        let new = entries
            .iter()
            .find(|entry| entry.command == C::BoxNew)
            .unwrap();
        assert_eq!(new.name, "box.new");
        assert_eq!(new.description, "New box");
        assert_eq!(keymap.binding(Scope::Box, C::BoxNew), "Ctrl+B then c");
        assert_eq!(keymap.binding(Scope::Tab, C::TabNext), "Ctrl+S then n");
        assert!(
            keymap
                .help()
                .iter()
                .any(|row| row.description == "Open command palette"
                    && row.binding == "Ctrl+B then p")
        );
        let unbound = Keymap::from_config(&json!({ "box": { "new": [] } }), &[]).unwrap();
        assert_eq!(unbound.binding(Scope::Box, C::BoxNew), "");
    }

    #[test]
    fn labels_and_symbols() {
        let help = Key::parse("?").unwrap();
        // Typing "?" arrives as shifted "/" with the typed character attached.
        let typed = Keystroke {
            modifiers: gpui::Modifiers {
                shift: true,
                ..Default::default()
            },
            key: "/".into(),
            key_char: Some("?".into()),
        };
        assert!(help.matches(&typed));
        assert!(!Key::parse("k").unwrap().matches(&stroke("shift-k")));
        assert_eq!(Key::parse("ctrl-b").unwrap().label(), "Ctrl+B");
        assert_eq!(Key::parse("ctrl--").unwrap().key, "-");
    }
}

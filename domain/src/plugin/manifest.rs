//! What a plugin declares about itself: mounts, commands, capabilities and settings.

use std::{collections::HashSet, error::Error, fmt};

/// Where a mount appears.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MountKind {
    /// An overlay panel, such as the dashboard.
    Panel,
    /// The status bar below the terminals. One owner at a time.
    TerminalBottom,
    /// The preview pane for local files with these lowercase extensions, without the dot.
    Preview { extensions: Vec<String> },
}

impl MountKind {
    /// Whether `html` nodes may appear in this mount. The bottom bar is too small for a
    /// web view.
    pub fn allows_html(&self) -> bool {
        matches!(self, Self::Panel | Self::Preview { .. })
    }
}

/// A place a plugin draws into.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mount {
    /// Unique within the plugin.
    pub id: String,
    pub title: String,
    pub kind: MountKind,
}

/// A host service a plugin must ask for in its manifest. See `HostCall::required`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Capability {
    QueryOverview,
    QueryActiveView,
    RunCommands,
    ReadMountFiles,
    Timers,
    Storage,
}

impl Capability {
    /// The capability's WIT name, such as `query-overview`.
    pub fn name(self) -> &'static str {
        match self {
            Self::QueryOverview => "query-overview",
            Self::QueryActiveView => "query-active-view",
            Self::RunCommands => "run-commands",
            Self::ReadMountFiles => "read-mount-files",
            Self::Timers => "timers",
            Self::Storage => "storage",
        }
    }
}

/// Which keys reach a plugin command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandScope {
    /// After the box prefix. Delivered without a mount context.
    Box,
    /// After the tab prefix. Delivered without a mount context.
    Tab,
    /// Directly, while the plugin's mount with this id has focus.
    Mount(String),
}

/// A command a plugin adds to the keymap.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginCommand {
    /// `<plugin name>.<name>`.
    pub id: String,
    pub title: String,
    pub description: String,
    pub scope: CommandScope,
    pub default_keys: Vec<String>,
}

/// The config.lua table a plugin reads and its JSON defaults.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginSettings {
    pub key: String,
    pub defaults_json: String,
}

/// What a plugin is and where it draws.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub mounts: Vec<Mount>,
    pub commands: Vec<PluginCommand>,
    pub capabilities: Vec<Capability>,
    pub settings: Option<PluginSettings>,
}

/// Why a manifest was rejected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManifestError {
    /// Names use lowercase letters, digits and `-`, start with a letter, and have at most
    /// 64 characters.
    InvalidName(String),
    InvalidMountId(String),
    DuplicateMount(String),
    /// A plugin can claim the bottom bar once.
    SeveralTerminalBottomMounts,
    /// A preview mount needs at least one extension.
    NoPreviewExtensions {
        mount: String,
    },
    /// Extensions are lowercase letters and digits, without the dot.
    InvalidExtension(String),
    /// Two of the plugin's preview mounts claim the same extension.
    DuplicateExtension(String),
    /// Command ids are `<plugin name>.<name>`.
    UnprefixedCommand {
        id: String,
        prefix: String,
    },
    InvalidCommandId(String),
    DuplicateCommand(String),
    /// A mount-scoped command names a mount the manifest doesn't declare.
    UnknownCommandMount {
        command: String,
        mount: String,
    },
    EmptySettingsKey,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(
                f,
                "Plugin name `{name}` must be lowercase letters, digits and `-`, starting with a letter"
            ),
            Self::InvalidMountId(id) => write!(
                f,
                "Mount id `{id}` must be lowercase letters, digits, `-` and `_`"
            ),
            Self::DuplicateMount(id) => write!(f, "Mount id `{id}` is declared twice"),
            Self::SeveralTerminalBottomMounts => {
                write!(f, "A plugin can declare only one terminal-bottom mount")
            }
            Self::NoPreviewExtensions { mount } => {
                write!(f, "Preview mount `{mount}` names no file extensions")
            }
            Self::InvalidExtension(extension) => write!(
                f,
                "Extension `{extension}` must be lowercase letters and digits, without the dot"
            ),
            Self::DuplicateExtension(extension) => {
                write!(
                    f,
                    "Extension `{extension}` is claimed by two of the plugin's mounts"
                )
            }
            Self::UnprefixedCommand { id, prefix } => {
                write!(f, "Command `{id}` must start with `{prefix}`")
            }
            Self::InvalidCommandId(id) => write!(
                f,
                "Command id `{id}` must be lowercase letters, digits, `-`, `_` and `.`"
            ),
            Self::DuplicateCommand(id) => write!(f, "Command `{id}` is declared twice"),
            Self::UnknownCommandMount { command, mount } => {
                write!(
                    f,
                    "Command `{command}` is scoped to unknown mount `{mount}`"
                )
            }
            Self::EmptySettingsKey => write!(f, "The settings key is empty"),
        }
    }
}

impl Error for ManifestError {}

fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_word(value: &str, extra: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || extra.contains(&byte))
}

impl Manifest {
    /// Checks names, ids and the references between them. Conflicts with other plugins
    /// are the mount registry's job.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if !valid_name(&self.name) {
            return Err(ManifestError::InvalidName(self.name.clone()));
        }
        let mut mounts = HashSet::new();
        let mut extensions = HashSet::new();
        let mut bottom = false;
        for mount in &self.mounts {
            if !valid_word(&mount.id, b"-_") {
                return Err(ManifestError::InvalidMountId(mount.id.clone()));
            }
            if !mounts.insert(mount.id.as_str()) {
                return Err(ManifestError::DuplicateMount(mount.id.clone()));
            }
            match &mount.kind {
                MountKind::Panel => {}
                MountKind::TerminalBottom if bottom => {
                    return Err(ManifestError::SeveralTerminalBottomMounts);
                }
                MountKind::TerminalBottom => bottom = true,
                MountKind::Preview {
                    extensions: claimed,
                } => {
                    if claimed.is_empty() {
                        return Err(ManifestError::NoPreviewExtensions {
                            mount: mount.id.clone(),
                        });
                    }
                    for extension in claimed {
                        if !valid_word(extension, b"") {
                            return Err(ManifestError::InvalidExtension(extension.clone()));
                        }
                        if !extensions.insert(extension.as_str()) {
                            return Err(ManifestError::DuplicateExtension(extension.clone()));
                        }
                    }
                }
            }
        }
        let prefix = format!("{}.", self.name);
        let mut commands = HashSet::new();
        for command in &self.commands {
            let Some(rest) = command.id.strip_prefix(&prefix) else {
                return Err(ManifestError::UnprefixedCommand {
                    id: command.id.clone(),
                    prefix,
                });
            };
            if !valid_word(rest, b"-_.") {
                return Err(ManifestError::InvalidCommandId(command.id.clone()));
            }
            if !commands.insert(command.id.as_str()) {
                return Err(ManifestError::DuplicateCommand(command.id.clone()));
            }
            if let CommandScope::Mount(mount) = &command.scope
                && !mounts.contains(mount.as_str())
            {
                return Err(ManifestError::UnknownCommandMount {
                    command: command.id.clone(),
                    mount: mount.clone(),
                });
            }
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.key.trim().is_empty())
        {
            return Err(ManifestError::EmptySettingsKey);
        }
        Ok(())
    }

    pub fn mount(&self, id: &str) -> Option<&Mount> {
        self.mounts.iter().find(|mount| mount.id == id)
    }

    pub fn grants(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

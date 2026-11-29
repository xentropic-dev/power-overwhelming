//! Which plugin owns each mount.

use super::{Origin, PluginId};
use domain::plugin::{Manifest, ManifestError, Mount, MountKind};
use std::{collections::BTreeMap, error::Error, fmt, path::Path};

/// A slot only one plugin can fill. Panels aren't contested: each plugin opens its own.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum MountKey {
    TerminalBottom,
    /// A lowercase file extension without the dot.
    Preview(String),
}

impl fmt::Display for MountKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TerminalBottom => write!(f, "the bottom bar"),
            Self::Preview(extension) => write!(f, "previews of .{extension} files"),
        }
    }
}

/// A plugin's mount.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountOwner {
    pub plugin: PluginId,
    /// The plugin's manifest name.
    pub name: String,
    /// The mount id within the plugin.
    pub mount: String,
}

/// Two plugins claimed the same slot. `kept` owns it; `refused` doesn't get it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountConflict {
    pub key: MountKey,
    pub kept: String,
    pub refused: String,
}

impl fmt::Display for MountConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Plugins `{}` and `{}` both claim {}; `{}` keeps it",
            self.kept, self.refused, self.key, self.kept
        )
    }
}

/// Why a plugin wasn't registered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryError {
    Invalid {
        name: String,
        error: ManifestError,
    },
    /// Two plugins from the same origin share a name.
    DuplicateName(String),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { name, error } => write!(f, "Plugin `{name}`: {error}"),
            Self::DuplicateName(name) => {
                write!(f, "Two plugins are named `{name}`; the second is ignored")
            }
        }
    }
}

impl Error for RegistryError {}

/// What `register` did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Registered {
    Added,
    /// A user plugin replaced the bundled plugin with this id. Unload it.
    Replaced(PluginId),
    /// A user plugin with the same name is already registered, so this bundled plugin is
    /// not used. Unload it.
    Shadowed,
}

/// A registered plugin.
#[derive(Clone, Debug)]
pub struct RegisteredPlugin {
    pub id: PluginId,
    pub origin: Origin,
    pub manifest: Manifest,
    order: usize,
}

/// Registered plugins by name, and the owner of every contested mount.
///
/// Ownership is recomputed from scratch on every change, so it doesn't depend on load
/// order beyond these rules: a user plugin beats a bundled one, and between plugins of the
/// same origin the one registered first wins. Every refused claim is kept as a conflict
/// for the host to report.
#[derive(Clone, Debug, Default)]
pub struct MountRegistry {
    plugins: BTreeMap<String, RegisteredPlugin>,
    owners: BTreeMap<MountKey, MountOwner>,
    conflicts: Vec<MountConflict>,
    next_order: usize,
}

impl MountRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and registers a loaded plugin.
    pub fn register(
        &mut self,
        id: PluginId,
        origin: Origin,
        manifest: Manifest,
    ) -> Result<Registered, RegistryError> {
        manifest
            .validate()
            .map_err(|error| RegistryError::Invalid {
                name: manifest.name.clone(),
                error,
            })?;
        let outcome = match self.plugins.get(&manifest.name).map(|entry| entry.origin) {
            None => Registered::Added,
            Some(existing) if existing == origin => {
                return Err(RegistryError::DuplicateName(manifest.name));
            }
            Some(Origin::User) => return Ok(Registered::Shadowed),
            Some(Origin::Bundled) => Registered::Replaced(self.plugins[&manifest.name].id),
        };
        let order = self.next_order;
        self.next_order += 1;
        self.plugins.insert(
            manifest.name.clone(),
            RegisteredPlugin {
                id,
                origin,
                manifest,
                order,
            },
        );
        self.resolve();
        Ok(outcome)
    }

    /// Removes a plugin by name and hands its slots to the next claimant.
    pub fn unregister(&mut self, name: &str) -> Option<PluginId> {
        let removed = self.plugins.remove(name)?;
        self.resolve();
        Some(removed.id)
    }

    /// Forgets every plugin, as before a reload.
    pub fn clear(&mut self) {
        *self = Self {
            next_order: self.next_order,
            ..Self::default()
        };
    }

    pub fn plugin(&self, name: &str) -> Option<&RegisteredPlugin> {
        self.plugins.get(name)
    }

    pub fn plugin_by_id(&self, id: PluginId) -> Option<&RegisteredPlugin> {
        self.plugins.values().find(|entry| entry.id == id)
    }

    /// Registered plugins by name.
    pub fn plugins(&self) -> impl Iterator<Item = &RegisteredPlugin> {
        self.plugins.values()
    }

    /// A plugin's mount by id.
    pub fn mount(&self, name: &str, mount: &str) -> Option<&Mount> {
        self.plugins.get(name)?.manifest.mount(mount)
    }

    pub fn owner(&self, key: &MountKey) -> Option<&MountOwner> {
        self.owners.get(key)
    }

    /// The plugin that draws the bottom bar, if any.
    pub fn terminal_bottom(&self) -> Option<&MountOwner> {
        self.owners.get(&MountKey::TerminalBottom)
    }

    /// The plugin that previews files with `extension`, with or without the dot, in any
    /// case.
    pub fn preview_for(&self, extension: &str) -> Option<&MountOwner> {
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        self.owners.get(&MountKey::Preview(extension))
    }

    /// The plugin that previews `path`, by its extension.
    pub fn preview_for_path(&self, path: &Path) -> Option<&MountOwner> {
        self.preview_for(path.extension()?.to_str()?)
    }

    /// Every panel mount, by plugin name.
    pub fn panels(&self) -> Vec<MountOwner> {
        self.plugins
            .values()
            .flat_map(|entry| {
                entry
                    .manifest
                    .mounts
                    .iter()
                    .filter(|mount| mount.kind == MountKind::Panel)
                    .map(|mount| MountOwner {
                        plugin: entry.id,
                        name: entry.manifest.name.clone(),
                        mount: mount.id.clone(),
                    })
            })
            .collect()
    }

    /// Claims refused because another plugin owns the slot.
    pub fn conflicts(&self) -> &[MountConflict] {
        &self.conflicts
    }

    fn resolve(&mut self) {
        self.owners.clear();
        self.conflicts.clear();
        let mut ranked: Vec<&RegisteredPlugin> = self.plugins.values().collect();
        ranked.sort_by_key(|entry| (entry.origin == Origin::Bundled, entry.order));
        for entry in ranked {
            for mount in &entry.manifest.mounts {
                let keys = match &mount.kind {
                    MountKind::Panel => Vec::new(),
                    MountKind::TerminalBottom => vec![MountKey::TerminalBottom],
                    MountKind::Preview { extensions } => extensions
                        .iter()
                        .map(|extension| MountKey::Preview(extension.clone()))
                        .collect(),
                };
                for key in keys {
                    match self.owners.get(&key) {
                        Some(owner) => self.conflicts.push(MountConflict {
                            key,
                            kept: owner.name.clone(),
                            refused: entry.manifest.name.clone(),
                        }),
                        None => {
                            self.owners.insert(
                                key,
                                MountOwner {
                                    plugin: entry.id,
                                    name: entry.manifest.name.clone(),
                                    mount: mount.id.clone(),
                                },
                            );
                        }
                    }
                }
            }
        }
    }
}

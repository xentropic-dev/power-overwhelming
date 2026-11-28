//! v2 plugin use cases and the ports they run behind.
//!
//! `PluginRuntime` is the Wasm side: infrastructure loads components and calls their
//! exports. `PluginHostServices` is what the host imports reach: data, commands, files,
//! timers and storage. `PluginHostApi` sits between a plugin's host calls and the services
//! and enforces the manifest's capabilities. `MountRegistry` decides which plugin owns each
//! mount.

mod host_api;
mod registry;

pub use host_api::{HostApiError, HostLimits, PluginGrant, PluginHostApi};
pub use registry::{
    MountConflict, MountKey, MountOwner, MountRegistry, Registered, RegisteredPlugin, RegistryError,
};

use anyhow::Result;
use domain::{
    overview::Overview,
    plugin::{
        ActiveView, CommandRequest, Context, Effect, Event, Field, LogLevel, Manifest, Palette,
        Topic, Tree,
    },
};
use std::path::{Path, PathBuf};

/// Identifies one loaded component for the life of the runtime. Ids are never reused, so
/// a stale id after a reload fails instead of reaching another plugin.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct PluginId(pub u64);

/// Where a component came from. A user plugin replaces a bundled one with the same name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    /// Embedded in the Power binary.
    Bundled,
    /// From the plugins folder next to config.lua.
    User,
}

/// A component to load.
#[derive(Clone, Debug)]
pub enum ComponentSource {
    /// An embedded component, by file name for errors.
    Bundled { file: String, bytes: &'static [u8] },
    /// A `.wasm` file in the user's plugins folder.
    File(PathBuf),
}

impl ComponentSource {
    pub fn origin(&self) -> Origin {
        match self {
            Self::Bundled { .. } => Origin::Bundled,
            Self::File(_) => Origin::User,
        }
    }
}

/// A component that loaded and returned its manifest.
#[derive(Clone, Debug)]
pub struct LoadedPlugin {
    pub id: PluginId,
    pub origin: Origin,
    pub manifest: Manifest,
}

/// The Wasm runtime for v2 plugins. Calls may block on the plugin, so callers on the GUI
/// thread must hand them to a worker. A plugin that traps or exceeds a limit fails every
/// later call until it is loaded again.
pub trait PluginRuntime: Send + Sync {
    /// Instantiates a component and reads its manifest. The manifest is not yet validated;
    /// `MountRegistry::register` does that.
    fn load(&self, source: ComponentSource) -> Result<LoadedPlugin>;
    /// Drops a loaded component and its timers and subscriptions.
    fn unload(&self, plugin: PluginId);
    /// The manifest the component returned when it loaded.
    fn manifest(&self, plugin: PluginId) -> Option<Manifest>;
    /// Passes the resolved settings as JSON (`{}` without settings).
    fn configure(&self, plugin: PluginId, settings_json: &str) -> Result<()>;
    /// Renders the mount in `context`. The tree is not yet validated;
    /// `PluginHostApi::check_tree` does that.
    fn render(&self, plugin: PluginId, context: &Context) -> Result<Tree>;
    /// Delivers an event to the mount in `context`.
    fn on_event(&self, plugin: PluginId, context: &Context, event: &Event) -> Result<Vec<Effect>>;
}

/// What plugin host imports reach once `PluginHostApi` has checked capabilities. Plugins
/// are named by their manifest name, so storage survives reloads.
pub trait PluginHostServices: Send + Sync {
    /// The latest overview, as `crate::overview::OverviewQuery` produced it.
    fn overview(&self) -> Result<Overview>;
    fn active_view(&self) -> Option<ActiveView>;
    /// Status fields for the active tab, such as `custom.branch`.
    fn status_fields(&self) -> Vec<Field>;
    fn palette(&self) -> Palette;
    /// The plugin's resolved settings as JSON.
    fn settings(&self, plugin: &str) -> String;
    /// Unix time in milliseconds.
    fn now_ms(&self) -> u64;
    /// Local time formatted with a strftime pattern.
    fn local_time(&self, format: &str) -> Result<String>;
    /// Runs a keymap command for the plugin, as if the user had.
    fn run_command(&self, request: CommandRequest) -> Result<()>;
    /// Resolves symlinks. Fails for missing paths.
    fn canonicalize(&self, path: &Path) -> Result<PathBuf>;
    /// Reads a whole file, failing if it is longer than `max_bytes`.
    fn read_file(&self, path: &Path, max_bytes: u64) -> Result<Vec<u8>>;
    /// Starts an interval timer whose firings reach the plugin as `timer` events.
    fn start_timer(&self, plugin: &str, interval_ms: u32) -> Result<u32>;
    fn stop_timer(&self, plugin: &str, timer: u32);
    /// Starts sending `topic` events for changes.
    fn subscribe(&self, plugin: &str, topic: Topic);
    fn unsubscribe(&self, plugin: &str, topic: Topic);
    fn storage_get(&self, plugin: &str, key: &str) -> Result<Option<String>>;
    /// Fails when the plugin's store is full.
    fn storage_set(&self, plugin: &str, key: &str, value: &str) -> Result<()>;
    fn storage_remove(&self, plugin: &str, key: &str) -> Result<()>;
    fn log(&self, plugin: &str, level: LogLevel, message: &str);
}

#[cfg(test)]
mod tests;

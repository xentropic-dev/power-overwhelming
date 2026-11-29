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
    /// Renders the mount in `context`. The runtime checks the tree with
    /// `PluginHostApi::check_tree` before returning it.
    fn render(&self, plugin: PluginId, context: &Context) -> Result<Tree>;
    /// Delivers an event to a mount, or to the plugin itself for a box- or tab-scoped
    /// command. Only plugin-level command events have no context.
    fn on_event(
        &self,
        plugin: PluginId,
        context: Option<&Context>,
        event: &Event,
    ) -> Result<Vec<Effect>>;
}

/// Access through an open handle to the trusted directory granted to one preview mount.
/// All paths are relative to that directory. Implementations must enforce containment
/// at each open (for example with Linux `openat2` and `RESOLVE_BENEATH`) and deny any
/// resolution failure. A prior check of the path gives no authority for a later open.
///
/// All path-based image loads and every local HTML asset request (including nested
/// resources) must use `PluginHostApi::read_file` with the current mount grant, just like
/// `files.read`. LocalPage must resolve asset URLs against the node's base directory
/// and serve local assets only when a base directory is present. Renderers and LocalPage
/// must use the returned bytes and must never open the guest path directly or give it to
/// a library or browser to open. When a preview retargets or closes, stop serving its old
/// page and discard outstanding asset results for that preview.
pub trait ScopedFiles: Send + Sync {
    /// Opens a path beneath the directory to verify it can be resolved. This is only
    /// for tree validation; access must be checked again when reading an asset.
    fn check_path(&self, relative: &Path) -> Result<()>;
    /// Opens and reads a regular file beneath the directory, failing if it exceeds `max_bytes`.
    fn read(&self, relative: &Path, max_bytes: u64) -> Result<Vec<u8>>;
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
    /// Takes a host-selected target. Returns its canonical file path and an open
    /// directory handle scoped to that path's parent. Denies missing targets or any
    /// failure to resolve the target and establish its scope.
    fn open_preview_files(&self, target: &Path) -> Result<(PathBuf, Box<dyn ScopedFiles>)>;
    /// Registers an interval timer and returns an id unique among this plugin's live
    /// timers. The runtime schedules the firings and delivers them as `timer` events.
    fn start_timer(&self, plugin: &str, interval_ms: u32) -> Result<u32>;
    fn stop_timer(&self, plugin: &str, timer: u32);
    /// Registers interest in changes. The runtime delivers them as `topic` events.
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

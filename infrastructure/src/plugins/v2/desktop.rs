//! The desktop's side of the v2 runtime: host services fed from the data the GUI already
//! has, and reloads that hand the keymap the plugins' commands.

use super::WasmPluginRuntime;
use crate::{
    client,
    config::{self, Sections},
    plugins::{PluginCommand, clock::Clock},
    theme::Scheme,
};
use anyhow::{Context as _, Result, ensure};
use application::plugins::{MountRegistry, PluginHostServices, ScopedFiles};
use domain::{
    overview::Overview,
    plugin::{ActiveView, CommandRequest, Field, LogLevel, Palette, Topic},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

/// Most keys one plugin can keep in its store.
const MAX_STORED_KEYS: usize = 256;

/// The file name of the v1 bottom-bar component in the plugins folder.
pub const V1_BOTTOM_FILE: &str = "terminal-bottom.wasm";

/// What a plugin asked the desktop to do. The services return before the GUI acts.
#[derive(Debug)]
pub enum HostRequest {
    /// A `commands.run` call whose id and arguments passed the desktop's check.
    Command(CommandRequest),
    /// An error-level log message, for the error toast.
    Error { plugin: String, message: String },
}

#[derive(Default)]
struct Snapshot {
    overview: Option<Overview>,
    active_view: Option<ActiveView>,
    custom_fields: Vec<Field>,
    palette: Option<Palette>,
}

/// `PluginHostServices` for the desktop. The GUI pushes the overview, active view and
/// palette in with the `set_*` methods and notifies the runtime when one changes. Host
/// commands and error logs leave through the request channel.
pub struct DesktopServices {
    snapshot: Mutex<Snapshot>,
    requests: async_channel::Sender<HostRequest>,
    /// Checks a command request's id and arguments before it is queued.
    check: fn(&CommandRequest) -> Result<()>,
    timers: Mutex<BTreeMap<String, BTreeSet<u32>>>,
    topics: Mutex<BTreeMap<String, BTreeSet<Topic>>>,
    storage: Option<PathBuf>,
    stores: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
}

impl DesktopServices {
    /// `check` validates `commands.run` requests synchronously, so a plugin hears about an
    /// unknown id or a bad argument. `storage` is the folder for per-plugin stores; without
    /// one, stores last until the app quits.
    pub fn new(
        check: fn(&CommandRequest) -> Result<()>,
        storage: Option<PathBuf>,
    ) -> (Arc<Self>, async_channel::Receiver<HostRequest>) {
        let (requests, received) = async_channel::unbounded();
        let services = Self {
            snapshot: Mutex::default(),
            requests,
            check,
            timers: Mutex::default(),
            topics: Mutex::default(),
            storage,
            stores: Mutex::default(),
        };
        (Arc::new(services), received)
    }

    /// The store folder the desktop uses: `plugin-data` next to config.lua.
    pub fn default_storage() -> Option<PathBuf> {
        config::directory().map(|directory| directory.join("plugin-data"))
    }

    fn snapshot(&self) -> MutexGuard<'_, Snapshot> {
        self.snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Records the latest overview. Returns whether it changed, ignoring when it was taken.
    pub fn set_overview(&self, overview: Overview) -> bool {
        let mut snapshot = self.snapshot();
        let changed = snapshot.overview.as_ref().is_none_or(|current| {
            let mut current = current.clone();
            current.at = overview.at;
            current != overview
        });
        snapshot.overview = Some(overview);
        changed
    }

    /// Records the active tab. Returns whether it changed.
    pub fn set_active_view(&self, view: Option<ActiveView>) -> bool {
        let mut snapshot = self.snapshot();
        if snapshot.active_view == view {
            return false;
        }
        snapshot.active_view = view;
        snapshot.custom_fields.clear();
        true
    }

    /// Updates the contributions gathered by the status-fields worker for the active view.
    pub fn set_custom_fields(&self, fields: Vec<Field>) -> bool {
        let mut snapshot = self.snapshot();
        if snapshot.custom_fields == fields {
            return false;
        }
        snapshot.custom_fields = fields;
        true
    }

    /// Records the active color scheme. Returns whether it changed.
    pub fn set_palette(&self, palette: Palette) -> bool {
        let mut snapshot = self.snapshot();
        let changed = snapshot.palette.as_ref() != Some(&palette);
        snapshot.palette = Some(palette);
        changed
    }

    /// Whether any plugin watches `topic`.
    pub fn watched(&self, topic: Topic) -> bool {
        self.topics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .any(|topics| topics.contains(&topic))
    }

    fn store_path(&self, plugin: &str) -> Option<PathBuf> {
        self.storage
            .as_ref()
            .map(|directory| directory.join(format!("{plugin}.json")))
    }

    fn with_store<T>(
        &self,
        plugin: &str,
        change: impl FnOnce(&mut BTreeMap<String, String>) -> Result<(T, bool)>,
    ) -> Result<T> {
        let mut stores = self
            .stores
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !stores.contains_key(plugin) {
            let loaded = match self.store_path(plugin) {
                Some(path) => match fs::read(&path) {
                    Ok(bytes) => serde_json::from_slice(&bytes)
                        .with_context(|| format!("Read {}", path.display()))?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                    Err(error) => {
                        return Err(error).with_context(|| format!("Read {}", path.display()));
                    }
                },
                None => BTreeMap::new(),
            };
            stores.insert(plugin.to_owned(), loaded);
        }
        let store = stores.get_mut(plugin).expect("store was loaded");
        let (result, changed) = change(store)?;
        if changed && let Some(path) = self.store_path(plugin) {
            if let Some(directory) = path.parent() {
                fs::create_dir_all(directory)
                    .with_context(|| format!("Create {}", directory.display()))?;
            }
            let temporary = path.with_extension("json.tmp");
            fs::write(&temporary, serde_json::to_vec(store)?)
                .with_context(|| format!("Write {}", temporary.display()))?;
            fs::rename(&temporary, &path).with_context(|| format!("Write {}", path.display()))?;
        }
        Ok(result)
    }
}

impl PluginHostServices for DesktopServices {
    fn overview(&self) -> Result<Overview> {
        if let Some(overview) = self.snapshot().overview.clone() {
            return Ok(overview);
        }
        let overview = client::overview()?;
        self.set_overview(overview.clone());
        Ok(overview)
    }

    fn active_view(&self) -> Option<ActiveView> {
        self.snapshot().active_view.clone()
    }

    fn status_fields(&self) -> Vec<Field> {
        let snapshot = self.snapshot();
        let mut fields = snapshot.custom_fields.clone();
        if let Some(value) = snapshot
            .active_view
            .as_ref()
            .and_then(|view| view.dag_progress.clone())
        {
            fields.push(Field {
                name: "@dag.progress".into(),
                value,
            });
        }
        fields
    }

    fn palette(&self) -> Palette {
        self.snapshot()
            .palette
            .clone()
            .unwrap_or_else(|| palette(crate::theme::default_scheme()))
    }

    fn settings(&self, _: &str) -> String {
        "{}".into()
    }

    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64)
    }

    fn local_time(&self, format: &str) -> Result<String> {
        Ok(Clock::new(format.to_owned())?.value())
    }

    fn run_command(&self, request: CommandRequest) -> Result<()> {
        (self.check)(&request)?;
        self.requests
            .try_send(HostRequest::Command(request))
            .map_err(|_| anyhow::anyhow!("The desktop is not accepting commands"))
    }

    fn open_preview_files(&self, target: &Path) -> Result<(PathBuf, Box<dyn ScopedFiles>)> {
        #[cfg(target_os = "linux")]
        return crate::plugins::open_preview_files(target);
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("Previews can't read {} on this platform", target.display())
    }

    fn start_timer(&self, plugin: &str, _: u32) -> Result<u32> {
        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let live = timers.entry(plugin.to_owned()).or_default();
        let id = (1..=u32::MAX)
            .find(|id| !live.contains(id))
            .context("The plugin has too many timers")?;
        live.insert(id);
        Ok(id)
    }

    fn stop_timer(&self, plugin: &str, timer: u32) {
        if let Some(live) = self
            .timers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_mut(plugin)
        {
            live.remove(&timer);
        }
    }

    fn subscribe(&self, plugin: &str, topic: Topic) {
        self.topics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(plugin.to_owned())
            .or_default()
            .insert(topic);
    }

    fn unsubscribe(&self, plugin: &str, topic: Topic) {
        if let Some(topics) = self
            .topics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_mut(plugin)
        {
            topics.remove(&topic);
        }
    }

    fn storage_get(&self, plugin: &str, key: &str) -> Result<Option<String>> {
        self.with_store(plugin, |store| Ok((store.get(key).cloned(), false)))
    }

    fn storage_set(&self, plugin: &str, key: &str, value: &str) -> Result<()> {
        self.with_store(plugin, |store| {
            ensure!(
                store.contains_key(key) || store.len() < MAX_STORED_KEYS,
                "The plugin's store is full ({MAX_STORED_KEYS} keys)"
            );
            let changed = store.get(key).map(String::as_str) != Some(value);
            store.insert(key.to_owned(), value.to_owned());
            Ok(((), changed))
        })
    }

    fn storage_remove(&self, plugin: &str, key: &str) -> Result<()> {
        self.with_store(plugin, |store| Ok(((), store.remove(key).is_some())))
    }

    fn log(&self, plugin: &str, level: LogLevel, message: &str) {
        if level == LogLevel::Error {
            let _ = self.requests.try_send(HostRequest::Error {
                plugin: plugin.to_owned(),
                message: message.to_owned(),
            });
        }
        if level >= LogLevel::Warn {
            eprintln!("Plugin `{plugin}`: {message}");
        }
    }
}

/// The palette plugins see for `scheme`.
pub fn palette(scheme: &Scheme) -> Palette {
    let colors = &scheme.colors;
    Palette {
        scheme: scheme.name.clone(),
        foreground: colors.foreground,
        background: colors.background,
        cursor: colors.cursor,
        selection_background: scheme.selection_background,
        selection_foreground: scheme.selection_foreground,
        indexed: colors.indexed.to_vec(),
        accent: colors.accent,
        muted: colors.muted,
        surface: colors.surface,
        raised: colors.raised,
        contrast: colors.contrast(colors.accent),
        border: colors.border,
        link: colors.link,
        error: colors.error,
        dark: !scheme.is_light(),
    }
}

/// Config defaults and keymap entries contributed by loaded plugins.
#[derive(Default)]
pub struct PluginSetup {
    pub settings: Sections,
    pub commands: Vec<PluginCommand>,
}

/// The result of a reload, for the GUI.
#[derive(Clone, Debug)]
pub struct Reloaded {
    pub registry: MountRegistry,
    /// The user's plugins folder has a v1 `terminal-bottom.wasm`, which keeps the bottom
    /// bar even when a v2 plugin claims it.
    pub v1_bottom: bool,
}

/// The v2 runtime as the desktop drives it. Reloads run on the caller's thread (the status
/// UI worker, which evaluates config.lua) and announce the new registry to the GUI.
#[derive(Clone)]
pub struct DesktopPlugins {
    runtime: WasmPluginRuntime,
    config_file: Option<PathBuf>,
    reloaded: async_channel::Sender<Reloaded>,
}

impl DesktopPlugins {
    pub fn new(
        runtime: WasmPluginRuntime,
        config_file: Option<PathBuf>,
    ) -> (Self, async_channel::Receiver<Reloaded>) {
        let (reloaded, receiver) = async_channel::unbounded();
        (
            Self {
                runtime,
                config_file,
                reloaded,
            },
            receiver,
        )
    }

    pub fn runtime(&self) -> &WasmPluginRuntime {
        &self.runtime
    }

    /// Reloads every v2 plugin against `defaults`, the configuration sections before
    /// config.lua runs, and returns the commands and settings tables they add to it.
    pub fn reload(&self, defaults: &Sections) -> Result<PluginSetup> {
        self.reload_with_legacy(defaults, false)
    }

    pub(crate) fn reload_with_legacy(
        &self,
        defaults: &Sections,
        v1_bottom: bool,
    ) -> Result<PluginSetup> {
        let registry = self.runtime.reload_with_legacy(
            self.config_file.as_deref(),
            defaults.clone(),
            v1_bottom,
        )?;
        let mut setup = PluginSetup::default();
        for plugin in registry.plugins() {
            setup
                .commands
                .extend(PluginCommand::from_manifest(&plugin.manifest));
            if let Some(settings) = &plugin.manifest.settings
                && !defaults.contains_key(&settings.key)
            {
                setup
                    .settings
                    .entry(settings.key.clone())
                    .or_insert_with(|| {
                        serde_json::from_str(&settings.defaults_json)
                            .unwrap_or_else(|_| serde_json::json!({}))
                    });
            }
        }
        let _ = self.reloaded.try_send(Reloaded {
            registry,
            v1_bottom,
        });
        Ok(setup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use domain::plugin::ArgValue;

    fn accept(_: &CommandRequest) -> Result<()> {
        Ok(())
    }

    fn refuse(request: &CommandRequest) -> Result<()> {
        bail!("Unknown command {}", request.id)
    }

    #[test]
    fn checked_commands_reach_the_desktop_and_others_fail() -> Result<()> {
        let (services, requests) = DesktopServices::new(accept, None);
        let request = CommandRequest {
            plugin: "counter".into(),
            id: "box.focus".into(),
            args: vec![domain::plugin::CommandArg {
                name: "box".into(),
                value: ArgValue::Text("b1".into()),
            }],
        };
        services.run_command(request.clone())?;
        assert!(matches!(requests.try_recv()?, HostRequest::Command(sent) if sent == request));

        let (services, requests) = DesktopServices::new(refuse, None);
        assert!(services.run_command(request).is_err());
        assert!(requests.is_empty());
        Ok(())
    }

    #[test]
    fn stores_persist_per_plugin_and_timers_get_unique_ids() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (services, _) = DesktopServices::new(accept, Some(directory.path().into()));
        services.storage_set("counter", "count", "3")?;
        services.storage_set("other", "count", "9")?;
        let (reopened, _) = DesktopServices::new(accept, Some(directory.path().into()));
        assert_eq!(
            reopened.storage_get("counter", "count")?.as_deref(),
            Some("3")
        );
        reopened.storage_remove("counter", "count")?;
        assert_eq!(reopened.storage_get("counter", "count")?, None);
        assert_eq!(
            reopened.storage_get("other", "count")?.as_deref(),
            Some("9")
        );

        let first = services.start_timer("counter", 1000)?;
        let second = services.start_timer("counter", 1000)?;
        assert_ne!(first, second);
        services.stop_timer("counter", first);
        assert_eq!(services.start_timer("counter", 1000)?, first);
        Ok(())
    }

    #[test]
    fn overview_changes_ignore_the_timestamp() {
        let (services, _) = DesktopServices::new(accept, None);
        let overview = Overview {
            boxes: vec![],
            runs: vec![],
            usage: vec![],
            system: Default::default(),
            totals: Default::default(),
            at: 1,
        };
        assert!(services.set_overview(overview.clone()));
        assert!(!services.set_overview(Overview { at: 2, ..overview }));
        assert!(services.set_palette(palette(crate::theme::default_scheme())));
        assert!(!services.set_palette(palette(crate::theme::default_scheme())));
    }
}

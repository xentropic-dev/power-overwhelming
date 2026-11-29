//! Capability checks between a plugin's host calls and the host services.

use super::{PluginHostServices, ScopedFiles};
use domain::{
    overview::Overview,
    plugin::{
        ActiveView, Capability, CommandArg, CommandRequest, Field, FileScope, FileScopeError,
        HostCall, Limits, LogLevel, Manifest, MountKind, Palette, Topic, Tree, TreeError,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

/// What one plugin may do: the capabilities its manifest lists and each mount's file
/// scope. The runtime keeps one per loaded plugin and passes it with every host call.
pub struct PluginGrant {
    pub plugin: String,
    capabilities: BTreeSet<Capability>,
    mounts: BTreeMap<String, MountGrant>,
    settings_json: Option<String>,
}

struct MountGrant {
    kind: MountKind,
    files: Option<(FileScope, Box<dyn ScopedFiles>)>,
}

impl PluginGrant {
    /// Grants what the manifest asks for. Every mount starts with no file scope.
    pub fn new(manifest: &Manifest) -> Self {
        Self {
            plugin: manifest.name.clone(),
            capabilities: manifest.capabilities.iter().copied().collect(),
            mounts: manifest
                .mounts
                .iter()
                .map(|mount| {
                    (
                        mount.id.clone(),
                        MountGrant {
                            kind: mount.kind.clone(),
                            files: None,
                        },
                    )
                })
                .collect(),
            settings_json: None,
        }
    }

    /// Keeps the query import in sync with the JSON the runtime passes to configure.
    pub fn set_settings(&mut self, settings_json: String) {
        self.settings_json = Some(settings_json);
    }

    pub fn has(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// The file scope of one of the plugin's mounts. Use `PluginHostApi::read_file`
    /// for access to the files themselves.
    pub fn scope(&self, mount: &str) -> Option<&FileScope> {
        self.mounts.get(mount).map(|mount| match &mount.files {
            Some((scope, _)) => scope,
            None => &FileScope::None,
        })
    }

    fn mount(&self, mount: &str) -> Outcome<&MountGrant> {
        self.mounts
            .get(mount)
            .ok_or_else(|| HostApiError::UnknownMount(mount.to_owned()))
    }

    fn files(&self, mount: &str) -> Outcome<&(FileScope, Box<dyn ScopedFiles>)> {
        Ok(self
            .mount(mount)?
            .files
            .as_ref()
            .ok_or(FileScopeError::NoScope)?)
    }
}

/// Bounds the host enforces on top of the tree limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostLimits {
    pub tree: Limits,
    /// The largest file `files.read` returns.
    pub max_file_bytes: u64,
    pub max_storage_key_bytes: usize,
    pub max_storage_value_bytes: usize,
    pub min_timer_interval_ms: u32,
}

impl Default for HostLimits {
    fn default() -> Self {
        Self {
            tree: Limits::default(),
            max_file_bytes: 16 * 1024 * 1024,
            max_storage_key_bytes: 256,
            max_storage_value_bytes: 64 * 1024,
            min_timer_interval_ms: 50,
        }
    }
}

/// Why a host call failed.
#[derive(Debug)]
pub enum HostApiError {
    /// The manifest doesn't list the capability the call needs.
    Denied {
        plugin: String,
        capability: Capability,
    },
    UnknownMount(String),
    Scope(FileScopeError),
    Tree(TreeError),
    /// The call's arguments break a host limit or rule.
    Invalid(String),
    /// The service behind the call failed.
    Service(anyhow::Error),
}

impl fmt::Display for HostApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied { plugin, capability } => write!(
                f,
                "Plugin `{plugin}` needs the `{}` capability in its manifest for this",
                capability.name()
            ),
            Self::UnknownMount(mount) => write!(f, "The plugin has no mount `{mount}`"),
            Self::Scope(error) => error.fmt(f),
            Self::Tree(error) => error.fmt(f),
            Self::Invalid(message) => f.write_str(message),
            Self::Service(error) => write!(f, "{error:#}"),
        }
    }
}

impl Error for HostApiError {}

impl From<FileScopeError> for HostApiError {
    fn from(error: FileScopeError) -> Self {
        Self::Scope(error)
    }
}

impl From<TreeError> for HostApiError {
    fn from(error: TreeError) -> Self {
        Self::Tree(error)
    }
}

impl From<anyhow::Error> for HostApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::Service(error)
    }
}

type Outcome<T> = Result<T, HostApiError>;

/// The host side of every plugin import. Each method checks the plugin's grant with the
/// domain capability rules, then delegates to the services.
pub struct PluginHostApi {
    services: Arc<dyn PluginHostServices>,
    limits: HostLimits,
}

impl PluginHostApi {
    pub fn new(services: Arc<dyn PluginHostServices>, limits: HostLimits) -> Self {
        Self { services, limits }
    }

    pub fn limits(&self) -> &HostLimits {
        &self.limits
    }

    fn check(&self, grant: &PluginGrant, call: HostCall) -> Outcome<()> {
        match call.required() {
            Some(capability) if !grant.has(capability) => Err(HostApiError::Denied {
                plugin: grant.plugin.clone(),
                capability,
            }),
            _ => Ok(()),
        }
    }

    /// Sets the file a preview mount shows, or none, and with it the mount's file scope.
    /// Revokes the old grant before attempting to establish a new one. Returns the
    /// canonical target path to send in the preview's context.
    pub fn set_target(
        &self,
        grant: &mut PluginGrant,
        mount: &str,
        target: Option<&Path>,
    ) -> Outcome<Option<PathBuf>> {
        let mount = grant
            .mounts
            .get_mut(mount)
            .ok_or_else(|| HostApiError::UnknownMount(mount.to_owned()))?;
        mount.files = None;
        let (MountKind::Preview { .. }, Some(target)) = (&mount.kind, target) else {
            return Ok(None);
        };
        let (target, files) = self.services.open_preview_files(target)?;
        let scope = FileScope::for_mount(&mount.kind, Some(&target))?;
        mount.files = Some((scope, files));
        Ok(Some(target))
    }

    /// Validates a rendered tree for one of the plugin's mounts: the tree limits, html
    /// only where allowed, and image paths and HTML folders inside the mount's file scope.
    /// Renderers must still use `read_file` for every actual load.
    pub fn check_tree(&self, grant: &PluginGrant, mount: &str, tree: &Tree) -> Outcome<()> {
        tree.validate(&self.limits.tree, &grant.mount(mount)?.kind)?;
        let mut paths = tree.local_paths().peekable();
        if paths.peek().is_none() {
            return Ok(());
        }
        self.check(grant, HostCall::ReadFile)?;
        let (scope, files) = grant.files(mount)?;
        for path in paths {
            if !Path::new(path).is_absolute() {
                return Err(HostApiError::Invalid(format!(
                    "Image and html paths must be absolute, not {path}"
                )));
            }
            files.check_path(&scope.relative_path(path)?)?;
        }
        Ok(())
    }

    pub fn overview(&self, grant: &PluginGrant) -> Outcome<Overview> {
        self.check(grant, HostCall::Overview)?;
        Ok(self.services.overview()?)
    }

    pub fn active_view(&self, grant: &PluginGrant) -> Outcome<Option<ActiveView>> {
        self.check(grant, HostCall::ActiveView)?;
        Ok(self.services.active_view())
    }

    pub fn status_fields(&self, grant: &PluginGrant) -> Outcome<Vec<Field>> {
        self.check(grant, HostCall::StatusFields)?;
        Ok(self.services.status_fields())
    }

    pub fn palette(&self) -> Palette {
        self.services.palette()
    }

    pub fn settings(&self, grant: &PluginGrant) -> String {
        grant
            .settings_json
            .clone()
            .unwrap_or_else(|| self.services.settings(&grant.plugin))
    }

    pub fn now_ms(&self) -> u64 {
        self.services.now_ms()
    }

    pub fn local_time(&self, format: &str) -> Outcome<String> {
        Ok(self.services.local_time(format)?)
    }

    /// Runs a keymap command for the plugin. The services map the id to a keymap command
    /// and check the arguments.
    pub fn run_command(&self, grant: &PluginGrant, id: &str, args: Vec<CommandArg>) -> Outcome<()> {
        self.check(grant, HostCall::RunCommand)?;
        if id.trim().is_empty() {
            return Err(HostApiError::Invalid("The command id is empty".into()));
        }
        Ok(self.services.run_command(CommandRequest {
            plugin: grant.plugin.clone(),
            id: id.to_owned(),
            args,
        })?)
    }

    /// Reads a file through the mount's current scoped directory handle, for `files.read`,
    /// image loads and every local HTML asset request.
    pub fn read_file(&self, grant: &PluginGrant, mount: &str, path: &str) -> Outcome<Vec<u8>> {
        self.check(grant, HostCall::ReadFile)?;
        let (scope, files) = grant.files(mount)?;
        Ok(files.read(&scope.relative_path(path)?, self.limits.max_file_bytes)?)
    }

    pub fn start_timer(&self, grant: &PluginGrant, interval_ms: u32) -> Outcome<u32> {
        self.check(grant, HostCall::StartTimer)?;
        if interval_ms < self.limits.min_timer_interval_ms {
            return Err(HostApiError::Invalid(format!(
                "Timers fire at most every {} ms",
                self.limits.min_timer_interval_ms
            )));
        }
        Ok(self.services.start_timer(&grant.plugin, interval_ms)?)
    }

    pub fn stop_timer(&self, grant: &PluginGrant, timer: u32) {
        self.services.stop_timer(&grant.plugin, timer);
    }

    pub fn subscribe(&self, grant: &PluginGrant, topic: Topic) -> Outcome<()> {
        self.check(grant, HostCall::Subscribe(topic))?;
        self.services.subscribe(&grant.plugin, topic);
        Ok(())
    }

    pub fn unsubscribe(&self, grant: &PluginGrant, topic: Topic) {
        self.services.unsubscribe(&grant.plugin, topic);
    }

    pub fn storage_get(&self, grant: &PluginGrant, key: &str) -> Outcome<Option<String>> {
        self.check(grant, HostCall::Storage)?;
        self.check_key(key)?;
        Ok(self.services.storage_get(&grant.plugin, key)?)
    }

    pub fn storage_set(&self, grant: &PluginGrant, key: &str, value: &str) -> Outcome<()> {
        self.check(grant, HostCall::Storage)?;
        self.check_key(key)?;
        if value.len() > self.limits.max_storage_value_bytes {
            return Err(HostApiError::Invalid(format!(
                "Stored values are at most {} bytes",
                self.limits.max_storage_value_bytes
            )));
        }
        Ok(self.services.storage_set(&grant.plugin, key, value)?)
    }

    pub fn storage_remove(&self, grant: &PluginGrant, key: &str) -> Outcome<()> {
        self.check(grant, HostCall::Storage)?;
        self.check_key(key)?;
        Ok(self.services.storage_remove(&grant.plugin, key)?)
    }

    pub fn log(&self, grant: &PluginGrant, level: LogLevel, message: &str) {
        self.services.log(&grant.plugin, level, message);
    }

    fn check_key(&self, key: &str) -> Outcome<()> {
        if key.is_empty() || key.len() > self.limits.max_storage_key_bytes {
            return Err(HostApiError::Invalid(format!(
                "Storage keys are 1 to {} bytes",
                self.limits.max_storage_key_bytes
            )));
        }
        Ok(())
    }
}

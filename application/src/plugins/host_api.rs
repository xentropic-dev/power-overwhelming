//! Capability checks between a plugin's host calls and the host services.

use super::PluginHostServices;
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
    path::Path,
    sync::Arc,
};

/// What one plugin may do: the capabilities its manifest lists and each mount's file
/// scope. The runtime keeps one per loaded plugin and passes it with every host call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginGrant {
    pub plugin: String,
    capabilities: BTreeSet<Capability>,
    mounts: BTreeMap<String, (MountKind, FileScope)>,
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
                .map(|mount| (mount.id.clone(), (mount.kind.clone(), FileScope::None)))
                .collect(),
        }
    }

    pub fn has(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// The file scope of one of the plugin's mounts.
    pub fn scope(&self, mount: &str) -> Option<&FileScope> {
        self.mounts.get(mount).map(|(_, scope)| scope)
    }

    fn kind(&self, mount: &str) -> Result<&MountKind, HostApiError> {
        self.mounts
            .get(mount)
            .map(|(kind, _)| kind)
            .ok_or_else(|| HostApiError::UnknownMount(mount.to_owned()))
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
    /// The target is canonicalized first, so the scope is the folder it really lives in.
    pub fn set_target(
        &self,
        grant: &mut PluginGrant,
        mount: &str,
        target: Option<&Path>,
    ) -> Outcome<()> {
        let kind = grant.kind(mount)?.clone();
        let target = target
            .map(|target| self.services.canonicalize(target))
            .transpose()?;
        let scope = FileScope::for_mount(&kind, target.as_deref())?;
        grant.mounts.insert(mount.to_owned(), (kind, scope));
        Ok(())
    }

    /// Validates a rendered tree for one of the plugin's mounts: the tree limits, html
    /// only where allowed, and image paths and html folders inside the mount's file scope.
    pub fn check_tree(&self, grant: &PluginGrant, mount: &str, tree: &Tree) -> Outcome<()> {
        tree.validate(&self.limits.tree, grant.kind(mount)?)?;
        let mut paths = tree.local_paths().peekable();
        if paths.peek().is_none() {
            return Ok(());
        }
        self.check(grant, HostCall::ReadFile)?;
        let scope = grant.scope(mount).unwrap_or(&FileScope::None);
        for path in paths {
            if !Path::new(path).is_absolute() {
                return Err(HostApiError::Invalid(format!(
                    "Image and html paths must be absolute, not {path}"
                )));
            }
            let resolved = scope.resolve(path)?;
            // A missing file can't leak anything; the renderer reports it as unavailable.
            if let Ok(real) = self.services.canonicalize(&resolved)
                && !scope.contains(&real)
            {
                return Err(FileScopeError::OutsideScope(real).into());
            }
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

    pub fn palette(&self, grant: &PluginGrant) -> Palette {
        let _ = grant;
        self.services.palette()
    }

    pub fn settings(&self, grant: &PluginGrant) -> String {
        self.services.settings(&grant.plugin)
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

    /// Reads a file inside the mount's scope. Symlinks are resolved before the scope check.
    pub fn read_file(&self, grant: &PluginGrant, mount: &str, path: &str) -> Outcome<Vec<u8>> {
        self.check(grant, HostCall::ReadFile)?;
        grant.kind(mount)?;
        let scope = grant.scope(mount).unwrap_or(&FileScope::None);
        let resolved = scope.resolve(path)?;
        let real = self.services.canonicalize(&resolved)?;
        if !scope.contains(&real) {
            return Err(FileScopeError::OutsideScope(real).into());
        }
        Ok(self.services.read_file(&real, self.limits.max_file_bytes)?)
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

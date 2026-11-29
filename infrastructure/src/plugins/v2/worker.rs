use super::{
    PluginUpdate,
    instance::{CallError, Instance, Sandbox},
};
use crate::{
    config::{self, Sections},
    plugins::host::components,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use application::plugins::{
    ComponentSource, HostLimits, LoadedPlugin, MountRegistry, PluginHostApi, PluginHostServices,
    PluginId, Registered,
};
use domain::plugin::{Context, Effect, Event, Manifest, Topic, Tree};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Instant,
};
use wasmtime::component::Component;

const POWER_BAR: &str = "power-bar.wasm";
/// Components that ship with Power, by file name. A user plugin with the same manifest name
/// replaces one.
const BUNDLED_V2: &[(&str, &[u8])] = &[
    (
        POWER_BAR,
        include_bytes!("../../../../plugins/power-bar/power-bar.wasm"),
    ),
    (
        "dashboard.wasm",
        include_bytes!("../../../../plugins/dashboard/dashboard.wasm"),
    ),
    (
        "markdown.wasm",
        include_bytes!("../../../../plugins/markdown/markdown.wasm"),
    ),
];

pub(super) type Job = Box<dyn FnOnce(&mut Worker) + Send>;

pub(super) struct Worker {
    sandbox: Sandbox,
    host_api: Arc<PluginHostApi>,
    plugins: BTreeMap<PluginId, Plugin>,
    next_id: u64,
    updates: async_channel::Sender<PluginUpdate>,
    /// Files in the plugins folder the last reload skipped because they use an older world.
    legacy: Vec<PathBuf>,
}

struct Plugin {
    manifest: Manifest,
    instance: Result<Instance, String>,
}

impl Worker {
    pub fn new(
        services: Arc<dyn PluginHostServices>,
        limits: HostLimits,
        updates: async_channel::Sender<PluginUpdate>,
    ) -> Result<Self> {
        Ok(Self {
            sandbox: Sandbox::new()?,
            host_api: Arc::new(PluginHostApi::new(services, limits)),
            plugins: BTreeMap::new(),
            next_id: 0,
            updates,
            legacy: Vec::new(),
        })
    }

    pub fn run(mut self, jobs: &mpsc::Receiver<Job>) {
        loop {
            self.fire_timers();
            let next_tick = self
                .instances()
                .flat_map(|(_, instance)| {
                    instance
                        .store
                        .data()
                        .timers
                        .values()
                        .map(|timer| timer.next)
                })
                .min();
            let job = match next_tick {
                Some(deadline) => {
                    match jobs.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match jobs.recv() {
                    Ok(job) => job,
                    Err(_) => break,
                },
            };
            job(&mut self);
        }
    }

    pub fn load(&mut self, source: ComponentSource) -> Result<LoadedPlugin> {
        let component = self.sandbox.compile(&source)?;
        self.insert(&source, &component)
    }

    fn insert(&mut self, source: &ComponentSource, component: &Component) -> Result<LoadedPlugin> {
        let (manifest, instance) = self.sandbox.instantiate(component, self.host_api.clone())?;
        let id = PluginId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .context("Plugin IDs exhausted")?;
        self.plugins.insert(
            id,
            Plugin {
                manifest: manifest.clone(),
                instance: Ok(instance),
            },
        );
        Ok(LoadedPlugin {
            id,
            origin: source.origin(),
            manifest,
        })
    }

    pub fn unload(&mut self, plugin: PluginId) {
        self.plugins.remove(&plugin);
    }

    pub fn manifest(&self, plugin: PluginId) -> Option<Manifest> {
        self.plugins
            .get(&plugin)
            .map(|entry| entry.manifest.clone())
    }

    pub fn configure(&mut self, plugin: PluginId, settings: String) -> Result<()> {
        self.call(plugin, |instance, sandbox, _| {
            instance.configure(sandbox, settings)
        })
    }

    pub fn render(&mut self, plugin: PluginId, context: &Context) -> Result<Tree> {
        self.call(plugin, |instance, sandbox, _| {
            instance.render(sandbox, context)
        })
    }

    pub fn on_event(
        &mut self,
        plugin: PluginId,
        context: Option<&Context>,
        event: &Event,
    ) -> Result<Vec<Effect>> {
        self.call(plugin, |instance, sandbox, manifest| {
            instance.on_event(sandbox, manifest, context, event)
        })
    }

    pub fn legacy(&self) -> Vec<PathBuf> {
        self.legacy.clone()
    }

    pub fn read_file(&self, plugin: PluginId, mount: &str, path: &str) -> Result<Vec<u8>> {
        self.plugins
            .get(&plugin)
            .context("The plugin is no longer loaded")?
            .instance
            .as_ref()
            .map_err(|error| anyhow!("{error}"))?
            .read_file(mount, path)
    }

    pub fn reload(
        &mut self,
        config_file: Option<&Path>,
        mut defaults: Sections,
        legacy_bottom: bool,
    ) -> Result<MountRegistry> {
        self.plugins.clear();
        self.legacy.clear();
        let mut sources = BUNDLED_V2
            .iter()
            .filter(|(file, _)| !legacy_bottom || *file != POWER_BAR)
            .map(|(file, bytes)| ComponentSource::Bundled {
                file: (*file).into(),
                bytes,
            })
            .collect::<Vec<_>>();
        if let Some(parent) = config_file.and_then(Path::parent) {
            let directory = parent.join("plugins");
            match directory.metadata() {
                Ok(_) => match components(&directory) {
                    Ok(paths) => sources.extend(paths.into_iter().map(ComponentSource::File)),
                    Err(error) => self.send(PluginUpdate::LoadError(format!("{error:#}"))),
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => self.send(PluginUpdate::LoadError(format!(
                    "Read {}. {error}",
                    directory.display()
                ))),
            }
        }
        let mut registry = MountRegistry::new();
        for source in sources {
            if let Err(error) = self.register(&mut registry, &source) {
                let file = match &source {
                    ComponentSource::Bundled { file, .. } => file.clone(),
                    ComponentSource::File(path) => path.display().to_string(),
                };
                self.send(PluginUpdate::LoadError(format!(
                    "Could not load v2 plugin {file}. {error:#}"
                )));
            }
        }
        for conflict in registry.conflicts() {
            self.send(PluginUpdate::LoadError(conflict.to_string()));
        }

        let mut plugins: Vec<_> = registry.plugins().collect();
        plugins.sort_by_key(|plugin| plugin.id);
        let mut keys = BTreeMap::new();
        for plugin in &plugins {
            if let Some(settings) = &plugin.manifest.settings {
                match defaults.entry(settings.key.clone()) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(settings_defaults(&settings.defaults_json)?);
                        keys.insert(plugin.id, &settings.key);
                    }
                    std::collections::btree_map::Entry::Occupied(_) => {
                        self.send(PluginUpdate::LoadError(format!(
                            "Plugin `{}` repeats the settings table {:?}. It gets no settings.",
                            plugin.manifest.name, settings.key
                        )));
                    }
                }
            }
        }
        // Seed the keys of v2 commands so config.lua can read and rebind them.
        let commands: Vec<_> = plugins
            .iter()
            .flat_map(|plugin| crate::plugins::PluginCommand::from_manifest(&plugin.manifest))
            .collect();
        if !commands.is_empty() {
            crate::plugins::merge_command_keys(
                defaults
                    .entry(config::KEYS_SECTION.into())
                    .or_insert_with(|| serde_json::json!({})),
                &commands,
            );
        }
        let mut sections = defaults;
        if let Some(file) = config_file {
            match config::load_from(file, sections.clone()) {
                Ok(evaluated) => sections = evaluated,
                Err(error) => self.send(PluginUpdate::LoadError(format!(
                    "v2 plugin configuration failed. {error:#}"
                ))),
            }
        }
        for plugin in plugins {
            let settings = keys
                .get(&plugin.id)
                .and_then(|key| sections.get(*key))
                .map_or_else(|| "{}".into(), serde_json::Value::to_string);
            if let Err(error) = self.configure(plugin.id, settings)
                && self.is_running(plugin.id)
            {
                self.mount_error(
                    plugin.id,
                    None,
                    format!("Configure plugin `{}`. {error:#}", plugin.manifest.name),
                );
            }
        }
        Ok(registry)
    }

    fn register(&mut self, registry: &mut MountRegistry, source: &ComponentSource) -> Result<()> {
        let component = self.sandbox.compile(source)?;
        if let ComponentSource::File(path) = source
            && self.sandbox.is_legacy(&component)
        {
            self.legacy.push(path.clone());
            return Ok(());
        }
        let loaded = self.insert(source, &component)?;
        let result = (|| {
            if let Some(settings) = &loaded.manifest.settings {
                settings_defaults(&settings.defaults_json)?;
            }
            Ok(registry.register(loaded.id, loaded.origin, loaded.manifest)?)
        })();
        match result {
            Ok(Registered::Added) => {}
            Ok(Registered::Replaced(previous)) => self.unload(previous),
            Ok(Registered::Shadowed) => self.unload(loaded.id),
            Err(error) => {
                self.unload(loaded.id);
                return Err(error);
            }
        }
        Ok(())
    }

    fn call<T>(
        &mut self,
        id: PluginId,
        call: impl FnOnce(&mut Instance, &Sandbox, &Manifest) -> Result<T, CallError>,
    ) -> Result<T> {
        let plugin = self
            .plugins
            .get_mut(&id)
            .context("The plugin is no longer loaded")?;
        let instance = plugin
            .instance
            .as_mut()
            .map_err(|error| anyhow!("{error}"))?;
        match call(instance, &self.sandbox, &plugin.manifest) {
            Ok(result) => Ok(result),
            Err(CallError::Reject(error)) => Err(error),
            Err(CallError::Disable(error)) => {
                let message = format!("Disabled plugin `{}`. {error:#}", plugin.manifest.name);
                plugin.instance = Err(message.clone());
                self.mount_error(id, None, message.clone());
                Err(anyhow!("{message}"))
            }
        }
    }

    fn is_running(&self, id: PluginId) -> bool {
        self.plugins
            .get(&id)
            .is_some_and(|plugin| plugin.instance.is_ok())
    }

    fn instances(&self) -> impl Iterator<Item = (PluginId, &Instance)> {
        self.plugins.iter().filter_map(|(&id, plugin)| {
            plugin.instance.as_ref().ok().map(|instance| (id, instance))
        })
    }

    fn fire_timers(&mut self) {
        let now = Instant::now();
        let due: Vec<_> = self
            .instances()
            .flat_map(|(id, instance)| {
                instance
                    .store
                    .data()
                    .timers
                    .iter()
                    .filter_map(move |(&timer, schedule)| {
                        (schedule.next <= now).then_some((id, timer))
                    })
            })
            .collect();
        for (id, timer) in due {
            if let Some(instance) = self
                .plugins
                .get_mut(&id)
                .and_then(|plugin| plugin.instance.as_mut().ok())
                && let Some(schedule) = instance.store.data_mut().timers.get_mut(&timer)
            {
                // Coalesce missed ticks instead of queuing a burst on a busy worker.
                schedule.next = Instant::now() + schedule.interval;
                self.deliver(id, &Event::Timer(timer));
            }
        }
    }

    pub fn notify_topic(&mut self, topic: Topic) {
        let subscribed: Vec<_> = self
            .instances()
            .filter_map(|(id, instance)| {
                instance.store.data().topics.contains(&topic).then_some(id)
            })
            .collect();
        for id in subscribed {
            self.deliver(id, &Event::Topic(topic));
        }
    }

    fn deliver(&mut self, id: PluginId, event: &Event) {
        let contexts = match &self.plugins[&id].instance {
            Ok(instance) => instance.open.values().cloned().collect::<Vec<_>>(),
            Err(_) => return,
        };
        for context in contexts {
            let effects = self.call(id, |instance, sandbox, manifest| {
                instance.deliver(sandbox, manifest, Some(&context), event)
            });
            match effects {
                Ok(effects) if effects.is_empty() => {}
                Ok(effects) => self.send(PluginUpdate::Effects {
                    plugin: id,
                    mount: context.mount,
                    effects,
                }),
                Err(error) if self.is_running(id) => {
                    self.mount_error(id, Some(context.mount), format!("{error:#}"));
                }
                Err(_) => break,
            }
        }
    }

    fn mount_error(&self, plugin: PluginId, mount: Option<String>, message: String) {
        let mounts = match mount {
            Some(mount) => vec![mount],
            None => self.plugins[&plugin]
                .manifest
                .mounts
                .iter()
                .map(|mount| mount.id.clone())
                .collect(),
        };
        self.send(PluginUpdate::MountError {
            plugin,
            mounts,
            message,
        });
    }

    fn send(&self, update: PluginUpdate) {
        let _ = self.updates.send_blocking(update);
    }
}

fn settings_defaults(json: &str) -> Result<serde_json::Value> {
    let value: serde_json::Value =
        serde_json::from_str(json).context("Invalid plugin settings defaults")?;
    ensure!(
        value.is_object(),
        "Plugin settings defaults must be a JSON object"
    );
    Ok(value)
}

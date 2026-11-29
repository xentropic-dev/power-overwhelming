//! Wasmtime adapter for the v2 plugin world. All guest instances live on one worker.

mod desktop;
mod imports;
mod instance;
mod tree;
mod types;
mod worker;

mod bindings {
    wasmtime::component::bindgen!({
        path: ["../plugins/wit/ui.wit", "../plugins/wit/plugin.wit"],
        world: "power:plugin/plugin@0.2.0",
    });
}

use crate::config::Sections;
use anyhow::{Result, anyhow};
use application::plugins::{
    ComponentSource, HostLimits, LoadedPlugin, MountRegistry, PluginHostServices, PluginId,
    PluginRuntime,
};
use domain::plugin::{Context, Effect, Event, Manifest, Topic, Tree};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
};
use worker::{Job, Worker};

pub use desktop::{
    DesktopPlugins, DesktopServices, HostRequest, PluginSetup, Reloaded, V1_BOTTOM_FILE, palette,
};

/// Unsolicited results from the worker. The caller applies effects on its UI thread.
#[derive(Debug)]
pub enum PluginUpdate {
    Effects {
        plugin: PluginId,
        mount: String,
        effects: Vec<Effect>,
    },
    /// A guest call failed. A disabled plugin reports every mount in its manifest here.
    MountError {
        plugin: PluginId,
        mounts: Vec<String>,
        message: String,
    },
    LoadError(String),
}

/// A handle to the v2 worker. The worker drops its instances when the last handle closes.
#[derive(Clone)]
pub struct WasmPluginRuntime(mpsc::Sender<Job>);

impl WasmPluginRuntime {
    /// Starts the worker. Service callbacks run on it and must return promptly. They may
    /// enqueue a topic notification, or post a command to the UI, without waiting for
    /// the runtime or the UI to respond.
    pub fn start(
        services: Arc<dyn PluginHostServices>,
    ) -> Result<(Self, async_channel::Receiver<PluginUpdate>)> {
        let (requests, jobs) = mpsc::channel();
        let (updates, results) = async_channel::unbounded();
        let (ready, started) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("v2-plugins".into())
            .spawn(
                move || match Worker::new(services, HostLimits::default(), updates) {
                    Ok(worker) => {
                        if ready.send(Ok(())).is_ok() {
                            worker.run(&jobs);
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                },
            )?;
        started.recv()??;
        Ok((Self(requests), results))
    }

    /// Reloads the bundled components and the plugins next to the given config.lua.
    /// Pass the application's built-in config defaults to reserve their section names.
    /// With no config path, only bundled plugins and their defaults are used.
    pub fn reload(&self, config_file: Option<&Path>, defaults: Sections) -> Result<MountRegistry> {
        self.reload_with_legacy(config_file, defaults, false)
    }

    fn reload_with_legacy(
        &self,
        config_file: Option<&Path>,
        defaults: Sections,
        legacy_bottom: bool,
    ) -> Result<MountRegistry> {
        let config_file = config_file.map(Path::to_owned);
        self.request(move |worker| worker.reload(config_file.as_deref(), defaults, legacy_bottom))
    }

    /// Files in the plugins folder the last reload left to the older plugin hosts, such as a
    /// v1 `terminal-bottom.wasm`.
    pub fn legacy_components(&self) -> Vec<PathBuf> {
        self.request(|worker| Ok(worker.legacy()))
            .unwrap_or_default()
    }

    /// Queues a change to host data after its service snapshot has been updated.
    pub fn notify_topic(&self, topic: Topic) {
        let _ = self
            .0
            .send(Box::new(move |worker| worker.notify_topic(topic)));
    }

    /// Reads an image or HTML asset through the same current preview grant as the guest.
    /// Discard outstanding results when the preview changes target or closes.
    pub fn read_file(&self, plugin: PluginId, mount: &str, path: &str) -> Result<Vec<u8>> {
        let (mount, path) = (mount.to_owned(), path.to_owned());
        self.request(move |worker| worker.read_file(plugin, &mount, &path))
    }

    fn request<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Worker) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, response) = mpsc::sync_channel(1);
        self.0
            .send(Box::new(move |worker| {
                let _ = reply.send(job(worker));
            }))
            .map_err(|_| anyhow!("The v2 plugin worker has stopped"))?;
        response.recv()?
    }
}

impl PluginRuntime for WasmPluginRuntime {
    fn load(&self, source: ComponentSource) -> Result<LoadedPlugin> {
        self.request(move |worker| worker.load(source))
    }

    fn unload(&self, plugin: PluginId) {
        let _ = self.request(move |worker| {
            worker.unload(plugin);
            Ok(())
        });
    }

    fn manifest(&self, plugin: PluginId) -> Option<Manifest> {
        self.request(move |worker| Ok(worker.manifest(plugin)))
            .ok()
            .flatten()
    }

    fn configure(&self, plugin: PluginId, settings_json: &str) -> Result<()> {
        let settings_json = settings_json.to_owned();
        self.request(move |worker| worker.configure(plugin, settings_json))
    }

    fn render(&self, plugin: PluginId, context: &Context) -> Result<Tree> {
        let context = context.clone();
        self.request(move |worker| worker.render(plugin, &context))
    }

    fn on_event(
        &self,
        plugin: PluginId,
        context: Option<&Context>,
        event: &Event,
    ) -> Result<Vec<Effect>> {
        let (context, event) = (context.cloned(), event.clone());
        self.request(move |worker| worker.on_event(plugin, context.as_ref(), &event))
    }
}

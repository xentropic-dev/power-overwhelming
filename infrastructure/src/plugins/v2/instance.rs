use super::{bindings::Plugin as World, imports::HostState, tree};
use crate::plugins::host::{
    CALL_EPOCHS, CALL_FUEL, CALL_TIMEOUT, load_component, sandbox_engine, store_limits_builder,
};
use anyhow::{Result, anyhow, ensure};
use application::plugins::{ComponentSource, HostApiError, PluginGrant, PluginHostApi};
use domain::plugin::{Context, Effect, Event, Manifest, Tree, TreeError};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, mpsc},
    time::Instant,
};
use wasmtime::{
    Engine, Store,
    component::{Component, HasSelf, Linker},
};

pub(super) struct Sandbox {
    engine: Engine,
    linker: Linker<HostState>,
    watchdog: mpsc::Sender<()>,
}

impl Sandbox {
    pub fn new() -> Result<Self> {
        let (engine, watchdog) = sandbox_engine(true)?;
        let mut linker = Linker::new(&engine);
        World::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)?;
        Ok(Self {
            engine,
            linker,
            watchdog,
        })
    }

    pub fn compile(&self, source: &ComponentSource) -> Result<Component> {
        match source {
            ComponentSource::Bundled { bytes, .. } => {
                Ok(Component::from_binary(&self.engine, bytes)?)
            }
            ComponentSource::File(path) => load_component(path, &self.engine),
        }
    }

    pub fn is_legacy(&self, component: &Component) -> bool {
        // Older plugin worlds can live in the same directory.
        let ty = component.component_type();
        ty.get_export(&self.engine, "manifest").is_none()
            && ["render-panel", "settings", "on-artifact-published"]
                .iter()
                .any(|name| ty.get_export(&self.engine, name).is_some())
    }

    pub fn instantiate(
        &self,
        component: &Component,
        host_api: Arc<PluginHostApi>,
    ) -> Result<(Manifest, Instance)> {
        let mut store = Store::new(
            &self.engine,
            HostState {
                limits: store_limits_builder().trap_on_grow_failure(true).build(),
                api: host_api,
                grant: None,
                topics: Default::default(),
                timers: Default::default(),
            },
        );
        store.limiter(|state| &mut state.limits);
        store.set_hostcall_fuel(24 * 1024 * 1024);
        let api = self.call(&mut store, |store| {
            World::instantiate(store, component, &self.linker)
        })?;
        let manifest: Manifest = self
            .call(&mut store, |store| api.call_manifest(store))?
            .into();
        let mut grant = PluginGrant::new(&manifest);
        grant.set_settings("{}".into());
        store.data_mut().grant = Some(grant);
        Ok((
            manifest,
            Instance {
                store,
                api,
                open: BTreeMap::new(),
            },
        ))
    }

    fn call<T>(
        &self,
        store: &mut Store<HostState>,
        call: impl FnOnce(&mut Store<HostState>) -> wasmtime::Result<T>,
    ) -> Result<T> {
        store.set_fuel(CALL_FUEL)?;
        self.watchdog.send(())?;
        store.set_epoch_deadline(CALL_EPOCHS);
        let started = Instant::now();
        let result = call(store);
        let elapsed = started.elapsed();
        self.watchdog.send(())?;
        let result = result?;
        ensure!(
            elapsed <= CALL_TIMEOUT,
            "Plugin call exceeded the time limit of {CALL_TIMEOUT:?}"
        );
        Ok(result)
    }
}

pub(super) struct Instance {
    pub store: Store<HostState>,
    api: World,
    pub open: BTreeMap<String, Context>,
}

/// Wasmtime errors leave the component instance unusable. A guest's explicit result
/// error, or a malformed tree, can be corrected on a later request.
pub(super) enum CallError {
    Disable(anyhow::Error),
    Reject(anyhow::Error),
}

impl Instance {
    pub fn configure(&mut self, sandbox: &Sandbox, settings: String) -> Result<(), CallError> {
        let state = self.store.data_mut();
        state.grant.as_mut().unwrap().set_settings(settings.clone());
        sandbox
            .call(&mut self.store, |store| {
                self.api.call_configure(store, &settings)
            })
            .map_err(CallError::Disable)?
            .map_err(|message| CallError::Reject(anyhow!("{message}")))
    }

    pub fn render(&mut self, sandbox: &Sandbox, context: &Context) -> Result<Tree, CallError> {
        let context = self
            .prepare_context(context, false)
            .map_err(CallError::Reject)?;
        if let Some(open) = self.open.get_mut(&context.mount) {
            *open = context.clone();
        }
        let tree = sandbox
            .call(&mut self.store, |store| {
                self.api.call_render(store, &(&context).into())
            })
            .map_err(CallError::Disable)?
            .map_err(|message| CallError::Reject(anyhow!("{message}")))?;
        let tree = tree::convert(tree).map_err(CallError::Reject)?;
        let state = self.store.data();
        state
            .api
            .check_tree(state.grant.as_ref().unwrap(), &context.mount, &tree)
            .map_err(|error| match error {
                HostApiError::Tree(
                    TreeError::TooManyNodes { .. }
                    | TreeError::TooManyStyles { .. }
                    | TreeError::TooDeep { .. }
                    | TreeError::TooMuchText { .. }
                    | TreeError::TooManyTextRuns { .. }
                    | TreeError::TooManyImageBytes { .. }
                    | TreeError::TooManyCanvasShapes { .. }
                    | TreeError::TooManyPathOps { .. },
                ) => CallError::Disable(error.into()),
                _ => CallError::Reject(error.into()),
            })?;
        Ok(tree)
    }

    pub fn on_event(
        &mut self,
        sandbox: &Sandbox,
        manifest: &Manifest,
        context: Option<&Context>,
        event: &Event,
    ) -> Result<Vec<Effect>, CallError> {
        let context = context
            .map(|context| self.prepare_context(context, *event == Event::Closed))
            .transpose()
            .map_err(CallError::Reject)?;
        if let Some(context) = &context {
            match event {
                Event::Opened => {
                    self.open.insert(context.mount.clone(), context.clone());
                }
                Event::Closed => {
                    self.open.remove(&context.mount);
                }
                _ => {
                    if let Some(open) = self.open.get_mut(&context.mount) {
                        *open = context.clone();
                    }
                }
            }
        }
        self.deliver(sandbox, manifest, context.as_ref(), event)
    }

    /// Timer and topic delivery uses the open mount's current context and file scope.
    pub fn deliver(
        &mut self,
        sandbox: &Sandbox,
        manifest: &Manifest,
        context: Option<&Context>,
        event: &Event,
    ) -> Result<Vec<Effect>, CallError> {
        if context.is_none() && !matches!(event, Event::Command(_)) {
            return Err(CallError::Reject(anyhow!(
                "This plugin event requires a mount"
            )));
        }
        let context = context.map(Into::into);
        let effects = sandbox
            .call(&mut self.store, |store| {
                self.api
                    .call_on_event(store, context.as_ref(), &event.into())
            })
            .map_err(CallError::Disable)?
            .map_err(|message| CallError::Reject(anyhow!("{message}")))?;
        let effects: Vec<Effect> = effects.into_iter().map(Into::into).collect();
        for effect in &effects {
            match effect {
                Effect::OpenMount(id) | Effect::CloseMount(id) if manifest.mount(id).is_none() => {
                    return Err(CallError::Reject(anyhow!("The plugin has no mount `{id}`")));
                }
                Effect::Render | Effect::Focus(_) | Effect::ScrollIntoView(_)
                    if context.is_none() =>
                {
                    return Err(CallError::Reject(anyhow!(
                        "This plugin effect requires a mount"
                    )));
                }
                _ => {}
            }
        }
        Ok(effects)
    }

    pub fn read_file(&self, mount: &str, path: &str) -> Result<Vec<u8>> {
        let state = self.store.data();
        Ok(state
            .api
            .read_file(state.grant.as_ref().unwrap(), mount, path)?)
    }

    fn prepare_context(&mut self, context: &Context, closed: bool) -> Result<Context> {
        let state = self.store.data_mut();
        let target = if closed {
            None
        } else {
            context.target.as_deref().map(Path::new)
        };
        let canonical = state
            .api
            .set_target(state.grant.as_mut().unwrap(), &context.mount, target);
        // If retargeting fails, subsequent automatic events must see the revoked scope.
        if let Some(open) = self.open.get_mut(&context.mount) {
            open.target = None;
        }
        let mut context = context.clone();
        context.target = match canonical? {
            Some(path) => match path.into_os_string().into_string() {
                Ok(path) => Some(path),
                Err(_) => {
                    state
                        .api
                        .set_target(state.grant.as_mut().unwrap(), &context.mount, None)?;
                    return Err(anyhow!("The canonical preview path is not UTF-8"));
                }
            },
            None => None,
        };
        Ok(context)
    }
}

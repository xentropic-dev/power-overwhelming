//! v2 plugin mounts in the workspace: the panel overlay, the bottom bar and the preview
//! pane.
//!
//! Plugin calls never run on the GUI thread. Every call goes through one job queue that a
//! single task drains in order, each call on the background executor, so a quick `j j k`
//! reaches the plugin in the order it was pressed and a render's tree lands before the
//! focus effects that followed it.

use super::{DesktopScheme, Workspace, panel_view};
use crate::{
    keymap::{Command, HostCommand, PluginCommandId, Scope},
    plugin_view::{FileLoader, Metrics, PluginView, PluginViewEvent},
    preview::{Preview, PreviewAction},
    status_bar::{BOTTOM_TEXT_SIZE, bottom_view},
};
use anyhow::Result;
use application::plugins::{MountRegistry, PluginId, PluginRuntime};
use domain::plugin::{self as model, Capability, Effect, Event, MountKind, Topic, Tree};
use gpui::{prelude::*, *};
use infrastructure::{
    client,
    plugins::v2::{
        DesktopPlugins, DesktopServices, HostRequest, PluginUpdate, Reloaded, WasmPluginRuntime,
        palette,
    },
    theme::{Colors, Scheme},
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// The widest a plugin panel grows, as v1 panels do.
const PANEL_MAX_WIDTH: f32 = 960.;
/// The share of the window the preview pane takes, as `Workspace::previews` lays it out.
pub(super) const PREVIEW_WIDTH: f32 = 0.48;
/// How often the overview is read while an open mount's plugin can see it.
const OVERVIEW_REFRESH: Duration = Duration::from_secs(2);

/// One open mount and the view that draws it.
pub(super) struct Mount {
    pub plugin: PluginId,
    /// The plugin's manifest name, which keymap entries use.
    pub name: String,
    pub mount: String,
    pub title: String,
    pub view: Entity<PluginView>,
    pub focus: FocusHandle,
    metrics: Metrics,
    /// The command that opened the panel. Pressing its key again closes it.
    pub opener: Option<Command>,
    /// The file a preview mount shows, sent in its context.
    target: Option<String>,
}

impl Mount {
    fn is(&self, plugin: PluginId, mount: &str) -> bool {
        self.plugin == plugin && self.mount == mount
    }
}

/// The open preview mount: the plugin preview in the shown preview tab. Only one is open
/// at a time, so its mount's file grant always belongs to the preview on screen.
pub(super) struct PreviewMount {
    /// The preview tab it draws.
    tab: u64,
    generation: u64,
    open: Mount,
    /// Cleared when the preview closes or retargets, so its pages and image loads stop
    /// reading files and outstanding results are dropped.
    live: Arc<AtomicBool>,
}

/// A call into the runtime, run in queue order.
pub(super) enum Job {
    /// Sends an event. Mount events take the open mount's current context unless one is
    /// given, as for `closed`, which goes out after the mount is gone. `render` asks for
    /// a render afterwards even when the plugin returns none, as when a mount opens.
    Event {
        plugin: PluginId,
        mount: Option<String>,
        event: Event,
        context: Option<model::Context>,
        render: bool,
    },
    /// Renders an open mount, then applies `then`, the effects that followed `render`.
    Render {
        plugin: PluginId,
        mount: String,
        then: Vec<Effect>,
    },
}

/// A job ready to run: its plugin, mount, context and what to call.
struct Call {
    plugin: PluginId,
    mount: Option<String>,
    context: Option<model::Context>,
    kind: CallKind,
}

enum CallKind {
    Event { event: Event, render: bool },
    Render { then: Vec<Effect> },
}

enum Outcome {
    Effects(Vec<Effect>),
    Tree(Tree),
}

/// The v2 runtime and the mounts it draws.
pub(super) struct Plugins {
    desktop: Option<DesktopPlugins>,
    services: Arc<DesktopServices>,
    registry: MountRegistry,
    jobs: async_channel::Sender<Job>,
    pub panel: Option<Mount>,
    bottom: Option<Mount>,
    preview: Option<PreviewMount>,
    /// The plugin command whose effect is pending, so its panel knows its opening key.
    opener: Option<Command>,
}

impl Plugins {
    /// Starts the runtime and the tasks that feed the workspace its updates. The runtime
    /// loads plugins when the status UI worker first reads config.lua, through
    /// [`Plugins::desktop`].
    pub fn start(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let (services, requests) =
            DesktopServices::new(HostCommand::check, DesktopServices::default_storage());
        services.set_palette(palette(cx.global::<DesktopScheme>().0));
        let (jobs, queue) = async_channel::unbounded();
        let desktop = match WasmPluginRuntime::start(services.clone()) {
            Ok((runtime, updates)) => {
                let config = infrastructure::config::directory()
                    .map(|directory| directory.join("config.lua"));
                let (desktop, reloads) = DesktopPlugins::new(runtime.clone(), config);
                Workspace::watch_v2(window, cx, updates, reloads, requests);
                Workspace::drain_v2_jobs(window, cx, runtime, queue);
                Some(desktop)
            }
            Err(error) => {
                eprintln!("Could not start the v2 plugin runtime. {error:#}");
                None
            }
        };
        Workspace::poll_v2_overview(window, cx);
        Self {
            desktop,
            services,
            registry: MountRegistry::new(),
            jobs,
            panel: None,
            bottom: None,
            preview: None,
            opener: None,
        }
    }

    /// The handle the status UI worker reloads plugins through.
    pub fn desktop(&self) -> Option<DesktopPlugins> {
        self.desktop.clone()
    }

    fn send(&self, job: Job) {
        let _ = self.jobs.try_send(job);
    }

    fn mount(&self, plugin: PluginId, mount: &str) -> Option<&Mount> {
        self.open_mounts().find(|open| open.is(plugin, mount))
    }

    fn open_mounts(&self) -> impl Iterator<Item = &Mount> {
        [&self.panel, &self.bottom]
            .into_iter()
            .flatten()
            .chain(self.preview.as_ref().map(|preview| &preview.open))
    }

    /// The plugin and mount that preview `path`, if a loaded plugin claims its extension.
    fn preview_owner(&self, path: &Path) -> Option<(PluginId, String)> {
        self.registry
            .preview_for_path(path)
            .map(|owner| (owner.plugin, owner.mount.clone()))
    }

    /// Whether an open mount's plugin reads the overview.
    fn wants_overview(&self) -> bool {
        self.open_mounts().any(|open| {
            self.registry
                .plugin_by_id(open.plugin)
                .is_some_and(|entry| entry.manifest.grants(Capability::QueryOverview))
        })
    }

    /// Asks the runtime to tell subscribed plugins about a change.
    fn notify(&self, topic: Topic) {
        if let Some(desktop) = &self.desktop {
            desktop.runtime().notify_topic(topic);
        }
    }

    /// Records the active tab for `query.get-active-view` and the `active-view` topic.
    pub fn set_active_view(&self, view: Option<model::ActiveView>) {
        if self.services.set_active_view(view) {
            self.notify(Topic::ActiveView);
        }
    }

    pub fn set_custom_fields(&self, values: &std::collections::BTreeMap<String, String>) {
        let fields = values
            .iter()
            .map(|(name, value)| model::Field {
                name: name.clone(),
                value: value.clone(),
            })
            .collect();
        if self.services.set_custom_fields(fields) {
            self.notify(Topic::ActiveView);
        }
    }

    /// Records the color scheme for `query.get-palette` and the `theme` topic, and
    /// recolors open mounts.
    pub fn set_scheme(&self, scheme: &'static Scheme, cx: &mut App) {
        if self.services.set_palette(palette(scheme)) {
            self.notify(Topic::Theme);
        }
        for open in self.open_mounts() {
            open.view
                .update(cx, |view, cx| view.set_colors(&scheme.colors, cx));
        }
    }

    /// The registered v2 plugin that handles a keymap entry, if it belongs to one.
    fn plugin_for(&self, name: Option<&str>) -> Option<PluginId> {
        Some(self.registry.plugin(name?)?.id)
    }
}

/// The context of `open`, sized from its last layout or `estimate` before the first.
fn mount_context(open: &Mount, estimate: (u32, u32), cx: &App) -> model::Context {
    let view = open.view.read(cx);
    let (cols, rows) = match view.size() {
        (0, _) | (_, 0) => estimate,
        size => size,
    };
    model::Context {
        mount: open.mount.clone(),
        cols,
        rows,
        cell: model::Size {
            width: f32::from(open.metrics.cell.width),
            height: f32::from(open.metrics.cell.height),
        },
        focused: view.focused().map(str::to_owned),
        target: open.target.clone(),
    }
}

/// Splits effects at the first `render`: those before it apply now and the rest wait for
/// its tree. `None` when there is no render.
fn split_render(mut effects: Vec<Effect>) -> (Vec<Effect>, Option<Vec<Effect>>) {
    match effects.iter().position(|effect| *effect == Effect::Render) {
        Some(at) => {
            let then = effects.split_off(at + 1);
            effects.pop();
            (effects, Some(then))
        }
        None => (effects, None),
    }
}

impl Workspace {
    fn watch_v2(
        window: &mut Window,
        cx: &mut Context<Self>,
        updates: async_channel::Receiver<PluginUpdate>,
        reloads: async_channel::Receiver<Reloaded>,
        requests: async_channel::Receiver<HostRequest>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(update) = updates.recv().await {
                let handled = this.update_in(cx, |this, window, cx| match update {
                    PluginUpdate::Effects {
                        plugin,
                        mount,
                        effects,
                    } => this.v2_apply(plugin, Some(&mount), effects, window, cx),
                    PluginUpdate::MountError {
                        plugin,
                        mounts,
                        message,
                    } => this.v2_mount_error(plugin, &mounts, message, cx),
                    PluginUpdate::LoadError(error) => this.show_error(error, cx),
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(reloaded) = reloads.recv().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.v2_reloaded(reloaded, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(request) = requests.recv().await {
                if this
                    .update_in(cx, |this, window, cx| match request {
                        HostRequest::Command(request) => match HostCommand::parse(&request) {
                            Ok(command) => this.run_host_command(command, window, cx),
                            Err(error) => this.show_error(format!("{error:#}"), cx),
                        },
                        HostRequest::Error { plugin, message } => {
                            this.show_error(format!("Plugin `{plugin}`: {message}"), cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Runs queued plugin calls one at a time, off the GUI thread.
    fn drain_v2_jobs(
        window: &mut Window,
        cx: &mut Context<Self>,
        runtime: WasmPluginRuntime,
        queue: async_channel::Receiver<Job>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(job) = queue.recv().await {
                let Ok(call) =
                    this.update_in(cx, |this, window, cx| this.v2_prepare(job, window, cx))
                else {
                    break;
                };
                let Some(Call {
                    plugin,
                    mount,
                    context,
                    kind,
                }) = call
                else {
                    continue;
                };
                let runtime = runtime.clone();
                let (result, kind) = cx
                    .background_executor()
                    .spawn(async move {
                        let result = match (&kind, &context) {
                            (CallKind::Event { event, .. }, context) => runtime
                                .on_event(plugin, context.as_ref(), event)
                                .map(Outcome::Effects),
                            (CallKind::Render { .. }, Some(context)) => {
                                runtime.render(plugin, context).map(Outcome::Tree)
                            }
                            (CallKind::Render { .. }, None) => {
                                Err(anyhow::anyhow!("A render needs a mount"))
                            }
                        };
                        (result, kind)
                    })
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        this.v2_finish(plugin, mount, kind, result, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Reads the overview for plugins that can see it, while one of their mounts is open,
    /// and tells subscribers when it changes.
    fn poll_v2_overview(window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(OVERVIEW_REFRESH).await;
                let Ok(wanted) = this.update(cx, |this, _| this.v2.wants_overview()) else {
                    break;
                };
                if !wanted {
                    continue;
                }
                let overview = cx
                    .background_executor()
                    .spawn(async { client::overview() })
                    .await;
                let Ok(overview) = overview else {
                    continue;
                };
                if this
                    .update(cx, |this, _| {
                        if this.v2.services.set_overview(overview) {
                            this.v2.notify(Topic::Overview);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Turns a queued job into a call with its current context. Mount jobs for a mount that
    /// has closed are dropped.
    fn v2_prepare(&mut self, job: Job, window: &Window, cx: &mut Context<Self>) -> Option<Call> {
        match job {
            Job::Event {
                plugin,
                mount,
                event,
                context,
                render,
            } => {
                let context = match (context, &mount) {
                    (Some(context), _) => Some(context),
                    (None, Some(mount)) => {
                        let open = self.v2.mount(plugin, mount)?;
                        Some(mount_context(open, self.v2_estimate(open, window), cx))
                    }
                    (None, None) => None,
                };
                Some(Call {
                    plugin,
                    mount,
                    context,
                    kind: CallKind::Event { event, render },
                })
            }
            Job::Render {
                plugin,
                mount,
                then,
            } => {
                let open = self.v2.mount(plugin, &mount)?;
                let context = mount_context(open, self.v2_estimate(open, window), cx);
                Some(Call {
                    plugin,
                    mount: Some(mount),
                    context: Some(context),
                    kind: CallKind::Render { then },
                })
            }
        }
    }

    /// The size of a mount before its first layout.
    fn v2_estimate(&self, open: &Mount, window: &Window) -> (u32, u32) {
        let cell = open.metrics.cell;
        let viewport = window.viewport_size();
        let cols = |width: f32| (width / f32::from(cell.width).max(1.)).max(1.) as u32;
        let rows = |height: f32| (height / f32::from(cell.height).max(1.)).max(1.) as u32;
        if self
            .v2
            .bottom
            .as_ref()
            .is_some_and(|bottom| std::ptr::eq(bottom, open))
        {
            (cols(f32::from(viewport.width)), 1)
        } else if self
            .v2
            .preview
            .as_ref()
            .is_some_and(|preview| std::ptr::eq(&preview.open, open))
        {
            // The preview pane takes about half the window, under its tab row.
            (
                cols(f32::from(viewport.width) * PREVIEW_WIDTH),
                rows(f32::from(viewport.height) - 80.),
            )
        } else {
            (
                cols((f32::from(viewport.width) - 32.).clamp(0., PANEL_MAX_WIDTH) - 24.),
                rows(f32::from(viewport.height) - 120.),
            )
        }
    }

    fn v2_finish(
        &mut self,
        plugin: PluginId,
        mount: Option<String>,
        kind: CallKind,
        result: Result<Outcome>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (result, kind) {
            (Ok(Outcome::Effects(mut effects)), CallKind::Event { render, event }) => {
                if render && mount.is_some() && !effects.contains(&Effect::Render) {
                    effects.insert(0, Effect::Render);
                }
                if matches!(event, Event::Command(id) if id == "tab.paths")
                    && effects
                        .iter()
                        .any(|effect| matches!(effect, Effect::OpenMount(_)))
                {
                    self.v2.opener = Some(Command::TabPaths);
                }
                self.v2_apply(plugin, mount.as_deref(), effects, window, cx);
            }
            (Ok(Outcome::Tree(tree)), CallKind::Render { then }) => {
                let Some(open) = mount
                    .as_deref()
                    .and_then(|mount| self.v2.mount(plugin, mount))
                else {
                    return;
                };
                let view = open.view.clone();
                view.update(cx, |view, cx| view.set_tree(Arc::new(tree), window, cx));
                cx.notify();
                self.v2_apply(plugin, mount.as_deref(), then, window, cx);
            }
            (Ok(_), _) => {}
            (Err(error), kind) => {
                let message = format!("{error:#}");
                match mount
                    .as_deref()
                    .and_then(|mount| self.v2.mount(plugin, mount))
                {
                    Some(open) if matches!(kind, CallKind::Render { .. }) => {
                        open.view
                            .update(cx, |view, cx| view.set_error(Some(message), cx));
                        cx.notify();
                    }
                    _ => self.show_error(message, cx),
                }
            }
        }
    }

    /// Applies a plugin's effects for `mount`, or for the plugin itself when `None`.
    fn v2_apply(
        &mut self,
        plugin: PluginId,
        mount: Option<&str>,
        effects: Vec<Effect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (now, rendering) = split_render(effects);
        for effect in now {
            match effect {
                Effect::OpenMount(id) => self.v2_open(plugin, &id, window, cx),
                Effect::CloseMount(id) => self.v2_close(plugin, &id, true, window, cx),
                Effect::Focus(_) | Effect::ScrollIntoView(_) => {
                    if let Some(open) = mount.and_then(|mount| self.v2.mount(plugin, mount)) {
                        open.view.update(cx, |view, cx| {
                            view.apply(&effect, cx);
                        });
                    }
                }
                Effect::Render => {}
            }
        }
        if let (Some(then), Some(mount)) = (rendering, mount) {
            self.v2.send(Job::Render {
                plugin,
                mount: mount.to_owned(),
                then,
            });
        }
    }

    fn v2_mount_error(
        &mut self,
        plugin: PluginId,
        mounts: &[String],
        message: String,
        cx: &mut Context<Self>,
    ) {
        let mut shown = false;
        for mount in mounts {
            if let Some(open) = self.v2.mount(plugin, mount) {
                open.view
                    .update(cx, |view, cx| view.set_error(Some(message.clone()), cx));
                shown = true;
            }
        }
        if shown {
            cx.notify();
        } else {
            self.show_error(message, cx);
        }
    }

    /// Creates the view for a mount and sends it `opened`. A preview mount passes its
    /// target and the loader for its files.
    fn v2_mount(
        &mut self,
        plugin: PluginId,
        mount: &str,
        text_size: f32,
        preview: Option<(String, FileLoader)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Mount> {
        let entry = self.v2.registry.plugin_by_id(plugin)?;
        let declared = entry.manifest.mount(mount)?;
        let title = declared.title.clone();
        let is_bottom = declared.kind == MountKind::TerminalBottom;
        let name = entry.manifest.name.clone();
        let metrics = Metrics::terminal(text_size, window, cx);
        let scheme: &'static Scheme = cx.global::<DesktopScheme>().0;
        let colors = &scheme.colors;
        let jobs = self.v2.jobs.clone();
        let id = mount.to_owned();
        let (target, files) = preview.unzip();
        let view = cx.new(|_| {
            let view = PluginView::new(colors, metrics, move |event, _, _| {
                let event = match event {
                    PluginViewEvent::Click(node) => Event::Click(node.clone()),
                    PluginViewEvent::Focus(node) => Event::Focus(node.clone()),
                    PluginViewEvent::Resized { .. } => Event::Resized,
                };
                let _ = jobs.try_send(Job::Event {
                    plugin,
                    mount: Some(id.clone()),
                    event,
                    context: None,
                    render: false,
                });
            });
            let view = match files {
                Some(files) => view.with_files(files),
                None => view,
            };
            if is_bottom {
                view.with_line_height(phi())
            } else {
                view
            }
        });
        self.v2.send(Job::Event {
            plugin,
            mount: Some(mount.to_owned()),
            event: Event::Opened,
            context: None,
            render: true,
        });
        Some(Mount {
            plugin,
            name,
            mount: mount.to_owned(),
            title,
            view,
            focus: cx.focus_handle(),
            metrics,
            opener: None,
            target,
        })
    }

    /// Opens one of a plugin's mounts. Panels take the overlay slot; the bottom bar and
    /// previews are opened by the host, not by effects.
    fn v2_open(
        &mut self,
        plugin: PluginId,
        mount: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opener = self.v2.opener.take();
        let Some(kind) = self
            .v2
            .registry
            .plugin_by_id(plugin)
            .and_then(|entry| entry.manifest.mount(mount))
            .map(|mount| mount.kind.clone())
        else {
            return;
        };
        if kind != MountKind::Panel {
            return;
        }
        if let Some(open) = self.v2.panel.as_ref().filter(|open| open.is(plugin, mount)) {
            open.focus.focus(window);
            return;
        }
        if let Some(open) = self.v2.panel.as_ref() {
            let (plugin, mount) = (open.plugin, open.mount.clone());
            self.v2_close(plugin, &mount, false, window, cx);
        }
        self.panel = None;
        self.picker = None;
        self.dag = None;
        let Some(mut open) = self.v2_mount(plugin, mount, panel_view::TEXT_SIZE, None, window, cx)
        else {
            return;
        };
        open.opener = opener;
        open.focus.focus(window);
        self.v2.panel = Some(open);
        cx.notify();
    }

    /// Closes an open panel mount and sends it `closed`.
    fn v2_close(
        &mut self,
        plugin: PluginId,
        mount: &str,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .v2
            .panel
            .as_ref()
            .is_some_and(|open| open.is(plugin, mount))
        {
            return;
        }
        let open = self.v2.panel.take().expect("the panel is open");
        let context = mount_context(&open, self.v2_estimate(&open, window), cx);
        open.view.update(cx, |view, cx| view.release(window, cx));
        self.v2.send(Job::Event {
            plugin,
            mount: Some(open.mount),
            event: Event::Closed,
            context: Some(context),
            render: false,
        });
        if restore {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    /// Closes the open plugin panel, if any.
    pub(super) fn v2_close_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &self.v2.panel {
            let (plugin, mount) = (open.plugin, open.mount.clone());
            self.v2_close(plugin, &mount, true, window, cx);
        }
    }

    /// Takes a reload's registry. Open mounts belonged to the unloaded instances, so the
    /// panel closes and the bottom bar starts again with its new owner.
    fn v2_reloaded(&mut self, reloaded: Reloaded, window: &mut Window, cx: &mut Context<Self>) {
        let had_panel = self.v2.panel.is_some();
        let preview = self.v2.preview.take().map(|preview| {
            preview.live.store(false, Ordering::Relaxed);
            preview.open
        });
        for open in [self.v2.panel.take(), self.v2.bottom.take(), preview]
            .into_iter()
            .flatten()
        {
            open.view.update(cx, |view, cx| view.release(window, cx));
        }
        self.v2.registry = reloaded.registry;
        if !reloaded.v1_bottom
            && let Some(owner) = self.v2.registry.terminal_bottom().cloned()
        {
            self.v2.bottom = self.v2_mount(
                owner.plugin,
                &owner.mount,
                BOTTOM_TEXT_SIZE,
                None,
                window,
                cx,
            );
        }
        // The preview's owner may have changed; open it again from the new registry.
        self.v2_sync_preview(window, cx);
        if had_panel {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    /// Runs a keymap entry that belongs to a v2 plugin. Returns false for other entries.
    pub(super) fn v2_invoke(&mut self, id: PluginCommandId) -> bool {
        let Some(entry) = self.keymap.plugin(id) else {
            return false;
        };
        let Some(plugin) = self.v2.plugin_for(entry.plugin.as_deref()) else {
            return entry.plugin.is_some();
        };
        let mount = match entry.scope {
            Scope::Mount => match entry.mount.as_deref().and_then(|mount| {
                [
                    self.v2.panel.as_ref(),
                    self.v2.preview.as_ref().map(|preview| &preview.open),
                ]
                .into_iter()
                .flatten()
                .find(|open| open.is(plugin, mount))
                .map(|open| open.mount.clone())
            }) {
                Some(mount) => Some(mount),
                // A mount command only runs while its mount is open.
                None => return true,
            },
            _ => None,
        };
        let event = Event::Command(entry.name.clone());
        if mount.is_none() {
            self.v2.opener = Some(Command::Plugin(id));
        }
        self.v2.send(Job::Event {
            plugin,
            mount,
            event,
            context: None,
            render: false,
        });
        true
    }

    /// Hands the built-in `tab.paths` command to the v2 bottom-bar owner. Returns false
    /// when there is none, so the v1 picker opens instead.
    pub(super) fn v2_tab_paths(&mut self) -> bool {
        let Some(bottom) = &self.v2.bottom else {
            return false;
        };
        self.v2.send(Job::Event {
            plugin: bottom.plugin,
            mount: Some(bottom.mount.clone()),
            event: Event::Command("tab.paths".into()),
            context: None,
            render: false,
        });
        true
    }

    /// Keys while a plugin panel has focus. Prefixed commands fall through to the usual
    /// handling. Esc closes the panel; other keys run the panel's mount commands.
    pub(super) fn v2_panel_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &event.keystroke;
        if self.prefix.is_some() || self.keymap.command(Scope::Prefix, stroke).is_some() {
            return false;
        }
        cx.stop_propagation();
        let Some(open) = &self.v2.panel else {
            return true;
        };
        if self.keymap.command(Scope::Panel, stroke) == Some(Command::PanelClose) {
            if !event.is_held {
                self.v2_close_panel(window, cx);
            }
            return true;
        }
        if let Some(command @ (Command::MountFocusNext | Command::MountFocusPrevious)) =
            self.keymap.command(Scope::Mount, stroke)
        {
            let view = open.view.clone();
            view.update(cx, |view, cx| {
                view.focus_step(command == Command::MountFocusNext, window, cx);
            });
            return true;
        }
        if let Some(Command::Plugin(id)) =
            self.keymap.mount_command(&open.name, &open.mount, stroke)
        {
            self.v2_invoke(id);
        }
        true
    }

    /// Runs a command a plugin asked for, as the user's own command would.
    fn run_host_command(
        &mut self,
        command: HostCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(command, HostCommand::Copy(_)) {
            self.v2_close_panel(window, cx);
        }
        match command {
            HostCommand::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            HostCommand::OpenRun(run) => self.open_dag_link(run, window, cx),
            HostCommand::FocusBox(id) => {
                if self.layout.boxes.iter().any(|entry| entry.id == id) {
                    self.activate_box(id, window, cx);
                } else {
                    self.show_error(format!("There is no box {id}."), cx);
                }
            }
            HostCommand::OpenPreview(path) => {
                let target = path.display().to_string();
                self.v2_resolve(target, window, cx);
            }
            HostCommand::OpenArtifact(uri) => self.v2_resolve(uri, window, cx),
        }
    }

    fn v2_resolve(&mut self, target: String, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_view() {
            Some(session) => self.resolve(session, target, true, window, cx),
            None => self.show_error("Open a terminal in this box to preview files.", cx),
        }
    }

    /// Opens, closes or reopens the preview mount so it matches the shown preview tab: open
    /// while a tab with a plugin preview is shown and a plugin claims its extension, for that
    /// tab's file. Called after every change to the previews and on render, since some
    /// changes happen where no window is at hand.
    pub(super) fn v2_sync_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.active_preview_index().and_then(|index| {
            let tab = &self.previews[index];
            let Preview::Plugin { path, generation } = &tab.preview else {
                return None;
            };
            let (plugin, mount) = self.v2.preview_owner(path)?;
            Some((tab.id, *generation, plugin, mount, path.clone()))
        });
        let current = self.v2.preview.as_ref().map(|preview| {
            (
                preview.tab,
                preview.generation,
                preview.open.plugin,
                preview.open.mount.clone(),
            )
        });
        if current
            == wanted.as_ref().map(|(tab, generation, plugin, mount, _)| {
                (*tab, *generation, *plugin, mount.clone())
            })
        {
            return;
        }
        self.v2_close_preview(window, cx);
        let Some((tab, generation, plugin, mount, path)) = wanted else {
            return;
        };
        let Some(runtime) = self
            .v2
            .desktop
            .as_ref()
            .map(|desktop| desktop.runtime().clone())
        else {
            return;
        };
        let Some(target) = path.to_str().map(str::to_owned) else {
            self.show_error(
                format!("Can't preview {}: the path isn't UTF-8.", path.display()),
                cx,
            );
            return;
        };
        let live = Arc::new(AtomicBool::new(true));
        let files: FileLoader = {
            let (live, mount) = (live.clone(), mount.clone());
            Arc::new(move |path: &str| {
                let closed = || "This preview has closed".to_owned();
                if !live.load(Ordering::Relaxed) {
                    return Err(closed());
                }
                let bytes = runtime
                    .read_file(plugin, &mount, path)
                    .map_err(|error| format!("{error:#}"))?;
                // Drop what a read returns after the preview closed or moved on.
                live.load(Ordering::Relaxed)
                    .then_some(bytes)
                    .ok_or_else(closed)
            })
        };
        let Some(open) = self.v2_mount(
            plugin,
            &mount,
            panel_view::TEXT_SIZE,
            Some((target, files)),
            window,
            cx,
        ) else {
            return;
        };
        self.v2.preview = Some(PreviewMount {
            tab,
            generation,
            open,
            live,
        });
    }

    /// Closes the open preview mount: its pages stop serving, its loads are dropped, and
    /// the plugin gets `closed`, which revokes the mount's file grant.
    fn v2_close_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.v2.preview.take() else {
            return;
        };
        preview.live.store(false, Ordering::Relaxed);
        let open = preview.open;
        let context = mount_context(&open, self.v2_estimate(&open, window), cx);
        open.view.update(cx, |view, cx| view.release(window, cx));
        self.v2.send(Job::Event {
            plugin: open.plugin,
            mount: Some(open.mount),
            event: Event::Closed,
            context: Some(context),
            render: false,
        });
    }

    /// Applies a preview key to the plugin preview in tab `tab`: scroll moves its html page
    /// or first scroll node, reload opens the mount afresh so the plugin reads the file
    /// again, and interact focuses its html page. Returns false when the action doesn't fit.
    pub(super) fn v2_preview_action(
        &mut self,
        tab: usize,
        action: PreviewAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if action == PreviewAction::Reload {
            let generation = self.next_id();
            if let Preview::Plugin {
                generation: current,
                ..
            } = &mut self.previews[tab].preview
            {
                *current = generation;
            }
            self.v2_sync_preview(window, cx);
            return true;
        }
        let id = self.previews[tab].id;
        let Some(view) = self
            .v2
            .preview
            .as_ref()
            .filter(|preview| preview.tab == id)
            .map(|preview| preview.open.view.clone())
        else {
            return false;
        };
        match action {
            PreviewAction::Scroll(lines) => view.update(cx, |view, cx| view.scroll_by(lines, cx)),
            PreviewAction::Interact => view.read(cx).focus_page(window, cx),
            _ => false,
        }
    }

    /// Runs the shown plugin preview's mount command for a key the preview pane doesn't
    /// use. Returns false when there is none.
    pub(super) fn v2_preview_key(&mut self, stroke: &Keystroke) -> bool {
        let Some(open) = self.v2.preview.as_ref().map(|preview| &preview.open) else {
            return false;
        };
        match self.keymap.mount_command(&open.name, &open.mount, stroke) {
            Some(Command::Plugin(id)) => self.v2_invoke(id),
            _ => false,
        }
    }

    /// The content of a plugin preview tab: the plugin's mount once it's open, or why no
    /// plugin shows the file.
    pub(super) fn render_v2_preview(&self, tab: u64, path: &Path, colors: &Colors) -> AnyElement {
        if let Some(preview) = self
            .v2
            .preview
            .as_ref()
            .filter(|preview| preview.tab == tab)
        {
            return div()
                .size_full()
                .p_2()
                .child(preview.open.view.clone())
                .into_any_element();
        }
        let message = match path.extension().and_then(|extension| extension.to_str()) {
            _ if self.v2.desktop.is_none() => {
                "Plugins are unavailable, so this file can't be previewed".to_owned()
            }
            Some(extension) => format!(
                "No plugin previews .{} files",
                extension.to_ascii_lowercase()
            ),
            None => "No plugin previews files without an extension".to_owned(),
        };
        div()
            .p_4()
            .text_color(rgb(colors.muted))
            .child(message)
            .into_any_element()
    }

    /// The plugin panel overlay, in the slot v1 panels use.
    pub(super) fn render_v2_panel(&self, colors: &Colors, cx: &App) -> Option<AnyElement> {
        let open = self.v2.panel.as_ref()?;
        let close = self.keymap.first(Scope::Panel, Command::PanelClose);
        let (width, height) = open.view.read(cx).panel_size_caps();
        let max_width = width.map_or(px(PANEL_MAX_WIDTH), |width| {
            (width + px(24.)).min(px(PANEL_MAX_WIDTH))
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba((colors.background << 8) | 0x88))
                .flex()
                .justify_center()
                .items_start()
                .pt(px(48.))
                .px_4()
                .pb_4()
                .child(
                    div()
                        .id("v2-panel")
                        .track_focus(&open.focus)
                        .w_full()
                        .max_w(max_width)
                        .h_full()
                        .when_some(height, |panel, height| panel.max_h(height + px(52.)))
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .overflow_hidden()
                        .bg(rgb(colors.surface))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .rounded_md()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_color(rgb(colors.accent))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(open.title.clone())
                                .child(
                                    div()
                                        .text_color(rgb(colors.muted))
                                        .font_weight(FontWeight::NORMAL)
                                        .child(format!("{close} closes")),
                                ),
                        )
                        .child(div().flex_1().min_h_0().child(open.view.clone())),
                )
                .into_any_element(),
        )
    }

    /// The v2 bottom bar, when a v2 plugin owns it.
    pub(super) fn render_v2_bottom(&self, colors: &Colors, cx: &App) -> Option<AnyElement> {
        let open = self.v2.bottom.as_ref()?;
        Some(
            bottom_view(open.view.clone(), open.view.read(cx).has_body(), colors)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
#[path = "v2_mounts_tests.rs"]
mod tests;

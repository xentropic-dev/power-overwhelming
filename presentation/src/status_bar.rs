use crate::plugin_view::{Metrics, PluginView, PluginViewEvent};
use gpui::{prelude::*, *};
use infrastructure::plugins::{
    ActiveView,
    panel::PanelPlugins,
    ui::{UiActions, UiColor, UiPlugins, UiRow, UiUpdate, row_tree},
    v2::DesktopPlugins,
};
use infrastructure::{
    config::Sections,
    theme::{self, Colors, Scheme},
};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) const BOTTOM_TEXT_SIZE: f32 = 11.;
const BOTTOM_HEIGHT: f32 = 25.;

pub(crate) fn bottom_view(view: Entity<PluginView>, visible: bool, colors: &Colors) -> Div {
    div()
        .flex_none()
        .w_full()
        .h(px(if visible { BOTTOM_HEIGHT } else { 0. }))
        .min_w_0()
        .overflow_hidden()
        .when(visible, |bar| {
            bar.border_t_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.surface))
        })
        .child(view)
}

/// The RGB value of a plugin color name. `contrast` picks ink that reads on `background`.
pub(crate) fn ui_color(colors: &Colors, role: UiColor, background: u32) -> u32 {
    match role {
        UiColor::Contrast => colors.contrast(background),
        UiColor::Foreground => colors.foreground,
        UiColor::Background => colors.background,
        UiColor::Accent => colors.accent,
        UiColor::Muted => colors.muted,
        UiColor::Surface => colors.surface,
        UiColor::Raised => colors.raised,
        UiColor::Ansi(index) => colors.indexed[index],
        UiColor::Hex(value) => value,
    }
}

pub enum ConfigChanged<S> {
    Settings(S),
    Error(Option<String>),
    Fields(BTreeMap<String, String>),
}
impl<S: 'static> EventEmitter<ConfigChanged<S>> for StatusBar {}

pub struct StatusBar {
    active: Option<ActiveView>,
    scheme: &'static Scheme,
    view: Entity<PluginView>,
    metrics: Metrics,
    columns: Option<usize>,
    revision: u64,
    fields_revision: u64,
    row: Option<UiRow>,
    plugins: UiPlugins,
    _updates: Task<()>,
}

impl StatusBar {
    pub fn new<S: Send + Sync + 'static>(
        window: &mut Window,
        cx: &mut Context<Self>,
        defaults: Sections,
        validate: fn(&Sections) -> anyhow::Result<S>,
        panels: PanelPlugins,
        v2: Option<DesktopPlugins>,
    ) -> Self {
        let metrics = Metrics::terminal(BOTTOM_TEXT_SIZE, window, cx);
        let owner = cx.weak_entity();
        let view = cx.new(|_| {
            PluginView::new(
                &theme::default_scheme().colors,
                metrics,
                move |event, window, cx| {
                    if let PluginViewEvent::Resized { cols, .. } = *event {
                        // The listener runs while PluginView is borrowed, so defer replacing its tree.
                        let owner = owner.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = owner.update(cx, |bar, cx| {
                                if cols > 0 && Some(cols as usize) != bar.columns {
                                    bar.columns = Some(cols as usize);
                                    bar.refresh(window, cx);
                                }
                            });
                        });
                    }
                },
            )
            .with_line_height(phi())
        });
        let (plugins, updates) = UiPlugins::start(defaults, validate, panels, v2);
        let updates = cx.spawn_in(window, async move |bar, cx| {
            while let Ok(update) = updates.recv().await {
                if bar
                    .update_in(cx, |bar, window, cx| match update {
                        UiUpdate::Row { revision, row } if revision == bar.revision => {
                            bar.row = row;
                            bar.refresh(window, cx);
                        }
                        UiUpdate::Row { .. } => {}
                        UiUpdate::Settings(settings) => cx.emit(ConfigChanged::Settings(settings)),
                        UiUpdate::Error(error) => cx.emit(ConfigChanged::<S>::Error(error)),
                        UiUpdate::Fields { revision, values }
                            if revision == bar.fields_revision =>
                        {
                            cx.emit(ConfigChanged::<S>::Fields(values));
                        }
                        UiUpdate::Fields { .. } => {}
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            active: None,
            scheme: theme::default_scheme(),
            view,
            metrics,
            columns: None,
            revision: 0,
            fields_revision: 0,
            row: None,
            plugins,
            _updates: updates,
        }
    }

    pub fn reload(&mut self, _: &mut Context<Self>) {
        self.plugins.reload();
    }

    pub fn actions(&self) -> Option<&UiActions> {
        self.row.as_ref()?.actions.as_ref()
    }

    pub fn set_view(
        &mut self,
        active: Option<ActiveView>,
        scheme: &'static Scheme,
        cx: &mut Context<Self>,
    ) {
        let view_changed = self.active != active;
        let scheme_changed = !std::ptr::eq(self.scheme, scheme);
        if !view_changed && !scheme_changed {
            return;
        }
        if scheme_changed
            || self.active.as_ref().map(|view| &view.session)
                != active.as_ref().map(|view| &view.session)
        {
            self.row = None;
        }
        self.scheme = scheme;
        self.revision += 1;
        if view_changed {
            self.fields_revision = self.revision;
            self.active = active;
            self.plugins
                .view(self.revision, self.active.clone(), scheme);
        } else {
            self.plugins.theme(self.revision, scheme);
        }
        cx.notify();
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = &self.row {
            let columns = self.columns.unwrap_or_else(|| {
                (window.viewport_size().width / self.metrics.cell.width) as usize
            });
            let tree = row_tree(
                row,
                self.scheme,
                columns,
                f32::from(self.metrics.cell.width),
            );
            self.view.update(cx, |view, cx| {
                view.set_colors(&self.scheme.colors, cx);
                view.set_tree(Arc::new(tree), window, cx);
            });
        }
        cx.notify();
    }
}

impl Render for StatusBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.row.is_some() && self.view.read(cx).has_body();
        bottom_view(self.view.clone(), visible, &self.scheme.colors)
    }
}

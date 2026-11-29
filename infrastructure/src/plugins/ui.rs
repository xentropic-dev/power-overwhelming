use super::{
    ActiveView as ViewSnapshot, PLUGIN_COMMANDS_SECTION, StatusBarPlugins,
    clock::Clock,
    host::{CALL_EPOCHS, engine, load_component, store_limits},
    merge_command_keys,
    panel::{PanelPlugins, PanelSetup},
    v2::DesktopPlugins,
};
use crate::{
    config::{self, Sections},
    theme::{self, Scheme},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};
use wasmtime::{
    Engine, Store, StoreLimits,
    component::{HasSelf, Linker},
};

wasmtime::component::bindgen!({
    path: "../plugins/wit/terminal-ui.wit",
    world: "terminal-bottom-with-palette",
});

use self::power::terminal_ui::{palette, types};
pub use power::terminal_ui::types::{ActionMenu as UiActions, Overflow, Segment as UiSegment};

pub use self::Row as UiRow;

struct HostState {
    limits: StoreLimits,
    scheme: Option<&'static Scheme>,
}

impl types::Host for HostState {}

impl palette::Host for HostState {
    fn get_palette(&mut self) -> Option<palette::Colors> {
        self.scheme.map(palette_colors)
    }
}

/// The palette a plugin sees for `scheme`.
pub(super) fn palette_colors(scheme: &Scheme) -> palette::Colors {
    let colors = &scheme.colors;
    palette::Colors {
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
        border: colors.border,
        link: colors.link,
        error: colors.error,
    }
}

pub enum UiUpdate<S> {
    Settings(S),
    Row {
        revision: u64,
        row: Option<Row>,
    },
    Error(Option<String>),
    Fields {
        revision: u64,
        values: BTreeMap<String, String>,
    },
}

enum Event {
    View(u64, Option<ViewSnapshot>, &'static Scheme),
    Theme(u64, &'static Scheme),
    Reload,
    Fields(u64, BTreeMap<String, String>),
    Stop,
}

pub struct UiPlugins(mpsc::Sender<Event>);

impl UiPlugins {
    /// Starts the bottom-row worker. It also merges the commands and settings tables of
    /// `panels` into the defaults before config.lua runs, records the commands for `validate`
    /// under [`PLUGIN_COMMANDS_SECTION`], and hands `panels` their evaluated settings.
    ///
    /// `v2` reloads the v2 plugins whenever this worker loads the configuration, and its
    /// commands and settings tables join the panel plugins'.
    pub fn start<S: Send + Sync + 'static>(
        defaults: Sections,
        validate: fn(&Sections) -> Result<S>,
        panels: PanelPlugins,
        v2: Option<DesktopPlugins>,
    ) -> (Self, async_channel::Receiver<UiUpdate<S>>) {
        let (events, receiver) = mpsc::channel();
        let (updates, results) = async_channel::unbounded();
        let fields_events = events.clone();
        let (field_requests, requests) = async_channel::bounded(1);
        thread::spawn(move || publish_fields(requests, fields_events));
        thread::spawn(move || {
            if let Err(error) = run(
                receiver,
                &updates,
                field_requests,
                defaults,
                validate,
                &panels,
                v2.as_ref(),
            ) {
                let _ = updates.send_blocking(UiUpdate::Error(Some(format!(
                    "Status UI failed. {error:#}"
                ))));
            }
        });
        (Self(events), results)
    }

    pub fn view(&self, revision: u64, view: Option<ViewSnapshot>, scheme: &'static Scheme) {
        let _ = self.0.send(Event::View(revision, view, scheme));
    }

    pub fn theme(&self, revision: u64, scheme: &'static Scheme) {
        let _ = self.0.send(Event::Theme(revision, scheme));
    }

    pub fn reload(&self) {
        let _ = self.0.send(Event::Reload);
    }
}

impl Drop for UiPlugins {
    fn drop(&mut self) {
        // The field worker also holds a sender and shuts down after the UI worker drops its queue.
        let _ = self.0.send(Event::Stop);
    }
}

struct Runtime {
    engine: Engine,
    linker: Linker<HostState>,
    watchdog: mpsc::Sender<()>,
}

impl Runtime {
    fn new() -> Result<Self> {
        let (engine, watchdog) = engine()?;
        let mut linker = Linker::new(&engine);
        TerminalBottomWithPalette::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)?;
        Ok(Self {
            engine,
            linker,
            watchdog,
        })
    }

    fn load(&self, path: &Path) -> Result<Option<(Plugin, Option<PluginSettings>)>> {
        let component = load_component(path, &self.engine)
            .with_context(|| format!("Load {}", path.display()))?;
        if component
            .component_type()
            .get_export(&self.engine, "manifest")
            .is_some()
        {
            return Ok(None);
        }
        let mut store = Store::new(
            &self.engine,
            HostState {
                limits: store_limits(),
                scheme: None,
            },
        );
        store.limiter(|state| &mut state.limits);
        self.watchdog.send(())?;
        let loaded = (|| -> Result<_> {
            store.set_epoch_deadline(CALL_EPOCHS);
            let api = TerminalBottomWithPalette::instantiate(&mut store, &component, &self.linker)?;
            store.set_epoch_deadline(CALL_EPOCHS);
            let settings = api.call_settings(&mut store)?;
            if let Some(settings) = &settings {
                ensure!(
                    super::valid_status_field(&settings.key),
                    "Invalid plugin configuration key"
                );
            }
            Ok((
                Plugin {
                    store,
                    api,
                    clock: None,
                },
                settings,
            ))
        })();
        self.watchdog.send(())?;
        loaded.map(Some)
    }

    fn configure(&self, plugin: &mut Plugin, settings: &str) -> Result<()> {
        self.watchdog.send(())?;
        plugin.store.set_epoch_deadline(CALL_EPOCHS);
        let format = plugin.api.call_configure(&mut plugin.store, settings);
        self.watchdog.send(())?;
        plugin.clock = format?
            .map_err(anyhow::Error::msg)?
            .map(Clock::new)
            .transpose()?;
        Ok(())
    }

    fn render(
        &self,
        plugin: &mut Plugin,
        view: &ViewSnapshot,
        fields: &BTreeMap<String, String>,
        home: Option<&str>,
        scheme: &'static Scheme,
    ) -> Result<Option<Row>> {
        let fields = fields
            .iter()
            .map(|(name, value)| Field {
                name: name.clone(),
                value: value.clone(),
            })
            .chain(view.dag_progress.iter().map(|value| Field {
                name: "@dag.progress".into(),
                value: value.clone(),
            }))
            .collect::<Vec<_>>();
        let view = self::ActiveViewInput::from_view(view, home);
        let time = plugin.clock.as_ref().map(Clock::value);
        self.watchdog.send(())?;
        plugin.store.data_mut().scheme = Some(scheme);
        plugin.store.set_epoch_deadline(CALL_EPOCHS);
        let row = plugin
            .api
            .call_render(&mut plugin.store, &view, &fields, time.as_deref());
        plugin.store.data_mut().scheme = None;
        self.watchdog.send(())?;
        let row = row?.map_err(anyhow::Error::msg)?;
        if let Some(row) = &row {
            validate_row(row)?;
        }
        Ok(row)
    }
}

use self::power::terminal_ui::types::ActiveView as ActiveViewInput;

impl ActiveViewInput {
    fn from_view(view: &ViewSnapshot, home: Option<&str>) -> Self {
        Self {
            session: view.session.clone(),
            worktree_name: view.worktree_name.clone(),
            worktree_path: view.worktree_path.clone(),
            repository_path: view.repository_path.clone(),
            agent_type: view.agent_type.clone(),
            agent_task: view.agent_task.clone(),
            agent_model: view.agent_model.clone(),
            home: home.map(str::to_owned),
        }
    }
}

struct Plugin {
    store: Store<HostState>,
    api: TerminalBottomWithPalette,
    clock: Option<Clock>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiColor {
    Foreground,
    Background,
    Accent,
    Muted,
    Surface,
    Raised,
    Contrast,
    Ansi(usize),
    Hex(u32),
}

impl UiColor {
    pub fn parse(value: &str) -> Result<Self> {
        const ANSI: [&str; 16] = [
            "black",
            "red",
            "green",
            "yellow",
            "blue",
            "magenta",
            "cyan",
            "white",
            "bright-black",
            "bright-red",
            "bright-green",
            "bright-yellow",
            "bright-blue",
            "bright-magenta",
            "bright-cyan",
            "bright-white",
        ];
        Ok(match value {
            "foreground" => Self::Foreground,
            "background" => Self::Background,
            "accent" => Self::Accent,
            "muted" => Self::Muted,
            "surface" => Self::Surface,
            "raised" => Self::Raised,
            "contrast" => Self::Contrast,
            hex if hex.starts_with('#') && hex.len() == 7 => {
                Self::Hex(u32::from_str_radix(&hex[1..], 16)?)
            }
            name => Self::Ansi(
                ANSI.iter()
                    .position(|color| *color == name)
                    .with_context(|| format!("Unknown color {name:?}"))?,
            ),
        })
    }
}

fn validate_row(row: &Row) -> Result<()> {
    let line = |text: &str, max| text.len() <= max && !text.chars().any(char::is_control);
    ensure!(line(&row.separator, 32), "Invalid status separator");
    ensure!(
        row.left.len() + row.right.len() <= 48,
        "Too many status segments"
    );
    ensure!(
        row.left
            .iter()
            .chain(&row.right)
            .map(|segment| segment.text.len())
            .sum::<usize>()
            <= 64 * 1024,
        "Status text exceeds the row size limit"
    );
    for segment in row.left.iter().chain(&row.right) {
        ensure!(
            line(&segment.text, 16 * 1024),
            "Invalid status segment text"
        );
        for color in [segment.fg.as_deref(), segment.bg.as_deref()]
            .into_iter()
            .flatten()
        {
            ensure!(line(color, 32), "Invalid status segment color");
            UiColor::parse(color)?;
        }
    }
    if let Some(command) = &row.actions {
        ensure!(
            line(&command.title, 100) && command.choices.len() <= 20,
            "Invalid status command"
        );
        for choice in &command.choices {
            ensure!(
                line(&choice.title, 100)
                    && line(&choice.detail, 16 * 1024)
                    && choice.copy_text.len() <= 16 * 1024,
                "Invalid status command choice"
            );
        }
    }
    Ok(())
}

/// `defaults` with panel plugin settings tables and command keys merged in. A settings table
/// never replaces a section that already exists.
fn with_panels(mut defaults: Sections, panels: &PanelSetup) -> Sections {
    for settings in &panels.settings {
        defaults
            .entry(settings.key.clone())
            .or_insert_with(|| settings.defaults.clone());
    }
    if !panels.commands.is_empty() {
        merge_command_keys(
            defaults
                .entry(config::KEYS_SECTION.into())
                .or_insert_with(|| serde_json::json!({})),
            &panels.commands,
        );
    }
    defaults
}

/// Load both generations of plugins before evaluating the desktop configuration.
fn load<S>(
    runtime: &Runtime,
    directory: Option<&Path>,
    defaults: &Sections,
    panels: &PanelPlugins,
    v2: Option<&DesktopPlugins>,
    validate: fn(&Sections) -> Result<S>,
) -> Result<(Option<Plugin>, S)> {
    let mut defaults = defaults.clone();
    for section in [config::WORKTREES_SECTION, config::DAG_SECTION] {
        defaults
            .entry(section.into())
            .or_insert_with(|| serde_json::json!({}));
    }
    let mut setup = panels.setup();
    let mut legacy = directory
        .and_then(legacy_path)
        .map(|path| runtime.load(&path))
        .transpose()?
        .flatten();
    if let Some((_, Some(settings))) = &legacy {
        let value = serde_json::from_str(&settings.defaults_json)?;
        defaults.entry(settings.key.clone()).or_insert(value);
    }
    if v2.is_none() || legacy.is_some() {
        defaults.entry("power_bar".into()).or_insert_with(|| {
            serde_json::from_str(include_str!("../../../plugins/power-bar/defaults.json"))
                .expect("valid embedded Power-bar defaults")
        });
    }
    if let Some(v2) = v2 {
        let extra =
            v2.reload_with_legacy(&with_panels(defaults.clone(), &setup), legacy.is_some())?;
        setup.commands.extend(extra.commands);
        setup.settings.extend(extra.settings);
    }
    let resolved_defaults = with_panels(defaults.clone(), &setup);
    let evaluated = (|| -> Result<_> {
        let mut sections = match directory {
            Some(directory) => {
                config::load_from(&directory.join("config.lua"), resolved_defaults.clone())?
            }
            None => resolved_defaults.clone(),
        };
        if !setup.commands.is_empty() {
            sections.insert(
                PLUGIN_COMMANDS_SECTION.into(),
                serde_json::to_value(&setup.commands)?,
            );
        }
        config::worktree_root(&sections)?;
        config::worker_budget(&sections)?;
        let validated = validate(&sections)?;
        if let Some((plugin, settings)) = &mut legacy {
            let settings = settings.as_ref().map_or_else(
                || "{}".into(),
                |settings| sections[&settings.key].to_string(),
            );
            runtime.configure(plugin, &settings)?;
        }
        Ok((validated, sections))
    })();
    match evaluated {
        Ok((validated, sections)) => {
            panels.configure(panel_settings(&defaults, &sections, &setup));
            Ok((legacy.map(|(plugin, _)| plugin), validated))
        }
        Err(error) => {
            panels.configure(panel_settings(&defaults, &resolved_defaults, &setup));
            Err(error)
        }
    }
}

fn legacy_path(directory: &Path) -> Option<PathBuf> {
    let file = super::v2::V1_BOTTOM_FILE;
    [directory.join(file), directory.join("plugins").join(file)]
        .into_iter()
        .find(|path| path.is_file())
}

/// The evaluated settings tables of panel plugins whose key no built-in section claims.
fn panel_settings(
    base: &Sections,
    sections: &Sections,
    panels: &PanelSetup,
) -> BTreeMap<String, serde_json::Value> {
    panels
        .settings
        .iter()
        .filter(|settings| !base.contains_key(&settings.key))
        .filter_map(|settings| {
            let value = sections.get(&settings.key)?;
            Some((settings.key.clone(), value.clone()))
        })
        .collect()
}

fn run<S: Send + Sync + 'static>(
    receiver: mpsc::Receiver<Event>,
    updates: &async_channel::Sender<UiUpdate<S>>,
    field_requests: async_channel::Sender<(u64, ViewSnapshot)>,
    defaults: Sections,
    validate: fn(&Sections) -> Result<S>,
    panels: &PanelPlugins,
    v2: Option<&DesktopPlugins>,
) -> Result<()> {
    let runtime = Runtime::new()?;
    let directory = config::directory();
    let home = env::var("HOME").ok();
    let mut plugin = match load(
        &runtime,
        directory.as_deref(),
        &defaults,
        panels,
        v2,
        validate,
    ) {
        Ok((plugin, settings)) => {
            updates.send_blocking(UiUpdate::Settings(settings))?;
            plugin
        }
        Err(error) => {
            updates.send_blocking(UiUpdate::Error(Some(format!(
                "Status UI configuration failed. {error:#}"
            ))))?;
            None
        }
    };
    let mut active = None;
    let mut fields = BTreeMap::new();
    let mut revision = 0;
    let mut fields_revision = 0;
    let mut scheme = theme::default_scheme();
    let mut next_tick: Option<Instant> = None;
    loop {
        let message = if let Some(deadline) = next_tick {
            receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        } else {
            receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match message {
            Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Event::View(next, view, next_scheme)) => {
                active = view;
                fields.clear();
                revision = next;
                fields_revision = next;
                scheme = next_scheme;
                if let Some(view) = &active {
                    let _ = field_requests.force_send((revision, view.clone()));
                }
            }
            Ok(Event::Theme(next, next_scheme)) => {
                revision = next;
                scheme = next_scheme;
            }
            Ok(Event::Fields(next, values)) if next == fields_revision => {
                updates.send_blocking(UiUpdate::Fields {
                    revision: next,
                    values: values.clone(),
                })?;
                fields = values;
            }
            Ok(Event::Fields(..)) => continue,
            Ok(Event::Reload) => {
                panels.reload(None);
                match load(
                    &runtime,
                    directory.as_deref(),
                    &defaults,
                    panels,
                    v2,
                    validate,
                ) {
                    Ok((candidate, settings)) => {
                        plugin = candidate;
                        updates.send_blocking(UiUpdate::Settings(settings))?;
                        updates.send_blocking(UiUpdate::Error(None))?;
                    }
                    Err(error) => {
                        updates.send_blocking(UiUpdate::Error(Some(format!(
                            "Status UI configuration failed. {error:#}"
                        ))))?;
                        continue;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let row = active
            .as_ref()
            .zip(plugin.as_mut())
            .map(|(view, plugin)| runtime.render(plugin, view, &fields, home.as_deref(), scheme))
            .transpose()
            .map(Option::flatten);
        match row {
            Ok(row) => {
                updates.send_blocking(UiUpdate::Row { revision, row })?;
                next_tick = active
                    .as_ref()
                    .and_then(|_| plugin.as_ref()?.clock.as_ref())
                    .map(|clock| Instant::now() + clock.next_tick() + Duration::from_millis(5));
            }
            Err(error) => {
                updates.send_blocking(UiUpdate::Error(Some(format!(
                    "Status UI plugin failed. {error:#}"
                ))))?;
                plugin = None;
                next_tick = None;
            }
        }
    }
    Ok(())
}

fn publish_fields(
    requests: async_channel::Receiver<(u64, ViewSnapshot)>,
    events: mpsc::Sender<Event>,
) {
    let directory = match env::var_os("POWER_STATUS_PLUGIN_DIR") {
        Some(directory) if directory.is_empty() => return,
        Some(directory) => PathBuf::from(directory),
        None => {
            let Some(directory) = config::directory()
                .map(|dir| dir.join("status-plugins"))
                .filter(|dir| dir.is_dir())
            else {
                return;
            };
            directory
        }
    };
    let mut worker = None;
    let mut retry_after = Instant::now();
    while let Ok((revision, view)) = requests.recv_blocking() {
        if Instant::now() < retry_after {
            continue;
        }
        let result = (|| {
            let worker = match &mut worker {
                Some(worker) => worker,
                slot @ None => slot.insert(StatusBarPlugins::start(&directory)?),
            };
            worker.fields(view)
        })();
        match result {
            Ok(fields) => {
                if events.send(Event::Fields(revision, fields)).is_err() {
                    break;
                }
            }
            Err(error) => {
                eprintln!("Status field plugin host failed. {error:#}");
                worker = None;
                retry_after = Instant::now() + Duration::from_secs(3);
            }
        }
    }
}

/// Convert a validated v1 row into the same retained layout as the bundled v2 bar.
pub fn row_tree(
    row: &UiRow,
    scheme: &Scheme,
    columns: usize,
    cell_width: f32,
) -> domain::plugin::Tree {
    use domain::plugin::{
        Color, ThemeToken,
        bottom_bar::{self, Segment},
    };

    let colors = &scheme.colors;
    let convert = |group: &[UiSegment]| {
        group
            .iter()
            .map(|segment| Segment {
                text: segment.text.clone(),
                fg: segment.fg.as_deref().and_then(bottom_bar::parse_color),
                bg: segment.bg.as_deref().and_then(bottom_bar::parse_color).map(
                    |color| match color {
                        Color::Rgb(rgb) => rgb,
                        Color::Token(token) => match token {
                            ThemeToken::Foreground | ThemeToken::Contrast => colors.foreground,
                            ThemeToken::Background => colors.background,
                            ThemeToken::Accent => colors.accent,
                            ThemeToken::Muted => colors.muted,
                            ThemeToken::Surface => colors.surface,
                            ThemeToken::Raised => colors.raised,
                            ThemeToken::Border => colors.border,
                            ThemeToken::Link => colors.link,
                            ThemeToken::Error => colors.error,
                            ThemeToken::Ansi(index) => colors.indexed[usize::from(index)],
                        },
                    },
                ),
                bold: segment.bold,
                italic: segment.italic,
                overflow: match segment.overflow {
                    Overflow::Path => bottom_bar::Overflow::Path,
                    Overflow::Text => bottom_bar::Overflow::Text,
                    Overflow::Keep => bottom_bar::Overflow::Keep,
                },
            })
            .collect()
    };
    bottom_bar::layout(
        &row.separator,
        convert(&row.left),
        convert(&row.right),
        columns,
        cell_width,
        colors.surface,
        bottom_bar::separator_ink(colors.foreground, colors.surface),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::plugin::{Content, PathOp};

    #[test]
    fn legacy_row_adapter_rejoins_visible_segments_and_mirrors_caps() {
        let row = UiRow {
            separator: "".into(),
            left: vec![UiSegment {
                text: "/some/long/path/to/worktree".into(),
                fg: None,
                bg: Some("accent".into()),
                bold: true,
                italic: false,
                overflow: Overflow::Path,
            }],
            right: vec![UiSegment {
                text: "Codex".into(),
                fg: Some("contrast".into()),
                bg: Some("bright-blue".into()),
                bold: false,
                italic: false,
                overflow: Overflow::Keep,
            }],
            actions: None,
        };
        validate_row(&row).unwrap();
        let tree = row_tree(&row, theme::default_scheme(), 26, 8.);
        assert!(tree.nodes.iter().any(
            |node| matches!(&node.content, Content::Text(text) if text.runs[0].text == "…/worktree")
        ));
        let caps = tree
            .nodes
            .iter()
            .filter_map(|node| match &node.content {
                Content::Canvas(canvas) => match canvas.shapes.first()?.ops.first()? {
                    PathOp::MoveTo(point) => Some(point.x),
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(caps, [0., 1.]);
    }
}

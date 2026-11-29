#![cfg(target_arch = "wasm32")]

use serde::Deserialize;
use std::{cell::RefCell, collections::BTreeMap, path::Path};

mod layout;

use domain::plugin::{
    Color, ThemeToken,
    bottom_bar::{Overflow, Segment, parse_color},
};
use power_plugin::{
    Plugin, host,
    types::*,
    ui::{self, Element, Tree},
};

const DEFAULTS: &str = include_str!("../defaults.json");
const COPY: &str = "copy-path";
const WORKTREE: &str = "worktree";
const CHECKOUT: &str = "checkout";

struct PowerBar;
power_plugin::export!(PowerBar);

thread_local! {
    static CONFIG: RefCell<Option<Config>> = const { RefCell::new(None) };
    static COPY_PATHS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

impl Plugin for PowerBar {
    fn manifest() -> Manifest {
        let command = |id: &str, title: &str, description: &str, keys: &[&str]| Command {
            id: format!("power-bar.{id}"),
            title: title.into(),
            description: description.into(),
            scope: CommandScope::Mount(COPY.into()),
            default_keys: keys.iter().map(|key| (*key).into()).collect(),
        };
        Manifest {
            name: "power-bar".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            mounts: vec![
                Mount {
                    id: "bottom".into(),
                    title: "Power-bar".into(),
                    kind: MountKind::TerminalBottom,
                },
                Mount {
                    id: COPY.into(),
                    title: "Copy a path".into(),
                    kind: MountKind::Panel,
                },
            ],
            commands: vec![
                command(
                    "next",
                    "Next path",
                    "Focus the next path",
                    &["j", "l", "down", "right"],
                ),
                command(
                    "previous",
                    "Previous path",
                    "Focus the previous path",
                    &["k", "h", "up", "left"],
                ),
                command("copy", "Copy path", "Copy the focused path", &["enter"]),
            ],
            capabilities: vec![
                Capability::QueryActiveView,
                Capability::RunCommands,
                Capability::Timers,
            ],
            settings: Some(PluginSettings {
                key: "power_bar".into(),
                defaults_json: DEFAULTS.into(),
            }),
        }
    }

    fn configure(config_json: String) -> Result<(), String> {
        let config = Config::read(&config_json)?;
        if let Some(format) = &config.clock {
            host::local_time(format)?;
        }
        CONFIG.set(Some(config));
        Ok(())
    }

    fn render(ctx: Context) -> Result<Tree, String> {
        if ctx.mount == COPY {
            return Ok(render_copy());
        }
        with_config(|config| {
            if config.enabled
                && let Some(view) = host::active_view()?
            {
                return config.render(view, host::status_fields()?, &ctx);
            }
            Ok(ui::row([]).build())
        })
    }

    fn on_event(ctx: Option<Context>, event: Event) -> Result<Vec<Effect>, String> {
        let Some(ctx) = ctx else { return Ok(vec![]) };
        if ctx.mount == COPY {
            return copy_event(&ctx, event);
        }
        match event {
            Event::Opened => {
                host::subscribe(Topic::ActiveView)?;
                host::subscribe(Topic::Theme)?;
                if with_config(|config| Ok(config.clock.is_some()))? {
                    host::start_timer(1000)?;
                }
                Ok(vec![Effect::Render])
            }
            Event::Command(command) if command == "tab.paths" => {
                if with_config(|config| Ok(config.enabled))?
                    && let Some(view) = host::active_view()?
                {
                    let mut paths = vec![(WORKTREE.into(), view.worktree_path)];
                    if let Some(path) = view.repository_path {
                        paths.push((CHECKOUT.into(), path));
                    }
                    COPY_PATHS.set(paths);
                    return Ok(vec![Effect::OpenMount(COPY.into())]);
                }
                Ok(vec![])
            }
            Event::Resized | Event::Topic(_) | Event::Timer(_) => Ok(vec![Effect::Render]),
            _ => Ok(vec![]),
        }
    }
}

fn with_config<T>(f: impl FnOnce(&Config) -> Result<T, String>) -> Result<T, String> {
    CONFIG.with_borrow(|config| {
        f(config
            .as_ref()
            .ok_or("Configure Power-bar before rendering")?)
    })
}

fn render_copy() -> Tree {
    COPY_PATHS.with_borrow(|paths| {
        ui::scroll(paths.iter().map(|(id, path)| {
            let title = if id == WORKTREE {
                "Worktree path"
            } else {
                "Main checkout path"
            };
            let detail = ui::TextNode {
                runs: vec![ui::run(one_line(path))],
                overflow: ui::Overflow::EllipsisStart,
                priority: 0,
            };
            ui::col([
                ui::runs([ui::Run {
                    bold: true,
                    ..ui::run(title)
                }]),
                Element::from(detail).foreground("muted"),
            ])
            .id(id.clone())
            .focusable()
            .width(ui::Length::Fill)
            .padding(ui::Edges::all(ui::Dimension::Px(6.)))
        }))
        .id("paths")
        .gap(ui::Dimension::Px(4.))
        .height(ui::Length::Fill)
        .max_width(ui::Length::Px(596.))
        .max_height(ui::Length::Px(56. * paths.len() as f32 + 4.))
        .build()
    })
}

fn copy_event(ctx: &Context, event: Event) -> Result<Vec<Effect>, String> {
    COPY_PATHS.with_borrow_mut(|paths| {
        let selected = ctx
            .focused
            .as_ref()
            .and_then(|id| paths.iter().position(|(entry, _)| entry == id))
            .unwrap_or(0);
        let copy = |path: &str| {
            host::run_command(
                "clipboard.copy",
                &[host::Arg {
                    name: "text".into(),
                    value: host::ArgValue::Text(path.into()),
                }],
            )?;
            Ok(vec![Effect::CloseMount(COPY.into())])
        };
        Ok(match event {
            Event::Opened => vec![Effect::Render, Effect::Focus(WORKTREE.into())],
            Event::Closed => {
                paths.clear();
                vec![]
            }
            Event::Command(command) if !paths.is_empty() => match command.as_str() {
                "power-bar.next" => {
                    vec![Effect::Focus(paths[(selected + 1) % paths.len()].0.clone())]
                }
                "power-bar.previous" => vec![Effect::Focus(
                    paths[(selected + paths.len() - 1) % paths.len()].0.clone(),
                )],
                "power-bar.copy" => return copy(&paths[selected].1),
                _ => vec![],
            },
            Event::Click(id) => {
                if let Some((_, path)) = paths.iter().find(|(entry, _)| *entry == id) {
                    return copy(path);
                }
                vec![]
            }
            _ => vec![],
        })
    })
}

#[derive(Deserialize)]
struct Preferences {
    enabled: bool,
    theme: String,
    icons: bool,
    separator: String,
    clock: Clock,
    params: BTreeMap<String, String>,
    agent_colors: BTreeMap<String, String>,
    left: Vec<SegmentTemplate>,
    right: Vec<SegmentTemplate>,
}

#[derive(Deserialize)]
struct Clock {
    format: String,
}

#[derive(Deserialize)]
struct SegmentTemplate {
    text: String,
    icon: Option<String>,
    fg: Option<String>,
    bg: Option<String>,
    #[serde(default)]
    bold: bool,
    #[serde(default)]
    italic: bool,
}

struct Config {
    enabled: bool,
    icons: bool,
    separator: String,
    params: BTreeMap<String, String>,
    agent_colors: BTreeMap<String, String>,
    clock: Option<String>,
    uses_palette: bool,
    left: Vec<Template>,
    right: Vec<Template>,
}

impl Config {
    fn read(settings: &str) -> Result<Self, String> {
        use serde_json::{Value, from_str, from_value};

        let defaults = from_str::<Value>(DEFAULTS).map_err(|error| error.to_string())?;
        let mut settings = from_str::<Value>(settings).map_err(|error| error.to_string())?;
        let settings = settings
            .as_object_mut()
            .ok_or("power_bar must be a table")?;
        for (key, value) in defaults.as_object().expect("default object") {
            settings.entry(key.clone()).or_insert_with(|| value.clone());
        }
        for side in ["left", "right"] {
            if settings[side]
                .as_object()
                .is_some_and(|empty| empty.is_empty())
            {
                settings.insert(side.into(), Value::Array(Vec::new()));
            }
        }
        let prefs = from_value::<Preferences>(Value::Object(std::mem::take(settings)))
            .map_err(|error| error.to_string())?;
        if prefs.theme != "terminal" {
            return Err(format!("Unknown Power-bar theme {:?}", prefs.theme));
        }
        if prefs.separator.len() > 32 || prefs.separator.chars().any(char::is_control) {
            return Err("Invalid Power-bar separator".into());
        }
        for (name, value) in &prefs.params {
            if !custom_name(name) || value.len() > 256 || value.chars().any(char::is_control) {
                return Err(format!("Invalid custom field {name:?}"));
            }
        }
        let compile = |segments: Vec<SegmentTemplate>| {
            segments
                .into_iter()
                .map(Template::new)
                .collect::<Result<Vec<_>, _>>()
        };
        let left = compile(prefs.left)?;
        let right = compile(prefs.right)?;
        let uses_field = |name| {
            left.iter().chain(&right).any(|segment| {
                segment
                    .pieces
                    .iter()
                    .any(|piece| matches!(piece, Piece::Field(field) if field == name))
            })
        };
        Ok(Self {
            enabled: prefs.enabled,
            icons: prefs.icons,
            separator: prefs.separator,
            params: prefs.params,
            agent_colors: prefs.agent_colors,
            clock: (prefs.enabled && uses_field("time")).then_some(prefs.clock.format),
            uses_palette: uses_field("theme.name"),
            left,
            right,
        })
    }

    fn render(&self, view: ActiveView, custom: Vec<Field>, ctx: &Context) -> Result<Tree, String> {
        let palette = host::palette();
        let local_time = self.clock.as_deref().map(host::local_time).transpose()?;
        let agent_color = self
            .agent_colors
            .get(&view.agent_type)
            .map_or("accent", String::as_str);
        let display_path = |path: &str| display_path(path, view.home.as_deref());
        let mut fields = BTreeMap::from([
            ("worktree.name".to_owned(), one_line(&view.worktree_name)),
            (
                "worktree.path".to_owned(),
                display_path(&view.worktree_path),
            ),
            ("agent.type".to_owned(), view.agent_type),
        ]);
        if self.uses_palette {
            fields.insert("theme.name".into(), palette.scheme.clone());
        }
        if let Some(path) = &view.repository_path {
            fields.insert("repo.path".into(), display_path(path));
            let name = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(path);
            fields.insert("repo.name".into(), one_line(name));
        }
        for (name, value) in [
            ("agent.task", view.agent_task),
            ("agent.model", view.agent_model),
            ("time", local_time),
        ] {
            if let Some(value) = value {
                fields.insert(name.into(), value);
            }
        }
        fields.extend(custom.into_iter().map(|field| {
            let name = match field.name.as_str() {
                "@dag.progress" => "dag.progress".into(),
                name => format!("custom.{name}"),
            };
            (name, field.value)
        }));
        fields.extend(
            self.params
                .iter()
                .map(|(name, value)| (format!("custom.{name}"), value.clone())),
        );
        if let Some(progress) = view.dag_progress {
            fields.insert("dag.progress".into(), progress);
        }
        let resolve = |segments: &[Template]| {
            segments
                .iter()
                .filter_map(|segment| {
                    segment
                        .resolve(&fields, self.icons, agent_color, &palette)
                        .transpose()
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let tree = domain::plugin::bottom_bar::layout(
            &self.separator,
            resolve(&self.left)?,
            resolve(&self.right)?,
            ctx.size.cols as usize,
            ctx.cell.width,
            palette.surface,
            domain::plugin::bottom_bar::separator_ink(palette.foreground, palette.surface),
        );
        Ok(layout::element(&tree, 0).build())
    }
}

struct Template {
    segment: SegmentTemplate,
    pieces: Vec<Piece>,
    overflow: Overflow,
}

enum Piece {
    Literal(String),
    Field(String),
}

impl Template {
    fn new(segment: SegmentTemplate) -> Result<Self, String> {
        if segment.text.len() > 512
            || segment.text.chars().any(char::is_control)
            || segment
                .icon
                .as_ref()
                .is_some_and(|icon| icon.len() > 16 || icon.chars().any(char::is_control))
        {
            return Err("Invalid Power-bar segment".into());
        }
        let mut pieces = Vec::new();
        let mut literal = String::new();
        let mut chars = segment.text.chars().peekable();
        let mut overflow = Overflow::Text;
        while let Some(ch) = chars.next() {
            match ch {
                '{' | '}' if chars.next_if_eq(&ch).is_some() => literal.push(ch),
                '{' => {
                    if !literal.is_empty() {
                        pieces.push(Piece::Literal(std::mem::take(&mut literal)));
                    }
                    let mut field = String::new();
                    loop {
                        match chars.next() {
                            Some('}') => break,
                            Some(ch) => field.push(ch),
                            None => return Err("Unclosed Power-bar field".into()),
                        }
                    }
                    match field.as_str() {
                        "worktree.name" | "repo.name" | "agent.type" => overflow = Overflow::Keep,
                        "worktree.path" | "repo.path" => {
                            if !matches!(overflow, Overflow::Keep) {
                                overflow = Overflow::Path;
                            }
                        }
                        "agent.task" | "agent.model" | "dag.progress" | "time" | "theme.name" => {}
                        value if value.strip_prefix("custom.").is_some_and(custom_name) => {}
                        _ => return Err(format!("Unknown Power-bar field {field:?}")),
                    }
                    pieces.push(Piece::Field(field));
                }
                '}' => return Err("Unexpected closing brace in Power-bar template".into()),
                _ => literal.push(ch),
            }
        }
        if !literal.is_empty() {
            pieces.push(Piece::Literal(literal));
        }
        Ok(Self {
            segment,
            pieces,
            overflow,
        })
    }

    fn resolve(
        &self,
        fields: &BTreeMap<String, String>,
        icons: bool,
        agent_color: &str,
        palette: &Palette,
    ) -> Result<Option<Segment>, String> {
        let mut text = String::new();
        if let Some(icon) = self.segment.icon.as_ref().filter(|_| icons) {
            text.push_str(icon);
            text.push(' ');
        }
        for piece in &self.pieces {
            match piece {
                Piece::Literal(literal) => text.push_str(literal),
                Piece::Field(name) => {
                    let Some(value) = fields.get(name).filter(|value| !value.is_empty()) else {
                        return Ok(None);
                    };
                    text.push_str(value);
                }
            }
        }
        if text.trim().is_empty() {
            return Ok(None);
        }
        let color = |value: Option<&str>| {
            value
                .map(|value| {
                    let value = if value == "agent" { agent_color } else { value };
                    parse_color(value).ok_or_else(|| format!("Unknown Power-bar color {value:?}"))
                })
                .transpose()
        };
        Ok(Some(Segment {
            text: one_line(&text),
            fg: color(self.segment.fg.as_deref())?,
            bg: color(self.segment.bg.as_deref())?.map(|color| background(color, palette)),
            bold: self.segment.bold,
            italic: self.segment.italic,
            overflow: self.overflow,
        }))
    }
}

fn background(color: Color, palette: &Palette) -> u32 {
    match color {
        Color::Rgb(rgb) => rgb,
        Color::Token(token) => match token {
            ThemeToken::Foreground | ThemeToken::Contrast => palette.foreground,
            ThemeToken::Background => palette.background,
            ThemeToken::Accent => palette.accent,
            ThemeToken::Surface => palette.surface,
            ThemeToken::Raised => palette.raised,
            ThemeToken::Muted => palette.muted,
            ThemeToken::Border => palette.border,
            ThemeToken::Link => palette.link,
            ThemeToken::Error => palette.error,
            ThemeToken::Ansi(index) => palette.indexed[usize::from(index)],
        },
    }
}

fn custom_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn display_path(path: &str, home: Option<&str>) -> String {
    if let Some(relative) = home.and_then(|home| Path::new(path).strip_prefix(home).ok()) {
        if relative.as_os_str().is_empty() {
            "~".into()
        } else {
            format!("~/{}", one_line(&relative.to_string_lossy()))
        }
    } else {
        one_line(path)
    }
}

fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect()
}

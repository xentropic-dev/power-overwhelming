//! The v2 guest: the manifest, event handling and the element tree.

use crate::{Selection, Target, bar_width, duration, gib, percent, ratio, trim};
use power_plugin::{
    Plugin, host,
    types::{
        BoxOverview, Capability, Command, CommandScope, Context, Effect, Event, Manifest,
        ModelUsage, Mount, MountKind, Overview, PluginSettings, RunOverview, RunStatus, Topic,
    },
    ui::{
        Align, Dimension, Edges, Element, Length, Overflow, TextNode, Tree, bar, col, row, run,
        runs, scroll, text, theme,
    },
};
use std::cell::RefCell;

const DEFAULTS: &str = include_str!("../defaults.json");
const MOUNT: &str = "main";
const OPEN: &str = "dashboard.open";
const NEXT: &str = "dashboard.next";
const PREVIOUS: &str = "dashboard.previous";
const CHOOSE: &str = "dashboard.choose";
const REFRESH: &str = "dashboard.refresh";

struct State {
    refresh_ms: u32,
    timer: Option<u32>,
    overview: Result<Option<Overview>, String>,
    selection: Selection,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State {
        refresh_ms: crate::DEFAULT_REFRESH_MS,
        timer: None,
        overview: Ok(None),
        selection: Selection::new(),
    }) };
}

impl State {
    /// Reads the latest overview and re-anchors the selection on it.
    fn reload(&mut self) {
        self.overview = host::overview().map(Some);
        let rows = self.rows();
        self.selection.sync(&rows);
    }

    /// The selectable rows in display order: live runs, then boxes.
    fn rows(&self) -> Vec<Target> {
        let Ok(Some(data)) = &self.overview else {
            return Vec::new();
        };
        live_runs(data)
            .map(|run| Target::Run(run.run.clone()))
            .chain(data.boxes.iter().map(|entry| Target::Box(entry.id.clone())))
            .collect()
    }

    /// Redraws, then moves focus to the selection when it isn't focused already.
    fn redraw(&self, focused: Option<&str>) -> Vec<Effect> {
        let mut effects = vec![Effect::Render];
        if let Some(id) = self.selection.current().map(Target::node_id)
            && focused != Some(id.as_str())
        {
            effects.push(Effect::Focus(id.clone()));
            effects.push(Effect::ScrollIntoView(id));
        }
        effects
    }

    /// Opens the selected run in the DAG view or focuses the selected box.
    fn choose(&self) -> Result<(), String> {
        let (id, name, value) = match self.selection.current() {
            Some(Target::Run(run)) => ("dag.open-run", "run", run),
            Some(Target::Box(entry)) => ("box.focus", "box", entry),
            None => return Ok(()),
        };
        host::run_command(
            id,
            &[host::Arg {
                name: name.into(),
                value: host::ArgValue::Text(value.clone()),
            }],
        )
    }

    fn start(&mut self) -> Result<(), String> {
        if self.timer.is_none() {
            self.timer = Some(host::start_timer(self.refresh_ms)?);
        }
        host::subscribe(Topic::Overview)
    }

    fn stop(&mut self) {
        if let Some(timer) = self.timer.take() {
            host::stop_timer(timer);
        }
        host::unsubscribe(Topic::Overview);
    }
}

struct Dashboard;
power_plugin::export!(Dashboard);

impl Plugin for Dashboard {
    fn manifest() -> Manifest {
        let mount = || CommandScope::Mount(MOUNT.into());
        Manifest {
            name: "dashboard".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            mounts: vec![Mount {
                id: MOUNT.into(),
                title: "Dashboard".into(),
                kind: MountKind::Panel,
            }],
            commands: vec![
                command(
                    OPEN,
                    "Open dashboard",
                    "Boxes, DAG runs, model usage and machine load at a glance",
                    CommandScope::Box,
                    &["o"],
                ),
                command(
                    NEXT,
                    "Next row",
                    "Select the next run or box in the dashboard",
                    mount(),
                    &["j", "down"],
                ),
                command(
                    PREVIOUS,
                    "Previous row",
                    "Select the previous run or box in the dashboard",
                    mount(),
                    &["k", "up"],
                ),
                command(
                    CHOOSE,
                    "Open row",
                    "Open the selected run in the DAG view, or focus the selected box",
                    mount(),
                    &["enter"],
                ),
                command(
                    REFRESH,
                    "Refresh dashboard",
                    "Redraw the dashboard from the latest overview",
                    mount(),
                    &["r"],
                ),
            ],
            capabilities: vec![
                Capability::QueryOverview,
                Capability::RunCommands,
                Capability::Timers,
            ],
            settings: Some(PluginSettings {
                key: "dashboard".into(),
                defaults_json: DEFAULTS.into(),
            }),
        }
    }

    fn configure(settings_json: String) -> Result<(), String> {
        let refresh_ms = crate::refresh_ms(&settings_json)?;
        STATE.with_borrow_mut(|state| state.refresh_ms = refresh_ms);
        Ok(())
    }

    fn render(ctx: Context) -> Result<Tree, String> {
        STATE.with_borrow(|state| {
            let style = Style::new(ctx.size.cols);
            let body = match &state.overview {
                Err(error) => vec![text(error.clone()).foreground(theme::ERROR)],
                Ok(None) => vec![text("Loading…").foreground(theme::MUTED)],
                Ok(Some(data)) => {
                    let now = host::now_ms() / 1000;
                    let selected = state.selection.current();
                    let sections = [
                        summary(data, &style),
                        dags(data, &style, selected),
                        usage(data, now.max(data.at), &style),
                        boxes(data, &style, selected),
                    ];
                    let mut body = Vec::new();
                    for (index, section) in sections.into_iter().enumerate() {
                        if index > 0 {
                            body.push(divider());
                        }
                        body.push(section);
                    }
                    body
                }
            };
            Ok(scroll(body)
                .id("body")
                .gap(Dimension::Px(6.0))
                .width(Length::Fill)
                .build())
        })
    }

    fn on_event(ctx: Option<Context>, event: Event) -> Result<Vec<Effect>, String> {
        let Some(ctx) = ctx else {
            return Ok(match event {
                Event::Command(id) if id == OPEN => vec![Effect::OpenMount(MOUNT.into())],
                _ => Vec::new(),
            });
        };
        let focused = ctx.focused.as_deref();
        STATE.with_borrow_mut(|state| {
            Ok(match event {
                Event::Opened => {
                    state.start()?;
                    state.reload();
                    state.redraw(None)
                }
                Event::Closed => {
                    state.stop();
                    Vec::new()
                }
                Event::Timer(timer) if state.timer == Some(timer) => {
                    state.reload();
                    state.redraw(focused)
                }
                Event::Topic(Topic::Overview) => {
                    state.reload();
                    state.redraw(focused)
                }
                Event::Resized => vec![Effect::Render],
                Event::Command(id) => match id.as_str() {
                    NEXT | PREVIOUS => {
                        let rows = state.rows();
                        state.selection.step(&rows, id == NEXT);
                        state.redraw(focused)
                    }
                    CHOOSE => {
                        state.choose()?;
                        Vec::new()
                    }
                    REFRESH => {
                        state.reload();
                        state.redraw(focused)
                    }
                    _ => Vec::new(),
                },
                Event::Focus(id) => match Target::from_node_id(&id) {
                    Some(target) => {
                        let rows = state.rows();
                        if state.selection.select(&rows, target) {
                            vec![Effect::Render]
                        } else {
                            Vec::new()
                        }
                    }
                    None => Vec::new(),
                },
                Event::Click(id) => match Target::from_node_id(&id) {
                    Some(target) => {
                        let rows = state.rows();
                        state.selection.select(&rows, target);
                        state.choose()?;
                        Vec::new()
                    }
                    None => Vec::new(),
                },
                _ => Vec::new(),
            })
        })
    }
}

fn command(
    id: &str,
    title: &str,
    description: &str,
    scope: CommandScope,
    keys: &[&str],
) -> Command {
    Command {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        scope,
        default_keys: keys.iter().map(|&key| key.into()).collect(),
    }
}

/// Sizes for one render, from the mount's width in terminal columns.
struct Style {
    bar: u32,
    /// Characters for a left-hand label.
    label: usize,
}

impl Style {
    fn new(cols: u32) -> Self {
        Self {
            bar: bar_width(cols),
            label: (cols as usize / 3).clamp(12, 48),
        }
    }
}

fn live_runs(data: &Overview) -> impl Iterator<Item = &RunOverview> {
    data.runs
        .iter()
        .filter(|run| matches!(run.status, RunStatus::Active | RunStatus::Stalled))
}

fn colored(value: impl Into<String>, fg: Option<&'static str>) -> Element {
    let element = text(value);
    match fg {
        Some(fg) => element.foreground(fg),
        None => element,
    }
}

fn muted(value: impl Into<String>) -> Element {
    text(value).foreground(theme::MUTED)
}

fn meter(ratio: f32, style: &Style, fill: Option<&'static str>) -> Element {
    bar(ratio, fill.unwrap_or(theme::ACCENT), theme::RAISED).width(Length::Cells(style.bar as f32))
}

fn spacer() -> Element {
    row([]).width(Length::Cells(2.0)).shrink(0.0)
}

fn divider() -> Element {
    row([])
        .width(Length::Fill)
        .height(Length::Px(1.0))
        .background(theme::BORDER)
}

/// One line: a label on the left that gives way first, and values on the right.
fn line(label: Element, right: Vec<Element>) -> Element {
    row([
        row([label]).shrink(1.0).min_width(Length::Cells(0.0)),
        row(right)
            .gap(Dimension::Cells(1.0))
            .align(Align::Center)
            .shrink(0.0),
    ])
    .width(Length::Fill)
    .justify(Align::Between)
    .align(Align::Center)
    .gap(Dimension::Cells(2.0))
    .padding(Edges {
        top: Dimension::Px(1.0),
        right: Dimension::Cells(0.5),
        bottom: Dimension::Px(1.0),
        left: Dimension::Cells(0.5),
    })
}

/// A label that ends in `…` when the line is too narrow.
fn label(value: String, fg: Option<&'static str>) -> Element {
    TextNode {
        runs: vec![power_plugin::ui::Run {
            fg: fg.map(Into::into),
            ..run(value)
        }],
        overflow: Overflow::EllipsisEnd,
        priority: 0,
    }
    .into()
}

/// A line the user can select and choose.
fn selectable(line: Element, target: &Target, selected: Option<&Target>) -> Element {
    let line = line.id(target.node_id()).focusable();
    if selected == Some(target) {
        line.background(theme::RAISED)
    } else {
        line
    }
}

fn section(heading: &str, lines: Vec<Element>) -> Element {
    let heading = runs([power_plugin::ui::Run {
        fg: Some(theme::ACCENT.into()),
        bold: true,
        ..run(heading)
    }]);
    col(std::iter::once(heading).chain(lines))
        .gap(Dimension::Px(2.0))
        .width(Length::Fill)
}

fn empty(message: &str) -> Vec<Element> {
    vec![line(muted(message), Vec::new())]
}

fn summary(data: &Overview, style: &Style) -> Element {
    let totals = &data.totals;
    let system = &data.system;
    let mut lines = vec![line(
        text(format!(
            "agents working {} · terminals {} · attached {}/{}",
            totals.agents_working, totals.terminals, totals.attached, totals.terminals,
        )),
        Vec::new(),
    )];
    if let Some(cpu) = system.cpu_percent {
        let busy = (cpu / 100.).clamp(0., 1.);
        lines.push(line(
            text("CPU"),
            vec![meter(busy, style, None), text(percent(busy))],
        ));
    }
    if system.mem_total > 0 {
        let used = ratio(system.mem_used as f64, system.mem_total as f64);
        lines.push(line(
            text("RAM"),
            vec![
                meter(used, style, None),
                text(format!(
                    "{}/{} GiB",
                    gib(system.mem_used),
                    gib(system.mem_total)
                )),
            ],
        ));
    }
    section("Summary", lines)
}

fn box_name<'a>(data: &'a Overview, id: &'a str) -> &'a str {
    data.boxes
        .iter()
        .find(|entry| entry.id == id)
        .map_or(id, |entry| entry.name.as_str())
}

fn dags(data: &Overview, style: &Style, selected: Option<&Target>) -> Element {
    let lines = live_runs(data)
        .map(|run| {
            selectable(
                run_line(data, run, style),
                &Target::Run(run.run.clone()),
                selected,
            )
        })
        .collect::<Vec<_>>();
    section(
        "DAGs",
        if lines.is_empty() {
            empty("No active DAG runs")
        } else {
            lines
        },
    )
}

fn run_line(data: &Overview, run: &RunOverview, style: &Style) -> Element {
    let stalled = run.status == RunStatus::Stalled;
    let fg = stalled.then_some(theme::ERROR);
    let done = ratio(f64::from(run.completed), f64::from(run.total));
    let eta = if stalled {
        "stalled".into()
    } else if run.paused {
        "paused".into()
    } else {
        run.eta_secs
            .map_or_else(|| "ETA —".into(), |secs| format!("ETA {}", duration(secs)))
    };
    let name = format!("{} · {}", box_name(data, &run.box_id), run.title);
    line(
        label(trim(&name, style.label), fg),
        vec![
            colored(format!("{}/{}", run.completed, run.total), fg),
            meter(done, style, fg),
            colored(percent(done), fg),
            colored(format!("workers {}", run.workers), fg),
            colored(eta, fg),
        ],
    )
}

fn usage(data: &Overview, now: u64, style: &Style) -> Element {
    let lines = data
        .usage
        .iter()
        .map(|model| usage_line(model, now, style))
        .collect::<Vec<_>>();
    section(
        "Usage",
        if lines.is_empty() {
            empty("No models in use")
        } else {
            lines
        },
    )
}

fn usage_line(model: &ModelUsage, now: u64, style: &Style) -> Element {
    let name = match &model.model {
        Some(name) => format!("{} {name}", model.provider),
        None => model.provider.clone(),
    };
    let left = label(trim(&name, style.label), None);
    if model.windows.is_empty() {
        return line(left, vec![muted("no data")]);
    }
    let mut right = Vec::new();
    for window in &model.windows {
        if !right.is_empty() {
            right.push(spacer());
        }
        let used = (window.used_percent / 100.).clamp(0., 1.);
        right.push(muted(window.label.clone()));
        right.push(meter(used, style, None));
        right.push(text(percent(used)));
        if let Some(resets) = window.resets_at {
            right.push(muted(format!(
                "resets {}",
                duration(resets.saturating_sub(now))
            )));
        }
    }
    line(left, right)
}

fn boxes(data: &Overview, style: &Style, selected: Option<&Target>) -> Element {
    let lines = data
        .boxes
        .iter()
        .map(|entry| {
            selectable(
                box_line(entry, style),
                &Target::Box(entry.id.clone()),
                selected,
            )
        })
        .collect::<Vec<_>>();
    section(
        "Boxes",
        if lines.is_empty() {
            empty("No boxes")
        } else {
            lines
        },
    )
}

fn box_line(entry: &BoxOverview, style: &Style) -> Element {
    line(
        label(trim(&entry.name, style.label), None),
        vec![
            text(format!("terminals {}/{}", entry.attached, entry.terminals)),
            text(format!("agents {}", entry.agents_working)),
            text(format!("DAGs {}", entry.runs_active)),
        ],
    )
}

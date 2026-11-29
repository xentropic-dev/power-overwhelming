#![cfg(target_arch = "wasm32")]

use power_plugin::{
    Plugin, host,
    types::{
        Capability, Command, CommandScope, Context, Effect, Event, Manifest, Mount, MountKind,
    },
    ui::{Dimension, Edges, Length, Tree, col, scroll, text, theme},
};
use std::cell::RefCell;

const PANEL: &str = "main";
const OPEN: &str = "counter.open";
const NEXT: &str = "counter.next";
const PREVIOUS: &str = "counter.previous";
const CHOOSE: &str = "counter.choose";

const ACTIONS: [(&str, &str); 3] = [
    ("increment", "Increment"),
    ("decrement", "Decrement"),
    ("reset", "Reset"),
];

struct State {
    count: i64,
    selected: usize,
    ticks: u64,
    timer: Option<u32>,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State {
        count: 0,
        selected: 0,
        ticks: 0,
        timer: None,
    }) };
}

impl State {
    fn focus_selection(&self) -> Vec<Effect> {
        let id = ACTIONS[self.selected].0;
        vec![
            Effect::Render,
            Effect::Focus(id.into()),
            Effect::ScrollIntoView(id.into()),
        ]
    }

    fn choose(&mut self) {
        self.count = match ACTIONS[self.selected].0 {
            "increment" => self.count.saturating_add(1),
            "decrement" => self.count.saturating_sub(1),
            _ => 0,
        };
    }
}

struct Counter;
power_plugin::export!(Counter);

impl Plugin for Counter {
    fn manifest() -> Manifest {
        Manifest {
            name: "counter".into(),
            version: "0.1.0".into(),
            mounts: vec![Mount {
                id: PANEL.into(),
                title: "Counter".into(),
                kind: MountKind::Panel,
            }],
            commands: vec![
                command(
                    OPEN,
                    "Open counter",
                    "Open the counter panel",
                    CommandScope::Box,
                    &["g"],
                ),
                command(
                    NEXT,
                    "Next action",
                    "Select the next counter action",
                    mount_scope(),
                    &["j", "l", "down", "right"],
                ),
                command(
                    PREVIOUS,
                    "Previous action",
                    "Select the previous counter action",
                    mount_scope(),
                    &["k", "h", "up", "left"],
                ),
                command(
                    CHOOSE,
                    "Choose action",
                    "Run the selected counter action",
                    mount_scope(),
                    &["enter"],
                ),
            ],
            capabilities: vec![Capability::Timers],
            settings: None,
        }
    }

    fn configure(_: String) -> Result<(), String> {
        Ok(())
    }

    fn render(_: Context) -> Result<Tree, String> {
        Ok(STATE.with_borrow(|state| {
            let actions = ACTIONS.iter().enumerate().map(|(index, &(id, label))| {
                let item = text(label)
                    .id(id)
                    .focusable()
                    .width(Length::Fill)
                    .padding(Edges::all(Dimension::Px(4.0)));
                if index == state.selected {
                    item.background(theme::RAISED)
                } else {
                    item
                }
            });
            col([
                text(format!("Count: {}", state.count)).foreground(theme::ACCENT),
                text(format!("Seconds open: {}", state.ticks)).foreground(theme::MUTED),
                scroll(actions)
                    .id("actions")
                    .width(Length::Fill)
                    .height(Length::Cells(4.0)),
            ])
            .gap(Dimension::Px(6.0))
            .padding(Edges::all(Dimension::Px(8.0)))
            .build()
        }))
    }

    fn on_event(context: Option<Context>, event: Event) -> Result<Vec<Effect>, String> {
        if context.is_none() {
            return Ok(match event {
                Event::Command(id) if id == OPEN => vec![Effect::OpenMount(PANEL.into())],
                _ => vec![],
            });
        }

        STATE.with_borrow_mut(|state| {
            let effects = match event {
                Event::Opened => {
                    if state.timer.is_none() {
                        state.timer = Some(host::start_timer(1_000)?);
                    }
                    state.ticks = 0;
                    state.focus_selection()
                }
                Event::Closed => {
                    if let Some(timer) = state.timer.take() {
                        host::stop_timer(timer);
                    }
                    vec![]
                }
                Event::Timer(timer) if state.timer == Some(timer) => {
                    state.ticks += 1;
                    vec![Effect::Render]
                }
                Event::Command(id) if id == NEXT => {
                    state.selected = (state.selected + 1).min(ACTIONS.len() - 1);
                    state.focus_selection()
                }
                Event::Command(id) if id == PREVIOUS => {
                    state.selected = state.selected.saturating_sub(1);
                    state.focus_selection()
                }
                Event::Command(id) if id == CHOOSE => {
                    state.choose();
                    vec![Effect::Render]
                }
                Event::Focus(id) => match action_index(&id) {
                    Some(index) if index != state.selected => {
                        state.selected = index;
                        vec![Effect::Render]
                    }
                    _ => vec![],
                },
                Event::Click(id) => match action_index(&id) {
                    Some(index) => {
                        state.selected = index;
                        state.choose();
                        state.focus_selection()
                    }
                    None => vec![],
                },
                _ => vec![],
            };
            Ok(effects)
        })
    }
}

fn action_index(id: &str) -> Option<usize> {
    ACTIONS.iter().position(|&(action, _)| action == id)
}

fn mount_scope() -> CommandScope {
    CommandScope::Mount(PANEL.into())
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

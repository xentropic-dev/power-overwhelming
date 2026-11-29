#![cfg(feature = "wasm-plugins")]

//! The bundled dashboard component, through the v2 plugin runtime.

use anyhow::{Context as _, Result, bail};
use application::plugins::{PluginHostServices, PluginId, PluginRuntime, ScopedFiles};
use domain::{
    dag::RunStatus,
    overview::{BoxOverview, ModelUsage, Overview, RunOverview, SystemStats, Totals, UsageWindow},
    plugin::{
        ActiveView, ArgValue, Capability, CommandRequest, CommandScope, Content, Context, Effect,
        Event, Field, LogLevel, MountKind, Node, Palette, Size, Topic, Tree,
    },
};
use infrastructure::plugins::v2::{PluginUpdate, WasmPluginRuntime};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const NOW: u64 = 1_800_000_000;

fn run(title: &str, status: RunStatus, completed: usize, eta_secs: Option<u64>) -> RunOverview {
    RunOverview {
        run: format!("run-{title}"),
        box_id: "b1".into(),
        title: title.into(),
        completed,
        total: 8,
        workers: 3,
        eta_secs,
        status,
        paused: false,
    }
}

fn overview() -> Overview {
    Overview {
        boxes: vec![
            BoxOverview {
                id: "b1".into(),
                name: "power".into(),
                terminals: 5,
                attached: 3,
                agents_working: 2,
                runs_active: 1,
            },
            BoxOverview {
                id: "b2".into(),
                name: "notes".into(),
                terminals: 1,
                attached: 1,
                agents_working: 0,
                runs_active: 0,
            },
        ],
        runs: vec![
            run("ship", RunStatus::Active, 5, Some(14 * 60)),
            run("stuck", RunStatus::Stalled, 2, None),
            run("done", RunStatus::Completed, 8, Some(0)),
        ],
        usage: vec![
            ModelUsage {
                provider: "Claude".into(),
                model: Some("Opus".into()),
                windows: vec![UsageWindow {
                    label: "5h".into(),
                    used_percent: 42.,
                    resets_at: Some(NOW + 3600),
                }],
            },
            ModelUsage {
                provider: "Codex".into(),
                model: None,
                windows: Vec::new(),
            },
        ],
        system: SystemStats {
            cpu_percent: Some(12.5),
            mem_used: 6 << 30,
            mem_total: 32 << 30,
        },
        totals: Totals {
            agents_working: 2,
            terminals: 5,
            attached: 3,
        },
        at: NOW,
    }
}

#[derive(Default)]
struct Services {
    overview: Mutex<Option<Overview>>,
    commands: Mutex<Vec<CommandRequest>>,
    timers: Mutex<Vec<(u32, bool)>>,
    topics: Mutex<Vec<(Topic, bool)>>,
}

impl PluginHostServices for Services {
    fn overview(&self) -> Result<Overview> {
        Ok(self
            .overview
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(overview))
    }
    fn active_view(&self) -> Option<ActiveView> {
        None
    }
    fn status_fields(&self) -> Vec<Field> {
        vec![]
    }
    fn palette(&self) -> Palette {
        unreachable!("The dashboard uses theme tokens")
    }
    fn settings(&self, _: &str) -> String {
        "{}".into()
    }
    fn now_ms(&self) -> u64 {
        NOW * 1000
    }
    fn local_time(&self, _: &str) -> Result<String> {
        bail!("Unexpected clock call")
    }
    fn run_command(&self, request: CommandRequest) -> Result<()> {
        self.commands.lock().unwrap().push(request);
        Ok(())
    }
    fn open_preview_files(&self, _: &Path) -> Result<(PathBuf, Box<dyn ScopedFiles>)> {
        bail!("Unexpected file access")
    }
    fn start_timer(&self, _: &str, interval_ms: u32) -> Result<u32> {
        self.timers.lock().unwrap().push((interval_ms, true));
        Ok(7)
    }
    fn stop_timer(&self, _: &str, timer: u32) {
        assert_eq!(timer, 7);
        self.timers.lock().unwrap().push((0, false));
    }
    fn subscribe(&self, _: &str, topic: Topic) {
        self.topics.lock().unwrap().push((topic, true));
    }
    fn unsubscribe(&self, _: &str, topic: Topic) {
        self.topics.lock().unwrap().push((topic, false));
    }
    fn storage_get(&self, _: &str, _: &str) -> Result<Option<String>> {
        bail!("Unexpected storage access")
    }
    fn storage_set(&self, _: &str, _: &str, _: &str) -> Result<()> {
        bail!("Unexpected storage access")
    }
    fn storage_remove(&self, _: &str, _: &str) -> Result<()> {
        bail!("Unexpected storage access")
    }
    fn log(&self, _: &str, _: LogLevel, _: &str) {}
}

fn context(focused: Option<&str>) -> Context {
    Context {
        mount: "main".into(),
        cols: 100,
        rows: 30,
        cell: Size {
            width: 8.0,
            height: 16.0,
        },
        focused: focused.map(Into::into),
        target: None,
    }
}

struct Dashboard {
    runtime: WasmPluginRuntime,
    _updates: async_channel::Receiver<PluginUpdate>,
    services: Arc<Services>,
    id: PluginId,
    _directory: tempfile::TempDir,
}

impl Dashboard {
    fn start(config: &str) -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("config.lua");
        fs::write(&file, config)?;
        let services = Arc::new(Services::default());
        let (runtime, updates) = WasmPluginRuntime::start(services.clone())?;
        let registry = runtime.reload(Some(&file), Default::default())?;
        let id = registry
            .plugin("dashboard")
            .context("The dashboard is bundled")?
            .id;
        Ok(Self {
            runtime,
            _updates: updates,
            services,
            id,
            _directory: directory,
        })
    }

    fn event(&self, focused: Option<&str>, event: Event) -> Result<Vec<Effect>> {
        self.runtime
            .on_event(self.id, Some(&context(focused)), &event)
    }

    fn render(&self) -> Result<Tree> {
        self.runtime.render(self.id, &context(None))
    }
}

/// The text of a node and everything below it, with nodes separated by `|`.
fn texts(tree: &Tree, node: &Node) -> String {
    match &node.content {
        Content::Text(text) => text.runs.iter().map(|run| run.text.as_str()).collect(),
        content => content
            .children()
            .iter()
            .map(|&child| texts(tree, &tree.nodes[child as usize]))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("|"),
    }
}

fn bars(tree: &Tree, node: &Node) -> usize {
    match &node.content {
        Content::Bar(_) => 1,
        content => content
            .children()
            .iter()
            .map(|&child| bars(tree, &tree.nodes[child as usize]))
            .sum(),
    }
}

fn node<'a>(tree: &'a Tree, id: &str) -> Result<&'a Node> {
    tree.nodes
        .iter()
        .find(|node| node.id.as_deref() == Some(id))
        .with_context(|| format!("No node {id}"))
}

fn focus(id: &str) -> Vec<Effect> {
    vec![
        Effect::Render,
        Effect::Focus(id.into()),
        Effect::ScrollIntoView(id.into()),
    ]
}

#[test]
fn bundled_dashboard_declares_its_panel_and_keys() -> Result<()> {
    let dashboard = Dashboard::start("")?;
    let manifest = dashboard
        .runtime
        .manifest(dashboard.id)
        .context("Missing manifest")?;
    assert_eq!(manifest.mounts[0].id, "main");
    assert_eq!(manifest.mounts[0].kind, MountKind::Panel);
    assert_eq!(
        manifest.capabilities,
        [
            Capability::QueryOverview,
            Capability::RunCommands,
            Capability::Timers
        ]
    );
    let keys = |id: &str| {
        let command = manifest
            .commands
            .iter()
            .find(|command| command.id == id)
            .unwrap();
        (command.scope.clone(), command.default_keys.clone())
    };
    let mount = CommandScope::Mount("main".into());
    assert_eq!(
        keys("dashboard.open"),
        (CommandScope::Box, vec!["o".into()])
    );
    assert_eq!(
        keys("dashboard.next"),
        (mount.clone(), vec!["j".into(), "down".into()])
    );
    assert_eq!(
        keys("dashboard.previous"),
        (mount.clone(), vec!["k".into(), "up".into()])
    );
    assert_eq!(
        keys("dashboard.choose"),
        (mount.clone(), vec!["enter".into()])
    );
    assert_eq!(keys("dashboard.refresh"), (mount, vec!["r".into()]));
    assert_eq!(
        dashboard
            .runtime
            .on_event(dashboard.id, None, &Event::Command("dashboard.open".into()))?,
        [Effect::OpenMount("main".into())]
    );
    Ok(())
}

#[test]
fn bundled_dashboard_draws_every_section() -> Result<()> {
    let dashboard = Dashboard::start("")?;
    assert_eq!(dashboard.event(None, Event::Opened)?, focus("run:run-ship"));
    let tree = dashboard.render()?;
    let root = tree.root().context("Missing root")?;
    let all = texts(&tree, root);
    for heading in ["Summary", "DAGs", "Usage", "Boxes"] {
        assert!(all.contains(heading), "{all}");
    }
    assert!(all.contains("agents working 2 · terminals 5 · attached 3/5"));
    assert!(all.contains("CPU|12%") || all.contains("CPU|13%"), "{all}");
    assert!(all.contains("RAM|6.0/32.0 GiB"), "{all}");
    // CPU, RAM, two runs and one usage window.
    assert_eq!(bars(&tree, root), 5);

    // Completed runs are left out; stalled ones are drawn in the error color.
    assert!(!all.contains("done"), "{all}");
    let ship = node(&tree, "run:run-ship")?;
    assert!(ship.focusable);
    assert_eq!(texts(&tree, ship), "power · ship|5/8|62%|workers 3|ETA 14m");
    assert_eq!(bars(&tree, ship), 1);
    let stuck = node(&tree, "run:run-stuck")?;
    assert!(texts(&tree, stuck).ends_with("stalled"));
    let error = tree.nodes.iter().any(|node| match &node.content {
        Content::Text(text) => text.runs.iter().any(|run| {
            run.text == "power · stuck"
                && run.fg
                    == Some(domain::plugin::Color::Token(
                        domain::plugin::ThemeToken::Error,
                    ))
        }),
        _ => false,
    });
    assert!(error, "the stalled run's label uses the error color");

    assert!(all.contains("Claude Opus|5h|42%|resets 1h00m"), "{all}");
    assert!(all.contains("Codex|no data"), "{all}");
    assert_eq!(
        texts(&tree, node(&tree, "box:b1")?),
        "power|terminals 3/5|agents 2|DAGs 1"
    );
    assert_eq!(
        tree.focus_order(),
        ["run:run-ship", "run:run-stuck", "box:b1", "box:b2"]
    );
    // Only the selected row is highlighted.
    assert_ne!(tree.style(ship), tree.style(stuck));
    Ok(())
}

#[test]
fn bundled_dashboard_moves_chooses_and_refreshes() -> Result<()> {
    let dashboard = Dashboard::start("dashboard.refresh_ms = 5000")?;
    let services = &dashboard.services;
    dashboard.event(None, Event::Opened)?;
    assert_eq!(*services.timers.lock().unwrap(), [(5000, true)]);
    assert_eq!(*services.topics.lock().unwrap(), [(Topic::Overview, true)]);

    let command = |focused: &str, id: &str| {
        dashboard.event(Some(focused), Event::Command(format!("dashboard.{id}")))
    };
    assert_eq!(command("run:run-ship", "previous")?, [Effect::Render]);
    assert_eq!(command("run:run-ship", "next")?, focus("run:run-stuck"));
    assert_eq!(command("run:run-stuck", "next")?, focus("box:b1"));
    assert_eq!(command("box:b1", "choose")?, []);
    assert_eq!(command("box:b1", "next")?, focus("box:b2"));
    assert_eq!(command("box:b2", "next")?, [Effect::Render]);

    // Tab focus selects the row; Enter then opens it.
    assert_eq!(
        dashboard.event(Some("run:run-ship"), Event::Focus("run:run-ship".into()))?,
        [Effect::Render]
    );
    command("run:run-ship", "choose")?;
    let requests = services.commands.lock().unwrap().clone();
    let summary: Vec<_> = requests
        .iter()
        .map(|request| {
            let [arg] = &request.args[..] else {
                panic!("one argument")
            };
            let ArgValue::Text(value) = &arg.value else {
                panic!("text argument")
            };
            (request.id.as_str(), arg.name.as_str(), value.as_str())
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("box.focus", "box", "b1"),
            ("dag.open-run", "run", "run-ship")
        ]
    );

    // When the selected row goes away, the row now in its place is selected and focused.
    let mut fewer = overview();
    fewer.boxes.remove(0);
    fewer.runs.remove(0);
    *services.overview.lock().unwrap() = Some(fewer.clone());
    assert_eq!(
        dashboard.event(
            Some("run:run-ship"),
            Event::Command("dashboard.refresh".into())
        )?,
        focus("run:run-stuck")
    );
    assert!(node(&dashboard.render()?, "run:run-ship").is_err());

    fewer.runs.clear();
    *services.overview.lock().unwrap() = Some(fewer);
    assert_eq!(
        dashboard.event(Some("run:run-stuck"), Event::Timer(7))?,
        focus("box:b2")
    );
    assert_eq!(
        dashboard.event(Some("box:b2"), Event::Topic(Topic::Overview))?,
        [Effect::Render]
    );
    let tree = dashboard.render()?;
    let all = texts(&tree, &tree.nodes[0]);
    assert!(all.contains("No active DAG runs"), "{all}");

    dashboard.event(Some("box:b2"), Event::Closed)?;
    assert_eq!(*services.timers.lock().unwrap(), [(5000, true), (0, false)]);
    assert_eq!(
        *services.topics.lock().unwrap(),
        [(Topic::Overview, true), (Topic::Overview, false)]
    );
    Ok(())
}

#![cfg(feature = "wasm-plugins")]

use anyhow::{Context as _, Result, bail};
use application::plugins::{PluginHostServices, PluginRuntime, ScopedFiles};
use domain::{
    overview::Overview,
    plugin::{
        ActiveView, Capability, CommandRequest, CommandScope, Content, Context, Effect, Event,
        Field, LogLevel, MountKind, Palette, Size, Topic,
    },
};
use infrastructure::plugins::v2::{PluginUpdate, WasmPluginRuntime};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

const FIXTURE: &str = include_str!("fixtures/v2-plugin.wat");

fn install(config: &Path, source: &str) -> Result<()> {
    let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/wit");
    let mut resolve = wit_parser::Resolve::default();
    resolve.push_file(wit.join("ui.wit"))?;
    let package = resolve.push_file(wit.join("plugin.wit"))?;
    let world = resolve.select_world(&[package], Some("plugin"))?;
    let mut module = wat::parse_str(source)?;
    wit_component::embed_component_metadata(
        &mut module,
        &resolve,
        world,
        wit_component::StringEncoding::UTF8,
        false, // The fixture uses legacy core export names.
    )?;
    let component = wit_component::ComponentEncoder::default()
        .module(&module)?
        .validate(true)
        .encode()?;
    let directory = config.parent().unwrap().join("plugins");
    fs::create_dir_all(&directory)?;
    fs::write(
        directory.join("different-from-manifest-name.wasm"),
        component,
    )?;
    Ok(())
}

#[derive(Default)]
struct Services {
    overview_calls: AtomicUsize,
    timers_stopped: AtomicUsize,
    themes_unsubscribed: AtomicUsize,
}

impl PluginHostServices for Services {
    fn overview(&self) -> Result<Overview> {
        self.overview_calls.fetch_add(1, Relaxed);
        bail!("Unexpected overview call")
    }
    fn active_view(&self) -> Option<ActiveView> {
        None
    }
    fn status_fields(&self) -> Vec<Field> {
        vec![]
    }
    fn palette(&self) -> Palette {
        unreachable!()
    }
    fn settings(&self, _: &str) -> String {
        "{}".into()
    }
    fn now_ms(&self) -> u64 {
        0
    }
    fn local_time(&self, _: &str) -> Result<String> {
        bail!("Unexpected clock call")
    }
    fn run_command(&self, _: CommandRequest) -> Result<()> {
        bail!("Unexpected host command")
    }
    fn open_preview_files(&self, _: &Path) -> Result<(PathBuf, Box<dyn ScopedFiles>)> {
        bail!("Unexpected file access")
    }
    fn start_timer(&self, _: &str, _: u32) -> Result<u32> {
        Ok(42)
    }
    fn stop_timer(&self, _: &str, timer: u32) {
        assert_eq!(timer, 42);
        self.timers_stopped.fetch_add(1, Relaxed);
    }
    fn subscribe(&self, _: &str, topic: Topic) {
        assert_eq!(topic, Topic::Theme);
    }
    fn unsubscribe(&self, _: &str, topic: Topic) {
        assert_eq!(topic, Topic::Theme);
        self.themes_unsubscribed.fetch_add(1, Relaxed);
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

fn context() -> Context {
    Context {
        mount: "main".into(),
        cols: 80,
        rows: 24,
        cell: Size {
            width: 8.0,
            height: 16.0,
        },
        focused: None,
        target: None,
    }
}

fn next(updates: &async_channel::Receiver<PluginUpdate>) -> Result<PluginUpdate> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match updates.try_recv() {
            Ok(update) => return Ok(update),
            Err(async_channel::TryRecvError::Empty) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => bail!("No plugin update arrived. {error}"),
        }
    }
}

#[test]
fn loads_manifest_configures_renders_and_delivers_commands() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config.lua");
    fs::write(
        &config,
        "fixture.label = 'custom'; fixture.nested.added = true",
    )?;
    install(&config, FIXTURE)?;
    let services = Arc::new(Services::default());
    let (runtime, _updates) = WasmPluginRuntime::start(services.clone())?;
    let registry = runtime.reload(Some(&config), Default::default())?;
    let plugin = registry.plugin("fixture").context("Missing fixture")?;
    assert_eq!(runtime.manifest(plugin.id), Some(plugin.manifest.clone()));
    assert_eq!(plugin.manifest.version, "1.0");
    assert_eq!(plugin.manifest.mounts[0].kind, MountKind::Panel);
    assert_eq!(plugin.manifest.commands[0].scope, CommandScope::Box);
    assert_eq!(plugin.manifest.commands[0].default_keys, ["o"]);
    assert_eq!(plugin.manifest.capabilities, [Capability::Timers]);

    let ctx = context();
    let tree = runtime.render(plugin.id, &ctx)?;
    let Content::Text(text) = &tree.root().context("Missing root")?.content else {
        bail!("Expected a text node");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text.runs[0].text)?,
        json!({"label": "custom", "nested": {"keep": true, "added": true}}),
    );
    assert_eq!(
        runtime.on_event(plugin.id, None, &Event::Command("fixture.open".into()))?,
        [Effect::OpenMount("main".into())],
    );

    let denied = runtime
        .on_event(plugin.id, Some(&ctx), &Event::Click("probe".into()))
        .unwrap_err();
    assert!(denied.to_string().contains("query-overview"));
    assert_eq!(services.overview_calls.load(Relaxed), 0);
    runtime.render(plugin.id, &ctx)?;
    Ok(())
}

#[test]
fn sends_timer_and_topic_events_to_open_mounts() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config.lua");
    install(&config, FIXTURE)?;
    let services = Arc::new(Services::default());
    let (runtime, updates) = WasmPluginRuntime::start(services.clone())?;
    let registry = runtime.reload(Some(&config), Default::default())?;
    let id = registry.plugin("fixture").context("Missing fixture")?.id;
    runtime.notify_topic(Topic::Theme);
    runtime.on_event(id, Some(&context()), &Event::Opened)?;
    runtime.notify_topic(Topic::Overview);
    runtime.notify_topic(Topic::Theme);

    let (mut timer, mut theme) = (false, false);
    for _ in 0..20 {
        let update = next(&updates)?;
        match update {
            PluginUpdate::Effects {
                plugin,
                mount,
                effects,
            } => {
                assert_eq!((plugin, mount.as_str()), (id, "main"));
                match effects.as_slice() {
                    [Effect::Render] => timer = true,
                    [Effect::Focus(node)] if node == "theme" => theme = true,
                    _ => bail!("Unexpected effects {effects:?}"),
                }
            }
            other => bail!("Unexpected update {other:?}"),
        }
        if timer && theme {
            break;
        }
    }
    assert!(timer && theme);
    runtime.on_event(id, Some(&context()), &Event::Closed)?;
    while updates.try_recv().is_ok() {}
    runtime.notify_topic(Topic::Theme);
    // The synchronous request drains any earlier notification on the worker.
    assert!(runtime.manifest(id).is_some());
    assert!(updates.is_empty());
    runtime.unload(id);
    assert_eq!(services.timers_stopped.load(Relaxed), 1);
    assert_eq!(services.themes_unsubscribed.load(Relaxed), 1);
    Ok(())
}

#[test]
fn rejects_invalid_trees_and_disables_trapping_plugins_until_reload() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config.lua");
    let malformed = FIXTURE.replace("(i32.const 176))", "(i32.const 752))");
    install(&config, &malformed)?;
    let services = Arc::new(Services::default());
    let (runtime, updates) = WasmPluginRuntime::start(services.clone())?;
    let registry = runtime.reload(Some(&config), Default::default())?;
    let id = registry.plugin("fixture").context("Missing fixture")?.id;
    assert!(
        runtime
            .render(id, &context())
            .unwrap_err()
            .to_string()
            .contains("no root")
    );
    assert_eq!(
        runtime.on_event(id, None, &Event::Command("fixture.open".into()))?,
        [Effect::OpenMount("main".into())],
    );

    let trapping = FIXTURE.replace("(i32.const 176))", "(loop $spin (br $spin)) unreachable)");
    install(&config, &trapping)?;
    let registry = runtime.reload(Some(&config), Default::default())?;
    let trapped = registry.plugin("fixture").context("Missing fixture")?.id;
    assert_ne!(trapped, id);
    assert!(runtime.manifest(id).is_none());
    let error = runtime.render(trapped, &context()).unwrap_err().to_string();
    assert!(error.contains("Disabled plugin `fixture`"), "{error}");
    assert!(matches!(
        next(&updates)?,
        PluginUpdate::MountError { plugin, mounts, message }
        if plugin == trapped && mounts == ["main"] && message == error
    ));
    assert_eq!(services.timers_stopped.load(Relaxed), 2);
    assert_eq!(services.themes_unsubscribed.load(Relaxed), 2);
    assert_eq!(
        runtime
            .on_event(trapped, None, &Event::Command("fixture.open".into()))
            .unwrap_err()
            .to_string(),
        error
    );

    install(&config, FIXTURE)?;
    let registry = runtime.reload(Some(&config), Default::default())?;
    let replacement = registry.plugin("fixture").context("Missing fixture")?.id;
    assert_ne!(replacement, trapped);
    assert!(runtime.manifest(trapped).is_none());
    runtime.render(replacement, &context())?;
    Ok(())
}

//! The SDK counter example driven through the same keymap routing and runtime calls the
//! workspace makes: open, j/k, Enter, a timer refresh and Esc.

use super::split_render;
use crate::{
    keymap::{Command, HostCommand, Keymap, PluginEntry, Scope},
    settings::Settings,
};
use anyhow::{Context as _, Result, bail};
use application::plugins::{PluginId, PluginRuntime};
use domain::plugin::{
    ArgValue, CommandArg, CommandRequest, Content, Context, Effect, Event, Size, Tree,
};
use gpui::Keystroke;
use infrastructure::plugins::v2::{
    DesktopPlugins, DesktopServices, PluginUpdate, WasmPluginRuntime,
};
use std::{
    fs,
    time::{Duration, Instant},
};

const COUNTER: &[u8] = include_bytes!("../tests/fixtures/counter.wasm");

fn stroke(key: &str) -> Keystroke {
    Keystroke::parse(key).unwrap()
}

fn context() -> Context {
    Context {
        mount: "main".into(),
        cols: 80,
        rows: 20,
        cell: Size {
            width: 8.,
            height: 20.,
        },
        focused: None,
        target: None,
    }
}

fn texts(tree: &Tree) -> Vec<String> {
    tree.nodes
        .iter()
        .filter_map(|node| match &node.content {
            Content::Text(text) => Some(text.runs.iter().map(|run| run.text.as_str()).collect()),
            _ => None,
        })
        .collect()
}

/// Sends a mount event and renders when the plugin asks, as `v2_apply` does.
fn deliver(
    runtime: &WasmPluginRuntime,
    plugin: PluginId,
    event: Event,
) -> Result<(Vec<Effect>, Option<Tree>)> {
    let effects = runtime.on_event(plugin, Some(&context()), &event)?;
    let (now, then) = split_render(effects);
    let tree = match then {
        Some(_) => Some(runtime.render(plugin, &context())?),
        None => None,
    };
    Ok((now, tree))
}

fn press(
    keymap: &Keymap,
    runtime: &WasmPluginRuntime,
    plugin: PluginId,
    key: &str,
) -> Result<Tree> {
    let Some(Command::Plugin(id)) = keymap.mount_command("counter", "main", &stroke(key)) else {
        bail!("{key} is not a counter command");
    };
    let name = keymap.plugin(id).context("Missing entry")?.name.clone();
    deliver(runtime, plugin, Event::Command(name))?
        .1
        .context("The command did not render")
}

#[test]
fn counter_opens_moves_chooses_ticks_and_closes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("plugins"))?;
    fs::write(directory.path().join("plugins/counter.wasm"), COUNTER)?;
    let config = directory.path().join("config.lua");
    fs::write(
        &config,
        r#"keys.mount["counter.choose"] = { "enter", "space" }"#,
    )?;

    let (services, _requests) = DesktopServices::new(HostCommand::check, None);
    let (runtime, updates) = WasmPluginRuntime::start(services)?;
    let (desktop, reloads) = DesktopPlugins::new(runtime.clone(), Some(config.clone()));
    let mut defaults = Settings::defaults();
    let setup = desktop.reload(&defaults)?;
    let registry = reloads.try_recv()?.registry;
    let plugin = registry.plugin("counter").context("Missing counter")?.id;

    // The keymap sees the commands the way the status worker records them.
    infrastructure::plugins::merge_command_keys(
        defaults.get_mut("keys").context("Missing keys")?,
        &setup.commands,
    );
    let sections = infrastructure::config::load_from(&config, defaults)?;
    let entries: Vec<_> = setup
        .commands
        .into_iter()
        .map(PluginEntry::from_command)
        .collect();
    let keymap = Keymap::from_config(&sections["keys"], &entries)?;

    // Ctrl+B then g opens the panel through a mountless command.
    let Some(Command::Plugin(open)) = keymap.command(Scope::Box, &stroke("g")) else {
        bail!("g should open the counter");
    };
    let entry = keymap.plugin(open).context("Missing entry")?;
    assert_eq!(entry.plugin.as_deref(), Some("counter"));
    assert!(
        keymap
            .palette_entries()
            .iter()
            .any(|entry| entry.name == "counter.open")
    );
    assert!(keymap.help().iter().any(|shortcut| shortcut.binding
        == "In the counter plugin: Space/Enter"
        || shortcut.binding == "In the counter plugin: Enter/Space"));
    assert_eq!(
        runtime.on_event(plugin, None, &Event::Command(entry.name.clone()))?,
        [Effect::OpenMount("main".into())]
    );

    let (focus, tree) = deliver(&runtime, plugin, Event::Opened)?;
    assert_eq!(focus.len(), 0);
    let tree = tree.context("Opening renders")?;
    assert_eq!(texts(&tree)[0], "Count: 0");

    // The mount scope routes j/k only for the counter's own mount.
    assert!(
        keymap
            .mount_command("other", "main", &stroke("j"))
            .is_none()
    );
    assert!(keymap.command(Scope::Mount, &stroke("j")).is_none());
    press(&keymap, &runtime, plugin, "j")?;
    press(&keymap, &runtime, plugin, "j")?;
    press(&keymap, &runtime, plugin, "k")?;
    let tree = press(&keymap, &runtime, plugin, "enter")?;
    assert_eq!(texts(&tree)[0], "Count: -1");
    // The config.lua binding adds Space.
    let tree = press(&keymap, &runtime, plugin, "space")?;
    assert_eq!(texts(&tree)[0], "Count: -2");

    // The timer asks for a render on its own.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match updates.try_recv() {
            Ok(PluginUpdate::Effects { mount, effects, .. }) => {
                assert_eq!(mount, "main");
                assert_eq!(effects, [Effect::Render]);
                break;
            }
            Ok(other) => bail!("Unexpected update {other:?}"),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => bail!("No timer refresh arrived. {error}"),
        }
    }
    let tree = runtime.render(plugin, &context())?;
    assert!(texts(&tree)[1].starts_with("Seconds open: "));
    assert_ne!(texts(&tree)[1], "Seconds open: 0");

    // Esc closes the panel; the plugin stops its timer.
    assert_eq!(
        keymap.command(Scope::Panel, &stroke("escape")),
        Some(Command::PanelClose)
    );
    assert!(
        keymap
            .mount_command("counter", "main", &stroke("escape"))
            .is_none()
    );
    runtime.on_event(plugin, Some(&context()), &Event::Closed)?;
    while updates.try_recv().is_ok() {}
    std::thread::sleep(Duration::from_millis(1_200));
    assert!(runtime.manifest(plugin).is_some());
    assert!(updates.is_empty(), "A closed counter kept ticking");
    Ok(())
}

#[test]
fn render_splits_the_effects_that_wait_for_the_tree() {
    let (now, then) = split_render(vec![
        Effect::OpenMount("a".into()),
        Effect::Render,
        Effect::Focus("x".into()),
    ]);
    assert_eq!(now, [Effect::OpenMount("a".into())]);
    assert_eq!(then, Some(vec![Effect::Focus("x".into())]));
    assert_eq!(split_render(vec![Effect::Focus("x".into())]).1, None);
}

#[test]
fn host_commands_take_one_typed_argument() {
    let request = |id: &str, args: Vec<(&str, ArgValue)>| CommandRequest {
        plugin: "dashboard".into(),
        id: id.into(),
        args: args
            .into_iter()
            .map(|(name, value)| CommandArg {
                name: name.into(),
                value,
            })
            .collect(),
    };
    let text = |value: &str| ArgValue::Text(value.into());
    assert_eq!(
        HostCommand::parse(&request("dag.open-run", vec![("run", text("r1"))])).unwrap(),
        HostCommand::OpenRun("r1".into())
    );
    assert_eq!(
        HostCommand::parse(&request("box.focus", vec![("box", text("b1"))]))
            .unwrap()
            .command(),
        Command::BoxPick
    );
    assert_eq!(
        HostCommand::parse(&request(
            "preview.open",
            vec![("path", ArgValue::Path("/tmp/a.md".into()))]
        ))
        .unwrap(),
        HostCommand::OpenPreview("/tmp/a.md".into())
    );
    for bad in [
        request("box.quit", vec![("box", text("b1"))]),
        request("box.focus", vec![]),
        request("box.focus", vec![("box", text("b1")), ("box", text("b2"))]),
        request("box.focus", vec![("run", text("b1"))]),
        request("box.focus", vec![("box", ArgValue::Integer(1))]),
        request(
            "preview.open",
            vec![("path", ArgValue::Path("a.md".into()))],
        ),
        request("preview.open", vec![("path", text("/tmp/a.md"))]),
    ] {
        assert!(HostCommand::parse(&bad).is_err(), "{bad:?}");
    }
}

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
/// The SDK's `text-preview` example: previews `.txt` and `.log` files.
const TEXT_PREVIEW: &[u8] = include_bytes!("../tests/fixtures/text-preview.wasm");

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

/// A preview mount gets its target in the context and reads only that file's folder,
/// for the plugin itself and for the host's asset loads, until the preview closes.
#[test]
fn a_preview_mount_reads_its_targets_folder_until_it_closes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    fs::create_dir(directory.path().join("plugins"))?;
    fs::write(
        directory.path().join("plugins/text-preview.wasm"),
        TEXT_PREVIEW,
    )?;
    let files = directory.path().join("files");
    fs::create_dir_all(files.join("docs"))?;
    fs::write(files.join("docs/notes.txt"), "first line\nsecond line")?;
    fs::write(files.join("docs/sibling.log"), "beside")?;
    fs::write(files.join("secret.txt"), "secret")?;
    let target = files.join("docs/notes.txt").canonicalize()?;
    let folder = target.parent().context("No folder")?;

    let (services, _requests) = DesktopServices::new(HostCommand::check, None);
    let (runtime, _updates) = WasmPluginRuntime::start(services)?;
    let config = directory.path().join("config.lua");
    fs::write(&config, "")?;
    let (desktop, reloads) = DesktopPlugins::new(runtime.clone(), Some(config));
    desktop.reload(&Settings::defaults())?;
    let registry = reloads.try_recv()?.registry;
    let owner = registry
        .preview_for_path(&target)
        .context("No owner for .txt")?;
    assert_eq!(
        (owner.name.as_str(), owner.mount.as_str()),
        ("text-preview", "view")
    );
    assert!(registry.preview_for("unknown").is_none());
    let plugin = owner.plugin;

    let preview = Context {
        mount: "view".into(),
        target: Some(target.display().to_string()),
        ..context()
    };
    let effects = runtime.on_event(plugin, Some(&preview), &Event::Opened)?;
    assert_eq!(effects, [Effect::Render]);
    let tree = runtime.render(plugin, &preview)?;
    assert_eq!(texts(&tree), ["notes.txt", "first line", "second line"]);

    let read =
        |path: &std::path::Path| runtime.read_file(plugin, "view", &path.display().to_string());
    assert_eq!(read(&folder.join("sibling.log"))?, b"beside");
    assert!(read(&folder.join("../secret.txt")).is_err());
    assert!(read(&files.join("secret.txt")).is_err());
    std::os::unix::fs::symlink(files.join("secret.txt"), folder.join("link.txt"))?;
    assert!(read(&folder.join("link.txt")).is_err());

    runtime.on_event(plugin, Some(&preview), &Event::Closed)?;
    assert!(
        read(&folder.join("sibling.log")).is_err(),
        "A closed preview kept its grant"
    );
    Ok(())
}

#[test]
fn bundled_markdown_previews_both_extensions_and_reads_edits_on_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config.lua");
    fs::write(&config, "")?;
    let target = directory.path().join("notes.markdown");
    fs::write(&target, include_str!("../../docs/artifacts.md"))?;
    let target = target.canonicalize()?;

    let (services, _requests) = DesktopServices::new(HostCommand::check, None);
    let (runtime, _updates) = WasmPluginRuntime::start(services.clone())?;
    let (desktop, reloads) = DesktopPlugins::new(runtime.clone(), Some(config));
    desktop.reload(&Settings::defaults())?;
    let registry = reloads.try_recv()?.registry;
    let owner = registry
        .preview_for_path(&target)
        .context("No Markdown owner")?;
    assert_eq!(owner.name, "markdown");
    assert_eq!(registry.preview_for("md"), Some(owner));

    let preview = Context {
        mount: owner.mount.clone(),
        target: Some(target.display().to_string()),
        ..context()
    };
    let open = || -> Result<()> {
        assert_eq!(
            runtime.on_event(owner.plugin, Some(&preview), &Event::Opened)?,
            [Effect::Render]
        );
        Ok(())
    };
    let render = || -> Result<_> {
        let tree = runtime.render(owner.plugin, &preview)?;
        let Ok([node]) = <[_; 1]>::try_from(tree.nodes) else {
            bail!("Expected one node");
        };
        let Content::Html(html) = node.content else {
            bail!("Expected HTML");
        };
        Ok(html)
    };

    let dark = infrastructure::theme::find("VS Code Dark").context("Missing dark scheme")?;
    services.set_palette(infrastructure::plugins::v2::palette(dark));
    open()?;
    let page = render()?;
    assert!(page.document.contains("color-scheme: dark"));
    assert_eq!(
        page.base_dir.as_deref(),
        target.parent().and_then(std::path::Path::to_str)
    );
    assert!(page.document.contains("id=\"markdown-previews\""));
    assert!(
        page.document
            .contains("src=\"screenshots/website-preview.png\"")
    );

    let light = infrastructure::theme::find("Catppuccin Latte").context("Missing light scheme")?;
    services.set_palette(infrastructure::plugins::v2::palette(light));
    assert!(render()?.document.contains("color-scheme: light"));

    runtime.on_event(owner.plugin, Some(&preview), &Event::Closed)?;
    fs::write(&target, "# Updated after publishing")?;
    open()?;
    assert!(
        render()?
            .document
            .contains("id=\"updated-after-publishing\"")
    );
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

#[test]
fn power_bar_renders_lua_fields_and_copies_the_focused_path() -> Result<()> {
    use domain::plugin::{ActiveView, Color, Field, PathOp, Topic};
    use infrastructure::plugins::v2::HostRequest;

    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config.lua");
    fs::write(
        &config,
        r##"
        power_bar.left = {
            { icon = "▣", text = "{repo.path}", fg = "contrast", bg = "accent" },
            { text = "{custom.status}", bg = "raised" },
            { text = "{custom.source}" },
        }
        power_bar.right = {
            { text = "{dag.progress}", bg = "raised" },
            { text = "{time}", bg = "raised" },
            { text = "{agent.type}", bg = "agent" },
        }
        power_bar.clock.format = "clock %H:%M:%S"
        power_bar.separator = ""
        power_bar.params.status = "Lua override"
        power_bar.agent_colors.Codex = "#62a0ea"
        keys.tab.paths = "z"
        keys.mount["power-bar.copy"] = {"enter", "space"}
    "##,
    )?;

    let (services, requests) = DesktopServices::new(HostCommand::check, None);
    let (runtime, _updates) = WasmPluginRuntime::start(services.clone())?;
    let (desktop, reloads) = DesktopPlugins::new(runtime.clone(), Some(config.clone()));
    let mut defaults = Settings::defaults();
    let setup = desktop.reload(&defaults)?;
    let registry = reloads.try_recv()?.registry;
    let owner = registry.terminal_bottom().context("Missing bottom bar")?;
    let plugin = owner.plugin;
    assert_eq!(registry.plugin("power-bar").unwrap().id, plugin);
    let bottom = Context {
        mount: owner.mount.clone(),
        cols: 128,
        rows: 1,
        ..context()
    };
    assert_eq!(
        texts(&runtime.render(plugin, &bottom)?),
        Vec::<String>::new()
    );

    let view = ActiveView {
        session: "tab".into(),
        worktree_name: "fix-webm".into(),
        worktree_path: "/home/test/trees/fix-webm".into(),
        repository_path: Some("/home/test/repos/power".into()),
        agent_type: "Codex".into(),
        agent_task: Some("Fix WebM playback".into()),
        agent_model: Some("gpt-6".into()),
        home: Some("/home/test".into()),
        dag_progress: Some("DAG 1/6 done".into()),
    };
    assert!(services.set_active_view(Some(view.clone())));
    assert!(services.set_custom_fields(vec![
        Field {
            name: "status".into(),
            value: "External value".into()
        },
        Field {
            name: "source".into(),
            value: "Status plugin".into()
        },
    ]));
    assert!(!services.set_active_view(Some(view)));
    assert_eq!(
        runtime.on_event(plugin, Some(&bottom), &Event::Opened)?,
        [Effect::Render]
    );
    assert_eq!(
        runtime.on_event(plugin, Some(&bottom), &Event::Topic(Topic::ActiveView))?,
        [Effect::Render]
    );
    let tree = runtime.render(plugin, &bottom)?;
    let rendered = texts(&tree);
    assert_eq!(
        &rendered[..4],
        &[
            "▣ ~/repos/power",
            "Lua override",
            "Status plugin",
            "DAG 1/6 done"
        ]
    );
    assert!(rendered[4].starts_with("clock "));
    assert_eq!(rendered[4].matches(':').count(), 2);
    assert_eq!(rendered[5], "Codex");
    assert!(
        tree.styles
            .iter()
            .any(|style| style.background == Some(Color::Rgb(0x62a0ea)))
    );
    let starts = tree
        .nodes
        .iter()
        .filter_map(|node| match &node.content {
            Content::Canvas(canvas) => match canvas.shapes.first()?.ops.as_slice() {
                [
                    PathOp::MoveTo(start),
                    PathOp::QuadTo(..),
                    PathOp::QuadTo(..),
                    PathOp::Close,
                ] => Some(start.x),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(starts.contains(&0.) && starts.contains(&1.));

    for setting in setup.settings {
        defaults.insert(setting.key, setting.defaults);
    }
    infrastructure::plugins::merge_command_keys(defaults.get_mut("keys").unwrap(), &setup.commands);
    let sections = infrastructure::config::load_from(&config, defaults)?;
    let entries = setup
        .commands
        .into_iter()
        .map(PluginEntry::from_command)
        .collect::<Vec<_>>();
    let keymap = Keymap::from_config(&sections["keys"], &entries)?;
    assert_eq!(
        keymap.command(Scope::Tab, &stroke("z")),
        Some(Command::TabPaths)
    );
    let effects = runtime.on_event(plugin, Some(&bottom), &Event::Command("tab.paths".into()))?;
    let [Effect::OpenMount(mount)] = effects.as_slice() else {
        bail!("Expected a copy panel");
    };
    let mut panel = Context {
        mount: mount.clone(),
        ..context()
    };
    assert_eq!(
        runtime.on_event(plugin, Some(&panel), &Event::Opened)?,
        [Effect::Render, Effect::Focus("worktree".into())]
    );
    assert_eq!(
        runtime
            .render(plugin, &panel)?
            .nodes
            .iter()
            .filter(|node| node.focusable)
            .count(),
        2
    );
    let press = |panel: &Context, key: &str| {
        let Some(Command::Plugin(id)) = keymap.mount_command("power-bar", mount, &stroke(key))
        else {
            bail!("Missing mount binding {key}");
        };
        let command = keymap.plugin(id).unwrap().name.clone();
        runtime.on_event(plugin, Some(panel), &Event::Command(command))
    };
    panel.focused = Some("worktree".into());
    for key in ["j", "l", "down", "right"] {
        assert_eq!(press(&panel, key)?, [Effect::Focus("checkout".into())]);
    }
    panel.focused = Some("checkout".into());
    for key in ["k", "h", "up", "left"] {
        assert_eq!(press(&panel, key)?, [Effect::Focus("worktree".into())]);
    }
    assert_eq!(press(&panel, "space")?, [Effect::CloseMount(mount.clone())]);
    let HostRequest::Command(request) = requests.try_recv()? else {
        bail!("Expected a copy command");
    };
    assert_eq!(request.id, "clipboard.copy");
    assert_eq!(
        request.args[0].value,
        ArgValue::Text("/home/test/repos/power".into())
    );
    assert_eq!(
        keymap.command(Scope::Panel, &stroke("escape")),
        Some(Command::PanelClose)
    );
    runtime.on_event(plugin, Some(&panel), &Event::Closed)?;
    Ok(())
}

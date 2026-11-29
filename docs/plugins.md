# Writing plugins

Power loads WebAssembly components that add UI and commands to the desktop. A plugin returns a tree of elements, and Power lays it out, draws it in the current color scheme, and routes keys to it as commands. Plugins run in a sandbox and reach the host only through calls their manifest asks for.

The dashboard, Power-bar and the Markdown preview are all plugins of this kind. Their sources are good references:

- [dashboard](../plugins/dashboard/README.md): a panel with overview data, selection and host commands.
- [power-bar](../plugins/power-bar/README.md): the bottom bar, with settings, canvas joins and a copy panel.
- [markdown](../plugins/markdown/README.md): a preview that reads its file and renders HTML.

The contract is two WIT packages: [`power:ui@0.2.0`](../plugins/wit/ui.wit) for the element tree and [`power:plugin@0.2.0`](../plugins/wit/plugin.wit) for the manifest, events, effects and host calls. The doc comments in those files are the reference. This guide explains how the pieces fit.

## Quick start

Build the SDK's counter example, install it and open it:

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked -p power-plugin --example counter --release --target wasm32-unknown-unknown
wasm-tools component new target/wasm32-unknown-unknown/release/examples/counter.wasm -o counter.wasm
wasm-tools validate counter.wasm
mkdir -p ~/.config/power-overwhelming/plugins
cp counter.wasm ~/.config/power-overwhelming/plugins/
```

Press Ctrl+B then `r` to reload, then Ctrl+B then `g` to open the counter. `j` and `k` move, Enter runs the selected action and Esc closes the panel.

## How a plugin works

A plugin exports four functions:

1. `manifest()` says what the plugin is: its name, where it draws (mounts), the commands it adds, the capabilities it needs and its settings table. Power reads it once per load.
2. `configure(settings-json)` receives the plugin's resolved settings after loading and after every reload.
3. `render(context)` returns the tree for one mount. The context names the mount and gives its size in terminal cells, the size of one cell in pixels, the focused node and, for previews, the target file.
4. `on-event(context, event)` handles something that happened and returns a list of effects, such as "render again".

Plugins keep their own state between calls. Power never changes a plugin's selection or scroll position for it, except for scroll offsets, which it keeps by node id.

## Mounts

A mount is a place the plugin draws into. Each has an id that is unique within the plugin, a title and a kind.

- **`panel`** opens in the overlay the dashboard uses. A plugin opens it by returning `open-mount` from an event, usually its own box command. Esc closes it (`keys.panel.close`), and so does the command that opened it. Tab and Shift+Tab move focus between focusable nodes (`keys.mount.focus_next` and `keys.mount.focus_previous`).
- **`terminal-bottom`** is the bar under the terminals. One plugin owns it. A plugin in your plugins folder takes it from the bundled Power-bar. It can't hold `html` nodes.
- **`preview(extensions)`** draws local files with those extensions in the preview pane, for example `preview(["md", "markdown"])`. Extensions are lowercase letters and digits without the dot. One plugin owns each extension. The mount is open while its preview tab is on screen, and the context's `target` is the file's canonical path. See [Artifacts and previews](artifacts.md#plugin-previews).

A mount gets `opened` when it appears and `closed` when it goes away. Power doesn't render a closed mount.

## The element tree

`render` returns a `tree`: a flat list of nodes where index 0 is the root and containers list their children by index. WIT has no recursive types, so the SDK builds this list for you.

| Node | What it draws |
| --- | --- |
| `container` | A flex row or column of children. |
| `scroll` | A container whose children scroll along its axis. Power keeps the offset by node id. |
| `text` | Styled runs (colors, bold, italic, underline, strikethrough) with an overflow rule: `clip`, `ellipsis-end`, `ellipsis-start` for paths, or `wrap`. |
| `bar` | A horizontal meter with a ratio from 0 to 1. |
| `image` | PNG, JPEG, WebP or GIF, from bytes or from a path in the mount's file scope. |
| `canvas` | Filled and stroked paths, such as Powerline joins. |
| `html` | A full HTML document in a web view. Panels and previews only. |

Every node can have a `style`: axis, gap, padding, width and height, min and max sizes, grow and shrink, alignment, background, foreground, border and radius. Styles live in a shared list and nodes point at them by index, so a repeated style crosses the boundary once.

Sizes are terminal cells, pixels, a percentage of the parent, `fill` or `auto`. A cell is the width of one character in the terminal font horizontally, and one line vertically, so cell sizes follow the font size.

Colors are theme tokens or `rgb(0xRRGGBB)`. Tokens follow the active scheme: `foreground`, `background`, `accent`, `surface`, `raised`, `muted`, `contrast` (readable on `accent`), `border`, `link`, `error`, and the ANSI names `black` to `white` with `bright-` forms. Use tokens so a plugin looks right in every scheme. An unknown token rejects the tree.

Give a node an `id` to receive clicks on it, to focus it, or to keep a scroll offset. Ids must be unique in the tree. A node with `focusable: true` needs an id. Power draws the focus ring.

### How Power draws a tree

- **Text that doesn't fit.** When a row is too narrow, Power shrinks its text nodes, including text in nested rows of automatic width. Text with the lowest `priority` shrinks first, and the latest of equal priority shrinks before earlier ones. Within one priority, `ellipsis-start` paths first drop folders down to `…/name`, then other text shrinks, then paths lose their file name. Text with `shrink` 0 never shrinks. Text shrunk to nothing is removed along with its gap. Text in a column is cut to the column's width. `wrap` text wraps instead.
- **Focus.** Focusable nodes take focus in document order. Power sends `focus` when the user moves focus. A `focus` effect from the plugin moves focus without sending an event back. If the focused node is missing from a new tree, nothing has focus.
- **Clicks.** A click goes to the innermost node with an id under the pointer and focuses it if it can take focus.
- **Scrolling.** Children of a scroll node keep their size along its axis. `scroll-into-view` scrolls every enclosing scroll node to show the node.
- **Images and HTML.** Power decodes an image once and reuses it while its bytes or path stay the same. An `html` node keeps its web view across renders. A changed document reloads in place, and a changed base folder opens a new view. The page can't call the plugin or the host.

## Events and effects

Power calls `on-event` with one of these:

| Event | When |
| --- | --- |
| `opened`, `closed` | The mount appeared or went away. |
| `command(id)` | The user ran one of the plugin's commands, by key or from the command palette. |
| `click(id)` | The user clicked the node with this id. |
| `focus(id)` | Focus moved to the node with this id. |
| `resized` | The mount's grid or cell size changed. The new sizes are in the context. |
| `timer(id)` | A timer the plugin started fired. |
| `topic(t)` | A subscribed topic changed: `overview`, `active-view` or `theme`. |

The plugin answers with effects:

| Effect | What Power does |
| --- | --- |
| `render` | Calls `render` again for the mount in the context. |
| `open-mount(id)`, `close-mount(id)` | Opens or closes one of the plugin's mounts. |
| `focus(id)` | Moves focus to the node. |
| `scroll-into-view(id)` | Scrolls enclosing scroll nodes to show the node. |

Box- and tab-scoped commands arrive with no context, even while every mount is closed. For those, only `open-mount` and `close-mount` are valid. Timer and topic events go to every open mount of the plugin.

## Commands and key bindings

Plugins never see key strings. Every input is a command the plugin declares in its manifest:

```rust
Command {
    id: "counter.next".into(),          // <plugin name>.<name>
    title: "Next action".into(),
    description: "Select the next counter action".into(),
    scope: CommandScope::Mount("main".into()),
    default_keys: vec!["j".into(), "down".into()],
}
```

- **`box`** commands run after the box prefix (Ctrl+B by default), **`tab`** commands after the tab prefix (Ctrl+S). Both appear in the command palette and the shortcut help.
- **`mount(id)`** commands run on a plain key while that mount has focus, like `j` in a list. They appear in the shortcut help.

Users rebind commands by id in `config.lua`:

```lua
keys.box["counter.open"] = "g"
keys.mount["counter.next"] = { "j", "n" }
```

A default key that clashes with another command is dropped, and Power reports the clash. Follow the desktop's conventions in lists: `j`/`k` and the arrows move, Enter chooses, and leave Esc to close the panel.

The built-in `tab.paths` command (Ctrl+S then `y`) is also sent as `command("tab.paths")` to the plugin that owns `terminal-bottom`, with the bottom mount's context. It needs no declaration. Power-bar opens its copy panel in response.

## Capabilities

A plugin lists the host services it needs. A call without its capability fails, and the error names what was missing.

| Capability | Unlocks |
| --- | --- |
| `query-overview` | `query.get-overview` and the `overview` topic: boxes, runs, usage and machine load. |
| `query-active-view` | `query.get-active-view`, `query.get-status-fields` and the `active-view` topic. |
| `run-commands` | `commands.run`. |
| `read-mount-files` | `files.read`, `image` paths and `html` base folders inside a mount's file scope. |
| `timers` | `timers.start`. |
| `storage` | The per-plugin key-value store. |

Every plugin can call `query.get-palette`, `query.get-settings`, `query.now-ms`, `query.local-time`, `topics.subscribe(theme)`, `topics.unsubscribe`, `timers.stop` and `log.log` without a capability.

Only preview mounts have a file scope: the target file's folder. Power checks containment each time it opens a file, including image paths and every local asset an HTML page requests. Symlinks and `..` that lead outside the folder are denied, and so is a path that fails to resolve. Closing a preview revokes its scope.

## Host calls

| Call | Returns |
| --- | --- |
| `query.get-overview` | Boxes, active and stalled runs, model usage, CPU and RAM, and totals. Power reads it every 2 seconds while a mount of a plugin with `query-overview` is open, and sends `topic(overview)` when it changes. |
| `query.get-active-view` | The active tab's worktree, repository, agent type, task, model and DAG progress, or none. |
| `query.get-status-fields` | Fields from status-field plugins and `power_bar.params`. |
| `query.get-palette` | The active scheme's colors, for canvas shapes or anything a token can't express. |
| `query.get-settings` | The resolved settings JSON. |
| `query.now-ms`, `query.local-time(format)` | The time, in Unix milliseconds or formatted with a strftime pattern. |
| `commands.run(id, args)` | Runs a host command. See below. |
| `files.read(mount, path)` | A whole file in the mount's scope. Relative paths resolve against the scope's folder. |
| `timers.start(ms)`, `timers.stop(id)` | An interval timer, every 50 ms or more. |
| `topics.subscribe(t)`, `topics.unsubscribe(t)` | Topic events for `overview`, `active-view` or `theme`. |
| `storage.get`, `storage.set`, `storage.remove` | Strings kept per plugin across restarts, in `plugin-data` next to `config.lua`. |
| `log.log(level, message)` | A log line. `error` messages also show in the plugin error toast. |

### Commands a plugin can run

`commands.run` takes the same ids users bind, with typed arguments instead of keys. Each command takes exactly one named argument. Power rejects missing, extra, duplicate or wrongly typed arguments.

| ID | Argument | Action |
| --- | --- | --- |
| `clipboard.copy` | `text: text` | Copies the text to the clipboard. |
| `dag.open-run` | `run: text` | Opens the DAG view for `run-overview.run`. |
| `box.focus` | `box: text` | Switches to the box with `box-overview.id`. |
| `preview.open` | `path: path` | Opens a preview of an absolute local file. |
| `artifact.open` | `uri: text` | Opens an artifact link in the preview pane. |

Each does what the user gets by picking the same thing in the copy picker, run picker, box picker or preview pane. Previews and artifacts open for the active tab. Every command except `clipboard.copy` closes the plugin's panel first.

## Settings

A manifest can name a Lua table and its defaults as a JSON object:

```rust
settings: Some(PluginSettings {
    key: "dashboard".into(),
    defaults_json: r#"{ "refresh_ms": 2000 }"#.into(),
}),
```

The defaults seed that table before `config.lua` runs, so a user can set one field and keep the rest:

```lua
dashboard.refresh_ms = 5000
```

Power passes the merged table to `configure` as JSON, and again after each reload. Return an error from `configure` to reject bad values. The message shows in the plugin's mounts. Two plugins can't share a table name: the second gets no settings.

## Limits

Plugins run on one worker thread, off the GUI thread, so a slow plugin never freezes the window.

| Limit | Value |
| --- | --- |
| Time per call | 100 ms |
| Fuel per call | 50 million units |
| Memory | 16 MiB per memory |
| Component file | 8 MiB |
| Components in the plugins folder | 8 |
| Nodes and styles per tree | 4,096 each |
| Tree depth | 64 |
| Text per tree | 2 MiB, 16,384 runs |
| Image bytes per tree | 4 MiB |
| Canvas | 4,096 shapes, 16,384 path steps |
| `files.read` | 16 MiB per file |
| Storage | 256 keys, 256-byte keys, 64 KiB values |
| Timers | 64 per plugin, at least 50 ms apart |

Power rejects a tree that breaks a limit or the tree's shape and shows the reason in the mount. A plugin that traps, runs out of time or fuel, or exceeds memory is disabled until the next reload, and each of its mounts shows the error. The rest of the desktop keeps working.

## Building with the SDK

The [`power-plugin`](../plugins/sdk/README.md) crate wraps the bindings and adds tree builders, theme constants and typed host calls. Make a `cdylib` crate:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
power-plugin = { git = "https://github.com/xentropic-dev/power-overwhelming", rev = "<commit>" }
```

Implement `power_plugin::Plugin` and export it:

```rust
use power_plugin::{Plugin, types::*, ui::{col, text, theme, Tree}};

struct Hello;
power_plugin::export!(Hello);

impl Plugin for Hello {
    fn manifest() -> Manifest { /* name, mounts, commands, capabilities */ }
    fn configure(_: String) -> Result<(), String> { Ok(()) }
    fn render(_: Context) -> Result<Tree, String> {
        Ok(col([text("Hello").foreground(theme::ACCENT)]).build())
    }
    fn on_event(_: Option<Context>, _: Event) -> Result<Vec<Effect>, String> { Ok(vec![]) }
}
```

Then build, componentize and validate:

```sh
cargo build --release --target wasm32-unknown-unknown
wasm-tools component new target/wasm32-unknown-unknown/release/hello.wasm -o hello.wasm
wasm-tools validate hello.wasm
```

The [counter example](../plugins/sdk/examples/counter.rs) shows a panel with mount-scoped keys, focus and a timer. The [text preview example](../plugins/sdk/examples/text_preview.rs) shows a preview that reads its target. The SDK README covers the builders and host helpers.

Without the SDK, generate bindings from `plugins/wit/ui.wit` and `plugins/wit/plugin.wit` together and target world `power:plugin/plugin@0.2.0`. Any language that builds a component for that world works.

## Installing plugins

Put `.wasm` components in the `plugins` folder next to `config.lua`, `~/.config/power-overwhelming/plugins/` by default. Press Ctrl+B then `r` to reload plugins and configuration. Power loads only regular `.wasm` files in that folder, in name order, and matches plugins by their manifest name, not their file name.

Load problems show in an error toast: a component that fails to compile, a manifest that breaks the naming rules, or two plugins that claim the same preview extension, the bottom bar or the same settings table. A command key that clashes with another binding is reported too.

### Overriding bundled plugins

Power embeds the dashboard (`dashboard`), Power-bar (`power-bar`) and Markdown preview (`markdown`). A plugin in your plugins folder with the same manifest name replaces the bundled one. A user plugin also wins a preview extension or the bottom bar from a bundled plugin. To go back, remove the file and reload.

## v1 compatibility

Bottom-bar components built for the v1 [`terminal-ui`](../plugins/wit/terminal-ui.wit) world keep working. Name the file `terminal-bottom.wasm` and put it next to `config.lua` or in the `plugins` folder. It takes precedence over the bundled Power-bar. Power converts its row into a v2 tree and keeps its copy menu. Other v1 components in the plugins folder are skipped.

The v1 panel world is gone. Port panels to a v2 `panel` mount, using the dashboard as a model.

Artifact notification plugins (`POWER_PLUGIN_DIR`) and status-field plugins (`status-plugins`) are separate interfaces and haven't changed. See the [README](../README.md#artifact-plugins).

## Bottom-bar overflow

Power's text priority rule only applies to sibling text in one row. A compound row like the bottom bar fits itself: the guest fits both segment groups together using the initial grid and cell size, and refits on `resized`. The width budget includes text, segment and row padding, the gap between groups, and all joins and end caps. Removing a segment frees its whole box. Rebuild the joins between the remaining neighbors, and omit the group gap when either group is empty.

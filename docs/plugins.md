# Plugins

Power loads Wasm components that add UI and commands. The current plugin interfaces are described in the [README](../README.md#plugin-commands): panel plugins ([panel.wit](../plugins/wit/panel.wit)) and the bottom bar ([terminal-ui.wit](../plugins/wit/terminal-ui.wit)).

## v2 plugin interface

The desktop loads v2 components next to the panel and bottom-bar plugins, and Ctrl+B then `r` reloads them all. Panel mounts, the bottom bar and preview mounts all work.

- `power:ui@0.2.0` describes the element tree a plugin returns. It includes boxes with flex layout, styled text with overflow and shrink priority, bars, images, canvas shapes, scroll areas and HTML. Colors are theme tokens such as `accent`, or RGB values. [ui.wit](../plugins/wit/ui.wit)
- `power:plugin@0.2.0` describes the plugin itself. A manifest declares where the plugin draws (panels, the bottom bar, or previews for given file extensions), the commands it adds to the keymap, the capabilities it needs and its config.lua settings. Power sends events (commands, clicks, focus, resizes, timers and data changes) and the plugin answers with effects such as "render again". [plugin.wit](../plugins/wit/plugin.wit)

A few rules are already settled:

- Plugins receive command IDs for keys you can rebind in config.lua.
- A preview can read its target's folder with `read-mount-files`. Power enforces containment at every open, including path-based images and each local HTML asset request. A path that fails to resolve is denied. Closing a preview or failing to retarget it revokes its scope.
- HTML is allowed in panels and previews. Only previews can load local assets.
- A plugin in your plugins folder replaces a bundled plugin with the same name.

### Mounts in the desktop

- **Panels.** A `panel` mount opens in the same overlay as the dashboard, when the plugin returns `open-mount`. The bundled [dashboard](../plugins/dashboard/README.md) is the reference panel plugin. Esc closes it (`keys.panel.close`), and so does the key that opened it. Tab and Shift+Tab move focus between focusable nodes (`keys.mount.focus_next` and `keys.mount.focus_previous`). When the panel's size changes, the plugin gets `resized`.
- **Bottom bar.** A v2 plugin that claims `terminal.bottom` draws the bar under the terminals in place of the v1 row. An existing v1 `terminal-bottom.wasm` next to `config.lua` or inside `plugins` takes precedence. Power adapts its row and preserves its copy menu.
- **Previews.** A `preview` mount draws a local file whose extension it claims in the preview pane, in place of "No plugin previews .ext files". The mount is open while its preview tab is shown, and the context's `target` is the file's path. See [Artifacts and previews](artifacts.md#plugin-previews).
- **Commands.** Box and tab commands appear in the command palette and the shortcut help. Mount commands appear in the help and only work while their panel or preview has focus. Rebind them in `config.lua` by id: `keys.box["counter.open"] = "g"` or `keys.mount["counter.next"] = { "j", "n" }`. A plugin's default key that clashes with another command is dropped.
- **Data.** Power reads the overview every 2 seconds while a mount of a plugin with `query-overview` is open, and sends `topic(overview)` when it changes. `active-view` follows the active tab and `theme` follows the color scheme.
- **Storage.** Each plugin's store is a JSON file in `plugin-data` next to `config.lua`, with up to 256 keys.

The runtime looks for `.wasm` components in the `plugins` folder beside `config.lua`. It matches plugins by their manifest name. A manifest's settings defaults seed its Lua table, so assigning an individual field keeps the other defaults. The plugin receives the resolved table as JSON.

V2 components run on a worker thread with memory, fuel and time limits. Power rejects invalid render trees. A component that traps or exceeds a runtime or tree limit is disabled until reload. The runtime reports the failure for its mounts.

### Rust guest SDK

Use [`power-plugin`](../plugins/sdk/README.md) to build a Rust guest for `wasm32-unknown-unknown`. Implement `power_plugin::Plugin` and call `power_plugin::export!(MyPlugin)`. The SDK includes tree builders, theme tokens and typed host calls. The [counter example](../plugins/sdk/examples/counter.rs) shows a panel with mount-scoped keys, focus and an interval timer. The [text preview example](../plugins/sdk/examples/text_preview.rs) shows a preview mount that reads its target. The [dashboard](../plugins/dashboard/README.md) is a complete panel with overview data, selection and host commands.

To generate bindings directly, pass `plugins/wit/ui.wit` and `plugins/wit/plugin.wit` together and select world `power:plugin/plugin@0.2.0`. The `plugins/wit` directory also contains earlier packages.

### Capabilities and host commands

The manifest must list the capability for each gated import. Every plugin can call `query.get-palette`, `query.get-settings`, `query.now-ms`, `query.local-time`, `topics.subscribe(theme)`, `topics.unsubscribe`, `timers.stop` and `log.log` without a capability.

`commands.run` requires `run-commands`. The following keymap IDs and argument schemas are stable in v2. Each takes exactly one named argument. The host rejects missing, extra, duplicate or incorrectly typed arguments.

| ID | Argument | Action |
| --- | --- | --- |
| `clipboard.copy` | `text: text` | Copies the supplied text to the clipboard. |
| `dag.open-run` | `run: text` | Opens the DAG for the ID in `run-overview.run`. |
| `box.focus` | `box: text` | Focuses the box identified by `box-overview.id`. |
| `preview.open` | `path: path` | Opens a preview for the absolute local file path. |
| `artifact.open` | `uri: text` | Opens an artifact link in the preview pane. |

Each ID does what a keymap command does when you pick the same thing yourself: the copy picker (`tab.paths`), the run picker (`box.runs`), the box picker (`box.pick`), the preview pane (`tab.preview`) and link opening (`tab.open_link`). Previews and artifacts open for the active tab. Running anything other than `clipboard.copy` closes the plugin's panel first.

The plugin's box- and tab-scoped commands receive `on-event` with no mount context, even if all mounts are closed. They can use `open-mount` or `close-mount` by ID. The host rejects `render`, `focus` and `scroll-into-view` effects for these events. A mount-scoped command receives its declared mount's context while that mount has focus.

The built-in `tab.paths` binding remains Ctrl+S then `y` by default and follows `keys.tab.paths` in config.lua. With a v2 owner for `terminal.bottom`, Power delivers `command("tab.paths")` to that owner with the bottom mount's context, regardless of focus. The guest handles it by returning `open-mount` for its copy panel and uses `clipboard.copy` with the selected path when the user confirms. The event needs no additional command declaration or key binding. Power opens the v1 status-actions picker when there is no v2 owner.

### How Power draws a tree

Power lays out a tree in terminal cells: one cell is the width of a character in the terminal font, and one line is its height. Sizes given in cells follow the font size.

- **Text that doesn't fit.** When a row is too narrow, Power shrinks its text nodes, including text in nested rows of automatic width. Text with the lowest `priority` shrinks first, and the latest of equal priority shrinks before earlier ones. Within one priority, `ellipsis-start` paths first drop folders down to `…/name`, then other text shrinks, then paths lose their file name. Text with `shrink` 0 never shrinks. Text shrunk to nothing is removed along with its gap. Text in a column is cut to the column's width. `wrap` text wraps instead of being cut.
- **Focus.** Focusable nodes take focus in document order. Power draws an accent ring around the focused node and sends `focus` when the user moves focus. A `focus` effect from the plugin moves focus without sending an event back. If the focused node is missing from a new tree, nothing has focus.
- **Clicks.** A click goes to the innermost node with an id under the pointer and focuses that node if it can take focus.
- **Scrolling.** Power keeps each scroll node's offset by id across renders, so give scroll nodes ids. Children of a scroll node keep their size along its axis. `scroll-into-view` scrolls every enclosing scroll node to show the node.
- **Images and HTML.** Power decodes an image once and reuses it while its bytes or path stay the same. An `html` node keeps its web view across renders. A changed document reloads in place, and a changed base folder opens a new view.

### Bottom-bar overflow

The guest fits both segment groups together using the initial grid and logical cell size. On `resized`, it refits the entire row and requests a render. The width budget includes text, segment and row padding, any gap between groups, and all joins and end caps. Removing a segment frees its entire box. The guest rebuilds joins between surviving neighbors and omits the group gap when either group is empty. The host's text priority rule only applies to sibling text nodes within a single row.

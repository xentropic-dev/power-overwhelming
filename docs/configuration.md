# Configuration

Power reads `${XDG_CONFIG_HOME:-~/.config}/power-overwhelming/config.lua` at startup. Press Ctrl+B then `r` to reload it along with the desktop plugins. If the file has a typo, an unknown key, a value out of range or a clash between key bindings, Power names the entry and keeps the settings it was already using.

Each table sets one area. Fields you leave out keep their defaults, so you can set a single field:

```lua
appearance.scheme = "Catppuccin Latte"
terminal.font_size = 14
keys.tab.next = { "n", "j" }
dashboard.refresh_ms = 5000
power_bar.separator = ""
```

| Table | What it sets | Details |
| --- | --- | --- |
| `appearance` | The color scheme. | [Color schemes](../README.md#color-schemes) |
| `terminal` | Font, cell size, padding, scrolling, clipboard and opacity. | [Terminal font](../README.md#terminal-font) |
| `keys` | Every key binding, by section and command id. | [Key bindings](../README.md#key-bindings) |
| `previews` | When published artifacts open and how many the link search lists. | [Key bindings](../README.md#key-bindings) |
| `dag` | Worker budget, stall detection and the finished-worker grace. | [DAG orchestration](../README.md#dag-orchestration) |
| `talk` | How long a quiet busy session waits before it counts as idle. | [Talk delivery](../README.md#talk-delivery-through-claude-code-hooks) |
| `power_bar` | The bottom bar's segments, colors and separator. | [Power-bar guide](power-bar.md) |
| `dashboard` | The dashboard's refresh interval. | [Dashboard](../README.md#dashboard) |
| `agents` | Agent profiles: launch commands and resume flags. | [Agent profiles](../README.md#agent-profiles) |

## Plugins

Folders next to `config.lua` hold plugins and their data:

- `plugins/`: desktop plugins (`.wasm` components). A plugin here replaces a bundled one with the same name. See [Writing plugins](plugins.md).
- `plugin-data/`: each plugin's small key-value store.
- `status-plugins/`: components that add `{custom.name}` fields to Power-bar.

A plugin can add its own table, such as `dashboard` or `power_bar`. Its defaults are filled in before `config.lua` runs. Plugin commands are rebound in `keys` by id:

```lua
keys.box["dashboard.open"] = "g"
keys.mount["dashboard.next"] = { "j", "n" }
```

`keys.box` and `keys.tab` hold commands that run after a prefix. `keys.mount` holds commands that work while a plugin's panel or preview has focus.

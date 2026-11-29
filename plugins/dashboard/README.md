# Dashboard

The dashboard is a v2 Rust WebAssembly component that ships with Power, built with the [guest SDK](../sdk/README.md). It is the reference panel plugin: it owns its layout, selection and actions, and Power only draws the element tree it returns.

It shows totals with CPU and RAM bars, one line per active or stalled DAG run, model usage limits, and one line per box. The [source](src/guest.rs) has the manifest, the event handling and the tree, and [lib.rs](src/lib.rs) has the text and selection helpers.

## Keys

| Command | Default | Scope | Action |
| --- | --- | --- | --- |
| `dashboard.open` | Ctrl+B then `o` | box | Open the dashboard. Press it again to close. |
| `dashboard.next` | `j`, Down | mount | Select the next run or box. |
| `dashboard.previous` | `k`, Up | mount | Select the previous run or box. |
| `dashboard.choose` | Enter | mount | Open the selected run in the DAG view, or focus the selected box. |
| `dashboard.refresh` | `r` | mount | Redraw from the latest overview. |

Esc closes the panel. That key belongs to Power (`keys.panel.close`), not the plugin, so it works the same in every plugin panel. Tab and Shift+Tab also move between rows, and clicking a row chooses it.

Rebind the box command with `keys.box["dashboard.open"]` and the others with `keys.mount`, for example `keys.mount["dashboard.next"] = { "j", "n" }`.

## How it works

- **Manifest.** One `panel` mount named `main`, the commands above, and the `query-overview`, `run-commands` and `timers` capabilities.
- **Data.** The dashboard reads `host::overview()` when it opens, on each timer tick, on each `overview` topic event and on `r`. Power fetches the overview from the daemon every 2 seconds while the panel is open and sends the topic when it changes. The timer runs at `refresh_ms`, so reset times and other values stay current between fetches.
- **Selection.** Runs and boxes form one list. The selected row is kept by id across refreshes. When it disappears, the row now at its position is selected. Selecting a row sends `focus` and `scroll-into-view` effects, and Tab focus updates the selection.
- **Actions.** Enter runs the host commands `dag.open-run` with the run id or `box.focus` with the box id. Power closes the panel before running them.
- **Lifecycle.** `opened` starts the timer and subscribes to `overview`. `closed` stops both.

## Settings

Set `dashboard` in `${XDG_CONFIG_HOME:-~/.config}/power-overwhelming/config.lua` and press Ctrl+B then `r` to reload. [Bundled defaults](defaults.json)

```lua
dashboard.refresh_ms = 5000   -- how often an open dashboard redraws, default 2000, at least 250
keys.box["dashboard.open"] = "g"
```

## Build the component

Run these commands from the repository root with the Rust toolchain and `wasm-tools` installed.

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked -p dashboard --release --target wasm32-unknown-unknown
wasm-tools component new target/wasm32-unknown-unknown/release/dashboard.wasm \
  -o plugins/dashboard/dashboard.wasm
wasm-tools validate plugins/dashboard/dashboard.wasm
```

The desktop embeds the built component in its v2 runtime. Regenerate it when changing the guest source, its defaults, the SDK or the WIT. `cargo test -p dashboard` runs the text and selection helpers natively, and `cargo test -p infrastructure --test dashboard_plugin` drives the built component through the runtime.

A `dashboard.wasm` with the manifest name `dashboard` in your `plugins` folder replaces the bundled one. To write your own panel plugin, start from this crate or the SDK's [counter example](../sdk/examples/counter.rs).

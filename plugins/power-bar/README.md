# Power-bar

Power-bar uses the [Rust guest SDK](../sdk) and the [v2 WIT contract](../wit/plugin.wit). It owns the templates and fitting for `terminal.bottom`, draws mirrored joins with retained canvas shapes, and opens a focusable copy panel on `tab.paths`. The panel runs the host's `clipboard.copy` command with the chosen full path. See the [Power-bar guide](../../docs/power-bar.md) for configuration and keys.

## Build the component

Run these commands from the repository root with the Rust toolchain and `wasm-tools` installed.

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked -p power-bar --release --target wasm32-unknown-unknown
wasm-tools component new target/wasm32-unknown-unknown/release/power_bar.wasm \
  -o plugins/power-bar/power-bar.wasm
wasm-tools validate plugins/power-bar/power-bar.wasm
```

The desktop embeds the component. Rebuild and commit it when changing the guest or its defaults.

## Build another bottom-bar plugin

The [minimal example](examples/minimal.rs) declares a terminal-bottom mount, queries the active view, and subscribes to view changes. Return a retained tree from `render` and `Effect::Render` when a change should redraw the mount. An empty root container hides the bar. For compound rows, fit the groups and reserve space for joins before returning the tree. A bottom mount receives the built-in `tab.paths` command and can open a panel with `Effect::OpenMount`.

Build the example with `cargo build --locked -p power-bar --example minimal --release --target wasm32-unknown-unknown`. Run `wasm-tools component new` on `target/wasm32-unknown-unknown/release/examples/minimal.wasm`. Place the resulting component in `${XDG_CONFIG_HOME:-~/.config}/power-overwhelming/plugins/` and reload with Ctrl+B then `r`.

The desktop also accepts existing [v1 components](../wit/terminal-ui.wit) named `terminal-bottom.wasm` next to `config.lua` or in the `plugins` folder. It adapts their rows to the retained renderer and keeps their declared copy choices available on Ctrl+S then `y`.

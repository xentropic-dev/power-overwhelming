# Power plugin SDK

`power-plugin` is the Rust guest SDK for the `power:plugin/plugin@0.2.0` world. Implement `power_plugin::Plugin` and call `power_plugin::export!(MyPlugin)` once in a `cdylib` crate. Use `power_plugin::types` for manifests, contexts, events and effects.

## Build the counter example

With Rust and [`wasm-tools`](https://github.com/bytecodealliance/wasm-tools) installed, run these commands from the repository root.

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked -p power-plugin --example counter --release --target wasm32-unknown-unknown
wasm-tools component new target/wasm32-unknown-unknown/release/examples/counter.wasm \
  -o target/counter.wasm
wasm-tools validate target/counter.wasm
```

Put `target/counter.wasm` in the `plugins` folder next to `config.lua` and reload with Ctrl+B then `r`. Open the panel with Ctrl+B then `g` or choose **Open counter** from the command palette. Use `j` or `k` to move, or use `h` and `l` or the arrow keys. Enter runs the selected action and Esc closes the panel. Rebind the panel keys in config.lua, for example `keys.mount["counter.next"] = "n"`. A timer updates the elapsed seconds while the panel is open.

The [text preview example](examples/text_preview.rs) previews `.txt` and `.log` files. Build it the same way with `--example text-preview`. Its output file is `text_preview.wasm`. Then publish a `.txt` file and open the link.

## Start a plugin crate

Add the SDK as a dependency from Git or from a local checkout at `plugins/sdk`. For a Git dependency, pin `rev` to the Power revision you are targeting.

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
power-plugin = { git = "https://github.com/xentropic-dev/power-overwhelming" }
```

Use [counter.rs](examples/counter.rs) as a starting point. Declare default bindings on commands in `Manifest::commands` and handle `Event::Command` by ID. A mount-scoped command names a mount from the same manifest and is active while that mount has focus. Build your crate with `cargo build --release --target wasm32-unknown-unknown`, then componentize and validate its `.wasm` as shown above.

### UI and host calls

Nest `col`, `row` and `scroll` around child builders from `power_plugin::ui`. Call `.build()` on the root to get the `Tree` returned by `render`. The builder assigns node indexes in document order and shares repeated styles. Give focusable nodes unique, stable IDs for focus effects and events. Give scroll nodes stable IDs to preserve their offsets across renders.

```rust
use power_plugin::ui::{Dimension, col, text, theme};

let tree = col([
    text("Counter").foreground(theme::ACCENT),
    text("Increment").id("increment").focusable(),
])
.gap(Dimension::Px(6.0))
.build();
```

Use `runs` for styled spans, or construct a `TextNode` and convert it to an `Element` to set overflow and shrink priority. Other leaf builders include `bar`, `image`, `canvas` and `html`. Color setters accept theme constants or `Color::Rgb(0xRRGGBB)`.

Use `power_plugin::host` for typed imports. For example, call `host::overview()` for structured overview data, `host::read_file(&ctx.mount, path)` for a scoped read, and `host::start_timer(1_000)` for an interval timer. `host::run_command` takes the command ID and a slice of named `host::Arg` values, such as `host::ArgValue::Text`. `host::storage` exposes `get`, `set` and `remove`. See the [v2 contract](../../docs/plugins.md) for capability and scope requirements.

Run the UI builder tests on your native target with `cargo test --locked -p power-plugin` from the repository root. Host imports require a running Wasm guest.

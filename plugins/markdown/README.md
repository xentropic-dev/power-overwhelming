# Markdown preview

Power bundles this v2 plugin for `.md` and `.markdown` files. It reads the file through the preview mount and renders it with pulldown-cmark using the active Power color scheme. It supports tables, task lists, footnotes, strikethrough, and heading anchors. Raw HTML appears as text. Fenced code blocks use a monospace font and horizontal scrolling.

Relative links and images resolve from the Markdown file's folder, within the preview mount's file scope. Press `r` in the focused preview pane to reload the file. See [Artifacts and previews](../../docs/artifacts.md) for publishing and preview keys.

## Build the component

Run these commands from the repository root with the Rust toolchain and `wasm-tools` installed.

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked -p power-markdown --release --target wasm32-unknown-unknown
wasm-tools component new target/wasm32-unknown-unknown/release/power_markdown.wasm \
  -o plugins/markdown/markdown.wasm
wasm-tools validate plugins/markdown/markdown.wasm
```

Rebuild and commit the component when changing the guest or its stylesheet.

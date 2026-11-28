# Plugins

Power loads Wasm components that add UI and commands. The current plugin interfaces are described in the [README](../README.md#plugin-commands): panel plugins ([panel.wit](../plugins/wit/panel.wit)) and the bottom bar ([terminal-ui.wit](../plugins/wit/terminal-ui.wit)).

## v2 contract (in progress)

A single plugin interface is on its way to replace the per-surface ones. Power doesn't load v2 plugins yet, and the interface may still change before it does.

- [ui.wit](../plugins/wit/ui.wit) (`power:ui@0.2.0`) describes the element tree a plugin returns: boxes with flex layout, styled text with overflow and shrink priority, bars, images, canvas shapes, scroll areas and HTML. Colors are theme tokens such as `accent`, or RGB values.
- [plugin.wit](../plugins/wit/plugin.wit) (`power:plugin@0.2.0`) describes the plugin itself. A manifest declares where the plugin draws (panels, the bottom bar, or previews for given file extensions), the commands it adds to the keymap, the capabilities it needs and its config.lua settings. Power sends events (commands, clicks, focus, resizes, timers and data changes) and the plugin answers with effects such as "render again". Host calls for data, commands, files, timers, storage and logs only work when the manifest lists the matching capability.

A few rules are already settled:

- Plugins never see key strings. Every key a plugin reacts to is a command you can rebind in config.lua.
- A preview can read only the previewed file's folder. Panels and the bottom bar read no files.
- HTML is allowed in panels and previews, not in the bottom bar.
- A plugin in your plugins folder replaces a bundled plugin with the same name.

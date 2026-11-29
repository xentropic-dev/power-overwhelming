# Artifacts and previews

An artifact is a file or a loopback server that an agent publishes with `power artifact publish`. Publishing returns a `pwr://artifact/…` link, and the preview pane opens it. The [README](../README.md#preview-an-artifact) covers the preview keys and settings.

## What the preview pane shows

| File | Viewer |
| --- | --- |
| PNG, JPEG, WebP | Built-in image viewer |
| MP4, WebM | Built-in video player |
| HTML | Built-in browser. Sibling assets load from the file's folder. |
| `http://localhost…` and other loopback URLs | Built-in browser |
| Markdown (`.md`, `.markdown`) | Bundled Markdown preview |
| Any other extension | The v2 plugin that claims the extension |

You can publish a local file with any extension. The daemon only records the file. It doesn't know about plugins. When you open the file, the desktop looks for a loaded v2 plugin with a `preview` mount for its extension. If no plugin claims it, the pane shows "No plugin previews .ext files". Extensions match in any case. A plugin in your plugins folder overrides a bundled plugin with the same name. If two plugins claim one extension, the first one to load keeps it, and Power reports the conflict.

## Markdown previews

The bundled [Markdown plugin](../plugins/markdown/README.md) follows the active color scheme and renders tables, task lists, footnotes, strikethrough, and heading anchors. It displays raw HTML as text. Relative links and images resolve from the Markdown file's folder.

Press `r` in the preview pane to read the file again after editing it. For example, publish this guide with `power artifact publish docs/artifacts.md` and open the resulting link. The image below loads from this guide's `screenshots` subfolder.

![A published website open in the Power preview pane](screenshots/website-preview.png)

## Plugin previews

The plugin draws its tree in the pane, and its preview mount is open while that preview tab is on screen. Switching tabs or boxes, closing the preview or reloading plugins closes the mount. Showing the tab again opens the mount again.

- The render context's `target` is the file's canonical path.
- With the `read-mount-files` capability, the plugin can read the target and other files in its folder, but nothing outside that folder. Image paths and the HTML node's local assets go through the same check each time Power loads them. Symlinks and `..` that lead out of the folder are denied.
- An `html` node with a `base-dir` in that folder serves relative links and images from it. Without a `base-dir`, the page loads only its own document.
- Closing the preview revokes the plugin's access to the folder, and its page stops serving.

The preview keys work on plugin previews. `j`/`k` scroll the plugin's HTML page, or its first scroll node if it has no page. `r` closes and reopens the mount, so the plugin reads the file again. `i` gives keys to the HTML page. Other keys go to the plugin's mount commands, which you can rebind with `keys.mount[...]` in `config.lua`.

To write a preview plugin, see the [plugin guide](plugins.md) and the SDK's [text preview example](../plugins/sdk/examples/text_preview.rs).

## Artifact notification plugins

The separate artifact host (`POWER_PLUGIN_DIR`) uses [artifact-plugin.wit](../infrastructure/wit/artifact-plugin.wit), now `power:plugins@0.2.0`. Version 0.2.0 adds the `file` target kind for local files that no built-in viewer handles. Components built against 0.1.0 still load. When they resolve a `file` artifact, they get an error instead of a kind they can't represent.

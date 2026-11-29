# Power-bar

Power-bar shows the main checkout, active worktree, and foreground agent. The task, model, and DAG progress appear when available. Press Ctrl+S then `y` to open the copy panel. Move with hjkl or the arrow keys, press Enter to copy the focused full path, or press Esc to close. Set `keys.tab.paths` to rebind the opener and `keys.mount["power-bar.copy"]` to rebind the choice.

Edit `power_bar` in `${XDG_CONFIG_HOME:-~/.config}/power-overwhelming/config.lua` and reload with Ctrl+B then `r`. The [bundled defaults](../plugins/power-bar/defaults.json) include the segment lists and agent colors.

```lua
power_bar.separator = ""
power_bar.left = {
  { icon = "▣", text = "{repo.path}", fg = "contrast", bg = "accent", bold = true },
  { icon = "", text = "{worktree.path}", bg = "raised" },
}
power_bar.agent_colors.Codex = "#62a0ea"
power_bar.right = {
  { text = "{dag.progress}", bg = "raised" },
  { text = "{agent.task}", bg = "surface" },
  { text = "{agent.model}", fg = "muted", bg = "surface" },
  { icon = "◷", text = "{time}", fg = "muted", bg = "raised" },
  { text = "{agent.type}", fg = "contrast", bg = "agent", bold = true },
}
```

Set `power_bar.enabled = false` to hide the bar or `power_bar.icons = false` to hide optional icons. The bar uses the terminal theme. Segment colors accept terminal names such as `bright-blue`, theme tokens such as `accent` and `contrast`, and hex RGB. The color `agent` uses `power_bar.agent_colors` for the active agent and falls back to the theme accent.

The default `` draws Powerline chevrons. Use `` for rounded joins or text such as `" │ "` for a plain separator. The joins mirror on the right. As space runs out, paths keep their tails and ordinary text trims at the end. Checkout names, worktree names, and agent types have higher priority.

Templates accept `{repo.name}`, `{repo.path}`, `{worktree.name}`, `{worktree.path}`, `{agent.type}`, `{agent.task}`, `{agent.model}`, `{dag.progress}`, `{time}`, `{theme.name}`, and `{custom.name}`. Double braces produce literal braces. A segment is omitted if one of its fields is unavailable. Displayed paths shorten the home directory to `~`, and the copy panel uses the original paths. Set `power_bar.clock.format` to a strftime format such as `"%H:%M:%S"`.

Set `power_bar.params.name = "value"` to supply `{custom.name}`. [Status fields plugins](../infrastructure/wit/status-bar.wit) can also supply values from the `status-plugins` folder next to `config.lua` or from `POWER_STATUS_PLUGIN_DIR`. They require the optional plugin host. Lua parameters take precedence.

Power-bar is a bundled [v2 plugin](../plugins/power-bar/README.md). A user plugin in the `plugins` directory can claim `terminal.bottom`. Existing v1 `terminal-bottom.wasm` files next to `config.lua` or in its `plugins` subdirectory still take precedence and retain their copy menu.

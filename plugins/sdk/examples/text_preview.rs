#![cfg(target_arch = "wasm32")]

//! A preview plugin that shows `.txt` and `.log` files as text in a scroll node. It reads
//! its target through `host::read_file`, which only reaches the target's folder.

use power_plugin::{
    Plugin, host,
    types::{Capability, Context, Effect, Event, Manifest, Mount, MountKind},
    ui::{Dimension, Edges, Length, Tree, col, scroll, text, theme},
};

const VIEW: &str = "view";

struct TextPreview;
power_plugin::export!(TextPreview);

impl Plugin for TextPreview {
    fn manifest() -> Manifest {
        Manifest {
            name: "text-preview".into(),
            version: "0.1.0".into(),
            mounts: vec![Mount {
                id: VIEW.into(),
                title: "Text".into(),
                kind: MountKind::Preview(vec!["txt".into(), "log".into()]),
            }],
            commands: Vec::new(),
            capabilities: vec![Capability::ReadMountFiles],
            settings: None,
        }
    }

    fn configure(_: String) -> Result<(), String> {
        Ok(())
    }

    fn render(context: Context) -> Result<Tree, String> {
        let target = context.target.ok_or("No file to preview")?;
        let bytes = host::read_file(&context.mount, &target)?;
        let body = String::from_utf8_lossy(&bytes);
        let lines = body.lines().map(|line| text(line.to_owned()));
        Ok(col([
            text(target.rsplit('/').next().unwrap_or_default().to_owned())
                .foreground(theme::ACCENT),
            scroll(lines).id("body").height(Length::Fill),
        ])
        .gap(Dimension::Px(6.0))
        .padding(Edges::all(Dimension::Px(8.0)))
        .build())
    }

    fn on_event(_: Option<Context>, event: Event) -> Result<Vec<Effect>, String> {
        Ok(match event {
            Event::Opened => vec![Effect::Render],
            _ => vec![],
        })
    }
}

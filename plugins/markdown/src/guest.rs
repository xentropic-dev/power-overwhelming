use power_plugin::{
    Plugin, host,
    types::{Capability, Context, Effect, Event, Manifest, Mount, MountKind, Topic},
    ui::{Length, Tree, html},
};
use std::path::Path;

struct Markdown;
power_plugin::export!(Markdown);

impl Plugin for Markdown {
    fn manifest() -> Manifest {
        Manifest {
            name: "markdown".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            mounts: vec![Mount {
                id: "view".into(),
                title: "Markdown".into(),
                kind: MountKind::Preview(vec!["md".into(), "markdown".into()]),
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
        let target = context.target.ok_or("No Markdown file to preview")?;
        let folder = Path::new(&target)
            .parent()
            .and_then(Path::to_str)
            .ok_or("No folder for the Markdown preview")?;
        let bytes = host::read_file(&context.mount, &target)?;
        let document = super::document(&String::from_utf8_lossy(&bytes), &host::palette());
        Ok(html(document, Some(folder.into()))
            .id("document")
            .focusable()
            .width(Length::Fill)
            .height(Length::Fill)
            .build())
    }

    fn on_event(_: Option<Context>, event: Event) -> Result<Vec<Effect>, String> {
        match event {
            Event::Opened => {
                host::subscribe(Topic::Theme)?;
                Ok(vec![Effect::Render])
            }
            Event::Topic(Topic::Theme) => Ok(vec![Effect::Render]),
            _ => Ok(Vec::new()),
        }
    }
}

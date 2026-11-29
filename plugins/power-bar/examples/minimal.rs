#![cfg(target_arch = "wasm32")]

use power_plugin::{Plugin, host, types::*, ui};

struct Example;
power_plugin::export!(Example);

impl Plugin for Example {
    fn manifest() -> Manifest {
        Manifest {
            name: "example-bar".into(),
            version: "0.1.0".into(),
            mounts: vec![Mount {
                id: "bottom".into(),
                title: "Example bar".into(),
                kind: MountKind::TerminalBottom,
            }],
            commands: vec![],
            capabilities: vec![Capability::QueryActiveView],
            settings: None,
        }
    }

    fn configure(_: String) -> Result<(), String> {
        Ok(())
    }

    fn render(_: Context) -> Result<ui::Tree, String> {
        let Some(view) = host::active_view()? else {
            return Ok(ui::row([]).build());
        };
        Ok(ui::runs([ui::Run {
            fg: Some(ui::Color::from("accent")),
            bold: true,
            ..ui::run(format!("Example plugin · {}", view.agent_type))
        }])
        .build())
    }

    fn on_event(_: Option<Context>, event: Event) -> Result<Vec<Effect>, String> {
        match event {
            Event::Opened => host::subscribe(Topic::ActiveView)?,
            Event::Topic(Topic::ActiveView) => return Ok(vec![Effect::Render]),
            _ => {}
        }
        Ok(vec![])
    }
}

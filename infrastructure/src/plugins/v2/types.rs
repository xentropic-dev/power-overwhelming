use super::bindings::power::plugin::types as wit;
use domain::{dag::RunStatus, overview::Overview, plugin as model};

impl From<wit::Manifest> for model::Manifest {
    fn from(manifest: wit::Manifest) -> Self {
        Self {
            name: manifest.name,
            version: manifest.version,
            mounts: manifest.mounts.into_iter().map(Into::into).collect(),
            commands: manifest.commands.into_iter().map(Into::into).collect(),
            capabilities: manifest.capabilities.into_iter().map(Into::into).collect(),
            settings: manifest.settings.map(|settings| model::PluginSettings {
                key: settings.key,
                defaults_json: settings.defaults_json,
            }),
        }
    }
}

impl From<wit::Mount> for model::Mount {
    fn from(mount: wit::Mount) -> Self {
        Self {
            id: mount.id,
            title: mount.title,
            kind: match mount.kind {
                wit::MountKind::Panel => model::MountKind::Panel,
                wit::MountKind::TerminalBottom => model::MountKind::TerminalBottom,
                wit::MountKind::Preview(extensions) => model::MountKind::Preview { extensions },
            },
        }
    }
}

impl From<wit::Command> for model::PluginCommand {
    fn from(command: wit::Command) -> Self {
        Self {
            id: command.id,
            title: command.title,
            description: command.description,
            scope: match command.scope {
                wit::CommandScope::Box => model::CommandScope::Box,
                wit::CommandScope::Tab => model::CommandScope::Tab,
                wit::CommandScope::Mount(id) => model::CommandScope::Mount(id),
            },
            default_keys: command.default_keys,
        }
    }
}

impl From<wit::Capability> for model::Capability {
    fn from(capability: wit::Capability) -> Self {
        match capability {
            wit::Capability::QueryOverview => Self::QueryOverview,
            wit::Capability::QueryActiveView => Self::QueryActiveView,
            wit::Capability::RunCommands => Self::RunCommands,
            wit::Capability::ReadMountFiles => Self::ReadMountFiles,
            wit::Capability::Timers => Self::Timers,
            wit::Capability::Storage => Self::Storage,
        }
    }
}

impl From<&model::Context> for wit::Context {
    fn from(context: &model::Context) -> Self {
        Self {
            mount: context.mount.clone(),
            size: wit::GridSize {
                cols: context.cols,
                rows: context.rows,
            },
            cell: wit::Size {
                width: context.cell.width,
                height: context.cell.height,
            },
            focused: context.focused.clone(),
            target: context.target.clone(),
        }
    }
}

impl From<&model::Event> for wit::Event {
    fn from(event: &model::Event) -> Self {
        match event {
            model::Event::Opened => Self::Opened,
            model::Event::Closed => Self::Closed,
            model::Event::Command(id) => Self::Command(id.clone()),
            model::Event::Click(id) => Self::Click(id.clone()),
            model::Event::Focus(id) => Self::Focus(id.clone()),
            model::Event::Resized => Self::Resized,
            model::Event::Timer(id) => Self::Timer(*id),
            model::Event::Topic(topic) => Self::Topic((*topic).into()),
        }
    }
}

impl From<wit::Effect> for model::Effect {
    fn from(effect: wit::Effect) -> Self {
        match effect {
            wit::Effect::Render => Self::Render,
            wit::Effect::OpenMount(id) => Self::OpenMount(id),
            wit::Effect::CloseMount(id) => Self::CloseMount(id),
            wit::Effect::Focus(id) => Self::Focus(id),
            wit::Effect::ScrollIntoView(id) => Self::ScrollIntoView(id),
        }
    }
}

impl From<model::Topic> for wit::Topic {
    fn from(topic: model::Topic) -> Self {
        match topic {
            model::Topic::Overview => Self::Overview,
            model::Topic::ActiveView => Self::ActiveView,
            model::Topic::Theme => Self::Theme,
        }
    }
}

impl From<wit::Topic> for model::Topic {
    fn from(topic: wit::Topic) -> Self {
        match topic {
            wit::Topic::Overview => Self::Overview,
            wit::Topic::ActiveView => Self::ActiveView,
            wit::Topic::Theme => Self::Theme,
        }
    }
}

impl From<wit::Arg> for model::CommandArg {
    fn from(arg: wit::Arg) -> Self {
        Self {
            name: arg.name,
            value: match arg.value {
                wit::ArgValue::Text(value) => model::ArgValue::Text(value),
                wit::ArgValue::Integer(value) => model::ArgValue::Integer(value),
                wit::ArgValue::Flag(value) => model::ArgValue::Flag(value),
                wit::ArgValue::Path(value) => model::ArgValue::Path(value),
            },
        }
    }
}

impl From<wit::LogLevel> for model::LogLevel {
    fn from(level: wit::LogLevel) -> Self {
        match level {
            wit::LogLevel::Debug => Self::Debug,
            wit::LogLevel::Info => Self::Info,
            wit::LogLevel::Warn => Self::Warn,
            wit::LogLevel::Error => Self::Error,
        }
    }
}

impl From<model::ActiveView> for wit::ActiveView {
    fn from(view: model::ActiveView) -> Self {
        Self {
            session: view.session,
            worktree_name: view.worktree_name,
            worktree_path: view.worktree_path,
            repository_path: view.repository_path,
            agent_type: view.agent_type,
            agent_task: view.agent_task,
            agent_model: view.agent_model,
            home: view.home,
            dag_progress: view.dag_progress,
        }
    }
}

impl From<model::Field> for wit::Field {
    fn from(field: model::Field) -> Self {
        Self {
            name: field.name,
            value: field.value,
        }
    }
}

impl From<model::Palette> for wit::Palette {
    fn from(palette: model::Palette) -> Self {
        Self {
            scheme: palette.scheme,
            foreground: palette.foreground,
            background: palette.background,
            cursor: palette.cursor,
            selection_background: palette.selection_background,
            selection_foreground: palette.selection_foreground,
            indexed: palette.indexed,
            accent: palette.accent,
            muted: palette.muted,
            surface: palette.surface,
            raised: palette.raised,
            contrast: palette.contrast,
            border: palette.border,
            link: palette.link,
            error: palette.error,
            dark: palette.dark,
        }
    }
}

impl From<Overview> for wit::Overview {
    fn from(overview: Overview) -> Self {
        let count = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
        Self {
            boxes: overview
                .boxes
                .into_iter()
                .map(|entry| wit::BoxOverview {
                    id: entry.id,
                    name: entry.name,
                    terminals: count(entry.terminals),
                    attached: count(entry.attached),
                    agents_working: count(entry.agents_working),
                    runs_active: count(entry.runs_active),
                })
                .collect(),
            runs: overview
                .runs
                .into_iter()
                .map(|run| wit::RunOverview {
                    run: run.run,
                    box_id: run.box_id,
                    title: run.title,
                    completed: count(run.completed),
                    total: count(run.total),
                    workers: count(run.workers),
                    eta_secs: run.eta_secs,
                    status: match run.status {
                        RunStatus::Active => wit::RunStatus::Active,
                        RunStatus::Completed => wit::RunStatus::Completed,
                        RunStatus::Stalled => wit::RunStatus::Stalled,
                        RunStatus::Archived => wit::RunStatus::Archived,
                    },
                    paused: run.paused,
                })
                .collect(),
            usage: overview
                .usage
                .into_iter()
                .map(|usage| wit::ModelUsage {
                    provider: usage.provider,
                    model: usage.model,
                    windows: usage
                        .windows
                        .into_iter()
                        .map(|window| wit::UsageWindow {
                            label: window.label,
                            used_percent: window.used_percent,
                            resets_at: window.resets_at,
                        })
                        .collect(),
                })
                .collect(),
            system: wit::SystemStats {
                cpu_percent: overview.system.cpu_percent,
                mem_used: overview.system.mem_used,
                mem_total: overview.system.mem_total,
            },
            totals: wit::Totals {
                agents_working: count(overview.totals.agents_working),
                terminals: count(overview.totals.terminals),
                attached: count(overview.totals.attached),
            },
            at: overview.at,
        }
    }
}

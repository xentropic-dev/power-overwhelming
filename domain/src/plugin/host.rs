//! Data that crosses the host imports: command requests, the active view, status fields,
//! the palette and log levels. The overview is `crate::overview::Overview`.

/// A typed argument value for a host command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArgValue {
    Text(String),
    Integer(i64),
    Flag(bool),
    /// An absolute file path.
    Path(String),
}

/// One named command argument.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandArg {
    pub name: String,
    pub value: ArgValue,
}

/// A plugin's request to run a keymap command, such as `dag.open-run` with `run`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandRequest {
    /// The plugin asking.
    pub plugin: String,
    pub id: String,
    pub args: Vec<CommandArg>,
}

impl CommandRequest {
    /// The argument named `name`, if given.
    pub fn arg(&self, name: &str) -> Option<&ArgValue> {
        self.args
            .iter()
            .find(|arg| arg.name == name)
            .map(|arg| &arg.value)
    }
}

/// The active tab and its agent.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActiveView {
    pub session: String,
    pub worktree_name: String,
    pub worktree_path: String,
    pub repository_path: Option<String>,
    pub agent_type: String,
    pub agent_task: Option<String>,
    pub agent_model: Option<String>,
    pub home: Option<String>,
    pub dag_progress: Option<String>,
}

/// A named status value, such as `custom.branch`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Field {
    pub name: String,
    pub value: String,
}

/// The active scheme's colors, packed `0xRRGGBB`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Palette {
    pub scheme: String,
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    /// Packed `0xRRGGBBAA`.
    pub selection_background: u32,
    pub selection_foreground: Option<u32>,
    pub indexed: Vec<u32>,
    pub accent: u32,
    pub muted: u32,
    pub surface: u32,
    pub raised: u32,
    /// Readable on `accent`.
    pub contrast: u32,
    pub border: u32,
    pub link: u32,
    pub error: u32,
    pub dark: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    /// Also shown to the user.
    Error,
}

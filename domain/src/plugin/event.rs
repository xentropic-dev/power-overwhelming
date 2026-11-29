//! What the host tells a plugin about a mount, and what the plugin asks back.

use super::tree::Size;

/// The mount being drawn or receiving an event.
#[derive(Clone, Debug, PartialEq)]
pub struct Context {
    /// The mount id from the manifest.
    pub mount: String,
    /// The mount's inner size in terminal cells.
    pub cols: u32,
    pub rows: u32,
    /// One terminal cell in logical pixels.
    pub cell: Size,
    /// The focused node's id, if a node in this mount has focus.
    pub focused: Option<String>,
    /// For a preview mount, the canonical absolute path of the previewed file.
    pub target: Option<String>,
}

/// Host data a plugin can watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Topic {
    Overview,
    ActiveView,
    Theme,
}

/// Something that happened to the plugin or one of its mounts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Opened,
    Closed,
    /// One of the plugin's commands ran, by id.
    Command(String),
    /// A node was clicked, by id.
    Click(String),
    /// Focus moved to a node, by id.
    Focus(String),
    Resized,
    /// A timer fired, by id.
    Timer(u32),
    Topic(Topic),
}

/// What the plugin asks the host to do after an event. A mountless command may only
/// return effects that name their own mount (`OpenMount` and `CloseMount`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Effect {
    /// Render the mount again.
    Render,
    /// Open one of the plugin's mounts, by id.
    OpenMount(String),
    /// Close one of the plugin's mounts, by id.
    CloseMount(String),
    /// Focus a node, by id.
    Focus(String),
    /// Scroll a node into view, by id.
    ScrollIntoView(String),
}

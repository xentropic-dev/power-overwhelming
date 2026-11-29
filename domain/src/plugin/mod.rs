//! The v2 plugin contract as pure data and rules. Mirrors `plugins/wit/ui.wit`
//! (`power:ui@0.2.0`) and `plugins/wit/plugin.wit` (`power:plugin@0.2.0`). Infrastructure
//! converts between the WIT bindings and these types; nothing here knows about Wasm.

pub mod bottom_bar;
mod capability;
mod event;
mod host;
mod manifest;
mod tree;

pub use capability::{FileScope, FileScopeError, HostCall};
pub use event::{Context, Effect, Event, Topic};
pub use host::{ActiveView, ArgValue, CommandArg, CommandRequest, Field, LogLevel, Palette};
pub use manifest::{
    Capability, CommandScope, Manifest, ManifestError, Mount, MountKind, PluginCommand,
    PluginSettings,
};
pub use tree::{
    Align, Axis, BarNode, CanvasNode, Color, Content, Dimension, Edges, HtmlNode, ImageFit,
    ImageNode, ImageSource, Length, Limits, Node, Overflow, PathOp, Point, Run, Shape, Size, Style,
    TextNode, ThemeToken, Tree, TreeError,
};

#[cfg(test)]
mod tests;

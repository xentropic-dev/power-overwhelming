//! The element tree a plugin renders (`power:ui/tree`), and its validation.

use super::manifest::MountKind;
use std::{error::Error, fmt};

/// A named color the host resolves against the active scheme.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ThemeToken {
    Foreground,
    Background,
    Accent,
    Surface,
    Raised,
    Muted,
    /// Text that stays readable on `Accent`.
    Contrast,
    Border,
    Link,
    Error,
    /// One of the 16 ANSI colors, 0 to 15 in terminal palette order.
    Ansi(u8),
}

const ANSI_NAMES: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];

impl ThemeToken {
    /// Parses a token name such as `accent`, `red` or `bright-blue`.
    pub fn parse(name: &str) -> Option<Self> {
        let token = match name {
            "foreground" => Self::Foreground,
            "background" => Self::Background,
            "accent" => Self::Accent,
            "surface" => Self::Surface,
            "raised" => Self::Raised,
            "muted" => Self::Muted,
            "contrast" => Self::Contrast,
            "border" => Self::Border,
            "link" => Self::Link,
            "error" => Self::Error,
            _ => {
                let (base, offset) = match name.strip_prefix("bright-") {
                    Some(base) => (base, 8),
                    None => (name, 0),
                };
                let index = ANSI_NAMES.iter().position(|ansi| *ansi == base)?;
                Self::Ansi(index as u8 + offset)
            }
        };
        Some(token)
    }

    /// The token's name, as `parse` accepts it.
    pub fn name(self) -> String {
        match self {
            Self::Foreground => "foreground".into(),
            Self::Background => "background".into(),
            Self::Accent => "accent".into(),
            Self::Surface => "surface".into(),
            Self::Raised => "raised".into(),
            Self::Muted => "muted".into(),
            Self::Contrast => "contrast".into(),
            Self::Border => "border".into(),
            Self::Link => "link".into(),
            Self::Error => "error".into(),
            Self::Ansi(index) => {
                let base = ANSI_NAMES[usize::from(index % 8)];
                if index >= 8 {
                    format!("bright-{base}")
                } else {
                    base.into()
                }
            }
        }
    }
}

/// A theme token or a packed `0xRRGGBB` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Token(ThemeToken),
    Rgb(u32),
}

/// A distance in terminal cells or logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dimension {
    Cells(f32),
    Px(f32),
}

impl Default for Dimension {
    fn default() -> Self {
        Self::Px(0.0)
    }
}

/// A node's size along one axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Length {
    Cells(f32),
    Px(f32),
    /// A share of the parent's inner size, from 0 to 100.
    Percent(f32),
    /// All of the parent's inner size.
    Fill,
    /// Sized by content.
    #[default]
    Auto,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Axis {
    #[default]
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    Stretch,
    Between,
}

/// What text does when it doesn't fit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Overflow {
    #[default]
    Clip,
    /// Keep the start, end with `…`.
    EllipsisEnd,
    /// Keep the end, start with `…`. For paths.
    EllipsisStart,
    /// Wrap onto more lines.
    Wrap,
}

/// Top, right, bottom and left distances.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: Dimension,
    pub right: Dimension,
    pub bottom: Dimension,
    pub left: Dimension,
}

/// Layout and decoration for one node. `Style::default()` is the style of nodes without one.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub axis: Axis,
    pub gap: Dimension,
    pub padding: Edges,
    pub width: Length,
    pub height: Length,
    pub min_width: Option<Length>,
    pub max_width: Option<Length>,
    pub min_height: Option<Length>,
    pub max_height: Option<Length>,
    pub grow: f32,
    /// 0 means the node never shrinks.
    pub shrink: f32,
    /// Cross-axis placement of children.
    pub align: Align,
    /// Main-axis placement of children.
    pub justify: Align,
    pub background: Option<Color>,
    /// Default text color for descendants.
    pub foreground: Option<Color>,
    pub border: Option<Color>,
    pub border_width: Dimension,
    pub radius: Dimension,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            axis: Axis::Row,
            gap: Dimension::default(),
            padding: Edges::default(),
            width: Length::Auto,
            height: Length::Auto,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            grow: 0.0,
            shrink: 1.0,
            align: Align::Start,
            justify: Align::Start,
            background: None,
            foreground: None,
            border: None,
            border_width: Dimension::default(),
            radius: Dimension::default(),
        }
    }
}

/// A span of text with one style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub text: String,
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextNode {
    pub runs: Vec<Run>,
    pub overflow: Overflow,
    /// Lower priority text shrinks first among sibling text nodes in the same row.
    /// The guest fits compound layouts, such as a bottom bar with joins, as a whole.
    pub priority: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarNode {
    /// From 0 to 1; the host clamps.
    pub ratio: f32,
    pub fill: Color,
    pub track: Color,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageSource {
    /// An absolute path inside the mount's file scope.
    Path(String),
    /// Encoded image data.
    Bytes(Vec<u8>),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ImageFit {
    #[default]
    Contain,
    Cover,
    Fill,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageNode {
    pub source: ImageSource,
    pub fit: ImageFit,
    pub alt: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

/// One step of a shape's outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathOp {
    MoveTo(Point),
    LineTo(Point),
    /// Control point, end point.
    QuadTo(Point, Point),
    /// Two control points, end point.
    CubicTo(Point, Point, Point),
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shape {
    pub ops: Vec<PathOp>,
    pub fill: Option<Color>,
    pub stroke: Option<Color>,
    pub stroke_width: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CanvasNode {
    /// When set, this box is stretched over the node; otherwise units are logical pixels.
    pub view_box: Option<Size>,
    pub shapes: Vec<Shape>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlNode {
    pub document: String,
    /// An absolute folder inside the mount's file scope.
    pub base_dir: Option<String>,
}

/// What a node is. Child lists hold indexes into `Tree::nodes`.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Container(Vec<u32>),
    Scroll(Vec<u32>),
    Text(TextNode),
    Bar(BarNode),
    Image(ImageNode),
    Canvas(CanvasNode),
    Html(HtmlNode),
}

impl Content {
    /// Child indexes of a container or scroll node; empty for leaves.
    pub fn children(&self) -> &[u32] {
        match self {
            Self::Container(children) | Self::Scroll(children) => children,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: Option<String>,
    /// An index into `Tree::styles`; none for `Style::default()`.
    pub style: Option<u32>,
    pub focusable: bool,
    pub content: Content,
}

impl Node {
    pub fn new(content: Content) -> Self {
        Self {
            id: None,
            style: None,
            focusable: false,
            content,
        }
    }
}

/// Nodes in a flat arena with index 0 as the root, and the styles they share.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub styles: Vec<Style>,
}

/// Per-render bounds on a tree. Over-limit trees are rejected, never truncated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    pub max_nodes: usize,
    pub max_styles: usize,
    /// The root is at depth 1.
    pub max_depth: usize,
    /// Run text, HTML documents, ids and alt text together.
    pub max_text_bytes: usize,
    /// Runs across all text nodes, including empty runs.
    pub max_text_runs: usize,
    /// Encoded bytes of every `ImageSource::Bytes` together.
    pub max_image_bytes: usize,
    /// Shapes across all canvases, including empty shapes.
    pub max_canvas_shapes: usize,
    /// Path operations across every canvas together.
    pub max_path_ops: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_nodes: 4096,
            max_styles: 4096,
            max_depth: 64,
            max_text_bytes: 2 * 1024 * 1024,
            max_text_runs: 16 * 1024,
            max_image_bytes: 4 * 1024 * 1024,
            max_canvas_shapes: 4096,
            max_path_ops: 16 * 1024,
        }
    }
}

/// Why a tree was rejected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TreeError {
    Empty,
    TooManyNodes {
        count: usize,
        max: usize,
    },
    TooManyStyles {
        count: usize,
        max: usize,
    },
    TooDeep {
        max: usize,
    },
    TooMuchText {
        bytes: usize,
        max: usize,
    },
    TooManyTextRuns {
        count: usize,
        max: usize,
    },
    TooManyImageBytes {
        bytes: usize,
        max: usize,
    },
    TooManyCanvasShapes {
        count: usize,
        max: usize,
    },
    TooManyPathOps {
        count: usize,
        max: usize,
    },
    /// A child index points past the end of the arena.
    ChildOutOfRange {
        parent: usize,
        child: u32,
    },
    /// The root is listed as a child, or a node has two parents. Either would allow a cycle.
    SharedChild {
        child: usize,
    },
    /// A node no container reaches from the root.
    Unreachable {
        node: usize,
    },
    StyleOutOfRange {
        node: usize,
        style: u32,
    },
    DuplicateId(String),
    EmptyId {
        node: usize,
    },
    /// A focusable node needs an id to report focus.
    FocusableWithoutId {
        node: usize,
    },
    /// `html` nodes appear only in panel and preview mounts.
    HtmlNotAllowed {
        node: usize,
    },
}

impl fmt::Display for TreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "The tree has no root node"),
            Self::TooManyNodes { count, max } => {
                write!(f, "The tree has {count} nodes, over the limit of {max}")
            }
            Self::TooManyStyles { count, max } => {
                write!(f, "The tree has {count} styles, over the limit of {max}")
            }
            Self::TooDeep { max } => write!(f, "The tree is nested deeper than {max} levels"),
            Self::TooMuchText { bytes, max } => {
                write!(
                    f,
                    "The tree has {bytes} bytes of text, over the limit of {max}"
                )
            }
            Self::TooManyTextRuns { count, max } => {
                write!(f, "The tree has {count} text runs, over the limit of {max}")
            }
            Self::TooManyImageBytes { bytes, max } => {
                write!(
                    f,
                    "The tree has {bytes} image bytes, over the limit of {max}"
                )
            }
            Self::TooManyCanvasShapes { count, max } => {
                write!(
                    f,
                    "The tree has {count} canvas shapes, over the limit of {max}"
                )
            }
            Self::TooManyPathOps { count, max } => write!(
                f,
                "The tree's canvases have {count} path steps, over the limit of {max}"
            ),
            Self::ChildOutOfRange { parent, child } => {
                write!(f, "Node {parent} lists child {child}, which doesn't exist")
            }
            Self::SharedChild { child } => write!(
                f,
                "Node {child} is the root or has more than one parent, so the nodes don't form a tree"
            ),
            Self::Unreachable { node } => write!(f, "Node {node} isn't reachable from the root"),
            Self::StyleOutOfRange { node, style } => {
                write!(f, "Node {node} uses style {style}, which doesn't exist")
            }
            Self::DuplicateId(id) => write!(f, "More than one node has the id `{id}`"),
            Self::EmptyId { node } => write!(f, "Node {node} has an empty id"),
            Self::FocusableWithoutId { node } => {
                write!(f, "Node {node} is focusable but has no id")
            }
            Self::HtmlNotAllowed { node } => write!(
                f,
                "Node {node} is html, which only panel and preview mounts can show"
            ),
        }
    }
}

impl Error for TreeError {}

impl Tree {
    pub fn root(&self) -> Option<&Node> {
        self.nodes.first()
    }

    /// The style of `node`, or the default when it has none. Call only on validated trees.
    pub fn style(&self, node: &Node) -> &Style {
        static DEFAULT: std::sync::OnceLock<Style> = std::sync::OnceLock::new();
        node.style
            .and_then(|index| self.styles.get(index as usize))
            .unwrap_or_else(|| DEFAULT.get_or_init(Style::default))
    }

    /// Checks that the nodes form one tree rooted at index 0 within `limits`, that ids are
    /// unique, and that `mount` can show every node kind used.
    pub fn validate(&self, limits: &Limits, mount: &MountKind) -> Result<(), TreeError> {
        let count = self.nodes.len();
        if count == 0 {
            return Err(TreeError::Empty);
        }
        if count > limits.max_nodes {
            return Err(TreeError::TooManyNodes {
                count,
                max: limits.max_nodes,
            });
        }
        if self.styles.len() > limits.max_styles {
            return Err(TreeError::TooManyStyles {
                count: self.styles.len(),
                max: limits.max_styles,
            });
        }
        self.check_structure(limits)?;

        let mut ids = std::collections::HashSet::new();
        let (mut text, mut image, mut ops) = (0usize, 0usize, 0usize);
        let (mut runs, mut shapes) = (0usize, 0usize);
        for (index, node) in self.nodes.iter().enumerate() {
            if let Some(style) = node.style
                && style as usize >= self.styles.len()
            {
                return Err(TreeError::StyleOutOfRange { node: index, style });
            }
            match &node.id {
                Some(id) if id.is_empty() => return Err(TreeError::EmptyId { node: index }),
                Some(id) => {
                    text += id.len();
                    if !ids.insert(id.as_str()) {
                        return Err(TreeError::DuplicateId(id.clone()));
                    }
                }
                None if node.focusable => {
                    return Err(TreeError::FocusableWithoutId { node: index });
                }
                None => {}
            }
            match &node.content {
                Content::Text(node) => {
                    runs += node.runs.len();
                    if runs > limits.max_text_runs {
                        return Err(TreeError::TooManyTextRuns {
                            count: runs,
                            max: limits.max_text_runs,
                        });
                    }
                    text += node.runs.iter().map(|run| run.text.len()).sum::<usize>();
                }
                Content::Image(node) => {
                    text += node.alt.len();
                    match &node.source {
                        ImageSource::Bytes(bytes) => image += bytes.len(),
                        ImageSource::Path(path) => text += path.len(),
                    }
                }
                Content::Canvas(node) => {
                    shapes += node.shapes.len();
                    if shapes > limits.max_canvas_shapes {
                        return Err(TreeError::TooManyCanvasShapes {
                            count: shapes,
                            max: limits.max_canvas_shapes,
                        });
                    }
                    ops += node
                        .shapes
                        .iter()
                        .map(|shape| shape.ops.len())
                        .sum::<usize>()
                }
                Content::Html(html) => {
                    if !mount.allows_html() {
                        return Err(TreeError::HtmlNotAllowed { node: index });
                    }
                    text += html.document.len() + html.base_dir.as_ref().map_or(0, String::len);
                }
                Content::Container(_) | Content::Scroll(_) | Content::Bar(_) => {}
            }
        }
        if text > limits.max_text_bytes {
            return Err(TreeError::TooMuchText {
                bytes: text,
                max: limits.max_text_bytes,
            });
        }
        if image > limits.max_image_bytes {
            return Err(TreeError::TooManyImageBytes {
                bytes: image,
                max: limits.max_image_bytes,
            });
        }
        if ops > limits.max_path_ops {
            return Err(TreeError::TooManyPathOps {
                count: ops,
                max: limits.max_path_ops,
            });
        }
        Ok(())
    }

    /// Every node except the root has exactly one parent, every child index is in range,
    /// and every node is reachable from the root within the depth limit. Together these
    /// rule out cycles.
    fn check_structure(&self, limits: &Limits) -> Result<(), TreeError> {
        let count = self.nodes.len();
        let mut has_parent = vec![false; count];
        for (parent, node) in self.nodes.iter().enumerate() {
            for &child in node.content.children() {
                let index = child as usize;
                if index >= count {
                    return Err(TreeError::ChildOutOfRange { parent, child });
                }
                if index == 0 || has_parent[index] {
                    return Err(TreeError::SharedChild { child: index });
                }
                has_parent[index] = true;
            }
        }
        // With one parent each and the root parentless, a walk from the root visits each
        // reachable node once, so it terminates.
        let mut reached = vec![false; count];
        let mut stack = vec![(0usize, 1usize)];
        while let Some((index, depth)) = stack.pop() {
            if depth > limits.max_depth {
                return Err(TreeError::TooDeep {
                    max: limits.max_depth,
                });
            }
            reached[index] = true;
            stack.extend(
                self.nodes[index]
                    .content
                    .children()
                    .iter()
                    .map(|&child| (child as usize, depth + 1)),
            );
        }
        match reached.iter().position(|reached| !reached) {
            Some(node) => Err(TreeError::Unreachable { node }),
            None => Ok(()),
        }
    }

    /// Local paths the tree asks the host to load: image paths and html base folders.
    /// Each must lie inside the mount's file scope.
    pub fn local_paths(&self) -> impl Iterator<Item = &str> {
        self.nodes.iter().filter_map(|node| match &node.content {
            Content::Image(ImageNode {
                source: ImageSource::Path(path),
                ..
            }) => Some(path.as_str()),
            Content::Html(HtmlNode {
                base_dir: Some(dir),
                ..
            }) => Some(dir.as_str()),
            _ => None,
        })
    }

    /// The ids of focusable nodes in document order, which is the host's focus order.
    /// On a raw tree, each reachable node is visited at most once.
    pub fn focus_order(&self) -> Vec<&str> {
        let mut order = Vec::new();
        let mut visited = vec![false; self.nodes.len()];
        let mut stack = vec![0usize];
        while let Some(index) = stack.pop() {
            let Some(node) = self.nodes.get(index) else {
                continue;
            };
            if std::mem::replace(&mut visited[index], true) {
                continue;
            }
            if node.focusable
                && let Some(id) = &node.id
            {
                order.push(id.as_str());
            }
            stack.extend(
                node.content
                    .children()
                    .iter()
                    .rev()
                    .map(|&child| child as usize),
            );
        }
        order
    }
}

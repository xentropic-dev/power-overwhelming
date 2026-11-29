//! Build a retained UI from nested elements. [`Element::build`] assigns arena indexes.

pub use crate::bindings::power::ui::tree::*;

/// Theme color names accepted by color setters and [`Color::from`].
pub mod theme {
    pub const FOREGROUND: &str = "foreground";
    pub const BACKGROUND: &str = "background";
    pub const ACCENT: &str = "accent";
    pub const SURFACE: &str = "surface";
    pub const RAISED: &str = "raised";
    pub const MUTED: &str = "muted";
    pub const CONTRAST: &str = "contrast";
    pub const BORDER: &str = "border";
    pub const LINK: &str = "link";
    pub const ERROR: &str = "error";

    pub const BLACK: &str = "black";
    pub const RED: &str = "red";
    pub const GREEN: &str = "green";
    pub const YELLOW: &str = "yellow";
    pub const BLUE: &str = "blue";
    pub const MAGENTA: &str = "magenta";
    pub const CYAN: &str = "cyan";
    pub const WHITE: &str = "white";
    pub const BRIGHT_BLACK: &str = "bright-black";
    pub const BRIGHT_RED: &str = "bright-red";
    pub const BRIGHT_GREEN: &str = "bright-green";
    pub const BRIGHT_YELLOW: &str = "bright-yellow";
    pub const BRIGHT_BLUE: &str = "bright-blue";
    pub const BRIGHT_MAGENTA: &str = "bright-magenta";
    pub const BRIGHT_CYAN: &str = "bright-cyan";
    pub const BRIGHT_WHITE: &str = "bright-white";
}

impl From<&str> for Color {
    fn from(token: &str) -> Self {
        Self::Token(token.into())
    }
}

impl Edges {
    /// Use the same padding on all four sides.
    pub const fn all(value: Dimension) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }
}

const ZERO: Dimension = Dimension::Px(0.0);
const DEFAULT_STYLE: Style = Style {
    axis: Axis::Row,
    gap: ZERO,
    padding: Edges::all(ZERO),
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
    border_width: ZERO,
    radius: ZERO,
};

impl Default for Style {
    fn default() -> Self {
        DEFAULT_STYLE
    }
}

/// A node and its children, with no arena indexes to track.
pub struct Element {
    id: Option<String>,
    focusable: bool,
    style: Style,
    content: ElementContent,
}

enum ElementContent {
    Container(Vec<Element>),
    Scroll(Vec<Element>),
    Leaf(Content),
}

impl Element {
    fn new(content: ElementContent) -> Self {
        Self {
            id: None,
            focusable: false,
            style: Style::default(),
            content,
        }
    }

    fn leaf(content: Content) -> Self {
        Self::new(ElementContent::Leaf(content))
    }

    /// Assign a stable, nonempty id unique within the tree.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Include this node in keyboard focus order. Also set an [`id`](Self::id).
    pub fn focusable(mut self) -> Self {
        self.focusable = true;
        self
    }

    /// Replace the entire style, including the axis chosen by the constructor.
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    pub fn axis(mut self, axis: Axis) -> Self {
        self.style.axis = axis;
        self
    }

    pub fn gap(mut self, gap: Dimension) -> Self {
        self.style.gap = gap;
        self
    }

    pub fn padding(mut self, padding: Edges) -> Self {
        self.style.padding = padding;
        self
    }

    pub fn width(mut self, width: Length) -> Self {
        self.style.width = width;
        self
    }

    pub fn height(mut self, height: Length) -> Self {
        self.style.height = height;
        self
    }

    pub fn min_width(mut self, width: Length) -> Self {
        self.style.min_width = Some(width);
        self
    }

    pub fn max_width(mut self, width: Length) -> Self {
        self.style.max_width = Some(width);
        self
    }

    pub fn min_height(mut self, height: Length) -> Self {
        self.style.min_height = Some(height);
        self
    }

    pub fn max_height(mut self, height: Length) -> Self {
        self.style.max_height = Some(height);
        self
    }

    pub fn grow(mut self, grow: f32) -> Self {
        self.style.grow = grow;
        self
    }

    pub fn shrink(mut self, shrink: f32) -> Self {
        self.style.shrink = shrink;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.style.align = align;
        self
    }

    pub fn justify(mut self, justify: Align) -> Self {
        self.style.justify = justify;
        self
    }

    pub fn background(mut self, color: impl Into<Color>) -> Self {
        self.style.background = Some(color.into());
        self
    }

    pub fn foreground(mut self, color: impl Into<Color>) -> Self {
        self.style.foreground = Some(color.into());
        self
    }

    pub fn border(mut self, color: impl Into<Color>, width: Dimension) -> Self {
        self.style.border = Some(color.into());
        self.style.border_width = width;
        self
    }

    pub fn radius(mut self, radius: Dimension) -> Self {
        self.style.radius = radius;
        self
    }

    /// Flatten in document order, with the root at index 0 and equal styles shared.
    /// The host checks ids, mount restrictions and render limits.
    pub fn build(self) -> Tree {
        let mut tree = Tree {
            nodes: Vec::new(),
            styles: Vec::new(),
        };
        self.append(&mut tree);
        tree
    }

    fn append(self, tree: &mut Tree) -> u32 {
        let index = tree.nodes.len();
        let style = if self.style == DEFAULT_STYLE {
            None
        } else if let Some(index) = tree.styles.iter().position(|style| style == &self.style) {
            Some(index as u32)
        } else {
            let index = tree.styles.len();
            tree.styles.push(self.style);
            Some(index as u32)
        };

        // Reserve the parent index before visiting children, keeping siblings in input order.
        tree.nodes.push(Node {
            id: self.id,
            style,
            focusable: self.focusable,
            content: Content::Container(Vec::new()),
        });
        let append_children = |children: Vec<Element>, tree: &mut Tree| {
            children
                .into_iter()
                .map(|child| child.append(tree))
                .collect()
        };
        tree.nodes[index].content = match self.content {
            ElementContent::Container(children) => {
                Content::Container(append_children(children, tree))
            }
            ElementContent::Scroll(children) => Content::Scroll(append_children(children, tree)),
            ElementContent::Leaf(content) => content,
        };
        index as u32
    }
}

/// A vertical flex container.
pub fn col(children: impl IntoIterator<Item = Element>) -> Element {
    Element::new(ElementContent::Container(children.into_iter().collect())).axis(Axis::Column)
}

/// A horizontal flex container.
pub fn row(children: impl IntoIterator<Item = Element>) -> Element {
    Element::new(ElementContent::Container(children.into_iter().collect()))
}

/// A vertical scroll container. Give it a stable id to preserve its offset.
pub fn scroll(children: impl IntoIterator<Item = Element>) -> Element {
    Element::new(ElementContent::Scroll(children.into_iter().collect())).axis(Axis::Column)
}

/// An unstyled text run, suitable for use with struct update syntax.
pub fn run(text: impl Into<String>) -> Run {
    Run {
        text: text.into(),
        fg: None,
        bg: None,
        bold: false,
        italic: false,
        underline: false,
        strikethrough: false,
    }
}

/// A plain text node.
pub fn text(value: impl Into<String>) -> Element {
    runs([run(value)])
}

/// A styled text node with clipping and priority 0. Convert a [`TextNode`] into an
/// [`Element`] to set overflow or priority explicitly.
pub fn runs(runs: impl IntoIterator<Item = Run>) -> Element {
    TextNode {
        runs: runs.into_iter().collect(),
        overflow: Overflow::Clip,
        priority: 0,
    }
    .into()
}

impl From<TextNode> for Element {
    fn from(text: TextNode) -> Self {
        Self::leaf(Content::Text(text))
    }
}

/// A horizontal meter with a ratio from 0 to 1.
pub fn bar(ratio: f32, fill: impl Into<Color>, track: impl Into<Color>) -> Element {
    Element::leaf(Content::Bar(BarNode {
        ratio,
        fill: fill.into(),
        track: track.into(),
    }))
}

/// An encoded image or a path within the mount's file scope.
pub fn image(source: ImageSource, fit: ImageFit, alt: impl Into<String>) -> Element {
    Element::leaf(Content::Image(ImageNode {
        source,
        fit,
        alt: alt.into(),
    }))
}

/// Custom shapes in logical pixels, or scaled to the node's size with a view box.
pub fn canvas(shapes: impl IntoIterator<Item = Shape>, view_box: Option<Size>) -> Element {
    Element::leaf(Content::Canvas(CanvasNode {
        view_box,
        shapes: shapes.into_iter().collect(),
    }))
}

/// An HTML document for a panel or preview. A base directory requires a preview file scope.
pub fn html(document: impl Into<String>, base_dir: Option<String>) -> Element {
    Element::leaf(Content::Html(HtmlNode {
        document: document.into(),
        base_dir,
    }))
}

#[cfg(test)]
mod tests;

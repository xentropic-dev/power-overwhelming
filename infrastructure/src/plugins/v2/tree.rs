use super::bindings::power::ui::tree as wit;
use anyhow::{Result, anyhow};
use domain::plugin as ui;

pub(super) fn convert(tree: wit::Tree) -> Result<ui::Tree> {
    Ok(ui::Tree {
        nodes: tree.nodes.into_iter().map(node).collect::<Result<_>>()?,
        styles: tree.styles.into_iter().map(style).collect::<Result<_>>()?,
    })
}

fn node(node: wit::Node) -> Result<ui::Node> {
    let content = match node.content {
        wit::Content::Container(children) => ui::Content::Container(children),
        wit::Content::Scroll(children) => ui::Content::Scroll(children),
        wit::Content::Text(text) => ui::Content::Text(ui::TextNode {
            runs: text.runs.into_iter().map(run).collect::<Result<_>>()?,
            overflow: text.overflow.into(),
            priority: text.priority,
        }),
        wit::Content::Bar(bar) => ui::Content::Bar(ui::BarNode {
            ratio: bar.ratio.clamp(0.0, 1.0),
            fill: color(bar.fill)?,
            track: color(bar.track)?,
        }),
        wit::Content::Image(image) => ui::Content::Image(ui::ImageNode {
            source: match image.source {
                wit::ImageSource::Path(path) => ui::ImageSource::Path(path),
                wit::ImageSource::Bytes(bytes) => ui::ImageSource::Bytes(bytes),
            },
            fit: image.fit.into(),
            alt: image.alt,
        }),
        wit::Content::Canvas(canvas) => ui::Content::Canvas(ui::CanvasNode {
            view_box: canvas.view_box.map(|size| ui::Size {
                width: size.width,
                height: size.height,
            }),
            shapes: canvas
                .shapes
                .into_iter()
                .map(shape)
                .collect::<Result<_>>()?,
        }),
        wit::Content::Html(html) => ui::Content::Html(ui::HtmlNode {
            document: html.document,
            base_dir: html.base_dir,
        }),
    };
    Ok(ui::Node {
        id: node.id,
        style: node.style,
        focusable: node.focusable,
        content,
    })
}

fn style(style: wit::Style) -> Result<ui::Style> {
    Ok(ui::Style {
        axis: style.axis.into(),
        gap: style.gap.into(),
        padding: ui::Edges {
            top: style.padding.top.into(),
            right: style.padding.right.into(),
            bottom: style.padding.bottom.into(),
            left: style.padding.left.into(),
        },
        width: style.width.into(),
        height: style.height.into(),
        min_width: style.min_width.map(Into::into),
        max_width: style.max_width.map(Into::into),
        min_height: style.min_height.map(Into::into),
        max_height: style.max_height.map(Into::into),
        grow: style.grow,
        shrink: style.shrink,
        align: style.align.into(),
        justify: style.justify.into(),
        background: style.background.map(color).transpose()?,
        foreground: style.foreground.map(color).transpose()?,
        border: style.border.map(color).transpose()?,
        border_width: style.border_width.into(),
        radius: style.radius.into(),
    })
}

fn run(run: wit::Run) -> Result<ui::Run> {
    Ok(ui::Run {
        text: run.text,
        fg: run.fg.map(color).transpose()?,
        bg: run.bg.map(color).transpose()?,
        bold: run.bold,
        italic: run.italic,
        underline: run.underline,
        strikethrough: run.strikethrough,
    })
}

fn shape(shape: wit::Shape) -> Result<ui::Shape> {
    Ok(ui::Shape {
        ops: shape.ops.into_iter().map(path_op).collect(),
        fill: shape.fill.map(color).transpose()?,
        stroke: shape.stroke.map(color).transpose()?,
        stroke_width: shape.stroke_width,
    })
}

fn path_op(op: wit::PathOp) -> ui::PathOp {
    let point = |p: wit::Point| ui::Point { x: p.x, y: p.y };
    match op {
        wit::PathOp::MoveTo(p) => ui::PathOp::MoveTo(point(p)),
        wit::PathOp::LineTo(p) => ui::PathOp::LineTo(point(p)),
        wit::PathOp::QuadTo((control, end)) => ui::PathOp::QuadTo(point(control), point(end)),
        wit::PathOp::CubicTo((first, second, end)) => {
            ui::PathOp::CubicTo(point(first), point(second), point(end))
        }
        wit::PathOp::Close => ui::PathOp::Close,
    }
}

fn color(color: wit::Color) -> Result<ui::Color> {
    match color {
        wit::Color::Token(name) => ui::ThemeToken::parse(&name)
            .map(ui::Color::Token)
            .ok_or_else(|| anyhow!("Unknown theme color {name:?}")),
        wit::Color::Rgb(rgb) => Ok(ui::Color::Rgb(rgb & 0x00ff_ffff)),
    }
}

impl From<wit::Dimension> for ui::Dimension {
    fn from(value: wit::Dimension) -> Self {
        match value {
            wit::Dimension::Cells(value) => Self::Cells(value),
            wit::Dimension::Px(value) => Self::Px(value),
        }
    }
}

impl From<wit::Length> for ui::Length {
    fn from(value: wit::Length) -> Self {
        match value {
            wit::Length::Cells(value) => Self::Cells(value),
            wit::Length::Px(value) => Self::Px(value),
            wit::Length::Percent(value) => Self::Percent(value),
            wit::Length::Fill => Self::Fill,
            wit::Length::Auto => Self::Auto,
        }
    }
}

impl From<wit::Axis> for ui::Axis {
    fn from(value: wit::Axis) -> Self {
        match value {
            wit::Axis::Row => Self::Row,
            wit::Axis::Column => Self::Column,
        }
    }
}

impl From<wit::Align> for ui::Align {
    fn from(value: wit::Align) -> Self {
        match value {
            wit::Align::Start => Self::Start,
            wit::Align::Center => Self::Center,
            wit::Align::End => Self::End,
            wit::Align::Stretch => Self::Stretch,
            wit::Align::Between => Self::Between,
        }
    }
}

impl From<wit::Overflow> for ui::Overflow {
    fn from(value: wit::Overflow) -> Self {
        match value {
            wit::Overflow::Clip => Self::Clip,
            wit::Overflow::EllipsisEnd => Self::EllipsisEnd,
            wit::Overflow::EllipsisStart => Self::EllipsisStart,
            wit::Overflow::Wrap => Self::Wrap,
        }
    }
}

impl From<wit::ImageFit> for ui::ImageFit {
    fn from(value: wit::ImageFit) -> Self {
        match value {
            wit::ImageFit::Contain => Self::Contain,
            wit::ImageFit::Cover => Self::Cover,
            wit::ImageFit::Fill => Self::Fill,
        }
    }
}

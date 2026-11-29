use domain::plugin as model;
use power_plugin::ui;

fn color(color: model::Color) -> ui::Color {
    match color {
        model::Color::Rgb(rgb) => ui::Color::Rgb(rgb),
        model::Color::Token(token) => ui::Color::Token(token.name()),
    }
}

fn dimension(value: model::Dimension) -> ui::Dimension {
    match value {
        model::Dimension::Px(px) => ui::Dimension::Px(px),
        model::Dimension::Cells(cells) => ui::Dimension::Cells(cells),
    }
}

fn length(value: model::Length) -> ui::Length {
    match value {
        model::Length::Px(px) => ui::Length::Px(px),
        model::Length::Cells(cells) => ui::Length::Cells(cells),
        model::Length::Percent(value) => ui::Length::Percent(value),
        model::Length::Fill => ui::Length::Fill,
        model::Length::Auto => ui::Length::Auto,
    }
}

fn align(value: model::Align) -> ui::Align {
    match value {
        model::Align::Start => ui::Align::Start,
        model::Align::Center => ui::Align::Center,
        model::Align::End => ui::Align::End,
        model::Align::Stretch => ui::Align::Stretch,
        model::Align::Between => ui::Align::Between,
    }
}

fn shape(shape: &model::Shape) -> ui::Shape {
    let point = |p: model::Point| ui::Point { x: p.x, y: p.y };
    ui::Shape {
        ops: shape
            .ops
            .iter()
            .map(|op| match *op {
                model::PathOp::MoveTo(p) => ui::PathOp::MoveTo(point(p)),
                model::PathOp::LineTo(p) => ui::PathOp::LineTo(point(p)),
                model::PathOp::QuadTo(c, p) => ui::PathOp::QuadTo((point(c), point(p))),
                model::PathOp::CubicTo(a, b, p) => {
                    ui::PathOp::CubicTo((point(a), point(b), point(p)))
                }
                model::PathOp::Close => ui::PathOp::Close,
            })
            .collect(),
        fill: shape.fill.map(color),
        stroke: shape.stroke.map(color),
        stroke_width: shape.stroke_width,
    }
}

/// Export the shared bar layout with the SDK's tree builders.
pub(super) fn element(tree: &model::Tree, index: u32) -> ui::Element {
    let node = &tree.nodes[index as usize];
    let style = tree.style(node);
    let element = match &node.content {
        model::Content::Container(children) => {
            ui::row(children.iter().map(|&child| element(tree, child)))
        }
        model::Content::Text(text) => ui::runs(text.runs.iter().map(|run| ui::Run {
            fg: run.fg.map(color),
            bold: run.bold,
            italic: run.italic,
            ..ui::run(run.text.clone())
        })),
        model::Content::Canvas(canvas) => ui::canvas(
            canvas.shapes.iter().map(shape),
            canvas.view_box.map(|s| ui::Size {
                width: s.width,
                height: s.height,
            }),
        ),
        _ => unreachable!("The shared bar layout only uses rows, text and canvas"),
    };
    let element = element
        .width(length(style.width))
        .height(length(style.height))
        .shrink(style.shrink)
        .align(align(style.align))
        .justify(align(style.justify))
        .gap(dimension(style.gap))
        .padding(ui::Edges {
            left: dimension(style.padding.left),
            right: dimension(style.padding.right),
            top: dimension(style.padding.top),
            bottom: dimension(style.padding.bottom),
        });
    match style.background {
        Some(bg) => element.background(color(bg)),
        None => element,
    }
}

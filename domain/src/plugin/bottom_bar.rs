//! Fitting and retained layout shared by Power-bar and the v1 row adapter.

use super::{
    Align, CanvasNode, Color, Content, Dimension, Edges, Length, Node, Overflow as TextOverflow,
    PathOp, Point, Run, Shape, Size, Style, TextNode, ThemeToken, Tree,
};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

const PADDING: f32 = 16.;
const GROUP_GAP: usize = 3;
const JOIN_WIDTH: f32 = 11.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Overflow {
    Path,
    Text,
    Keep,
}

#[derive(Clone, Debug)]
pub struct Segment {
    pub text: String,
    pub fg: Option<Color>,
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub overflow: Overflow,
}

#[derive(Clone, Copy)]
enum Separator<'a> {
    Text(&'a str),
    Arrow,
    Round,
}

impl<'a> Separator<'a> {
    fn from_glyph(text: &'a str) -> Self {
        match text.trim() {
            "" | "" => Self::Arrow,
            "" | "" => Self::Round,
            _ => Self::Text(text),
        }
    }

    fn columns(self, cell_width: f32) -> usize {
        match self {
            Self::Text(text) => text.width(),
            Self::Arrow | Self::Round => (JOIN_WIDTH / cell_width).ceil() as usize,
        }
    }
}

fn push(tree: &mut Tree, style: Style, content: Content) -> u32 {
    let style = tree
        .styles
        .iter()
        .position(|shared| *shared == style)
        .unwrap_or_else(|| {
            tree.styles.push(style);
            tree.styles.len() - 1
        });
    let mut node = Node::new(content);
    node.style = Some(style as u32);
    let index = tree.nodes.len() as u32;
    tree.nodes.push(node);
    index
}

fn horizontal_padding(value: f32) -> Edges {
    Edges {
        left: Dimension::Px(value),
        right: Dimension::Px(value),
        ..Edges::default()
    }
}

/// Fit both groups against the same width, then draw joins between the remaining segments.
pub fn layout(
    separator: &str,
    mut left: Vec<Segment>,
    mut right: Vec<Segment>,
    columns: usize,
    cell_width: f32,
    surface: u32,
    separator_ink: u32,
) -> Tree {
    let separator = Separator::from_glyph(separator);
    let joined = !matches!(separator, Separator::Text(_));
    let cell_width = cell_width.max(1.);
    let padding = if joined { 0. } else { PADDING };
    left.retain(|segment| !segment.text.is_empty());
    right.retain(|segment| !segment.text.is_empty());
    fit(
        &mut left,
        &mut right,
        columns.saturating_sub((padding / cell_width).ceil() as usize),
        separator.columns(cell_width),
        joined,
    );
    let mut tree = Tree::default();
    push(
        &mut tree,
        Style {
            height: Length::Fill,
            width: Length::Fill,
            align: Align::Center,
            justify: if left.is_empty() {
                Align::End
            } else {
                Align::Between
            },
            padding: horizontal_padding(padding / 2.),
            gap: Dimension::Cells(GROUP_GAP as f32),
            background: Some(Color::Rgb(surface)),
            ..Style::default()
        },
        Content::Container(vec![]),
    );
    let mut groups = Vec::new();
    for (segments, right) in [(left, false), (right, true)] {
        if !segments.is_empty() {
            groups.push(group(
                &mut tree,
                segments,
                separator,
                surface,
                separator_ink,
                right,
            ));
        }
    }
    tree.nodes[0].content = Content::Container(groups);
    tree
}

fn text(run: Run) -> Content {
    Content::Text(TextNode {
        runs: vec![run],
        overflow: TextOverflow::Clip,
        priority: 0,
    })
}

fn group(
    tree: &mut Tree,
    segments: Vec<Segment>,
    separator: Separator<'_>,
    surface: u32,
    separator_ink: u32,
    right: bool,
) -> u32 {
    let joined = !matches!(separator, Separator::Text(_));
    let mut children = Vec::new();
    let mut previous = surface;
    for (index, segment) in segments.into_iter().enumerate() {
        let next = segment.bg.unwrap_or(surface);
        match separator {
            Separator::Text(value) if index != 0 && !value.is_empty() => {
                children.push(push(
                    tree,
                    Style {
                        shrink: 0.,
                        ..Style::default()
                    },
                    text(Run {
                        text: value.into(),
                        fg: Some(Color::Rgb(separator_ink)),
                        ..Run::default()
                    }),
                ));
            }
            Separator::Arrow | Separator::Round if index != 0 || right => {
                children.push(join(tree, separator, previous, next, right));
            }
            _ => {}
        }
        let padding = if segment.bg.is_none() {
            0.
        } else if joined {
            6.
        } else {
            4.
        };
        let run = push(
            tree,
            Style {
                shrink: 0.,
                ..Style::default()
            },
            text(Run {
                text: segment.text,
                fg: segment.fg,
                bold: segment.bold,
                italic: segment.italic,
                ..Run::default()
            }),
        );
        children.push(push(
            tree,
            Style {
                shrink: 0.,
                align: Align::Center,
                height: if joined { Length::Fill } else { Length::Auto },
                padding: horizontal_padding(padding),
                background: segment.bg.map(Color::Rgb),
                ..Style::default()
            },
            Content::Container(vec![run]),
        ));
        previous = next;
    }
    if joined && !right {
        children.push(join(tree, separator, previous, surface, false));
    }
    push(
        tree,
        Style {
            shrink: 0.,
            height: Length::Fill,
            align: Align::Center,
            ..Style::default()
        },
        Content::Container(children),
    )
}

fn join(
    tree: &mut Tree,
    separator: Separator<'_>,
    left: u32,
    right: u32,
    points_left: bool,
) -> u32 {
    let (fill, background, base, tip) = if points_left {
        (right, left, 1., 0.)
    } else {
        (left, right, 0., 1.)
    };
    let shapes = if fill == background {
        vec![]
    } else {
        let mut ops = vec![PathOp::MoveTo(Point { x: base, y: 0. })];
        if matches!(separator, Separator::Round) {
            ops.extend([
                PathOp::QuadTo(Point { x: tip, y: 0. }, Point { x: tip, y: 0.5 }),
                PathOp::QuadTo(Point { x: tip, y: 1. }, Point { x: base, y: 1. }),
            ]);
        } else {
            ops.extend([
                PathOp::LineTo(Point { x: tip, y: 0.5 }),
                PathOp::LineTo(Point { x: base, y: 1. }),
            ]);
        }
        ops.push(PathOp::Close);
        vec![Shape {
            ops,
            fill: Some(Color::Rgb(fill)),
            ..Shape::default()
        }]
    };
    push(
        tree,
        Style {
            width: Length::Px(JOIN_WIDTH),
            height: Length::Fill,
            shrink: 0.,
            background: Some(Color::Rgb(background)),
            ..Style::default()
        },
        Content::Canvas(CanvasNode {
            view_box: Some(Size {
                width: 1.,
                height: 1.,
            }),
            shapes,
        }),
    )
}

pub fn parse_color(value: &str) -> Option<Color> {
    if let Some(hex) = value.strip_prefix('#').filter(|hex| hex.len() == 6) {
        return u32::from_str_radix(hex, 16).ok().map(Color::Rgb);
    }
    ThemeToken::parse(value).map(Color::Token)
}

/// Plain separators use foreground ink blended 55% toward the bar surface.
pub fn separator_ink(foreground: u32, surface: u32) -> u32 {
    [0, 8, 16]
        .into_iter()
        .map(|shift| {
            let from = (foreground >> shift) & 255;
            let to = (surface >> shift) & 255;
            ((from * 45 + to * 55) / 100) << shift
        })
        .sum()
}

fn segment_width(segment: &Segment) -> usize {
    if segment.text.is_empty() {
        0
    } else {
        segment.text.width() + usize::from(segment.bg.is_some()) * 2
    }
}

fn group_width(group: &[Segment], separator: usize) -> usize {
    let visible = group
        .iter()
        .filter(|segment| !segment.text.is_empty())
        .count();
    group.iter().map(segment_width).sum::<usize>() + visible.saturating_sub(1) * separator
}

fn fit(
    left: &mut Vec<Segment>,
    right: &mut Vec<Segment>,
    columns: usize,
    separator: usize,
    joined: bool,
) {
    let left_width = group_width(left, separator);
    let right_width = group_width(right, separator);
    let gap = if left_width > 0 && right_width > 0 {
        GROUP_GAP
    } else {
        0
    };
    let caps = if joined {
        usize::from(left_width > 0) + usize::from(right_width > 0)
    } else {
        0
    };
    let mut excess = (left_width + right_width + gap + caps * separator).saturating_sub(columns);
    let mut counts = [left.len(), right.len()];
    for (overflow, preserve_basename) in [
        (Overflow::Path, true),
        (Overflow::Text, false),
        (Overflow::Path, false),
        (Overflow::Keep, false),
    ] {
        for (side, group) in [(1, &mut *right), (0, &mut *left)] {
            for segment in group
                .iter_mut()
                .rev()
                .filter(|segment| segment.overflow == overflow)
            {
                if excess == 0 {
                    break;
                }
                let before = segment_width(segment);
                let width = segment.text.width();
                let minimum = if preserve_basename {
                    segment
                        .text
                        .rsplit('/')
                        .next()
                        .map_or(0, |tail| tail.width() + 2)
                } else {
                    0
                };
                if width <= minimum {
                    continue;
                }
                let budget = width.saturating_sub(excess).max(minimum);
                segment.text = if matches!(overflow, Overflow::Path) {
                    shorten_path(&segment.text, budget)
                } else {
                    clip(&segment.text, budget, false)
                };
                excess = excess.saturating_sub(before - segment_width(segment));
                if segment.text.is_empty() {
                    counts[side] -= 1;
                    if counts[side] > 0 {
                        excess = excess.saturating_sub(separator);
                    } else {
                        if joined {
                            excess = excess.saturating_sub(separator);
                        }
                        if counts[1 - side] > 0 {
                            excess = excess.saturating_sub(GROUP_GAP);
                        }
                    }
                }
            }
        }
    }
    left.retain(|segment| !segment.text.is_empty());
    right.retain(|segment| !segment.text.is_empty());
}

pub fn shorten_path(path: &str, budget: usize) -> String {
    if path.width() <= budget {
        return path.into();
    }
    if let Some(suffix) = path
        .match_indices('/')
        .map(|(index, _)| &path[index..])
        .find(|suffix| suffix.width() < budget)
    {
        return format!("…{suffix}");
    }
    clip(path.rsplit('/').next().unwrap_or(path), budget, true)
}

pub fn clip(text: &str, budget: usize, keep_end: bool) -> String {
    if budget == 0 {
        return String::new();
    }
    if text.width() <= budget {
        return text.into();
    }
    let mut available = budget - 1;
    let mut take_char = |ch: &char| {
        let width = ch.width().unwrap_or(0);
        if width > available {
            return false;
        }
        available -= width;
        true
    };
    if keep_end {
        let tail: Vec<_> = text.chars().rev().take_while(&mut take_char).collect();
        std::iter::once('…').chain(tail.into_iter().rev()).collect()
    } else {
        text.chars()
            .take_while(take_char)
            .chain(std::iter::once('…'))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(text: &str, overflow: Overflow) -> Segment {
        Segment {
            text: text.into(),
            fg: None,
            bg: None,
            bold: false,
            italic: false,
            overflow,
        }
    }

    fn text_values(tree: &Tree) -> Vec<&str> {
        tree.nodes
            .iter()
            .filter_map(|node| match &node.content {
                Content::Text(text) => Some(text.runs[0].text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fits_both_groups_and_preserves_path_tail_and_keep_segments() {
        let tree = layout(
            "",
            vec![
                segment("Context", Overflow::Keep),
                segment("/some/long/path/to/worktree", Overflow::Path),
            ],
            vec![
                segment("A long noisy description", Overflow::Text),
                segment("Provider", Overflow::Keep),
            ],
            34,
            8.,
            0,
            0,
        );
        assert_eq!(text_values(&tree), ["Context", "…/worktree", "Provider"]);
        let joins = tree
            .nodes
            .iter()
            .filter(|node| matches!(node.content, Content::Canvas(_)))
            .count();
        assert_eq!(joins, 3);

        let tree = layout(
            " │ ",
            vec![],
            vec![segment("long description", Overflow::Text)],
            8,
            8.,
            0,
            0,
        );
        assert_eq!(text_values(&tree), ["long …"]);
    }
}

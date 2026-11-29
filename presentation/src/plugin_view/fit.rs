//! Fits text into a tree's rows and columns in terminal cells, before GPUI lays it out.

use super::{MAX_DEPTH, Metrics};
use domain::plugin::bottom_bar::{clip, shorten_path};
use domain::plugin::{Axis, Content, Dimension, Length, Overflow, Run, Style, Tree};
use unicode_width::UnicodeWidthStr as _;

/// The part of a text node's joined runs that fits, as byte offsets, with the ellipses the
/// cut adds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cut {
    pub start: usize,
    pub end: usize,
    pub ellipsis_start: bool,
    pub ellipsis_end: bool,
}

impl Cut {
    pub fn is_empty(self) -> bool {
        self.start == self.end && !self.ellipsis_start && !self.ellipsis_end
    }

    pub fn width(self, text: &str) -> usize {
        text[self.start..self.end].width()
            + usize::from(self.ellipsis_start)
            + usize::from(self.ellipsis_end)
    }

    /// The cut of `text` that fits `budget` columns under `overflow`, matching how the
    /// bottom bar shortens its segments.
    pub fn of(text: &str, budget: usize, overflow: Overflow) -> Self {
        let full = Self {
            start: 0,
            end: text.len(),
            ellipsis_start: false,
            ellipsis_end: false,
        };
        if text.width() <= budget || overflow == Overflow::Wrap {
            return full;
        }
        match overflow {
            Overflow::Clip => {
                let mut used = 0;
                let end = text
                    .char_indices()
                    .find(|(_, ch)| {
                        used += unicode_width::UnicodeWidthChar::width(*ch).unwrap_or(0);
                        used > budget
                    })
                    .map_or(text.len(), |(at, _)| at);
                Self { end, ..full }
            }
            Overflow::EllipsisEnd => {
                let shown = clip(text, budget, false);
                match shown.strip_suffix('…') {
                    Some(head) => Self {
                        end: head.len(),
                        ellipsis_end: true,
                        ..full
                    },
                    None => Self {
                        end: shown.len(),
                        ..full
                    },
                }
            }
            Overflow::EllipsisStart | Overflow::Wrap => {
                let shown = shorten_path(text, budget);
                let (tail, ellipsis_start) = match shown.strip_prefix('…') {
                    Some(tail) => (tail, true),
                    None => (shown.as_str(), false),
                };
                if shown.is_empty() {
                    return Self {
                        start: text.len(),
                        ..full
                    };
                }
                Self {
                    start: text.len() - tail.len(),
                    ellipsis_start,
                    ..full
                }
            }
        }
    }
}

pub(super) fn joined(runs: &[Run]) -> String {
    runs.iter().map(|run| run.text.as_str()).collect()
}

/// Text that may give up width in a row.
struct Candidate {
    node: usize,
    /// Which direct child of the row holds it.
    slot: usize,
    /// Whether it is that child itself.
    direct: bool,
    priority: u32,
    overflow: Overflow,
}

/// Fits text into `cols` cells and returns the cut of each text node that needs one.
pub(super) fn fit(tree: &Tree, metrics: &Metrics, cols: f32) -> Vec<Option<Cut>> {
    let mut fitter = Fitter {
        tree,
        metrics,
        texts: tree
            .nodes
            .iter()
            .map(|node| match &node.content {
                Content::Text(text) => joined(&text.runs),
                _ => String::new(),
            })
            .collect(),
        widths: vec![0.; tree.nodes.len()],
        cuts: vec![None; tree.nodes.len()],
    };
    if tree.nodes.is_empty() {
        return fitter.cuts;
    }
    fitter.measure(0, 0);
    fitter.allot(0, Some(cols), 0, false);
    fitter.cuts
}

struct Fitter<'a> {
    tree: &'a Tree,
    metrics: &'a Metrics,
    /// Joined run text per text node.
    texts: Vec<String>,
    /// Width each node wants, in cells, before fitting.
    widths: Vec<f32>,
    cuts: Vec<Option<Cut>>,
}

impl Fitter<'_> {
    /// Horizontal padding and border, in cells.
    fn chrome(&self, style: &Style) -> f32 {
        let border = if style.border.is_some() {
            self.metrics.cells(style.border_width) * 2.
        } else {
            0.
        };
        self.metrics.cells(style.padding.left) + self.metrics.cells(style.padding.right) + border
    }

    fn fixed(&self, length: Length) -> Option<f32> {
        match length {
            Length::Cells(cells) => Some(cells),
            Length::Px(value) => Some(self.metrics.cells(Dimension::Px(value))),
            _ => None,
        }
    }

    fn clamp(&self, style: &Style, width: f32) -> f32 {
        let min = style.min_width.and_then(|value| self.fixed(value));
        let max = style.max_width.and_then(|value| self.fixed(value));
        let width = max.map_or(width, |max| width.min(max));
        min.map_or(width, |min| width.max(min))
    }

    /// Records the width every node wants, bottom up.
    fn measure(&mut self, index: usize, depth: usize) -> f32 {
        if depth > MAX_DEPTH {
            return 0.;
        }
        let tree = self.tree;
        let node = &tree.nodes[index];
        let style = tree.style(node);
        let content = match &node.content {
            Content::Text(text) if text.overflow == Overflow::Wrap => 0.,
            Content::Text(_) => self.texts[index].width() as f32,
            Content::Container(children) | Content::Scroll(children) => {
                let widths: Vec<f32> = children
                    .iter()
                    .map(|&child| self.measure(child as usize, depth + 1))
                    .collect();
                match (style.axis, &node.content) {
                    // A row that scrolls can be any width.
                    (Axis::Row, Content::Scroll(_)) => 0.,
                    (Axis::Row, _) => {
                        widths.iter().sum::<f32>()
                            + self.metrics.cells(style.gap) * widths.len().saturating_sub(1) as f32
                    }
                    (Axis::Column, _) => widths.into_iter().fold(0., f32::max),
                }
            }
            _ => 0.,
        };
        let width = self
            .fixed(style.width)
            .unwrap_or(content + self.chrome(style));
        let width = self.clamp(style, width);
        self.widths[index] = width;
        width
    }

    /// Gives node `index` up to `available` cells and fits the text inside it. A `shared`
    /// row's text was already fitted as part of its parent row.
    fn allot(&mut self, index: usize, available: Option<f32>, depth: usize, shared: bool) {
        if depth > MAX_DEPTH {
            return;
        }
        let tree = self.tree;
        let node = &tree.nodes[index];
        let style = tree.style(node);
        let width = match (style.width, available) {
            (Length::Percent(percent), Some(available)) => Some(available * percent / 100.),
            (Length::Fill, Some(available)) => Some(available),
            (Length::Auto, Some(available)) => Some(self.widths[index].min(available)),
            (Length::Percent(_) | Length::Fill | Length::Auto, None) => None,
            (fixed, _) => self.fixed(fixed),
        }
        .map(|width| self.clamp(style, width));
        let inner = width.map(|width| (width - self.chrome(style)).max(0.));
        match &node.content {
            Content::Text(text) => {
                if let Some(inner) = inner
                    && style.shrink > 0.
                    && self.widths[index] > inner
                    && self.cuts[index].is_none()
                {
                    self.cuts[index] = Some(Cut::of(
                        &self.texts[index],
                        inner.max(0.) as usize,
                        text.overflow,
                    ));
                }
            }
            Content::Container(children) if style.axis == Axis::Row => {
                let widths = match inner {
                    Some(inner) if !shared => self.shrink_row(index, children, inner),
                    _ => children.iter().map(|&c| self.widths[c as usize]).collect(),
                };
                for (&child, width) in children.iter().zip(widths) {
                    // Text in a nested auto-width row was fitted with this row's.
                    let shared = self.shares_row(child as usize);
                    self.allot(child as usize, Some(width), depth + 1, shared);
                }
            }
            Content::Scroll(children) if style.axis == Axis::Row => {
                for &child in children {
                    self.allot(child as usize, None, depth + 1, false);
                }
            }
            Content::Container(children) | Content::Scroll(children) => {
                for &child in children {
                    self.allot(child as usize, inner, depth + 1, false);
                }
            }
            _ => {}
        }
    }

    /// Shrinks text in a row so its children fit `inner` cells, lowest priority first.
    /// Returns each child's width afterwards.
    fn shrink_row(&mut self, row: usize, children: &[u32], inner: f32) -> Vec<f32> {
        let gap = self
            .metrics
            .cells(self.tree.style(&self.tree.nodes[row]).gap);
        let mut widths: Vec<f32> = children.iter().map(|&c| self.widths[c as usize]).collect();
        let total = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
        let mut excess = (total - inner).ceil();
        if excess <= 0. {
            return widths;
        }
        let mut candidates = Vec::new();
        for (slot, &child) in children.iter().enumerate() {
            self.collect(child as usize, slot, &mut candidates, 0);
        }
        // Later text shrinks before earlier text of the same priority, as in the bottom bar.
        candidates.reverse();
        candidates.sort_by_key(|candidate| candidate.priority);
        let mut at = 0;
        while at < candidates.len() && excess > 0. {
            let priority = candidates[at].priority;
            let end = candidates[at..]
                .iter()
                .position(|candidate| candidate.priority != priority)
                .map_or(candidates.len(), |offset| at + offset);
            let level = &candidates[at..end];
            // Paths give up their folders first, then ordinary text shrinks, then paths
            // give up their file names: the bottom bar's order, within one priority.
            // (paths, keep the file name) for each pass.
            for (paths, keep_name) in [(true, true), (false, false), (true, false)] {
                for candidate in level
                    .iter()
                    .filter(|candidate| (candidate.overflow == Overflow::EllipsisStart) == paths)
                {
                    if excess <= 0. {
                        break;
                    }
                    excess -= self.shrink_text(candidate, keep_name, excess, &mut widths, gap);
                }
            }
            at = end;
        }
        widths
    }

    /// Shrinks one text node by up to `excess` cells and returns how much space it freed.
    fn shrink_text(
        &mut self,
        candidate: &Candidate,
        keep_name: bool,
        excess: f32,
        widths: &mut [f32],
        gap: f32,
    ) -> f32 {
        let text = &self.texts[candidate.node];
        let before = self.cuts[candidate.node].map_or(text.width(), |cut| cut.width(text));
        let floor = if keep_name {
            text.rsplit('/').next().map_or(0, |tail| tail.width() + 2)
        } else {
            0
        };
        if before <= floor {
            return 0.;
        }
        let budget = before.saturating_sub(excess as usize).max(floor);
        // Cut from the whole text so repeated passes match a single cut.
        let cut = Cut::of(text, budget, candidate.overflow);
        let after = cut.width(text);
        self.cuts[candidate.node] = Some(cut);
        let mut freed = before.saturating_sub(after) as f32;
        widths[candidate.slot] -= freed;
        // A direct child fitted away is left out, and so is its gap.
        if cut.is_empty() && candidate.direct && widths.len() > 1 {
            freed += gap;
        }
        freed
    }

    /// Whether a row child is a row whose text shrinks with its parent's, as `collect` finds.
    fn shares_row(&self, index: usize) -> bool {
        let node = &self.tree.nodes[index];
        let style = self.tree.style(node);
        matches!(node.content, Content::Container(_))
            && style.axis == Axis::Row
            && style.width == Length::Auto
            && style.shrink > 0.
    }

    /// Text inside a row child that can shrink with the row: the child itself, or text in
    /// nested auto-width rows.
    fn collect(&self, index: usize, slot: usize, into: &mut Vec<Candidate>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let node = &self.tree.nodes[index];
        let style = self.tree.style(node);
        if style.shrink <= 0. {
            return;
        }
        match &node.content {
            Content::Text(text) if text.overflow != Overflow::Wrap => into.push(Candidate {
                node: index,
                slot,
                direct: depth == 0,
                priority: text.priority,
                overflow: text.overflow,
            }),
            Content::Container(children)
                if style.axis == Axis::Row && style.width == Length::Auto =>
            {
                for &child in children {
                    self.collect(child as usize, slot, into, depth + 1);
                }
            }
            _ => {}
        }
    }
}

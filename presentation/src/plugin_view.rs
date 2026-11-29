//! Draws a v2 plugin's element tree (`domain::plugin::Tree`) with GPUI.
//!
//! The view never calls a plugin. Its owner hands it validated trees with
//! [`PluginView::set_tree`] and hears about clicks, focus moves and size changes through the
//! listener it passed to [`PluginView::new`]. The view keeps what must survive a re-render:
//! the focused node, scroll offsets per node id, decoded images and web views.
//!
//! Text is fitted in terminal cells before GPUI lays it out, the way the bottom bar fits its
//! segments: when a row is too narrow, text with the lowest `priority` shrinks first, paths
//! (`ellipsis-start`) keep their file name as long as they can, and text with `shrink` 0
//! never shrinks.

use self::fit::{Cut, fit, joined};
use crate::{
    preview::{AssetLoader, PageAssets, WebView, decode_image_bytes},
    terminal::{column_width, terminal_font_family},
};
use domain::plugin::{
    Align, Axis, CanvasNode, Color, Content, Dimension, Effect, HtmlNode, ImageFit, ImageSource,
    Length, Node, Overflow, PathOp, Run, Style, TextNode, ThemeToken, Tree,
};
use gpui::{prelude::*, *};
use infrastructure::theme::Colors;
use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

/// The deepest the renderer walks. Validated trees stop far earlier; this only keeps a
/// malformed tree from overflowing the stack.
const MAX_DEPTH: usize = 256;

/// What the view reports to its owner, who forwards it to the plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginViewEvent {
    /// A node with an id was clicked. The innermost node with an id wins.
    Click(String),
    /// The user moved focus to a node, by click or [`PluginView::focus_step`].
    Focus(String),
    /// The mount's size in cells changed.
    Resized { cols: u32, rows: u32 },
}

/// How big one terminal cell is, and the font text draws in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub cell: Size<Pixels>,
    pub font_family: &'static str,
    pub text_size: Pixels,
}

impl Metrics {
    /// The cell of the terminal font at `text_size`, as panels lay out today.
    pub fn terminal(text_size: f32, window: &Window, cx: &App) -> Self {
        let font_family = terminal_font_family(cx);
        let width = column_width(
            window.text_system(),
            &font(font_family),
            px(text_size),
            window.scale_factor(),
        );
        Self {
            cell: size(width, px((text_size * 1.5).round())),
            font_family,
            text_size: px(text_size),
        }
    }

    fn horizontal(&self, dimension: Dimension) -> Pixels {
        match dimension {
            Dimension::Cells(cells) => self.cell.width * cells,
            Dimension::Px(value) => px(value),
        }
    }

    fn vertical(&self, dimension: Dimension) -> Pixels {
        match dimension {
            Dimension::Cells(cells) => self.cell.height * cells,
            Dimension::Px(value) => px(value),
        }
    }

    fn cells(&self, dimension: Dimension) -> f32 {
        match dimension {
            Dimension::Cells(cells) => cells,
            Dimension::Px(value) => value / f32::from(self.cell.width).max(1.),
        }
    }
}

type Listener = Rc<dyn Fn(&PluginViewEvent, &mut Window, &mut App)>;
/// Reads an image path or html asset through the mount's current grant. It runs off the
/// GUI thread.
pub type FileLoader = AssetLoader;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ImageKey {
    Path(String),
    Bytes(u64, usize),
}

impl ImageKey {
    fn of(source: &ImageSource) -> Self {
        match source {
            ImageSource::Path(path) => Self::Path(path.clone()),
            ImageSource::Bytes(bytes) => {
                let mut hasher = DefaultHasher::new();
                bytes.hash(&mut hasher);
                Self::Bytes(hasher.finish(), bytes.len())
            }
        }
    }
}

struct Page {
    view: Result<Entity<WebView>, String>,
    document: String,
    base: Option<String>,
}

/// Where each node sits, built once per tree.
#[derive(Default)]
struct TreeIndex {
    parents: Vec<Option<usize>>,
    ids: HashMap<String, usize>,
}

impl TreeIndex {
    fn new(tree: &Tree) -> Self {
        let mut parents = vec![None; tree.nodes.len()];
        let mut ids = HashMap::new();
        for (index, node) in tree.nodes.iter().enumerate() {
            for &child in node.content.children() {
                if let Some(parent) = parents.get_mut(child as usize) {
                    *parent = Some(index);
                }
            }
            if let Some(id) = &node.id {
                ids.insert(id.clone(), index);
            }
        }
        Self { parents, ids }
    }
}

pub struct PluginView {
    tree: Option<Arc<Tree>>,
    index: TreeIndex,
    error: Option<String>,
    colors: &'static Colors,
    metrics: Metrics,
    line_height: Option<DefiniteLength>,
    cols: u32,
    rows: u32,
    focused: Option<String>,
    /// Scroll state per scroll node key, kept across trees.
    scrolls: HashMap<String, ScrollHandle>,
    images: HashMap<ImageKey, Result<Arc<RenderImage>, String>>,
    /// Path images being read and decoded in the background.
    loading: HashSet<ImageKey>,
    pages: HashMap<String, Page>,
    /// Text cuts for the current tree at `cols`.
    fitted: Option<(u32, Arc<[Option<Cut>]>)>,
    listener: Listener,
    files: Option<FileLoader>,
}

impl PluginView {
    pub fn new(
        colors: &'static Colors,
        metrics: Metrics,
        listener: impl Fn(&PluginViewEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            tree: None,
            index: TreeIndex::default(),
            error: None,
            colors,
            metrics,
            line_height: None,
            cols: 0,
            rows: 0,
            focused: None,
            scrolls: HashMap::new(),
            images: HashMap::new(),
            loading: HashSet::new(),
            pages: HashMap::new(),
            fitted: None,
            listener: Rc::new(listener),
            files: None,
        }
    }

    /// Use the containing surface's text rhythm instead of the grid's cell height.
    pub fn with_line_height(mut self, line_height: DefiniteLength) -> Self {
        self.line_height = Some(line_height);
        self
    }

    /// Lets `image` nodes load paths and `html` nodes load assets from their base folder.
    /// Without a loader, path images show an error and pages load only their document.
    pub fn with_files(mut self, files: FileLoader) -> Self {
        self.files = Some(files);
        self
    }

    /// Shows `tree`, which the caller has validated against the mount's limits and file
    /// scope. An unchanged tree keeps everything; a changed one reuses images and web views
    /// whose sources didn't change.
    pub fn set_tree(&mut self, tree: Arc<Tree>, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        if self.tree.as_deref() == Some(&*tree) {
            return;
        }
        self.index = TreeIndex::new(&tree);
        self.fitted = None;
        if let Some(focused) = &self.focused
            && !self
                .index
                .ids
                .get(focused)
                .is_some_and(|&node| tree.nodes[node].focusable)
        {
            self.focused = None;
        }
        self.sync_resources(&tree, window, cx);
        self.tree = Some(tree);
        cx.notify();
    }

    /// An empty root container lets a bottom mount collapse while retaining its resize probe.
    pub fn has_body(&self) -> bool {
        self.error.is_some() || self.tree.as_ref().and_then(|tree| tree.nodes.first()).is_some_and(
            |root| !matches!(&root.content, Content::Container(children) if children.is_empty()),
        )
    }

    /// Pixel caps a panel can use to size its overlay around a compact root.
    pub fn panel_size_caps(&self) -> (Option<Pixels>, Option<Pixels>) {
        let Some(tree) = &self.tree else {
            return (None, None);
        };
        let Some(root) = tree.nodes.first() else {
            return (None, None);
        };
        let style = tree.style(root);
        let pixels = |length| match length {
            Some(Length::Px(value)) => Some(px(value)),
            _ => None,
        };
        (pixels(style.max_width), pixels(style.max_height))
    }

    /// Shows `error` in place of the tree, such as a plugin fault or a rejected tree.
    pub fn set_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.error = error;
        cx.notify();
    }

    pub fn set_colors(&mut self, colors: &'static Colors, cx: &mut Context<Self>) {
        if !std::ptr::eq(self.colors, colors) {
            self.colors = colors;
            cx.notify();
        }
    }

    #[allow(dead_code)] // For mounts whose font size changes.
    pub fn set_metrics(&mut self, metrics: Metrics, cx: &mut Context<Self>) {
        if self.metrics != metrics {
            self.metrics = metrics;
            self.fitted = None;
            cx.notify();
        }
    }

    /// The mount's inner size in cells, as last laid out.
    pub fn size(&self) -> (u32, u32) {
        (self.cols, self.rows)
    }

    pub fn focused(&self) -> Option<&str> {
        self.focused.as_deref()
    }

    /// Focuses a focusable node without reporting it, as the plugin's `focus` effect asks.
    /// Returns false when no focusable node has that id.
    pub fn focus(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_focusable(id) {
            return false;
        }
        if self.focused.as_deref() != Some(id) {
            self.focused = Some(id.to_owned());
            cx.notify();
        }
        true
    }

    /// Moves focus to the next (or previous) focusable node in document order, wrapping, and
    /// reports the move. Returns the newly focused id.
    pub fn focus_step(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let tree = self.tree.clone()?;
        let order = tree.focus_order();
        if order.is_empty() {
            return None;
        }
        let current = self
            .focused
            .as_deref()
            .and_then(|id| order.iter().position(|candidate| *candidate == id));
        let next = match (current, forward) {
            (None, true) => 0,
            (None, false) => order.len() - 1,
            (Some(at), true) => (at + 1) % order.len(),
            (Some(at), false) => (at + order.len() - 1) % order.len(),
        };
        let id = order[next].to_owned();
        self.focused = Some(id.clone());
        self.scroll_into_view(&id);
        cx.notify();
        (self.listener)(&PluginViewEvent::Focus(id.clone()), window, cx);
        Some(id)
    }

    /// Scrolls every scroll node around `id` so the node is in view on the next frame.
    /// Returns false when no node has that id.
    pub fn scroll_into_view(&mut self, id: &str) -> bool {
        let Some(tree) = self.tree.clone() else {
            return false;
        };
        let Some(&target) = self.index.ids.get(id) else {
            return false;
        };
        let mut child = target;
        while let Some(parent) = self.index.parents.get(child).copied().flatten() {
            if let Content::Scroll(children) = &tree.nodes[parent].content
                && let Some(position) = children.iter().position(|&c| c as usize == child)
            {
                self.scroll_handle(&tree, parent).scroll_to_item(position);
            }
            child = parent;
        }
        true
    }

    /// Applies the effects the view owns, `focus` and `scroll-into-view`. Returns false for
    /// other effects, which the caller handles, and for ids the tree doesn't have.
    pub fn apply(&mut self, effect: &Effect, cx: &mut Context<Self>) -> bool {
        match effect {
            Effect::Focus(id) => {
                let focused = self.focus(id, cx);
                if focused {
                    self.scroll_into_view(id);
                }
                focused
            }
            Effect::ScrollIntoView(id) => {
                let found = self.scroll_into_view(id);
                cx.notify();
                found
            }
            _ => false,
        }
    }

    /// Scrolls the mount's main surface by `lines`, positive down: its first html page,
    /// or else its first scroll node. Returns false when it has neither.
    pub fn scroll_by(&mut self, lines: f32, cx: &mut Context<Self>) -> bool {
        let Some(tree) = self.tree.clone() else {
            return false;
        };
        let mut first_scroll = None;
        for (index, node) in tree.nodes.iter().enumerate() {
            match &node.content {
                Content::Html(_) => {
                    if let Some(Page { view: Ok(view), .. }) =
                        self.pages.get(&node_key(&tree, index))
                    {
                        view.read(cx).scroll_lines(lines);
                        return true;
                    }
                }
                Content::Scroll(_) if first_scroll.is_none() => first_scroll = Some(index),
                _ => {}
            }
        }
        let Some(index) = first_scroll else {
            return false;
        };
        let handle = self.scroll_handle(&tree, index);
        let step = f32::from(self.metrics.cell.height) * lines;
        let max = handle.max_offset();
        let offset = handle.offset();
        let horizontal = tree.style(&tree.nodes[index]).axis == Axis::Row;
        let next = if horizontal {
            point((offset.x - px(step)).clamp(-max.width, px(0.)), offset.y)
        } else {
            point(offset.x, (offset.y - px(step)).clamp(-max.height, px(0.)))
        };
        handle.set_offset(next);
        cx.notify();
        true
    }

    /// Gives keyboard focus to the mount's first html page. Returns false without one.
    pub fn focus_page(&self, window: &mut Window, cx: &App) -> bool {
        let Some(tree) = &self.tree else {
            return false;
        };
        let page = tree.nodes.iter().enumerate().find_map(|(index, node)| {
            matches!(node.content, Content::Html(_))
                .then(|| self.pages.get(&node_key(tree, index)))
                .flatten()
        });
        match page {
            Some(Page { view: Ok(view), .. }) => {
                view.read(cx).focus_input(window);
                true
            }
            _ => false,
        }
    }

    /// Releases GPU images and web views, as a closing mount does.
    pub fn release(&mut self, window: &mut Window, cx: &mut App) {
        self.loading.clear();
        for (_, image) in self.images.drain() {
            if let Ok(image) = image {
                let _ = window.drop_image(image);
            }
        }
        for (_, page) in self.pages.drain() {
            if let Ok(view) = page.view {
                view.update(cx, |view, _| view.release(window));
            }
        }
    }

    fn is_focusable(&self, id: &str) -> bool {
        match (&self.tree, self.index.ids.get(id)) {
            (Some(tree), Some(&node)) => tree.nodes[node].focusable,
            _ => false,
        }
    }

    fn scroll_handle(&mut self, tree: &Tree, node: usize) -> ScrollHandle {
        self.scrolls
            .entry(node_key(tree, node))
            .or_default()
            .clone()
    }

    /// Decodes new images, opens new web views, and drops those the tree no longer uses.
    fn sync_resources(&mut self, tree: &Tree, window: &mut Window, cx: &mut Context<Self>) {
        let mut images = HashSet::new();
        let mut pages = HashSet::new();
        let mut scrolls = HashSet::new();
        for (index, node) in tree.nodes.iter().enumerate() {
            match &node.content {
                Content::Image(image) => {
                    let key = ImageKey::of(&image.source);
                    if !self.images.contains_key(&key) && !self.loading.contains(&key) {
                        self.load_image(key.clone(), &image.source, cx);
                    }
                    images.insert(key);
                }
                Content::Html(html) => {
                    let key = node_key(tree, index);
                    self.sync_page(&key, html, window, cx);
                    pages.insert(key);
                }
                Content::Scroll(_) => {
                    scrolls.insert(node_key(tree, index));
                }
                _ => {}
            }
        }
        self.loading.retain(|key| images.contains(key));
        self.images.retain(|key, image| {
            let keep = images.contains(key);
            if !keep && let Ok(image) = image {
                let _ = window.drop_image(image.clone());
            }
            keep
        });
        self.pages.retain(|key, page| {
            let keep = pages.contains(key);
            if !keep && let Ok(view) = &page.view {
                view.update(cx, |view, _| view.release(window));
            }
            keep
        });
        self.scrolls.retain(|key, _| scrolls.contains(key));
    }

    /// Decodes inline bytes now. Reads and decodes a path in the background, through the
    /// loader, and keeps the result only if the tree still shows that image.
    fn load_image(&mut self, key: ImageKey, source: &ImageSource, cx: &mut Context<Self>) {
        let path = match source {
            ImageSource::Bytes(bytes) => {
                self.images.insert(key, decode(bytes));
                return;
            }
            ImageSource::Path(path) => path.clone(),
        };
        let Some(files) = self.files.clone() else {
            self.images
                .insert(key, Err(format!("This mount can't load {path}")));
            return;
        };
        self.loading.insert(key.clone());
        let decoded = cx
            .background_executor()
            .spawn(async move { files(&path).and_then(|bytes| decode(&bytes)) });
        cx.spawn(async move |view, cx| {
            let decoded = decoded.await;
            let _ = view.update(cx, |view, cx| {
                if view.loading.remove(&key) {
                    view.images.insert(key, decoded);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn sync_page(&mut self, key: &str, html: &HtmlNode, window: &mut Window, cx: &mut App) {
        if let Some(page) = self.pages.get_mut(key)
            && page.base == html.base_dir
        {
            if page.document != html.document {
                if let Ok(view) = &page.view {
                    view.read(cx).set_document(&html.document);
                }
                page.document.clone_from(&html.document);
            }
            return;
        }
        if let Some(Page { view: Ok(view), .. }) = self.pages.remove(key) {
            view.update(cx, |view, _| view.release(window));
        }
        let assets = html
            .base_dir
            .clone()
            .zip(self.files.clone())
            .map(|(base, load)| PageAssets { base, load });
        let view = WebView::open_document(&html.document, assets, window, cx)
            .map_err(|error| format!("{error:#}"));
        self.pages.insert(
            key.to_owned(),
            Page {
                view,
                document: html.document.clone(),
                base: html.base_dir.clone(),
            },
        );
    }

    fn clicked(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_focusable(&id) && self.focused.as_deref() != Some(&id) {
            self.focused = Some(id.clone());
            cx.notify();
            (self.listener)(&PluginViewEvent::Focus(id.clone()), window, cx);
        }
        (self.listener)(&PluginViewEvent::Click(id), window, cx);
    }

    fn resized(&mut self, cols: u32, rows: u32, window: &mut Window, cx: &mut Context<Self>) {
        if (self.cols, self.rows) == (cols, rows) {
            return;
        }
        (self.cols, self.rows) = (cols, rows);
        cx.notify();
        (self.listener)(&PluginViewEvent::Resized { cols, rows }, window, cx);
    }

    /// The text cuts for the current tree and width, computed once per change.
    fn cuts(&mut self) -> Arc<[Option<Cut>]> {
        let Some(tree) = &self.tree else {
            return Arc::from([]);
        };
        if let Some((cols, cuts)) = &self.fitted
            && *cols == self.cols
        {
            return cuts.clone();
        }
        let cuts: Arc<[Option<Cut>]> = fit(tree, &self.metrics, self.cols as f32).into();
        self.fitted = Some((self.cols, cuts.clone()));
        cuts
    }

    /// Builds the element for the current tree.
    fn build(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tree) = self.tree.clone() else {
            return div().into_any_element();
        };
        let cuts = self.cuts();
        let mut scrolls = std::mem::take(&mut self.scrolls);
        let mut builder = Builder {
            tree: &tree,
            cuts: &cuts,
            colors: self.colors,
            metrics: self.metrics,
            focused: self.focused.as_deref(),
            images: &self.images,
            pages: &self.pages,
            scrolls: &mut scrolls,
            entity: cx.weak_entity(),
        };
        let element = builder.node(
            0,
            Inherited {
                foreground: self.colors.foreground,
                background: self.colors.background,
            },
            0,
            false,
        );
        self.scrolls = scrolls;
        element.unwrap_or_else(|| div().into_any_element())
    }
}

fn decode(bytes: &[u8]) -> Result<Arc<RenderImage>, String> {
    decode_image_bytes(bytes).map_err(|error| format!("{error:#}"))
}

/// The key that keeps a node's state across trees: its id, or its index when it has none.
fn node_key(tree: &Tree, index: usize) -> String {
    match &tree.nodes[index].id {
        Some(id) => id.clone(),
        None => format!("#{index}"),
    }
}

impl Render for PluginView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors;
        let metrics = self.metrics;
        let body = match self.error.clone() {
            Some(error) => div()
                .p(metrics.cell.width)
                .text_color(rgb(colors.error))
                .child(error)
                .into_any_element(),
            None => self.build(cx),
        };
        let owner = cx.weak_entity();
        let current = (self.cols, self.rows);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(metrics.font_family)
            .text_size(metrics.text_size)
            .line_height(
                self.line_height
                    .unwrap_or_else(|| metrics.cell.height.into()),
            )
            .text_color(rgb(colors.foreground))
            .child(body)
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let cols = (f32::from(bounds.size.width)
                            / f32::from(metrics.cell.width).max(1.))
                            as u32;
                        let rows = (f32::from(bounds.size.height)
                            / f32::from(metrics.cell.height).max(1.))
                            as u32;
                        if current != (cols, rows) {
                            window.defer(cx, move |window, cx| {
                                let _ = owner.update(cx, |view, cx| {
                                    view.resized(cols, rows, window, cx);
                                });
                            });
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }
}

/// Colors a node passes to its descendants.
#[derive(Clone, Copy)]
struct Inherited {
    foreground: u32,
    background: u32,
}

/// Resolves a color against the theme. `contrast` picks ink that reads on `background`.
fn resolve(colors: &Colors, color: Color, background: u32) -> u32 {
    match color {
        Color::Rgb(value) => value & 0x00ff_ffff,
        Color::Token(token) => match token {
            ThemeToken::Foreground => colors.foreground,
            ThemeToken::Background => colors.background,
            ThemeToken::Accent => colors.accent,
            ThemeToken::Surface => colors.surface,
            ThemeToken::Raised => colors.raised,
            ThemeToken::Muted => colors.muted,
            ThemeToken::Contrast => colors.contrast(background),
            ThemeToken::Border => colors.border,
            ThemeToken::Link => colors.link,
            ThemeToken::Error => colors.error,
            ThemeToken::Ansi(index) => colors.indexed[usize::from(index.min(15))],
        },
    }
}

fn length(length: Length, cell: Pixels) -> gpui::Length {
    match length {
        Length::Cells(cells) => px(f32::from(cell) * cells).into(),
        Length::Px(value) => px(value).into(),
        Length::Percent(percent) => relative(percent.clamp(0., 100.) / 100.).into(),
        Length::Fill => relative(1.).into(),
        Length::Auto => gpui::Length::Auto,
    }
}

fn align_items(align: Align) -> AlignItems {
    match align {
        Align::Start | Align::Between => AlignItems::FlexStart,
        Align::Center => AlignItems::Center,
        Align::End => AlignItems::FlexEnd,
        Align::Stretch => AlignItems::Stretch,
    }
}

fn justify_content(align: Align) -> JustifyContent {
    match align {
        Align::Start | Align::Stretch => JustifyContent::FlexStart,
        Align::Center => JustifyContent::Center,
        Align::End => JustifyContent::FlexEnd,
        Align::Between => JustifyContent::SpaceBetween,
    }
}

/// The GPUI style of a node's box, and the colors it passes down.
fn box_style(
    style: &Style,
    metrics: &Metrics,
    colors: &Colors,
    inherited: Inherited,
) -> (StyleRefinement, Inherited) {
    let mut refined = StyleRefinement {
        display: Some(Display::Flex),
        flex_direction: Some(match style.axis {
            Axis::Row => FlexDirection::Row,
            Axis::Column => FlexDirection::Column,
        }),
        flex_grow: Some(style.grow.max(0.)),
        flex_shrink: Some(style.shrink.max(0.)),
        align_items: Some(align_items(style.align)),
        justify_content: Some(justify_content(style.justify)),
        ..StyleRefinement::default()
    };
    let gap = match style.axis {
        Axis::Row => metrics.horizontal(style.gap),
        Axis::Column => metrics.vertical(style.gap),
    };
    refined.gap = gpui::SizeRefinement {
        width: Some(gap.into()),
        height: Some(gap.into()),
    };
    refined.padding = EdgesRefinement {
        top: Some(metrics.vertical(style.padding.top).into()),
        right: Some(metrics.horizontal(style.padding.right).into()),
        bottom: Some(metrics.vertical(style.padding.bottom).into()),
        left: Some(metrics.horizontal(style.padding.left).into()),
    };
    let (width, height) = (metrics.cell.width, metrics.cell.height);
    refined.size = gpui::SizeRefinement {
        width: Some(length(style.width, width)),
        height: Some(length(style.height, height)),
    };
    refined.min_size = gpui::SizeRefinement {
        width: style.min_width.map(|value| length(value, width)),
        height: style.min_height.map(|value| length(value, height)),
    };
    refined.max_size = gpui::SizeRefinement {
        width: style.max_width.map(|value| length(value, width)),
        height: style.max_height.map(|value| length(value, height)),
    };
    let background = style
        .background
        .map(|color| resolve(colors, color, inherited.background));
    if let Some(background) = background {
        refined.background = Some(rgb(background).into());
    }
    let background = background.unwrap_or(inherited.background);
    if let Some(border) = style.border {
        let border_width = metrics.horizontal(style.border_width);
        refined.border_color = Some(rgb(resolve(colors, border, background)).into());
        refined.border_widths = EdgesRefinement {
            top: Some(border_width.into()),
            right: Some(border_width.into()),
            bottom: Some(border_width.into()),
            left: Some(border_width.into()),
        };
    }
    let radius = metrics.horizontal(style.radius);
    if radius > px(0.) {
        refined.corner_radii = CornersRefinement {
            top_left: Some(radius.into()),
            top_right: Some(radius.into()),
            bottom_right: Some(radius.into()),
            bottom_left: Some(radius.into()),
        };
    }
    let foreground = style.foreground.map_or(inherited.foreground, |color| {
        resolve(colors, color, background)
    });
    if style.foreground.is_some() {
        refined.text = Some(TextStyleRefinement {
            color: Some(rgb(foreground).into()),
            ..TextStyleRefinement::default()
        });
    }
    (
        refined,
        Inherited {
            foreground,
            background,
        },
    )
}

struct Builder<'a> {
    tree: &'a Arc<Tree>,
    cuts: &'a [Option<Cut>],
    colors: &'static Colors,
    metrics: Metrics,
    focused: Option<&'a str>,
    images: &'a HashMap<ImageKey, Result<Arc<RenderImage>, String>>,
    pages: &'a HashMap<String, Page>,
    scrolls: &'a mut HashMap<String, ScrollHandle>,
    entity: WeakEntity<PluginView>,
}

impl Builder<'_> {
    /// The element for node `index`, or none for text fitted away entirely.
    fn node(
        &mut self,
        index: usize,
        inherited: Inherited,
        depth: usize,
        in_scroll: bool,
    ) -> Option<AnyElement> {
        let tree: &Arc<Tree> = self.tree;
        let node = tree.nodes.get(index)?;
        if depth > MAX_DEPTH {
            return None;
        }
        if let Content::Text(_) = node.content
            && self
                .cuts
                .get(index)
                .copied()
                .flatten()
                .is_some_and(Cut::is_empty)
        {
            return None;
        }
        let style = tree.style(node);
        let (mut refined, inherited) = box_style(style, &self.metrics, self.colors, inherited);
        if in_scroll {
            // Children keep their size along a scroll axis, or nothing would scroll.
            refined.flex_shrink = Some(0.);
        }
        let mut element = div();
        element.style().refine(&refined);
        let element =
            match &node.content {
                Content::Container(children) => {
                    element.children(self.children(children, inherited, depth, false))
                }
                Content::Scroll(children) => {
                    let key = node_key(tree, index);
                    let handle = self.scrolls.entry(key.clone()).or_default().clone();
                    let children = self.children(children, inherited, depth, true);
                    let scroll = element.id(SharedString::from(key)).track_scroll(&handle);
                    let scroll = match style.axis {
                        Axis::Row => scroll.overflow_x_scroll(),
                        Axis::Column => scroll.overflow_y_scroll(),
                    };
                    return Some(self.finish(node, style, scroll.children(children)));
                }
                Content::Text(text) => {
                    let cut = self.cuts.get(index).copied().flatten();
                    self.text(element, text, cut, inherited)
                }
                Content::Bar(bar) => {
                    let ratio = if bar.ratio.is_nan() {
                        0.
                    } else {
                        bar.ratio.clamp(0., 1.)
                    };
                    let element = if style.height == Length::Auto {
                        element.h(self.metrics.text_size * 0.7)
                    } else {
                        element
                    };
                    element
                        .overflow_hidden()
                        .bg(rgb(resolve(self.colors, bar.track, inherited.background)))
                        .child(div().h_full().w(relative(ratio)).bg(rgb(resolve(
                            self.colors,
                            bar.fill,
                            inherited.background,
                        ))))
                }
                Content::Image(image) => match self.images.get(&ImageKey::of(&image.source)) {
                    Some(Ok(decoded)) => element.overflow_hidden().child(
                        img(decoded.clone())
                            .size_full()
                            .object_fit(match image.fit {
                                ImageFit::Contain => ObjectFit::Contain,
                                ImageFit::Cover => ObjectFit::Cover,
                                ImageFit::Fill => ObjectFit::Fill,
                            }),
                    ),
                    failed => element
                        .overflow_hidden()
                        .text_color(rgb(self.colors.error))
                        .child(match failed {
                            Some(Err(error)) => error.clone(),
                            _ => image.alt.clone(),
                        }),
                },
                Content::Canvas(canvas) => element.child(self.canvas(index, canvas, inherited)),
                Content::Html(_) => match self.pages.get(&node_key(tree, index)).map(|p| &p.view) {
                    Some(Ok(view)) => element.overflow_hidden().child(view.clone()),
                    Some(Err(error)) => element
                        .text_color(rgb(self.colors.error))
                        .child(error.clone()),
                    None => element,
                },
            };
        Some(match &node.id {
            Some(id) => self.finish(node, style, element.id(SharedString::from(id.clone()))),
            None => element.into_any_element(),
        })
    }

    fn children(
        &mut self,
        children: &[u32],
        inherited: Inherited,
        depth: usize,
        in_scroll: bool,
    ) -> Vec<AnyElement> {
        children
            .iter()
            .filter_map(|&child| self.node(child as usize, inherited, depth + 1, in_scroll))
            .collect()
    }

    /// Adds the click handler and focus ring to a node with an id.
    fn finish(&self, node: &Node, style: &Style, element: Stateful<Div>) -> AnyElement {
        let Some(id) = node.id.clone() else {
            return element.into_any_element();
        };
        let focused = node.focusable && self.focused == Some(id.as_str());
        let entity = self.entity.clone();
        element
            .when(focused, |element| {
                element.relative().child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_2()
                        .border_color(rgb(self.colors.accent))
                        .rounded(self.metrics.horizontal(style.radius)),
                )
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let id = id.clone();
                let _ = entity.update(cx, |view, cx| view.clicked(id, window, cx));
            })
            .into_any_element()
    }

    fn text(&self, element: Div, text: &TextNode, cut: Option<Cut>, inherited: Inherited) -> Div {
        let (content, highlights) = styled_runs(self.colors, &text.runs, cut, inherited);
        let element = match text.overflow {
            Overflow::Wrap => element.min_w_0(),
            _ => element.whitespace_nowrap().overflow_x_hidden().min_w_0(),
        };
        element.child(StyledText::new(content).with_highlights(highlights))
    }

    fn canvas(&self, index: usize, node: &CanvasNode, inherited: Inherited) -> impl IntoElement {
        let colors = self.colors;
        let paints: Vec<_> = node
            .shapes
            .iter()
            .map(|shape| {
                (
                    shape
                        .fill
                        .map(|color| rgb(resolve(colors, color, inherited.background))),
                    shape
                        .stroke
                        .map(|color| rgb(resolve(colors, color, inherited.background))),
                )
            })
            .collect();
        let tree = self.tree.clone();
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let Content::Canvas(node) = &tree.nodes[index].content else {
                    return;
                };
                paint_canvas(node, &paints, bounds, window);
            },
        )
        .size_full()
    }
}

/// Paints canvas shapes into `bounds`, stretching the view box over it when there is one.
fn paint_canvas(
    node: &CanvasNode,
    paints: &[(Option<Rgba>, Option<Rgba>)],
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let (scale_x, scale_y) = match node.view_box {
        Some(view) if view.width > 0. && view.height > 0. => (
            f32::from(bounds.size.width) / view.width,
            f32::from(bounds.size.height) / view.height,
        ),
        _ => (1., 1.),
    };
    let at = |p: domain::plugin::Point| {
        point(
            bounds.origin.x + px(p.x * scale_x),
            bounds.origin.y + px(p.y * scale_y),
        )
    };
    for (shape, (fill, stroke)) in node.shapes.iter().zip(paints) {
        let mut builders = Vec::with_capacity(2);
        if let Some(fill) = fill {
            builders.push((PathBuilder::fill(), *fill));
        }
        if let Some(stroke) = stroke {
            let width = px((shape.stroke_width * scale_x.min(scale_y)).max(0.));
            builders.push((PathBuilder::stroke(width), *stroke));
        }
        for (mut path, color) in builders {
            for op in &shape.ops {
                match *op {
                    PathOp::MoveTo(to) => path.move_to(at(to)),
                    PathOp::LineTo(to) => path.line_to(at(to)),
                    PathOp::QuadTo(control, to) => path.curve_to(at(to), at(control)),
                    PathOp::CubicTo(a, b, to) => path.cubic_bezier_to(at(to), at(a), at(b)),
                    PathOp::Close => path.close(),
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
    }
}

/// The shown text and its per-run highlights after `cut`. Each ellipsis takes the style of
/// the run next to it.
fn styled_runs(
    colors: &Colors,
    runs: &[Run],
    cut: Option<Cut>,
    inherited: Inherited,
) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let text = joined(runs);
    let cut = cut.unwrap_or(Cut {
        start: 0,
        end: text.len(),
        ellipsis_start: false,
        ellipsis_end: false,
    });
    let prefix = if cut.ellipsis_start { "…" } else { "" };
    let suffix = if cut.ellipsis_end { "…" } else { "" };
    let shown = format!("{prefix}{}{suffix}", &text[cut.start..cut.end]);
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(runs.len());
    let mut offset = 0;
    for run in runs {
        let range = offset..offset + run.text.len();
        offset = range.end;
        let (start, end) = (range.start.max(cut.start), range.end.min(cut.end));
        if start >= end {
            continue;
        }
        let shift = |at: usize| at - cut.start + prefix.len();
        highlights.push((shift(start)..shift(end), run_style(colors, run, inherited)));
    }
    if let Some(first) = highlights.first_mut() {
        first.0.start = 0;
    }
    if let Some(last) = highlights.last_mut() {
        last.0.end = shown.len();
    }
    // Plain runs need no highlight; dropping them keeps GPUI's run list short.
    highlights.retain(|(_, style)| *style != HighlightStyle::default());
    (shown, highlights)
}

fn run_style(colors: &Colors, run: &Run, inherited: Inherited) -> HighlightStyle {
    let background = run
        .bg
        .map(|color| resolve(colors, color, inherited.background));
    let under = background.unwrap_or(inherited.background);
    HighlightStyle {
        color: run
            .fg
            .map(|color| rgb(resolve(colors, color, under)).into()),
        background_color: background.map(|color| rgb(color).into()),
        font_weight: run.bold.then_some(FontWeight::BOLD),
        font_style: run.italic.then_some(FontStyle::Italic),
        underline: run.underline.then(|| UnderlineStyle {
            thickness: px(1.),
            ..UnderlineStyle::default()
        }),
        strikethrough: run.strikethrough.then(|| StrikethroughStyle {
            thickness: px(1.),
            ..StrikethroughStyle::default()
        }),
        ..HighlightStyle::default()
    }
}

mod fit;

#[cfg(test)]
mod tests;

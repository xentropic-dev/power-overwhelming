use super::*;
use domain::plugin::bottom_bar::{clip, shorten_path};
// `gpui::*` brings `gpui::test`, which would shadow the standard test attribute.
use core::prelude::v1::test;
use domain::plugin::{BarNode, Edges, Limits, MountKind, Shape, TextNode};
use gpui::{TestAppContext, VisualTestContext};
use std::{cell::RefCell, time::Instant};

const CELL: f32 = 8.;
const LINE: f32 = 16.;

fn metrics() -> Metrics {
    Metrics {
        cell: size(px(CELL), px(LINE)),
        font_family: "Courier",
        text_size: px(13.),
    }
}

fn colors() -> &'static Colors {
    &infrastructure::theme::default_scheme().colors
}

/// Builds trees in tests: nodes are pushed in any order and linked by index.
#[derive(Default)]
struct Fixture {
    tree: Tree,
}

impl Fixture {
    fn push(&mut self, node: Node, style: Option<Style>) -> u32 {
        let style = style.map(|style| {
            self.tree.styles.push(style);
            self.tree.styles.len() as u32 - 1
        });
        self.tree.nodes.push(Node { style, ..node });
        self.tree.nodes.len() as u32 - 1
    }

    fn container(&mut self, style: Style) -> u32 {
        self.push(Node::new(Content::Container(Vec::new())), Some(style))
    }

    fn adopt(&mut self, parent: u32, child: u32) {
        match &mut self.tree.nodes[parent as usize].content {
            Content::Container(children) | Content::Scroll(children) => children.push(child),
            _ => panic!("not a container"),
        }
    }

    fn text(&mut self, parent: u32, text: &str, overflow: Overflow, priority: u32) -> u32 {
        let node = self.push(
            Node::new(Content::Text(TextNode {
                runs: vec![Run {
                    text: text.into(),
                    ..Run::default()
                }],
                overflow,
                priority,
            })),
            None,
        );
        self.adopt(parent, node);
        node
    }

    fn id(&mut self, node: u32, id: &str, focusable: bool) {
        let node = &mut self.tree.nodes[node as usize];
        node.id = Some(id.into());
        node.focusable = focusable;
    }

    fn done(self) -> Tree {
        self.tree
            .validate(&Limits::default(), &MountKind::Panel)
            .expect("fixture trees are valid");
        self.tree
    }
}

fn row() -> Style {
    Style::default()
}

fn column() -> Style {
    Style {
        axis: Axis::Column,
        ..Style::default()
    }
}

/// The text each text node shows after fitting the tree into `cols` cells.
fn shown(tree: &Tree, cols: f32) -> Vec<String> {
    let cuts = fit(tree, &metrics(), cols);
    tree.nodes
        .iter()
        .zip(cuts)
        .filter_map(|(node, cut)| match &node.content {
            Content::Text(text) => Some(styled_runs(colors(), &text.runs, cut, inherited()).0),
            _ => None,
        })
        .collect()
}

fn inherited() -> Inherited {
    Inherited {
        foreground: colors().foreground,
        background: colors().background,
    }
}

#[test]
fn style_maps_cells_tokens_and_alignment() {
    let style = Style {
        axis: Axis::Column,
        gap: Dimension::Cells(1.),
        padding: Edges {
            top: Dimension::Cells(1.),
            right: Dimension::Px(3.),
            bottom: Dimension::Px(0.),
            left: Dimension::Cells(2.),
        },
        width: Length::Cells(10.),
        height: Length::Percent(50.),
        max_width: Some(Length::Fill),
        grow: 2.,
        shrink: 0.,
        align: Align::Stretch,
        justify: Align::Between,
        background: Some(Color::Token(ThemeToken::Accent)),
        foreground: Some(Color::Token(ThemeToken::Contrast)),
        border: Some(Color::Rgb(0xff12_3456)),
        border_width: Dimension::Px(1.),
        radius: Dimension::Px(4.),
        ..Style::default()
    };
    let (refined, passed) = box_style(&style, &metrics(), colors(), inherited());
    assert_eq!(refined.flex_direction, Some(FlexDirection::Column));
    assert_eq!(refined.gap.height, Some(px(LINE).into()));
    assert_eq!(refined.padding.top, Some(px(LINE).into()));
    assert_eq!(refined.padding.left, Some(px(2. * CELL).into()));
    assert_eq!(refined.padding.right, Some(px(3.).into()));
    assert_eq!(refined.size.width, Some(px(10. * CELL).into()));
    assert_eq!(refined.size.height, Some(relative(0.5).into()));
    assert_eq!(refined.max_size.width, Some(relative(1.).into()));
    assert_eq!(refined.flex_grow, Some(2.));
    assert_eq!(refined.flex_shrink, Some(0.));
    assert_eq!(refined.align_items, Some(AlignItems::Stretch));
    assert_eq!(refined.justify_content, Some(JustifyContent::SpaceBetween));
    assert_eq!(refined.background, Some(rgb(colors().accent).into()));
    assert_eq!(refined.border_color, Some(rgb(0x12_3456).into()));
    // Contrast picks ink that reads on the node's own background.
    assert_eq!(passed.background, colors().accent);
    assert_eq!(passed.foreground, colors().contrast(colors().accent));
}

#[test]
fn tokens_resolve_against_the_theme() {
    let colors = colors();
    let token = |name| Color::Token(ThemeToken::parse(name).unwrap());
    assert_eq!(resolve(colors, token("muted"), 0), colors.muted);
    assert_eq!(resolve(colors, token("link"), 0), colors.link);
    assert_eq!(resolve(colors, token("bright-blue"), 0), colors.indexed[12]);
    assert_eq!(resolve(colors, token("red"), 0), colors.indexed[1]);
    assert_eq!(resolve(colors, Color::Rgb(0xaa00_ff00), 0), 0x00ff00);
}

#[test]
fn run_styles_and_ellipses_carry_over() {
    let runs = vec![
        Run {
            text: "bold ".into(),
            bold: true,
            ..Run::default()
        },
        Run {
            text: "plain".into(),
            ..Run::default()
        },
        Run {
            text: " red".into(),
            fg: Some(Color::Token(ThemeToken::Error)),
            underline: true,
            ..Run::default()
        },
    ];
    let text = joined(&runs);
    let cut = Cut::of(&text, 8, Overflow::EllipsisEnd);
    let (shown, highlights) = styled_runs(colors(), &runs, Some(cut), inherited());
    assert_eq!(shown, "bold pl…");
    // The plain run needs no highlight; the bold one starts the line.
    assert_eq!(highlights.len(), 1);
    assert_eq!(highlights[0].0, 0..5);
    assert_eq!(highlights[0].1.font_weight, Some(FontWeight::BOLD));

    let cut = Cut::of(&text, 6, Overflow::EllipsisStart);
    let (shown, highlights) = styled_runs(colors(), &runs, Some(cut), inherited());
    assert_eq!(shown, "…n red");
    // The leading ellipsis takes the style of the run after it.
    assert_eq!(highlights.len(), 1);
    assert_eq!(highlights[0].0, "…n".len()..shown.len());
    assert_eq!(
        highlights[0].1.color,
        Some(rgb(colors().error).into()),
        "the red run keeps its color"
    );
    assert!(highlights[0].1.underline.is_some());
}

#[test]
fn overflow_rules_cut_like_the_bottom_bar() {
    let path = "/some/long/path/to/worktree";
    let cut = |budget, overflow| {
        let cut = Cut::of(path, budget, overflow);
        let (shown, _) = styled_runs(
            colors(),
            &[Run {
                text: path.into(),
                ..Run::default()
            }],
            Some(cut),
            inherited(),
        );
        shown
    };
    assert_eq!(cut(12, Overflow::Clip), "/some/long/p");
    assert_eq!(cut(12, Overflow::EllipsisEnd), "/some/long/…");
    assert_eq!(cut(12, Overflow::EllipsisStart), "…/worktree");
    assert_eq!(cut(5, Overflow::EllipsisStart), "…tree");
    assert_eq!(cut(40, Overflow::EllipsisStart), path);
    assert_eq!(cut(4, Overflow::Wrap), path);
    // The same budgets through the bottom bar's own helpers.
    assert_eq!(shorten_path(path, 12), "…/worktree");
    assert_eq!(clip(path, 12, false), "/some/long/…");
}

#[test]
fn low_priority_text_shrinks_first() {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Fill,
        gap: Dimension::Cells(1.),
        ..row()
    });
    fixture.text(root, "Context", Overflow::EllipsisEnd, 2);
    fixture.text(
        root,
        "/some/long/path/to/worktree",
        Overflow::EllipsisStart,
        0,
    );
    fixture.text(root, "Provider", Overflow::EllipsisEnd, 1);
    let tree = fixture.done();

    // Everything fits: 7 + 27 + 8 + 2 gaps.
    assert_eq!(
        shown(&tree, 44.),
        ["Context", "/some/long/path/to/worktree", "Provider"]
    );
    // The path gives up folders before anything else shrinks.
    assert_eq!(shown(&tree, 30.), ["Context", "…/to/worktree", "Provider"]);
    assert_eq!(shown(&tree, 27.), ["Context", "…/worktree", "Provider"]);
    // Priority 0 gives up everything it has before priority 1 shrinks.
    assert_eq!(shown(&tree, 24.), ["Context", "…rktree", "Provider"]);
    assert_eq!(shown(&tree, 16.), ["Context", "", "Provider"]);
    assert_eq!(shown(&tree, 12.), ["Context", "", "Pro…"]);
}

#[test]
fn same_priority_text_shrinks_in_the_bottom_bar_order() {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Fill,
        gap: Dimension::Cells(1.),
        ..row()
    });
    fixture.text(root, "Context", Overflow::EllipsisEnd, 0);
    fixture.text(
        root,
        "/some/long/path/to/worktree",
        Overflow::EllipsisStart,
        0,
    );
    fixture.text(root, "Provider", Overflow::EllipsisEnd, 0);
    let tree = fixture.done();
    // Folders go first, then ordinary text from the end, and only then the file name.
    assert_eq!(shown(&tree, 27.), ["Context", "…/worktree", "Provider"]);
    assert_eq!(shown(&tree, 23.), ["Context", "…/worktree", "Pro…"]);
    // Provider and its gap go, then Context shrinks; the file name stays whole.
    assert_eq!(shown(&tree, 14.), ["Co…", "…/worktree", ""]);
    assert_eq!(shown(&tree, 8.), ["", "worktree", ""]);
    assert_eq!(shown(&tree, 6.), ["", "…ktree", ""]);
}

#[test]
fn text_that_cannot_shrink_keeps_its_width() {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Fill,
        ..row()
    });
    let keep = fixture.push(
        Node::new(Content::Text(TextNode {
            runs: vec![Run {
                text: "Keep me whole".into(),
                ..Run::default()
            }],
            overflow: Overflow::EllipsisEnd,
            priority: 0,
        })),
        Some(Style {
            shrink: 0.,
            ..Style::default()
        }),
    );
    fixture.adopt(root, keep);
    fixture.text(root, "Shrinks instead", Overflow::EllipsisEnd, 5);
    let tree = fixture.done();
    assert_eq!(shown(&tree, 20.), ["Keep me whole", "Shrink…"]);
}

#[test]
fn text_fitted_away_drops_out_with_its_gap() {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Fill,
        gap: Dimension::Cells(3.),
        ..row()
    });
    fixture.text(root, "Always", Overflow::Clip, 9);
    fixture.text(root, "optional", Overflow::Clip, 0);
    let tree = fixture.done();
    // 6 + 3 + 8 = 17; at 8 cells the optional text and its gap go.
    let cuts = fit(&tree, &metrics(), 8.);
    assert!(cuts[2].is_some_and(Cut::is_empty));
    assert_eq!(shown(&tree, 8.), ["Always", ""]);
}

#[test]
fn text_in_a_column_fits_the_column_width() {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Cells(10.),
        padding: Edges {
            left: Dimension::Cells(1.),
            right: Dimension::Cells(1.),
            ..Edges::default()
        },
        ..column()
    });
    fixture.text(root, "A rather long line", Overflow::EllipsisEnd, 0);
    fixture.text(root, "short", Overflow::EllipsisEnd, 0);
    fixture.text(root, "Wraps instead of cutting", Overflow::Wrap, 0);
    let tree = fixture.done();
    assert_eq!(
        shown(&tree, 80.),
        ["A rathe…", "short", "Wraps instead of cutting"]
    );
}

#[test]
fn nested_rows_shrink_with_their_parent_row() {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Fill,
        ..row()
    });
    let left = fixture.container(row());
    fixture.adopt(root, left);
    fixture.text(left, "left side", Overflow::EllipsisEnd, 0);
    fixture.text(root, "right side", Overflow::EllipsisEnd, 1);
    let tree = fixture.done();
    assert_eq!(shown(&tree, 15.), ["left…", "right side"]);
}

/// Hosts a view in a window and records what it reports.
struct Harness {
    view: Entity<PluginView>,
    events: Rc<RefCell<Vec<PluginViewEvent>>>,
}

impl Harness {
    /// Reported events other than size changes.
    fn reported(&self) -> Vec<PluginViewEvent> {
        self.events
            .borrow()
            .iter()
            .filter(|event| !matches!(event, PluginViewEvent::Resized { .. }))
            .cloned()
            .collect()
    }
}

struct Host(Entity<PluginView>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().child(self.0.clone())
    }
}

fn open(cx: &mut TestAppContext, tree: Tree) -> (Harness, &mut VisualTestContext) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let recorded = events.clone();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|_| {
            PluginView::new(colors(), metrics(), move |event, _, _| {
                recorded.borrow_mut().push(event.clone());
            })
        });
        view.update(cx, |view, cx| view.set_tree(Arc::new(tree), window, cx));
        Host(view)
    });
    cx.run_until_parked();
    let view = host.read_with(cx, |host, _| host.0.clone());
    (Harness { view, events }, cx)
}

/// A column of `count` focusable rows, `item-0` up, inside a scroll node.
fn list(count: usize) -> Tree {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Fill,
        height: Length::Fill,
        ..column()
    });
    let title = fixture.text(root, "Title", Overflow::Clip, 0);
    fixture.id(title, "title", false);
    let scroll = fixture.push(
        Node::new(Content::Scroll(Vec::new())),
        Some(Style {
            width: Length::Fill,
            height: Length::Fill,
            ..column()
        }),
    );
    fixture.id(scroll, "list", false);
    fixture.adopt(root, scroll);
    for index in 0..count {
        let item = fixture.container(Style {
            height: Length::Cells(1.),
            ..row()
        });
        fixture.id(item, &format!("item-{index}"), true);
        fixture.adopt(scroll, item);
        fixture.text(item, &format!("Item {index}"), Overflow::EllipsisEnd, 0);
    }
    fixture.done()
}

#[gpui::test]
fn focus_follows_document_order_and_wraps(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx, list(3));
    let step = |forward, cx: &mut VisualTestContext| {
        harness
            .view
            .update_in(cx, |view, window, cx| view.focus_step(forward, window, cx))
    };
    assert_eq!(step(true, cx).as_deref(), Some("item-0"));
    assert_eq!(step(true, cx).as_deref(), Some("item-1"));
    assert_eq!(step(true, cx).as_deref(), Some("item-2"));
    assert_eq!(step(true, cx).as_deref(), Some("item-0"));
    assert_eq!(step(false, cx).as_deref(), Some("item-2"));
    assert_eq!(
        harness.reported(),
        ["item-0", "item-1", "item-2", "item-0", "item-2"]
            .map(|id| PluginViewEvent::Focus(id.into())),
        "every user move is reported"
    );

    // A plugin's focus effect moves focus without echoing an event back.
    harness.events.borrow_mut().clear();
    let applied = harness.view.update(cx, |view, cx| {
        view.apply(&Effect::Focus("item-1".into()), cx)
    });
    assert!(applied);
    assert_eq!(
        harness
            .view
            .read_with(cx, |view, _| view.focused().map(str::to_owned))
            .as_deref(),
        Some("item-1")
    );
    assert!(harness.reported().is_empty());
    // Only focusable ids take focus.
    assert!(!harness.view.update(cx, |view, cx| view.focus("title", cx)));

    // A new tree without the focused node clears focus.
    harness.view.update_in(cx, |view, window, cx| {
        view.set_tree(Arc::new(list(1)), window, cx)
    });
    assert_eq!(
        harness
            .view
            .read_with(cx, |view, _| view.focused().map(str::to_owned)),
        None
    );
}

#[gpui::test]
fn clicks_report_the_innermost_id_and_focus_it(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx, list(3));
    cx.run_until_parked();
    // The title row is one line; item-1 is the second line of the list below it.
    cx.simulate_click(point(px(CELL * 2.), px(LINE * 2.5)), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        harness.reported(),
        [
            PluginViewEvent::Focus("item-1".into()),
            PluginViewEvent::Click("item-1".into())
        ]
    );
}

#[gpui::test]
fn resizing_reports_the_size_in_cells(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx, list(1));
    cx.run_until_parked();
    let (cols, rows) = harness.view.read_with(cx, |view, _| view.size());
    assert!(cols > 0 && rows > 0);
    assert!(
        harness
            .events
            .borrow()
            .contains(&PluginViewEvent::Resized { cols, rows })
    );
}

#[gpui::test]
fn scroll_into_view_reveals_a_node_below_the_fold(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx, list(400));
    cx.run_until_parked();
    let offset = |cx: &mut VisualTestContext| {
        harness
            .view
            .read_with(cx, |view, _| view.scrolls["list"].offset().y)
    };
    assert_eq!(offset(cx), px(0.));
    assert!(
        harness
            .view
            .update(cx, |view, _| view.scroll_into_view("item-300"))
    );
    harness.view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let after = offset(cx);
    assert!(after < px(-(LINE * 200.)), "scrolled down to {after:?}");

    // The offset survives a new tree, and an unknown id is refused.
    harness.view.update_in(cx, |view, window, cx| {
        view.set_tree(Arc::new(list(401)), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(offset(cx), after);
    assert!(
        !harness
            .view
            .update(cx, |view, _| view.scroll_into_view("missing"))
    );
}

/// A 1x1 PNG.
fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn with_image(bytes: Vec<u8>, label: &str) -> Tree {
    let mut fixture = Fixture::default();
    let root = fixture.container(column());
    let image = fixture.push(
        Node::new(Content::Image(domain::plugin::ImageNode {
            source: ImageSource::Bytes(bytes),
            fit: ImageFit::Contain,
            alt: "logo".into(),
        })),
        Some(Style {
            width: Length::Cells(4.),
            height: Length::Cells(2.),
            ..Style::default()
        }),
    );
    fixture.adopt(root, image);
    fixture.text(root, label, Overflow::Clip, 0);
    fixture.done()
}

#[gpui::test]
fn unchanged_images_are_not_decoded_again(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx, with_image(png(), "one"));
    let image = |cx: &mut VisualTestContext| {
        harness.view.read_with(cx, |view, _| {
            assert_eq!(view.images.len(), 1);
            view.images.values().next().unwrap().clone().unwrap()
        })
    };
    let first = image(cx);
    harness.view.update_in(cx, |view, window, cx| {
        view.set_tree(Arc::new(with_image(png(), "two")), window, cx)
    });
    assert!(Arc::ptr_eq(&first, &image(cx)), "same bytes, same image");

    let mut other = png();
    other.extend_from_slice(b"trailing bytes change the key");
    harness.view.update_in(cx, |view, window, cx| {
        view.set_tree(Arc::new(with_image(other, "three")), window, cx)
    });
    assert!(!Arc::ptr_eq(&first, &image(cx)), "new bytes, new image");
}

#[gpui::test]
fn path_images_load_through_the_callers_scope(cx: &mut TestAppContext) {
    let tree = {
        let mut tree = with_image(Vec::new(), "x");
        if let Content::Image(image) = &mut tree.nodes[1].content {
            image.source = ImageSource::Path("/scope/logo.png".into());
        }
        tree
    };
    let (harness, cx) = open(cx, Tree::default_root());
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    harness.view.update_in(cx, |view, window, cx| {
        view.files = Some(Arc::new(move |path: &str| {
            log.lock().unwrap().push(path.to_owned());
            Ok(png())
        }));
        view.set_tree(Arc::new(tree), window, cx);
    });
    // Path images load off the GUI thread.
    cx.run_until_parked();
    assert_eq!(*asked.lock().unwrap(), ["/scope/logo.png"]);
    harness.view.read_with(cx, |view, _| {
        assert!(view.images.values().all(Result::is_ok));
    });
}

trait DefaultRoot {
    fn default_root() -> Self;
}

impl DefaultRoot for Tree {
    fn default_root() -> Self {
        Tree {
            nodes: vec![Node::new(Content::Container(Vec::new()))],
            styles: Vec::new(),
        }
    }
}

/// A dashboard-like tree of 500 nodes: rows of labels, bars and a canvas join.
fn large_tree() -> Tree {
    let mut fixture = Fixture::default();
    let root = fixture.container(Style {
        width: Length::Fill,
        gap: Dimension::Px(2.),
        ..column()
    });
    let mut count = 1;
    let mut index = 0;
    while count + 6 <= 500 {
        let line = fixture.container(Style {
            width: Length::Fill,
            gap: Dimension::Cells(1.),
            align: Align::Center,
            ..row()
        });
        fixture.id(line, &format!("row-{index}"), true);
        fixture.adopt(root, line);
        fixture.text(line, &format!("Session {index}"), Overflow::EllipsisEnd, 2);
        fixture.text(
            line,
            &format!("/home/user/src/project/worktrees/branch-{index}"),
            Overflow::EllipsisStart,
            0,
        );
        let bar = fixture.push(
            Node::new(Content::Bar(BarNode {
                ratio: index as f32 / 100.,
                fill: Color::Token(ThemeToken::Accent),
                track: Color::Token(ThemeToken::Raised),
            })),
            Some(Style {
                width: Length::Cells(10.),
                ..Style::default()
            }),
        );
        fixture.adopt(line, bar);
        let join = fixture.push(
            Node::new(Content::Canvas(CanvasNode {
                view_box: Some(domain::plugin::Size {
                    width: 1.,
                    height: 1.,
                }),
                shapes: vec![Shape {
                    ops: vec![
                        PathOp::MoveTo(domain::plugin::Point { x: 0., y: 0. }),
                        PathOp::LineTo(domain::plugin::Point { x: 1., y: 0.5 }),
                        PathOp::LineTo(domain::plugin::Point { x: 0., y: 1. }),
                        PathOp::Close,
                    ],
                    fill: Some(Color::Token(ThemeToken::Surface)),
                    ..Shape::default()
                }],
            })),
            Some(Style {
                width: Length::Px(11.),
                height: Length::Cells(1.),
                ..Style::default()
            }),
        );
        fixture.adopt(line, join);
        fixture.text(line, "idle", Overflow::Clip, 1);
        count += 6;
        index += 1;
    }
    while count < 500 {
        fixture.text(root, "footer", Overflow::Clip, 0);
        count += 1;
    }
    let tree = fixture.done();
    assert_eq!(tree.nodes.len(), 500);
    tree
}

#[gpui::test]
fn a_500_node_tree_builds_within_a_frame(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx, large_tree());
    // Fit at a width that makes every row shrink, then build elements, as a fresh tree's
    // first frame does.
    let elapsed = harness.view.update(cx, |view, cx| {
        view.cols = 40;
        let mut best = std::time::Duration::MAX;
        for _ in 0..5 {
            view.fitted = None;
            let start = Instant::now();
            let element = view.build(cx);
            best = best.min(start.elapsed());
            drop(element);
        }
        best
    });
    eprintln!("500-node tree built in {elapsed:?}");
    if !cfg!(debug_assertions) {
        assert!(elapsed.as_secs_f64() < 0.004, "built in {elapsed:?}");
    }
}

use super::*;

#[test]
fn flattens_in_document_order_and_preserves_ids_and_focus() {
    let tree = col([
        row([text("Heading"), bar(0.5, theme::ACCENT, theme::MUTED)]),
        scroll([
            text("First").id("first").focusable(),
            text("Second").id("second").focusable(),
        ])
        .id("list"),
        html("<p>Footer</p>", None),
    ])
    .id("root")
    .build();

    assert_eq!(tree.nodes[0].content, Content::Container(vec![1, 4, 7]));
    assert_eq!(tree.nodes[1].content, Content::Container(vec![2, 3]));
    assert!(matches!(tree.nodes[2].content, Content::Text(_)));
    assert!(matches!(tree.nodes[3].content, Content::Bar(_)));
    assert_eq!(tree.nodes[4].content, Content::Scroll(vec![5, 6]));
    assert!(matches!(tree.nodes[7].content, Content::Html(_)));

    let ids_and_focus: Vec<_> = tree
        .nodes
        .iter()
        .map(|node| (node.id.as_deref(), node.focusable))
        .collect();
    assert_eq!(
        ids_and_focus,
        [
            (Some("root"), false),
            (None, false),
            (None, false),
            (None, false),
            (Some("list"), false),
            (Some("first"), true),
            (Some("second"), true),
            (None, false),
        ]
    );
}

#[test]
fn shares_equal_styles_and_omits_default_styles() {
    let tree = col([
        text("Plain"),
        text("First accent").foreground(theme::ACCENT),
        text("Second accent").style(Style {
            foreground: Some(theme::ACCENT.into()),
            ..Style::default()
        }),
        scroll([]).id("empty"),
    ])
    .build();

    assert_eq!(tree.styles.len(), 2);
    assert_eq!(tree.styles[0].axis, Axis::Column);
    assert_eq!(tree.styles[1].foreground, Some(theme::ACCENT.into()));
    assert_eq!(tree.nodes[0].style, Some(0));
    assert_eq!(tree.nodes[1].style, None);
    assert_eq!(tree.nodes[2].style, Some(1));
    assert_eq!(tree.nodes[3].style, Some(1));
    assert_eq!(tree.nodes[4].style, Some(0));
    assert_eq!(tree.nodes[4].content, Content::Scroll(vec![]));
}

#[test]
fn keeps_leaf_payloads() {
    let styled_runs = [Run {
        bold: true,
        ..run("Important")
    }];
    let tree = row([
        runs(styled_runs.clone()),
        image(ImageSource::Bytes(vec![1, 2]), ImageFit::Cover, "Example"),
        canvas(
            [],
            Some(Size {
                width: 10.0,
                height: 20.0,
            }),
        ),
    ])
    .build();

    assert_eq!(
        tree.nodes[1].content,
        Content::Text(TextNode {
            runs: styled_runs.into(),
            overflow: Overflow::Clip,
            priority: 0,
        })
    );
    assert_eq!(
        tree.nodes[2].content,
        Content::Image(ImageNode {
            source: ImageSource::Bytes(vec![1, 2]),
            fit: ImageFit::Cover,
            alt: "Example".into(),
        })
    );
    assert_eq!(
        tree.nodes[3].content,
        Content::Canvas(CanvasNode {
            view_box: Some(Size {
                width: 10.0,
                height: 20.0
            }),
            shapes: vec![],
        })
    );
}

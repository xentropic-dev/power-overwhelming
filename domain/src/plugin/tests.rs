use super::*;
use std::path::{Path, PathBuf};

fn text(value: &str) -> Node {
    Node::new(Content::Text(TextNode {
        runs: vec![Run {
            text: value.into(),
            ..Run::default()
        }],
        ..TextNode::default()
    }))
}

fn container(children: Vec<u32>) -> Node {
    Node::new(Content::Container(children))
}

fn tree(nodes: Vec<Node>) -> Tree {
    Tree {
        nodes,
        styles: Vec::new(),
    }
}

fn html() -> Node {
    Node::new(Content::Html(HtmlNode {
        document: "<p>hi</p>".into(),
        base_dir: None,
    }))
}

const PANEL: MountKind = MountKind::Panel;

#[test]
fn accepts_a_simple_tree() {
    let tree = tree(vec![container(vec![1, 2]), text("a"), text("b")]);
    assert_eq!(tree.validate(&Limits::default(), &PANEL), Ok(()));
}

#[test]
fn rejects_an_empty_tree() {
    assert_eq!(
        Tree::default().validate(&Limits::default(), &PANEL),
        Err(TreeError::Empty)
    );
}

#[test]
fn rejects_too_many_nodes() {
    let limits = Limits {
        max_nodes: 2,
        ..Limits::default()
    };
    let tree = tree(vec![container(vec![1, 2]), text("a"), text("b")]);
    assert_eq!(
        tree.validate(&limits, &PANEL),
        Err(TreeError::TooManyNodes { count: 3, max: 2 })
    );
}

#[test]
fn limits_even_unused_styles() {
    let mut tree = tree(vec![container(vec![])]);
    tree.styles = vec![Style::default(); 2];
    let mut limits = Limits {
        max_styles: 2,
        ..Limits::default()
    };
    assert_eq!(tree.validate(&limits, &PANEL), Ok(()));
    limits.max_styles = 1;
    assert_eq!(
        tree.validate(&limits, &PANEL),
        Err(TreeError::TooManyStyles { count: 2, max: 1 })
    );
}

#[test]
fn rejects_child_out_of_range() {
    let tree = tree(vec![container(vec![1, 5]), text("a")]);
    assert_eq!(
        tree.validate(&Limits::default(), &PANEL),
        Err(TreeError::ChildOutOfRange {
            parent: 0,
            child: 5
        })
    );
}

#[test]
fn rejects_cycles_and_shared_children() {
    let to_root = tree(vec![container(vec![1]), container(vec![0])]);
    assert_eq!(
        to_root.validate(&Limits::default(), &PANEL),
        Err(TreeError::SharedChild { child: 0 })
    );
    let shared = tree(vec![container(vec![1, 2]), container(vec![2]), text("a")]);
    assert_eq!(
        shared.validate(&Limits::default(), &PANEL),
        Err(TreeError::SharedChild { child: 2 })
    );
    let self_loop = tree(vec![container(vec![1]), container(vec![1])]);
    assert_eq!(
        self_loop.validate(&Limits::default(), &PANEL),
        Err(TreeError::SharedChild { child: 1 })
    );
}

#[test]
fn rejects_a_detached_cycle() {
    // 1 and 2 point at each other, each with one parent, but the root reaches neither.
    let tree = tree(vec![
        container(vec![]),
        container(vec![2]),
        container(vec![1]),
    ]);
    assert_eq!(
        tree.validate(&Limits::default(), &PANEL),
        Err(TreeError::Unreachable { node: 1 })
    );
}

#[test]
fn rejects_unreachable_nodes() {
    let tree = tree(vec![container(vec![1]), text("a"), text("lost")]);
    assert_eq!(
        tree.validate(&Limits::default(), &PANEL),
        Err(TreeError::Unreachable { node: 2 })
    );
}

#[test]
fn limits_depth() {
    let chain = tree(vec![
        container(vec![1]),
        container(vec![2]),
        container(vec![3]),
        text("deep"),
    ]);
    let limits = |max_depth| Limits {
        max_depth,
        ..Limits::default()
    };
    assert_eq!(chain.validate(&limits(4), &PANEL), Ok(()));
    assert_eq!(
        chain.validate(&limits(3), &PANEL),
        Err(TreeError::TooDeep { max: 3 })
    );
}

#[test]
fn limits_text_bytes_including_html() {
    let limits = Limits {
        max_text_bytes: 8,
        ..Limits::default()
    };
    let short = tree(vec![container(vec![1]), text("12345678")]);
    assert_eq!(short.validate(&limits, &PANEL), Ok(()));
    let long = tree(vec![container(vec![1, 2]), text("12345"), text("6789")]);
    assert_eq!(
        long.validate(&limits, &PANEL),
        Err(TreeError::TooMuchText { bytes: 9, max: 8 })
    );
    let page = tree(vec![html()]);
    assert_eq!(
        page.validate(&limits, &PANEL),
        Err(TreeError::TooMuchText { bytes: 9, max: 8 })
    );
}

#[test]
fn limits_empty_text_runs_across_nodes() {
    let empty = || text("");
    let tree = tree(vec![container(vec![1, 2]), empty(), empty()]);
    let mut limits = Limits {
        max_text_bytes: 0,
        max_text_runs: 2,
        ..Limits::default()
    };
    assert_eq!(tree.validate(&limits, &PANEL), Ok(()));
    limits.max_text_runs = 1;
    assert_eq!(
        tree.validate(&limits, &PANEL),
        Err(TreeError::TooManyTextRuns { count: 2, max: 1 })
    );
}

#[test]
fn limits_image_bytes() {
    let limits = Limits {
        max_image_bytes: 4,
        ..Limits::default()
    };
    let image = |bytes: usize| {
        tree(vec![Node::new(Content::Image(ImageNode {
            source: ImageSource::Bytes(vec![0; bytes]),
            fit: ImageFit::Contain,
            alt: String::new(),
        }))])
    };
    assert_eq!(image(4).validate(&limits, &PANEL), Ok(()));
    assert_eq!(
        image(5).validate(&limits, &PANEL),
        Err(TreeError::TooManyImageBytes { bytes: 5, max: 4 })
    );
}

#[test]
fn limits_canvas_path_ops() {
    let limits = Limits {
        max_path_ops: 2,
        ..Limits::default()
    };
    let canvas = tree(vec![Node::new(Content::Canvas(CanvasNode {
        view_box: Some(Size {
            width: 1.0,
            height: 1.0,
        }),
        shapes: vec![Shape {
            ops: vec![
                PathOp::MoveTo(Point::default()),
                PathOp::LineTo(Point { x: 1.0, y: 0.5 }),
                PathOp::Close,
            ],
            fill: Some(Color::Token(ThemeToken::Accent)),
            ..Shape::default()
        }],
    }))]);
    assert_eq!(
        canvas.validate(&limits, &PANEL),
        Err(TreeError::TooManyPathOps { count: 3, max: 2 })
    );
}

#[test]
fn limits_empty_canvas_shapes_across_nodes() {
    let empty = || {
        Node::new(Content::Canvas(CanvasNode {
            shapes: vec![Shape::default()],
            ..CanvasNode::default()
        }))
    };
    let tree = tree(vec![container(vec![1, 2]), empty(), empty()]);
    let mut limits = Limits {
        max_path_ops: 0,
        max_canvas_shapes: 2,
        ..Limits::default()
    };
    assert_eq!(tree.validate(&limits, &PANEL), Ok(()));
    limits.max_canvas_shapes = 1;
    assert_eq!(
        tree.validate(&limits, &PANEL),
        Err(TreeError::TooManyCanvasShapes { count: 2, max: 1 })
    );
}

#[test]
fn checks_ids_and_focus() {
    let mut duplicate = tree(vec![container(vec![1, 2]), text("a"), text("b")]);
    duplicate.nodes[1].id = Some("row".into());
    duplicate.nodes[2].id = Some("row".into());
    assert_eq!(
        duplicate.validate(&Limits::default(), &PANEL),
        Err(TreeError::DuplicateId("row".into()))
    );

    let mut anonymous = tree(vec![container(vec![1]), text("a")]);
    anonymous.nodes[1].focusable = true;
    assert_eq!(
        anonymous.validate(&Limits::default(), &PANEL),
        Err(TreeError::FocusableWithoutId { node: 1 })
    );

    let mut empty = tree(vec![text("a")]);
    empty.nodes[0].id = Some(String::new());
    assert_eq!(
        empty.validate(&Limits::default(), &PANEL),
        Err(TreeError::EmptyId { node: 0 })
    );
}

#[test]
fn checks_style_indexes() {
    let mut styled = tree(vec![container(vec![1]), text("a")]);
    styled.styles.push(Style {
        grow: 1.0,
        ..Style::default()
    });
    styled.nodes[1].style = Some(0);
    assert_eq!(styled.validate(&Limits::default(), &PANEL), Ok(()));
    assert_eq!(styled.style(&styled.nodes[1]).grow, 1.0);
    assert_eq!(styled.style(&styled.nodes[0]), &Style::default());

    styled.nodes[0].style = Some(1);
    assert_eq!(
        styled.validate(&Limits::default(), &PANEL),
        Err(TreeError::StyleOutOfRange { node: 0, style: 1 })
    );
}

#[test]
fn html_only_in_panels_and_previews() {
    let page = tree(vec![container(vec![1]), html()]);
    let preview = MountKind::Preview {
        extensions: vec!["md".into()],
    };
    assert_eq!(page.validate(&Limits::default(), &PANEL), Ok(()));
    assert_eq!(page.validate(&Limits::default(), &preview), Ok(()));
    assert_eq!(
        page.validate(&Limits::default(), &MountKind::TerminalBottom),
        Err(TreeError::HtmlNotAllowed { node: 1 })
    );
}

#[test]
fn lists_local_paths_and_focus_order() {
    let mut nodes = vec![
        container(vec![1, 3]),
        container(vec![2]),
        Node::new(Content::Image(ImageNode {
            source: ImageSource::Path("/docs/a.png".into()),
            fit: ImageFit::Contain,
            alt: String::new(),
        })),
        Node::new(Content::Html(HtmlNode {
            document: String::new(),
            base_dir: Some("/docs".into()),
        })),
    ];
    for (index, id) in [(3, "page"), (1, "list"), (2, "image")] {
        nodes[index].id = Some(id.into());
        nodes[index].focusable = true;
    }
    let tree = tree(nodes);
    assert_eq!(
        tree.local_paths().collect::<Vec<_>>(),
        ["/docs/a.png", "/docs"]
    );
    assert_eq!(tree.focus_order(), ["list", "image", "page"]);
}

#[test]
fn focus_traversal_terminates_on_a_raw_cycle() {
    let mut tree = tree(vec![container(vec![1]), container(vec![0])]);
    for (node, id) in tree.nodes.iter_mut().zip(["first", "second"]) {
        node.id = Some(id.into());
        node.focusable = true;
    }
    assert_eq!(tree.focus_order(), ["first", "second"]);
}

#[test]
fn theme_tokens_round_trip() {
    for name in [
        "foreground",
        "accent",
        "contrast",
        "error",
        "black",
        "white",
        "bright-black",
        "bright-cyan",
    ] {
        let token = ThemeToken::parse(name).expect(name);
        assert_eq!(token.name(), name);
    }
    assert_eq!(ThemeToken::parse("bright-cyan"), Some(ThemeToken::Ansi(14)));
    assert_eq!(ThemeToken::parse("purple"), None);
    assert_eq!(ThemeToken::parse("bright-accent"), None);
}

fn manifest() -> Manifest {
    Manifest {
        name: "dashboard".into(),
        version: "0.2.0".into(),
        mounts: vec![Mount {
            id: "main".into(),
            title: "Dashboard".into(),
            kind: MountKind::Panel,
        }],
        commands: vec![
            PluginCommand {
                id: "dashboard.open".into(),
                title: "Open dashboard".into(),
                description: "Show runs, usage and boxes.".into(),
                scope: CommandScope::Box,
                default_keys: vec!["o".into()],
            },
            PluginCommand {
                id: "dashboard.down".into(),
                title: "Down".into(),
                description: "Select the next row.".into(),
                scope: CommandScope::Mount("main".into()),
                default_keys: vec!["j".into(), "down".into()],
            },
        ],
        capabilities: vec![Capability::QueryOverview, Capability::RunCommands],
        settings: Some(PluginSettings {
            key: "dashboard".into(),
            defaults_json: "{}".into(),
        }),
    }
}

#[test]
fn accepts_a_valid_manifest() {
    assert_eq!(manifest().validate(), Ok(()));
}

#[test]
fn rejects_bad_names() {
    for name in ["", "Dashboard", "1bar", "power_bar", "a.b"] {
        let mut bad = manifest();
        bad.name = name.into();
        assert_eq!(bad.validate(), Err(ManifestError::InvalidName(name.into())));
    }
}

#[test]
fn commands_are_namespaced_and_scoped_to_known_mounts() {
    let mut foreign = manifest();
    foreign.commands[0].id = "power-bar.open".into();
    assert_eq!(
        foreign.validate(),
        Err(ManifestError::UnprefixedCommand {
            id: "power-bar.open".into(),
            prefix: "dashboard.".into()
        })
    );

    let mut twice = manifest();
    twice.commands[1].id = "dashboard.open".into();
    assert_eq!(
        twice.validate(),
        Err(ManifestError::DuplicateCommand("dashboard.open".into()))
    );

    let mut unknown = manifest();
    unknown.commands[1].scope = CommandScope::Mount("side".into());
    assert_eq!(
        unknown.validate(),
        Err(ManifestError::UnknownCommandMount {
            command: "dashboard.down".into(),
            mount: "side".into()
        })
    );

    let mut bare = manifest();
    bare.commands[0].id = "dashboard.".into();
    assert_eq!(
        bare.validate(),
        Err(ManifestError::InvalidCommandId("dashboard.".into()))
    );
}

#[test]
fn checks_mounts() {
    let mut twice = manifest();
    twice.mounts.push(twice.mounts[0].clone());
    assert_eq!(
        twice.validate(),
        Err(ManifestError::DuplicateMount("main".into()))
    );

    let mut bottoms = manifest();
    for id in ["bar", "bar2"] {
        bottoms.mounts.push(Mount {
            id: id.into(),
            title: "Bar".into(),
            kind: MountKind::TerminalBottom,
        });
    }
    assert_eq!(
        bottoms.validate(),
        Err(ManifestError::SeveralTerminalBottomMounts)
    );

    let preview = |id: &str, extensions: &[&str]| Mount {
        id: id.into(),
        title: "Preview".into(),
        kind: MountKind::Preview {
            extensions: extensions.iter().map(|value| value.to_string()).collect(),
        },
    };
    let mut none = manifest();
    none.mounts.push(preview("view", &[]));
    assert_eq!(
        none.validate(),
        Err(ManifestError::NoPreviewExtensions {
            mount: "view".into()
        })
    );
    let mut dotted = manifest();
    dotted.mounts.push(preview("view", &[".md"]));
    assert_eq!(
        dotted.validate(),
        Err(ManifestError::InvalidExtension(".md".into()))
    );
    let mut upper = manifest();
    upper.mounts.push(preview("view", &["MD"]));
    assert_eq!(
        upper.validate(),
        Err(ManifestError::InvalidExtension("MD".into()))
    );
    let mut shared = manifest();
    shared.mounts.push(preview("one", &["md"]));
    shared.mounts.push(preview("two", &["markdown", "md"]));
    assert_eq!(
        shared.validate(),
        Err(ManifestError::DuplicateExtension("md".into()))
    );
}

#[test]
fn host_calls_need_their_capability() {
    use Capability::*;
    let cases = [
        (HostCall::Overview, Some(QueryOverview)),
        (HostCall::Subscribe(Topic::Overview), Some(QueryOverview)),
        (HostCall::ActiveView, Some(QueryActiveView)),
        (HostCall::StatusFields, Some(QueryActiveView)),
        (
            HostCall::Subscribe(Topic::ActiveView),
            Some(QueryActiveView),
        ),
        (HostCall::RunCommand, Some(RunCommands)),
        (HostCall::ReadFile, Some(ReadMountFiles)),
        (HostCall::StartTimer, Some(Timers)),
        (HostCall::Storage, Some(Storage)),
        (HostCall::Subscribe(Topic::Theme), None),
        (HostCall::Palette, None),
        (HostCall::Settings, None),
        (HostCall::Clock, None),
        (HostCall::StopTimer, None),
        (HostCall::Unsubscribe, None),
        (HostCall::Log, None),
    ];
    for (call, capability) in cases {
        assert_eq!(call.required(), capability, "{call:?}");
    }
}

fn preview_kind() -> MountKind {
    MountKind::Preview {
        extensions: vec!["md".into()],
    }
}

#[test]
fn only_previews_have_a_file_scope() {
    let target = Path::new("/home/me/docs/README.md");
    assert_eq!(
        FileScope::for_mount(&MountKind::Panel, Some(target)),
        Ok(FileScope::None)
    );
    assert_eq!(
        FileScope::for_mount(&MountKind::TerminalBottom, None),
        Ok(FileScope::None)
    );
    assert_eq!(
        FileScope::for_mount(&preview_kind(), Some(target)),
        Ok(FileScope::Folder(PathBuf::from("/home/me/docs")))
    );
    assert_eq!(
        FileScope::for_mount(&preview_kind(), None),
        Ok(FileScope::None)
    );
    assert_eq!(
        FileScope::for_mount(&preview_kind(), Some(Path::new("docs/README.md"))),
        Err(FileScopeError::InvalidTarget("docs/README.md".into()))
    );
    assert_eq!(
        FileScope::None.relative_path("a.md"),
        Err(FileScopeError::NoScope)
    );
}

#[test]
fn a_preview_reads_its_target_and_its_folder() {
    let scope =
        FileScope::for_mount(&preview_kind(), Some(Path::new("/home/me/docs/README.md"))).unwrap();
    assert_eq!(
        scope.relative_path("README.md"),
        Ok(PathBuf::from("README.md"))
    );
    assert_eq!(
        scope.relative_path("/home/me/docs/README.md"),
        Ok(PathBuf::from("README.md"))
    );
    assert_eq!(
        scope.relative_path("./screenshots/../screenshots/a.png"),
        Ok(PathBuf::from("screenshots/a.png"))
    );
    assert_eq!(scope.relative_path("/home/me/docs"), Ok(PathBuf::from(".")));
    for outside in [
        "../secret.txt",
        "/etc/passwd",
        "/home/me/docs-other/a.md",
        "screenshots/../../x",
    ] {
        assert!(
            matches!(
                scope.relative_path(outside),
                Err(FileScopeError::OutsideScope(_))
            ),
            "{outside}"
        );
    }
}

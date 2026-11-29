use super::*;
use anyhow::{anyhow, bail};
use domain::{
    overview::{SystemStats, Totals},
    plugin::{
        ArgValue, Capability, CommandArg, CommandScope, Content, FileScope, FileScopeError,
        HtmlNode, ImageFit, ImageNode, ImageSource, Mount, MountKind, Node, PluginCommand, Run,
        TextNode, TreeError,
    },
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

fn mount(id: &str, kind: MountKind) -> Mount {
    Mount {
        id: id.into(),
        title: id.into(),
        kind,
    }
}

fn preview(extensions: &[&str]) -> MountKind {
    MountKind::Preview {
        extensions: extensions.iter().map(|value| value.to_string()).collect(),
    }
}

fn manifest(name: &str, mounts: Vec<Mount>) -> Manifest {
    Manifest {
        name: name.into(),
        version: "1.0.0".into(),
        mounts,
        commands: Vec::new(),
        capabilities: Vec::new(),
        settings: None,
    }
}

fn owner_name(owner: Option<&MountOwner>) -> Option<&str> {
    owner.map(|owner| owner.name.as_str())
}

#[test]
fn registers_owners_per_mount() {
    let mut registry = MountRegistry::new();
    let markdown = manifest(
        "markdown",
        vec![mount("view", preview(&["md", "markdown"]))],
    );
    let bar = manifest("power-bar", vec![mount("bar", MountKind::TerminalBottom)]);
    let dashboard = manifest("dashboard", vec![mount("main", MountKind::Panel)]);
    assert_eq!(
        registry.register(PluginId(1), Origin::Bundled, markdown),
        Ok(Registered::Added)
    );
    registry
        .register(PluginId(2), Origin::Bundled, bar)
        .unwrap();
    registry
        .register(PluginId(3), Origin::Bundled, dashboard)
        .unwrap();

    let md = registry.preview_for("md").unwrap();
    assert_eq!((md.plugin, md.mount.as_str()), (PluginId(1), "view"));
    assert_eq!(
        owner_name(registry.preview_for(".MarkDown")),
        Some("markdown")
    );
    assert_eq!(
        owner_name(registry.preview_for_path(Path::new("/docs/README.MD"))),
        Some("markdown")
    );
    assert_eq!(registry.preview_for("txt"), None);
    assert_eq!(registry.preview_for_path(Path::new("/docs/Makefile")), None);
    assert_eq!(owner_name(registry.terminal_bottom()), Some("power-bar"));
    assert_eq!(
        registry.panels(),
        [MountOwner {
            plugin: PluginId(3),
            name: "dashboard".into(),
            mount: "main".into()
        }]
    );
    assert!(registry.conflicts().is_empty());
    assert_eq!(
        registry.mount("dashboard", "main").map(|mount| &mount.kind),
        Some(&MountKind::Panel)
    );
}

#[test]
fn rejects_invalid_manifests() {
    let mut registry = MountRegistry::new();
    let mut bad = manifest("dash", vec![mount("main", MountKind::Panel)]);
    bad.commands.push(PluginCommand {
        id: "other.open".into(),
        title: "Open".into(),
        description: String::new(),
        scope: CommandScope::Box,
        default_keys: Vec::new(),
    });
    assert!(matches!(
        registry.register(PluginId(1), Origin::User, bad),
        Err(RegistryError::Invalid { .. })
    ));
    assert!(registry.plugin("dash").is_none());
}

#[test]
fn first_plugin_of_an_origin_keeps_a_contested_slot() {
    let mut registry = MountRegistry::new();
    registry
        .register(
            PluginId(1),
            Origin::User,
            manifest("notes", vec![mount("view", preview(&["md", "txt"]))]),
        )
        .unwrap();
    registry
        .register(
            PluginId(2),
            Origin::User,
            manifest("markdown", vec![mount("view", preview(&["md"]))]),
        )
        .unwrap();
    assert_eq!(owner_name(registry.preview_for("md")), Some("notes"));
    assert_eq!(
        registry.conflicts(),
        [MountConflict {
            key: MountKey::Preview("md".into()),
            kept: "notes".into(),
            refused: "markdown".into(),
        }]
    );
    assert_eq!(
        registry.conflicts()[0].to_string(),
        "Plugins `notes` and `markdown` both claim previews of .md files; `notes` keeps it"
    );

    // Once the owner goes, the next claimant gets the slot and the conflict clears.
    assert_eq!(registry.unregister("notes"), Some(PluginId(1)));
    assert_eq!(owner_name(registry.preview_for("md")), Some("markdown"));
    assert_eq!(registry.preview_for("txt"), None);
    assert!(registry.conflicts().is_empty());
}

#[test]
fn a_user_plugin_wins_a_slot_from_a_bundled_one() {
    let mut registry = MountRegistry::new();
    registry
        .register(
            PluginId(1),
            Origin::Bundled,
            manifest("power-bar", vec![mount("bar", MountKind::TerminalBottom)]),
        )
        .unwrap();
    registry
        .register(
            PluginId(2),
            Origin::User,
            manifest("my-bar", vec![mount("bottom", MountKind::TerminalBottom)]),
        )
        .unwrap();
    assert_eq!(owner_name(registry.terminal_bottom()), Some("my-bar"));
    assert_eq!(registry.conflicts()[0].refused, "power-bar");
}

#[test]
fn a_user_plugin_replaces_a_bundled_one_with_the_same_name() {
    let bundled = || manifest("markdown", vec![mount("view", preview(&["md"]))]);
    let user = || manifest("markdown", vec![mount("page", preview(&["md", "mdx"]))]);

    let mut registry = MountRegistry::new();
    registry
        .register(PluginId(1), Origin::Bundled, bundled())
        .unwrap();
    assert_eq!(
        registry.register(PluginId(2), Origin::User, user()),
        Ok(Registered::Replaced(PluginId(1)))
    );
    let owner = registry.preview_for("md").unwrap();
    assert_eq!((owner.plugin, owner.mount.as_str()), (PluginId(2), "page"));
    assert_eq!(registry.plugin("markdown").unwrap().origin, Origin::User);
    assert!(registry.conflicts().is_empty());

    // In the other order the bundled plugin is shadowed.
    let mut registry = MountRegistry::new();
    registry
        .register(PluginId(3), Origin::User, user())
        .unwrap();
    assert_eq!(
        registry.register(PluginId(4), Origin::Bundled, bundled()),
        Ok(Registered::Shadowed)
    );
    assert_eq!(registry.plugin("markdown").unwrap().id, PluginId(3));
    assert_eq!(registry.plugin_by_id(PluginId(4)).map(|p| p.id), None);
}

#[test]
fn two_plugins_of_one_origin_cannot_share_a_name() {
    let mut registry = MountRegistry::new();
    let plugin = || manifest("dashboard", vec![mount("main", MountKind::Panel)]);
    registry
        .register(PluginId(1), Origin::User, plugin())
        .unwrap();
    assert_eq!(
        registry.register(PluginId(2), Origin::User, plugin()),
        Err(RegistryError::DuplicateName("dashboard".into()))
    );
    assert_eq!(registry.plugin("dashboard").unwrap().id, PluginId(1));
    registry.clear();
    assert!(registry.plugins().next().is_none());
}

#[derive(Default)]
struct FakeServices {
    fs: Arc<FakeFiles>,
    commands: Mutex<Vec<CommandRequest>>,
    stored: Mutex<BTreeMap<String, String>>,
}

#[derive(Default)]
struct FakeFiles {
    files: BTreeMap<PathBuf, Vec<u8>>,
    /// Symlinks: path to real path.
    links: BTreeMap<PathBuf, PathBuf>,
}

impl FakeFiles {
    fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        let real = self.links.get(path).map_or(path, PathBuf::as_path);
        if self.files.keys().any(|file| file.starts_with(real)) {
            return Ok(real.to_owned());
        }
        bail!("{} is missing", path.display())
    }
}

struct FakeScope {
    root: PathBuf,
    fs: Arc<FakeFiles>,
}

impl FakeScope {
    fn open(&self, relative: &Path) -> Result<PathBuf> {
        assert!(relative.is_relative());
        let path = self.fs.canonicalize(&self.root.join(relative))?;
        if !path.starts_with(&self.root) {
            bail!("{} is outside the scope", path.display());
        }
        Ok(path)
    }
}

impl ScopedFiles for FakeScope {
    fn check_path(&self, relative: &Path) -> Result<()> {
        self.open(relative)?;
        Ok(())
    }

    fn read(&self, relative: &Path, max_bytes: u64) -> Result<Vec<u8>> {
        let path = self.open(relative)?;
        let bytes = self.fs.files.get(&path).ok_or_else(|| anyhow!("missing"))?;
        if bytes.len() as u64 > max_bytes {
            bail!("too big");
        }
        Ok(bytes.clone())
    }
}

impl PluginHostServices for FakeServices {
    fn overview(&self) -> Result<Overview> {
        Ok(Overview {
            boxes: Vec::new(),
            runs: Vec::new(),
            usage: Vec::new(),
            system: SystemStats::default(),
            totals: Totals {
                agents_working: 3,
                ..Totals::default()
            },
            at: 7,
        })
    }
    fn active_view(&self) -> Option<ActiveView> {
        Some(ActiveView::default())
    }
    fn status_fields(&self) -> Vec<Field> {
        Vec::new()
    }
    fn palette(&self) -> Palette {
        Palette {
            scheme: "test".into(),
            foreground: 0,
            background: 0,
            cursor: 0,
            selection_background: 0,
            selection_foreground: None,
            indexed: Vec::new(),
            accent: 0,
            muted: 0,
            surface: 0,
            raised: 0,
            contrast: 0,
            border: 0,
            link: 0,
            error: 0,
            dark: true,
        }
    }
    fn settings(&self, _plugin: &str) -> String {
        "{}".into()
    }
    fn now_ms(&self) -> u64 {
        0
    }
    fn local_time(&self, _format: &str) -> Result<String> {
        Ok("12:00".into())
    }
    fn run_command(&self, request: CommandRequest) -> Result<()> {
        self.commands.lock().unwrap().push(request);
        Ok(())
    }
    fn open_preview_files(&self, path: &Path) -> Result<(PathBuf, Box<dyn ScopedFiles>)> {
        let target = self.fs.canonicalize(path)?;
        if !self.fs.files.contains_key(&target) {
            bail!("Preview target is not a file");
        }
        let files = FakeScope {
            root: target.parent().unwrap().to_owned(),
            fs: self.fs.clone(),
        };
        Ok((target, Box::new(files)))
    }
    fn start_timer(&self, _plugin: &str, _interval_ms: u32) -> Result<u32> {
        Ok(1)
    }
    fn stop_timer(&self, _plugin: &str, _timer: u32) {}
    fn subscribe(&self, _plugin: &str, _topic: Topic) {}
    fn unsubscribe(&self, _plugin: &str, _topic: Topic) {}
    fn storage_get(&self, _plugin: &str, key: &str) -> Result<Option<String>> {
        Ok(self.stored.lock().unwrap().get(key).cloned())
    }
    fn storage_set(&self, _plugin: &str, key: &str, value: &str) -> Result<()> {
        self.stored.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }
    fn storage_remove(&self, _plugin: &str, key: &str) -> Result<()> {
        self.stored.lock().unwrap().remove(key);
        Ok(())
    }
    fn log(&self, _plugin: &str, _level: LogLevel, _message: &str) {}
}

fn services() -> Arc<FakeServices> {
    let mut fs = FakeFiles::default();
    for file in [
        "/home/me/docs/README.md",
        "/home/me/docs/shots/a.png",
        "/home/me/secret.txt",
    ] {
        fs.files.insert(file.into(), file.as_bytes().to_vec());
    }
    fs.links.insert(
        "/home/me/docs/escape.txt".into(),
        "/home/me/secret.txt".into(),
    );
    fs.links.insert(
        "/home/me/README.md".into(),
        "/home/me/docs/README.md".into(),
    );
    Arc::new(FakeServices {
        fs: Arc::new(fs),
        ..FakeServices::default()
    })
}

fn granted(capabilities: &[Capability]) -> Manifest {
    let mut manifest = manifest(
        "markdown",
        vec![
            mount("view", preview(&["md"])),
            mount("panel", MountKind::Panel),
            mount("bar", MountKind::TerminalBottom),
        ],
    );
    manifest.capabilities = capabilities.to_vec();
    manifest
}

fn api(services: Arc<FakeServices>) -> PluginHostApi {
    PluginHostApi::new(services, HostLimits::default())
}

#[test]
fn denies_calls_without_their_capability() {
    let api = api(services());
    let grant = PluginGrant::new(&granted(&[]));
    let denied = |result: Result<(), HostApiError>, wanted: Capability| match result {
        Err(HostApiError::Denied { capability, .. }) => assert_eq!(capability, wanted),
        other => panic!("expected denial of {wanted:?}, got {other:?}"),
    };
    denied(api.overview(&grant).map(drop), Capability::QueryOverview);
    denied(
        api.active_view(&grant).map(drop),
        Capability::QueryActiveView,
    );
    denied(
        api.status_fields(&grant).map(drop),
        Capability::QueryActiveView,
    );
    denied(
        api.run_command(&grant, "dag.open-run", Vec::new()),
        Capability::RunCommands,
    );
    denied(
        api.read_file(&grant, "view", "README.md").map(drop),
        Capability::ReadMountFiles,
    );
    denied(api.start_timer(&grant, 1000).map(drop), Capability::Timers);
    denied(api.storage_get(&grant, "k").map(drop), Capability::Storage);
    denied(
        api.subscribe(&grant, Topic::Overview),
        Capability::QueryOverview,
    );
    denied(
        api.subscribe(&grant, Topic::ActiveView),
        Capability::QueryActiveView,
    );
    // Theme, palette, settings, clock and log need nothing.
    api.subscribe(&grant, Topic::Theme).unwrap();
    assert_eq!(api.palette(&grant).scheme, "test");
    assert_eq!(api.settings(&grant), "{}");
    assert_eq!(api.local_time("%H:%M").unwrap(), "12:00");
}

#[test]
fn denial_names_the_capability() {
    let api = api(services());
    let grant = PluginGrant::new(&granted(&[]));
    assert_eq!(
        api.overview(&grant).unwrap_err().to_string(),
        "Plugin `markdown` needs the `query-overview` capability in its manifest for this"
    );
}

#[test]
fn granted_calls_reach_the_services() {
    let services = services();
    let api = api(services.clone());
    let grant = PluginGrant::new(&granted(&[
        Capability::QueryOverview,
        Capability::RunCommands,
        Capability::Storage,
        Capability::Timers,
    ]));
    assert_eq!(api.overview(&grant).unwrap().totals.agents_working, 3);

    let args = vec![CommandArg {
        name: "run".into(),
        value: ArgValue::Text("r1".into()),
    }];
    api.run_command(&grant, "dag.open-run", args).unwrap();
    let sent = services.commands.lock().unwrap().pop().unwrap();
    assert_eq!(sent.plugin, "markdown");
    assert_eq!(sent.id, "dag.open-run");
    assert_eq!(sent.arg("run"), Some(&ArgValue::Text("r1".into())));
    assert!(matches!(
        api.run_command(&grant, " ", Vec::new()),
        Err(HostApiError::Invalid(_))
    ));

    api.storage_set(&grant, "sel", "2").unwrap();
    assert_eq!(
        api.storage_get(&grant, "sel").unwrap().as_deref(),
        Some("2")
    );
    api.storage_remove(&grant, "sel").unwrap();
    assert_eq!(api.storage_get(&grant, "sel").unwrap(), None);
    assert!(matches!(
        api.storage_get(&grant, ""),
        Err(HostApiError::Invalid(_))
    ));
    let big = "x".repeat(HostLimits::default().max_storage_value_bytes + 1);
    assert!(matches!(
        api.storage_set(&grant, "k", &big),
        Err(HostApiError::Invalid(_))
    ));

    assert_eq!(api.start_timer(&grant, 2000).unwrap(), 1);
    assert!(matches!(
        api.start_timer(&grant, 10),
        Err(HostApiError::Invalid(_))
    ));
}

#[test]
fn a_preview_reads_only_inside_its_targets_folder() {
    let api = api(services());
    let mut grant = PluginGrant::new(&granted(&[Capability::ReadMountFiles]));

    // Before a target is set the mount has no scope.
    assert!(matches!(
        api.read_file(&grant, "view", "README.md"),
        Err(HostApiError::Scope(FileScopeError::NoScope))
    ));

    let target = api
        .set_target(&mut grant, "view", Some(Path::new("/home/me/README.md")))
        .unwrap();
    assert_eq!(
        target.as_deref(),
        Some(Path::new("/home/me/docs/README.md"))
    );
    assert_eq!(
        grant.scope("view"),
        Some(&FileScope::Folder("/home/me/docs".into()))
    );
    assert_eq!(
        api.read_file(&grant, "view", "README.md").unwrap(),
        b"/home/me/docs/README.md"
    );
    assert_eq!(
        api.read_file(&grant, "view", "/home/me/docs/shots/a.png")
            .unwrap(),
        b"/home/me/docs/shots/a.png"
    );
    for outside in ["../secret.txt", "/home/me/secret.txt"] {
        assert!(
            matches!(
                api.read_file(&grant, "view", outside),
                Err(HostApiError::Scope(FileScopeError::OutsideScope(_)))
            ),
            "{outside}"
        );
    }
    assert!(matches!(
        api.read_file(&grant, "view", "escape.txt"),
        Err(HostApiError::Service(_))
    ));

    // Panels and the bottom bar have no scope, even with the capability.
    assert!(matches!(
        api.read_file(&grant, "panel", "/home/me/docs/README.md"),
        Err(HostApiError::Scope(FileScopeError::NoScope))
    ));
    api.set_target(
        &mut grant,
        "panel",
        Some(Path::new("/home/me/docs/README.md")),
    )
    .unwrap();
    assert_eq!(grant.scope("panel"), Some(&FileScope::None));
    assert!(matches!(
        api.read_file(&grant, "nope", "README.md"),
        Err(HostApiError::UnknownMount(_))
    ));
}

#[test]
fn failed_retarget_revokes_the_old_preview_scope() {
    let api = api(services());
    let mut grant = PluginGrant::new(&granted(&[Capability::ReadMountFiles]));
    api.set_target(
        &mut grant,
        "view",
        Some(Path::new("/home/me/docs/README.md")),
    )
    .unwrap();
    assert!(api.read_file(&grant, "view", "README.md").is_ok());

    assert!(
        api.set_target(&mut grant, "view", Some(Path::new("/home/me/missing.md")))
            .is_err()
    );
    assert_eq!(grant.scope("view"), Some(&FileScope::None));
    assert!(matches!(
        api.read_file(&grant, "view", "/home/me/docs/README.md"),
        Err(HostApiError::Scope(FileScopeError::NoScope))
    ));
}

fn image(path: &str) -> Node {
    Node::new(Content::Image(ImageNode {
        source: ImageSource::Path(path.into()),
        fit: ImageFit::Contain,
        alt: String::new(),
    }))
}

fn html(base: Option<&str>) -> Node {
    Node::new(Content::Html(HtmlNode {
        document: "<p>hi</p>".into(),
        base_dir: base.map(Into::into),
    }))
}

fn tree_of(children: Vec<Node>) -> Tree {
    let count = children.len() as u32;
    let mut nodes = vec![Node::new(Content::Container((1..=count).collect()))];
    nodes.extend(children);
    Tree {
        nodes,
        styles: Vec::new(),
    }
}

#[test]
fn checks_trees_against_the_mount() {
    let api = api(services());
    let mut grant = PluginGrant::new(&granted(&[Capability::ReadMountFiles]));
    api.set_target(
        &mut grant,
        "view",
        Some(Path::new("/home/me/docs/README.md")),
    )
    .unwrap();

    let page = tree_of(vec![
        html(Some("/home/me/docs")),
        image("/home/me/docs/shots/a.png"),
    ]);
    api.check_tree(&grant, "view", &page).unwrap();
    for unavailable in [
        image("/home/me/docs/gone.png"),
        image("/home/me/docs/escape.txt"),
        html(Some("/home/me/docs/gone")),
    ] {
        assert!(matches!(
            api.check_tree(&grant, "view", &tree_of(vec![unavailable])),
            Err(HostApiError::Service(_))
        ));
    }

    for outside in ["/home/me/secret.txt", "/home/me/docs/../x"] {
        assert!(
            matches!(
                api.check_tree(&grant, "view", &tree_of(vec![image(outside)])),
                Err(HostApiError::Scope(FileScopeError::OutsideScope(_)))
            ),
            "{outside}"
        );
    }
    assert!(matches!(
        api.check_tree(&grant, "view", &tree_of(vec![image("shots/a.png")])),
        Err(HostApiError::Invalid(_))
    ));
    assert!(matches!(
        api.check_tree(&grant, "bar", &tree_of(vec![html(None)])),
        Err(HostApiError::Tree(TreeError::HtmlNotAllowed { node: 1 }))
    ));
    api.check_tree(&grant, "panel", &tree_of(vec![html(None)]))
        .unwrap();
    assert!(matches!(
        api.check_tree(&grant, "panel", &tree_of(vec![html(Some("/home/me/docs"))])),
        Err(HostApiError::Scope(FileScopeError::NoScope))
    ));

    // Without the capability, local paths are refused even inside the scope.
    let plain = PluginGrant::new(&granted(&[]));
    assert!(matches!(
        api.check_tree(
            &plain,
            "panel",
            &tree_of(vec![image("/home/me/docs/shots/a.png")])
        ),
        Err(HostApiError::Denied { .. })
    ));
    let text = Node::new(Content::Text(TextNode {
        runs: vec![Run {
            text: "ok".into(),
            ..Run::default()
        }],
        ..TextNode::default()
    }));
    api.check_tree(&plain, "bar", &tree_of(vec![text])).unwrap();
}

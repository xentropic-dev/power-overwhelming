use anyhow::{Context as _, Result, bail};
use domain::artifact::Target;
use gpui::{prelude::*, *};
use gpui_video_player::{
    Video,
    gst::{self, prelude::*},
    video,
};
use image::{Frame, RgbaImage};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use tiny_http::{Header, Response, Server, StatusCode};
use url::Url;

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/power-webkit"));

/// Keyboard actions on the active preview. Each applies to the preview types it fits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewAction {
    TogglePlay,
    /// Seek by this many seconds.
    Seek(i32),
    /// Scroll by this many lines; positive scrolls down.
    Scroll(f32),
    Reload,
    /// Send keyboard input to a web page.
    Interact,
}

pub enum Preview {
    Image(Arc<RenderImage>),
    Video(Entity<VideoView>),
    Web(Entity<WebView>),
    /// A local file a v2 plugin previews. The workspace opens the owning plugin's preview
    /// mount while this tab is shown; `generation` changes to open it afresh, as a reload
    /// does.
    Plugin {
        path: PathBuf,
        generation: u64,
    },
    Error(String),
}

impl Preview {
    /// Opens a built-in viewer. `generation` distinguishes reopenings of a plugin preview.
    pub fn open(target: &Target, generation: u64, window: &mut Window, cx: &mut App) -> Self {
        let opened = (|| -> Result<Self> {
            Ok(match target {
                Target::Image(path) => Self::Image(decode_image(path)?),
                Target::Video(path) => {
                    if !path.is_file() {
                        bail!("Video is unavailable at {}", path.display());
                    }
                    let uri = Url::from_file_path(path)
                        .map_err(|_| anyhow::anyhow!("Invalid video path"))?;
                    let playback = Video::new(&uri)?;
                    playback.set_muted(false);
                    Self::Video(cx.new(|cx| VideoView::new(playback, window, cx)))
                }
                Target::Html(path) => {
                    let host = LocalPage::serve(path)?;
                    Self::Web(WebView::open(host.url.clone(), Some(host), window, cx)?)
                }
                Target::File(path) => Self::Plugin {
                    path: path.clone(),
                    generation,
                },
                Target::Loopback(url) => Self::Web(WebView::open(url.clone(), None, window, cx)?),
            })
        })();
        opened.unwrap_or_else(|error| Self::Error(format!("{error:#}")))
    }

    pub fn render(&self, colors: &infrastructure::theme::Colors) -> AnyElement {
        match self {
            Self::Image(image) => img(image.clone())
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            Self::Video(view) => view.clone().into_any_element(),
            Self::Web(view) => view.clone().into_any_element(),
            // The workspace draws the plugin's mount in its place.
            Self::Plugin { .. } => div().into_any_element(),
            Self::Error(message) => div()
                .p_4()
                .text_color(rgb(colors.error))
                .child(message.clone())
                .into_any_element(),
        }
    }

    /// Applies a keyboard action. Returns false when it does not fit this preview.
    pub fn act(&self, action: PreviewAction, window: &mut Window, cx: &mut App) -> bool {
        match (self, action) {
            (Self::Video(view), PreviewAction::TogglePlay) => {
                view.update(cx, |view, cx| view.toggle_play(cx));
            }
            (Self::Video(view), PreviewAction::Seek(seconds)) => {
                view.update(cx, |view, cx| view.seek_by(seconds, cx));
            }
            (Self::Web(view), PreviewAction::Scroll(lines)) => view.read(cx).scroll_lines(lines),
            (Self::Web(view), PreviewAction::Reload) => view.read(cx).reload(),
            (Self::Web(view), PreviewAction::Interact) => view.read(cx).focus_input(window),
            _ => return false,
        }
        true
    }

    pub fn set_active(&self, active: bool, cx: &mut App) {
        match self {
            Self::Video(view) if !active => view.update(cx, |this, _| this.video.set_paused(true)),
            Self::Web(view) => view.update(cx, |this, _| {
                this.send(json!({"cmd":"visible", "value": usize::from(active)}));
            }),
            _ => {}
        }
    }

    pub fn close(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Image(image) => {
                let _ = window.drop_image(image.clone());
            }
            Self::Web(view) => view.update(cx, |view, _| {
                if let Some(frame) = view.frame.take() {
                    let _ = window.drop_image(frame);
                }
            }),
            _ => self.set_active(false, cx),
        }
    }
}

/// Decodes an image file into the BGRA frame GPUI renders.
pub(crate) fn decode_image(path: &Path) -> Result<Arc<RenderImage>> {
    let image = image::ImageReader::open(path)
        .with_context(|| format!("Image is unavailable at {}", path.display()))?
        .with_guessed_format()?
        .decode()
        .with_context(|| format!("Could not decode {}", path.display()))?;
    to_render_image(image)
}

/// Decodes encoded PNG, JPEG, WebP or GIF data into the BGRA frame GPUI renders.
pub(crate) fn decode_image_bytes(bytes: &[u8]) -> Result<Arc<RenderImage>> {
    let image = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()?
        .decode()
        .context("Could not decode the image")?;
    to_render_image(image)
}

fn to_render_image(image: image::DynamicImage) -> Result<Arc<RenderImage>> {
    let image = image.into_rgba8();
    let (width, height) = image.dimensions();
    let mut data = image.into_raw();
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    render_image(width, height, data).context("Invalid image size")
}

fn render_image(width: u32, height: u32, pixels: Vec<u8>) -> Option<Arc<RenderImage>> {
    let frame = Frame::new(RgbaImage::from_raw(width, height, pixels)?);
    Some(Arc::new(RenderImage::new(vec![frame])))
}

pub struct VideoView {
    video: Video,
    error: Arc<Mutex<Option<String>>>,
    seek_error: Option<String>,
}

impl VideoView {
    fn new(video: Video, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let error = Arc::new(Mutex::new(None));
        if let Some(bus) = video.pipeline().bus() {
            let error = error.clone();
            bus.set_sync_handler(move |_, message| {
                if let gst::MessageView::Error(details) = message.view() {
                    *error.lock().unwrap() = Some(details.error().to_string());
                }
                gst::BusSyncReply::Pass
            });
        }
        cx.spawn_in(window, async |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if view.update_in(cx, |_, _, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            video,
            error,
            seek_error: None,
        }
    }
}

impl VideoView {
    fn seek_by(&mut self, seconds: i32, cx: &mut Context<Self>) {
        let position = self.video.position().as_secs_f64();
        let target = (position + f64::from(seconds)).clamp(0., self.video.duration().as_secs_f64());
        self.seek_error = self
            .video
            .seek(Duration::from_secs_f64(target), true)
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        let ended = self.video.eos();
        let paused = self.video.paused();
        if ended {
            self.seek_error = self
                .video
                .seek(Duration::ZERO, true)
                .err()
                .map(|error| error.to_string());
        }
        self.video.set_paused(!paused && !ended);
        cx.notify();
    }
}

impl Render for VideoView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = crate::gui::colors(cx);
        let paused = self.video.paused() || self.video.eos();
        let position = self.video.position();
        let duration = self.video.duration();
        let seek = |seconds: i32| {
            cx.listener(move |view: &mut Self, _: &ClickEvent, _, cx| view.seek_by(seconds, cx))
        };
        let error = self
            .error
            .lock()
            .unwrap()
            .clone()
            .or_else(|| self.seek_error.clone());
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(video(self.video.clone()).id("preview-video")),
            )
            .when_some(error, |this, message| {
                this.child(div().px_2().text_color(rgb(colors.error)).child(message))
            })
            .child(
                div()
                    .p_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(crate::gui::button(colors, "back", "−5 s").on_click(seek(-5)))
                    .child(
                        crate::gui::button(colors, "play", if paused { "Play" } else { "Pause" })
                            .on_click(
                                cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_play(cx)),
                            ),
                    )
                    .child(crate::gui::button(colors, "forward", "+5 s").on_click(seek(5)))
                    .child(format!("{} / {}", clock(position), clock(duration))),
            )
    }
}

fn clock(duration: Duration) -> String {
    format!("{}:{:02}", duration.as_secs() / 60, duration.as_secs() % 60)
}

/// Reads a file for a plugin page or image by its absolute guest path. Plugin mounts back
/// it with `PluginHostApi::read_file` and the mount's current grant, so every read is
/// checked when it happens and the page never opens a path itself.
pub(crate) type AssetLoader = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// The local files a plugin page may load: paths under the html node's base folder, each
/// read through `load`.
#[derive(Clone)]
pub(crate) struct PageAssets {
    /// The node's base folder, as the plugin named it.
    pub base: String,
    pub load: AssetLoader,
}

impl PageAssets {
    /// The guest path a request path names: the base folder joined with the decoded path.
    /// Scope checks happen in `load`, not here.
    fn guest_path(&self, request: &str) -> Option<String> {
        let relative = percent_decode_str(request.trim_start_matches('/'))
            .decode_utf8()
            .ok()?;
        let relative = relative.trim_start_matches('/');
        (!relative.is_empty() && !relative.contains('\0'))
            .then(|| format!("{}/{relative}", self.base.trim_end_matches('/')))
    }
}

/// Where a [`LocalPage`] gets what it serves.
#[derive(Clone)]
enum PageSource {
    /// Files under a folder, entered through one of them. Built-in HTML previews only.
    Folder(PathBuf),
    /// A document held in memory, served at `/`, with other paths read through the page's
    /// assets. Without them, only the document loads.
    Document {
        html: Arc<Mutex<Arc<str>>>,
        assets: Option<PageAssets>,
    },
}

/// A loopback HTTP server for one page and the local files it may load.
pub(crate) struct LocalPage {
    url: String,
    stop: Arc<AtomicBool>,
    source: PageSource,
}

impl LocalPage {
    fn serve(entry: &Path) -> Result<Self> {
        let entry = entry
            .canonicalize()
            .context("HTML artifact is unavailable")?;
        anyhow::ensure!(entry.is_file(), "HTML artifact is unavailable");
        let root = entry
            .parent()
            .context("HTML file requires a directory")?
            .to_owned();
        let file = entry
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid HTML filename")?;
        Self::start(PageSource::Folder(root), Some(file))
    }

    /// Serves `document` at the page's root URL. Relative links and images load through
    /// `assets`; without them the page can load nothing local.
    pub(crate) fn serve_document(document: &str, assets: Option<PageAssets>) -> Result<Self> {
        Self::start(
            PageSource::Document {
                html: Arc::new(Mutex::new(document.into())),
                assets,
            },
            None,
        )
    }

    fn start(source: PageSource, file: Option<&str>) -> Result<Self> {
        let server = Server::http("127.0.0.1:0").map_err(|error| anyhow::anyhow!("{error}"))?;
        let authority = server.server_addr().to_string();
        let mut url = Url::parse(&format!("http://{authority}"))?;
        if let Some(file) = file {
            url.path_segments_mut()
                .map_err(|_| anyhow::anyhow!("Invalid preview address"))?
                .push(file);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let worker = stop.clone();
        let serving = source.clone();
        thread::spawn(move || {
            while !worker.load(Ordering::Relaxed) {
                match server.recv_timeout(Duration::from_millis(150)) {
                    Ok(Some(request)) => serve_asset(request, &serving, &authority),
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            url: url.into(),
            stop,
            source,
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// Replaces an in-memory document. Returns false for a page served from a folder.
    pub(crate) fn set_document(&self, document: &str) -> bool {
        match &self.source {
            PageSource::Document { html, .. } => {
                *html.lock().unwrap() = document.into();
                true
            }
            PageSource::Folder(_) => false,
        }
    }
}

impl Drop for LocalPage {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn serve_asset(request: tiny_http::Request, source: &PageSource, authority: &str) {
    let expected_host = request
        .headers()
        .iter()
        .any(|header| header.field.equiv("Host") && header.value.as_str() == authority);
    if !expected_host
        || !matches!(
            request.method(),
            tiny_http::Method::Get | tiny_http::Method::Head
        )
    {
        let _ = request.respond(Response::empty(StatusCode(403)));
        return;
    }
    let path = request.url().split('?').next().unwrap_or("/");
    let root = match source {
        PageSource::Document { html, .. } if path == "/" => {
            let document = html.lock().unwrap().clone();
            let content_type = Header::from_bytes("Content-Type", "text/html; charset=utf-8")
                .expect("static header");
            let _ = request.respond(
                Response::from_data(document.as_bytes().to_vec()).with_header(content_type),
            );
            return;
        }
        PageSource::Document { assets, .. } => {
            let bytes = assets.as_ref().and_then(|assets| {
                let guest = assets.guest_path(path)?;
                Some(((assets.load)(&guest).ok()?, guest))
            });
            match bytes {
                Some((bytes, guest)) => {
                    let size = bytes.len() as u64;
                    serve_media_asset(request, Path::new(&guest), Cursor::new(bytes), size);
                }
                None => {
                    let _ = request.respond(Response::empty(StatusCode(404)));
                }
            }
            return;
        }
        PageSource::Folder(root) => root,
    };
    let asset = percent_decode_str(path.trim_start_matches('/'))
        .decode_utf8()
        .ok()
        .and_then(|path| root.join(path.as_ref()).canonicalize().ok())
        .filter(|path| path.starts_with(root) && path.is_file());
    let Some((path, file)) = asset.and_then(|path| File::open(&path).ok().map(|file| (path, file)))
    else {
        let _ = request.respond(Response::empty(StatusCode(404)));
        return;
    };
    let Ok(metadata) = file.metadata() else {
        let _ = request.respond(Response::empty(StatusCode(404)));
        return;
    };
    serve_media_asset(request, &path, file, metadata.len());
}

#[derive(Debug, PartialEq)]
enum ByteRange {
    Full,
    Partial(std::ops::Range<u64>),
    Unsatisfiable,
}

fn byte_range(value: Option<&str>, size: u64) -> ByteRange {
    let Some(value) = value.and_then(|value| value.strip_prefix("bytes=")) else {
        return ByteRange::Full;
    };
    // Ignore unsupported multipart ranges (and malformed syntax) with a full 200.
    if value.contains(',') {
        return ByteRange::Full;
    }
    let Some((first, last)) = value.trim().split_once('-') else {
        return ByteRange::Full;
    };
    let (start, end) = if first.is_empty() {
        let Ok(suffix) = last.parse::<u64>() else {
            return ByteRange::Full;
        };
        (size.saturating_sub(suffix), size)
    } else {
        let Ok(start) = first.parse::<u64>() else {
            return ByteRange::Full;
        };
        let end = if last.is_empty() {
            size
        } else {
            let Ok(end) = last.parse::<u64>() else {
                return ByteRange::Full;
            };
            end.saturating_add(1).min(size)
        };
        (start, end)
    };
    if start >= end || start >= size {
        ByteRange::Unsatisfiable
    } else {
        ByteRange::Partial(start..end)
    }
}

/// WebKit may issue a Range request both when loading media and after a seek.
/// Bound the reader so a partial response never sends bytes beyond Content-Range.
/// Files stay streamed; plugin assets have already been loaded through their grant.
fn serve_media_asset(
    request: tiny_http::Request,
    path: &Path,
    mut reader: impl Read + Seek,
    size: u64,
) {
    // We do not provide validators, so cannot establish an If-Range match.
    // Send the complete current representation instead of combining stale bytes.
    let range = if request.method() == &tiny_http::Method::Get
        && !request
            .headers()
            .iter()
            .any(|header| header.field.equiv("If-Range"))
    {
        byte_range(
            request
                .headers()
                .iter()
                .find(|header| header.field.equiv("Range"))
                .map(|header| header.value.as_str()),
            size,
        )
    } else {
        ByteRange::Full
    };
    let mut headers = vec![
        content_type(path),
        Header::from_bytes("Accept-Ranges", "bytes").unwrap(),
    ];
    let (status, length) = match range {
        ByteRange::Full => (200, size),
        ByteRange::Partial(range) => {
            if reader.seek(SeekFrom::Start(range.start)).is_err() {
                let _ = request.respond(Response::empty(StatusCode(500)));
                return;
            }
            headers.push(
                Header::from_bytes(
                    "Content-Range",
                    format!("bytes {}-{}/{size}", range.start, range.end - 1),
                )
                .unwrap(),
            );
            (206, range.end - range.start)
        }
        ByteRange::Unsatisfiable => {
            let _ = request.respond(Response::empty(StatusCode(416)).with_header(
                Header::from_bytes("Content-Range", format!("bytes */{size}")).unwrap(),
            ));
            return;
        }
    };
    let _ = request.respond(Response::new(
        StatusCode(status),
        headers,
        reader.take(length),
        Some(length as usize),
        None,
    ));
}

fn content_type(path: &Path) -> Header {
    let mime = mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string();
    Header::from_bytes("Content-Type", mime).unwrap()
}

#[derive(Default)]
struct WebUpdate {
    frame: Option<Arc<RenderImage>>,
    error: Option<Option<String>>,
}

pub struct WebView {
    child: Child,
    commands: async_channel::Sender<Value>,
    _helper: tempfile::TempDir,
    page: Option<LocalPage>,
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
    focus: FocusHandle,
    bounds: Bounds<Pixels>,
    viewport: (u32, u32),
}

impl WebView {
    /// Shows `document` with relative links loaded through `assets`, as an `html` plugin
    /// node.
    pub(crate) fn open_document(
        document: &str,
        assets: Option<PageAssets>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        let page = LocalPage::serve_document(document, assets)?;
        Self::open(page.url().to_owned(), Some(page), window, cx)
    }

    /// Replaces the document of a page from [`Self::open_document`] and reloads it.
    pub(crate) fn set_document(&self, document: &str) {
        if self
            .page
            .as_ref()
            .is_some_and(|page| page.set_document(document))
        {
            self.send(json!({"cmd":"reload"}));
        }
    }

    fn open(
        url: String,
        page: Option<LocalPage>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("power-webkit");
        fs::write(&executable, HELPER)?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let mut child = Command::new(executable)
            .env("GDK_BACKEND", "wayland")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Start the WebKit preview helper")?;
        let stdout = child
            .stdout
            .take()
            .context("WebKit helper output unavailable")?;
        let mut stdin = child
            .stdin
            .take()
            .context("WebKit helper input unavailable")?;
        let (commands, requests) = async_channel::bounded::<Value>(128);
        thread::spawn(move || {
            while let Ok(request) = requests.recv_blocking() {
                if send_web(&mut stdin, &request).is_err() {
                    break;
                }
            }
        });
        let latest = Arc::new(Mutex::new(WebUpdate::default()));
        let (notify, updates) = async_channel::bounded(1);
        let frames = latest.clone();
        thread::spawn(move || {
            if let Err(error) = read_web(BufReader::new(stdout), &frames, &notify) {
                frames.lock().unwrap().error = Some(Some(format!("{error:#}")));
                let _ = notify.try_send(());
            }
        });

        Ok(cx.new(|cx| {
            cx.spawn_in(window, async move |view, cx| {
                while updates.recv().await.is_ok() {
                    let WebUpdate { frame, error } = std::mem::take(&mut *latest.lock().unwrap());
                    if view
                        .update_in(cx, |view: &mut Self, window, cx| {
                            if let Some(frame) = frame
                                && let Some(old) = view.frame.replace(frame)
                            {
                                let _ = window.drop_image(old);
                            }
                            if let Some(error) = error {
                                view.error = error;
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            let view = Self {
                child,
                commands,
                _helper: directory,
                page,
                frame: None,
                error: None,
                focus: cx.focus_handle(),
                bounds: Bounds::default(),
                viewport: (0, 0),
            };
            view.send(json!({"cmd":"create"}));
            view.send(json!({"cmd":"load","url":url}));
            view
        }))
    }

    /// Releases the last frame's GPU texture, as a preview does when it closes.
    pub(crate) fn release(&mut self, window: &mut Window) {
        if let Some(frame) = self.frame.take() {
            let _ = window.drop_image(frame);
        }
    }

    /// Scrolls the page by `lines`, at its center; positive scrolls down.
    pub(crate) fn scroll_lines(&self, lines: f32) {
        let center = self.bounds.size / 2.;
        self.send(json!({"cmd":"scroll","x":f32::from(center.width),
            "y":f32::from(center.height),"dx":0.,"dy":lines,"mods":0}));
    }

    pub(crate) fn reload(&self) {
        self.send(json!({"cmd":"reload"}));
    }

    /// Gives the page keyboard focus, so keys reach its inputs.
    pub(crate) fn focus_input(&self, window: &mut Window) {
        self.focus.focus(window);
    }

    fn send(&self, mut value: Value) {
        value["id"] = 1.into();
        let _ = self.commands.try_send(value);
    }

    fn set_bounds(&mut self, bounds: Bounds<Pixels>) {
        self.bounds = bounds;
        let viewport = (
            f32::from(bounds.size.width).clamp(1., 4096.) as u32,
            f32::from(bounds.size.height).clamp(1., 4096.) as u32,
        );
        if viewport != self.viewport {
            self.viewport = viewport;
            self.send(json!({"cmd":"resize","width":viewport.0,"height":viewport.1,"scale":1}));
        }
    }

    fn pointer(&self, command: &str, position: Point<Pixels>, button: u32, modifiers: Modifiers) {
        let position = position - self.bounds.origin;
        self.send(json!({"cmd":command, "x":f32::from(position.x), "y":f32::from(position.y),
            "button":button, "mods":mod_mask(modifiers) | if command == "move" && button == 1 { 256 } else { 0 }}));
    }

    fn key(&self, command: &str, keystroke: &Keystroke) {
        let key = match keystroke.key.as_str() {
            "enter" => "Return",
            "escape" => "Escape",
            "backspace" => "BackSpace",
            "tab" => "Tab",
            "up" => "Up",
            "down" => "Down",
            "left" => "Left",
            "right" => "Right",
            "delete" => "Delete",
            "home" => "Home",
            "end" => "End",
            "pageup" => "Page_Up",
            "pagedown" => "Page_Down",
            "space" => "space",
            other => other,
        };
        let key = keystroke
            .key_char
            .as_deref()
            .filter(|text| {
                text.chars().count() == 1
                    && !text.chars().any(char::is_control)
                    && !keystroke.modifiers.control
            })
            .unwrap_or(key);
        self.send(
            json!({"cmd":command,"key":key, "text":keystroke.key_char.as_deref().unwrap_or(""),
            "mods":mod_mask(keystroke.modifiers)}),
        );
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        self.commands.close();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Render for WebView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = crate::gui::colors(cx);
        let entity = cx.entity();
        let frame = self.frame.clone();
        div().id("web-preview").relative().size_full().overflow_hidden().bg(rgb(colors.background))
            .track_focus(&self.focus)
            .child(canvas(move |bounds, _, cx| entity.update(cx, |view, _| view.set_bounds(bounds)),
                move |bounds, (), window, _| {
                    if let Some(frame) = frame {
                        let _ = window.paint_image(bounds, Corners::default(), frame, 0, false);
                    }
                }).absolute().size_full())
            .when(self.frame.is_none() && self.error.is_none(), |this| this.child(div().p_3().child("Loading preview…")))
            .when_some(self.error.clone(), |this, error| this.child(div().absolute().top_0().left_0().right_0()
                .p_3().bg(rgb(colors.surface)).text_color(rgb(colors.error)).child(error)
                .child(crate::gui::button(colors, "retry", "Reload").on_click(cx.listener(|view, _: &ClickEvent, _, _| {
                    view.send(json!({"cmd":"reload"}));
                })))))
            .on_mouse_down(MouseButton::Left, cx.listener(|view, event: &MouseDownEvent, window, _| {
                view.focus.focus(window);
                view.pointer("down", event.position, 1, event.modifiers);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|view, event: &MouseUpEvent, _, _| {
                view.pointer("up", event.position, 1, event.modifiers);
            }))
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, _| {
                view.pointer("move", event.position, u32::from(event.pressed_button == Some(MouseButton::Left)), event.modifiers);
            }))
            .on_scroll_wheel(cx.listener(|view, event: &ScrollWheelEvent, _, _| {
                let local = event.position - view.bounds.origin;
                let delta = event.delta.pixel_delta(px(45.));
                view.send(json!({"cmd":"scroll","x":f32::from(local.x),"y":f32::from(local.y),
                    "dx":-f32::from(delta.x)/45.,"dy":-f32::from(delta.y)/45., "mods":mod_mask(event.modifiers)}));
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, _| view.key("key_down", &event.keystroke)))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, _, _| view.key("key_up", &event.keystroke)))
    }
}

fn mod_mask(modifiers: Modifiers) -> u32 {
    u32::from(modifiers.shift)
        | (u32::from(modifiers.control) << 2)
        | (u32::from(modifiers.alt) << 3)
}

fn send_web(mut destination: impl Write, request: &Value) -> Result<()> {
    let data = serde_json::to_vec(request)?;
    destination.write_all(&u32::try_from(data.len())?.to_le_bytes())?;
    destination.write_all(&data)?;
    Ok(())
}

fn read_web(
    mut source: impl BufRead,
    latest: &Mutex<WebUpdate>,
    notify: &async_channel::Sender<()>,
) -> Result<()> {
    loop {
        let mut header = [0; 9];
        source
            .read_exact(&mut header)
            .context("The browser preview process stopped")?;
        let length = u32::from_le_bytes(header[5..9].try_into()?) as usize;
        if length > 68 * 1024 * 1024 {
            bail!("The browser sent an oversized frame");
        }
        let mut bytes = vec![0; length];
        source.read_exact(&mut bytes)?;
        match header[0] {
            b'F' if bytes.len() >= 12 => {
                let width = u32::from_le_bytes(bytes[..4].try_into()?);
                let height = u32::from_le_bytes(bytes[4..8].try_into()?);
                latest.lock().unwrap().frame = render_image(width, height, bytes.split_off(12));
            }
            b'S' => {
                let state: Value = serde_json::from_slice(&bytes)?;
                latest.lock().unwrap().error = Some(state["error"].as_str().map(str::to_owned));
            }
            b'E' => {
                latest.lock().unwrap().error =
                    Some(Some(String::from_utf8_lossy(&bytes).into_owned()))
            }
            _ => continue,
        }
        let _ = notify.try_send(());
    }
}

#[cfg(test)]
mod tests {
    use super::{AssetLoader, LocalPage, PageAssets};
    use std::{
        io::{Read as _, Write as _},
        net::TcpStream,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    fn get(page: &LocalPage, path: &str) -> (u16, String) {
        let (status, _, body) = request(page, path, "GET", "");
        (status, body)
    }

    fn request(page: &LocalPage, path: &str, method: &str, extra: &str) -> (u16, String, String) {
        let url = url::Url::parse(page.url()).unwrap();
        let authority = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap());
        let mut stream = TcpStream::connect(&authority).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n{extra}\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response[9..12].parse().unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        (status, headers.to_ascii_lowercase(), body.to_owned())
    }

    /// A loader backed by the mount grant, as a preview mount's is: every request goes
    /// through `PluginHostApi::read_file` and the openat2 scope.
    fn granted_loader(target: &std::path::Path) -> (AssetLoader, Arc<AtomicBool>) {
        use application::plugins::{HostLimits, PluginGrant, PluginHostApi};
        use domain::plugin::{Capability, Manifest, Mount, MountKind};
        use infrastructure::plugins::v2::DesktopServices;
        let manifest = Manifest {
            name: "markdown".into(),
            version: "1.0.0".into(),
            mounts: vec![Mount {
                id: "view".into(),
                title: "Markdown".into(),
                kind: MountKind::Preview {
                    extensions: vec!["md".into()],
                },
            }],
            commands: Vec::new(),
            capabilities: vec![Capability::ReadMountFiles],
            settings: None,
        };
        let (services, _) = DesktopServices::new(|_| Ok(()), None);
        let api = PluginHostApi::new(services, HostLimits::default());
        let mut grant = PluginGrant::new(&manifest);
        api.set_target(&mut grant, "view", Some(target)).unwrap();
        let live = Arc::new(AtomicBool::new(true));
        let open = live.clone();
        let loader: AssetLoader = Arc::new(move |path: &str| {
            if !open.load(Ordering::Relaxed) {
                return Err("closed".into());
            }
            api.read_file(&grant, "view", path)
                .map_err(|error| error.to_string())
        });
        (loader, live)
    }

    #[test]
    fn a_document_page_loads_assets_only_through_the_mount_grant() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("docs");
        std::fs::create_dir_all(base.join("img")).unwrap();
        std::fs::write(base.join("notes.md"), "# Notes").unwrap();
        std::fs::write(base.join("img/logo.svg"), "<svg/>").unwrap();
        std::fs::write(root.path().join("secret.txt"), "secret").unwrap();
        let (load, live) = granted_loader(&base.join("notes.md"));
        let base_dir = base.canonicalize().unwrap().display().to_string();
        let assets = PageAssets {
            base: base_dir,
            load,
        };

        let page = LocalPage::serve_document("<p>Hello</p>", Some(assets)).unwrap();
        assert_eq!(get(&page, "/"), (200, "<p>Hello</p>".into()));
        assert_eq!(get(&page, "/img/logo.svg"), (200, "<svg/>".into()));
        assert_eq!(get(&page, "/img/../img/logo.svg").0, 200);
        assert_eq!(get(&page, "/../secret.txt").0, 404);
        assert_eq!(get(&page, "/%2e%2e/secret.txt").0, 404);
        assert_eq!(get(&page, "/img/%2e%2e/%2e%2e/secret.txt").0, 404);

        // Links made after the page started are checked when they are requested.
        std::os::unix::fs::symlink(root.path().join("secret.txt"), base.join("leak.txt")).unwrap();
        std::os::unix::fs::symlink(root.path(), base.join("up")).unwrap();
        assert_eq!(get(&page, "/leak.txt").0, 404);
        assert_eq!(get(&page, "/up/secret.txt").0, 404);

        assert!(page.set_document("<p>Again</p>"));
        assert_eq!(get(&page, "/"), (200, "<p>Again</p>".into()));

        // A closed preview's grant serves nothing more.
        live.store(false, Ordering::Relaxed);
        assert_eq!(get(&page, "/img/logo.svg").0, 404);

        let bare = LocalPage::serve_document("<p>Alone</p>", None).unwrap();
        assert_eq!(get(&bare, "/"), (200, "<p>Alone</p>".into()));
        assert_eq!(get(&bare, "/logo.svg").0, 404);
    }

    #[test]
    fn media_ranges_handle_bounds_suffixes_and_unsupported_syntax() {
        use super::{ByteRange::*, byte_range};
        for (value, size, expected) in [
            (None, 10, Full),
            (Some("bytes=2-4"), 10, Partial(2..5)),
            (Some("bytes=2-"), 10, Partial(2..10)),
            (Some("bytes=-3"), 10, Partial(7..10)),
            (Some("bytes=-99"), 10, Partial(0..10)),
            (Some("bytes=8-99"), 10, Partial(8..10)),
            (Some("bytes=0-18446744073709551615"), 10, Partial(0..10)),
            (Some("bytes=10-"), 10, Unsatisfiable),
            (Some("bytes=4-2"), 10, Unsatisfiable),
            (Some("bytes=-0"), 10, Unsatisfiable),
            (Some("bytes=0-0"), 0, Unsatisfiable),
            (Some("bytes=0-1,4-5"), 10, Full),
            (Some("bytes=abc-3"), 10, Full),
            (Some("bytes=0-no"), 10, Full),
            (Some("bytes=0"), 10, Full),
            (Some("items=0-1"), 10, Full),
        ] {
            assert_eq!(byte_range(value, size), expected, "{value:?}, size={size}");
        }
    }

    #[test]
    fn media_assets_serve_ranges_through_folder_and_mount_routes() {
        let root = tempfile::tempdir().unwrap();
        let entry = root.path().join("index.html");
        std::fs::write(&entry, "<audio controls src='sample.wav'></audio>").unwrap();
        std::fs::write(root.path().join("sample.wav"), "0123456789").unwrap();
        let folder = LocalPage::serve(&entry).unwrap();
        let (load, _) = granted_loader(&entry);
        let document = LocalPage::serve_document(
            "<audio controls src='sample.wav'></audio>",
            Some(PageAssets {
                base: root.path().canonicalize().unwrap().display().to_string(),
                load,
            }),
        )
        .unwrap();
        for page in [&folder, &document] {
            let (status, headers, body) = request(page, "/sample.wav", "GET", "");
            assert_eq!((status, body.as_str()), (200, "0123456789"));
            assert!(headers.contains("accept-ranges: bytes"));
            assert!(headers.contains("content-type: audio/"));
            assert!(headers.contains("content-length: 10"));
            let (status, headers, body) = request(
                page,
                "/sample.wav",
                "GET",
                "Range: bytes=2-4\r\nIf-Range: \"stale-version\"\r\n",
            );
            assert_eq!((status, body.as_str()), (200, "0123456789"));
            assert!(headers.contains("content-length: 10"));
            assert!(!headers.contains("content-range:"));
            for (range, expected_range, expected_body) in [
                ("2-4", "2-4/10", "234"),
                ("7-", "7-9/10", "789"),
                ("-2", "8-9/10", "89"),
                ("8-99", "8-9/10", "89"),
            ] {
                let (status, headers, body) = request(
                    page,
                    "/sample.wav",
                    "GET",
                    &format!("Range: bytes={range}\r\n"),
                );
                assert_eq!((status, body.as_str()), (206, expected_body));
                assert!(headers.contains(&format!("content-range: bytes {expected_range}")));
                assert!(headers.contains(&format!("content-length: {}", expected_body.len())));
            }
            let (status, headers, body) =
                request(page, "/sample.wav", "GET", "Range: bytes=10-\r\n");
            assert_eq!((status, body.as_str()), (416, ""));
            assert!(headers.contains("content-range: bytes */10"));
            let (status, headers, body) =
                request(page, "/sample.wav", "HEAD", "Range: bytes=2-4\r\n");
            assert_eq!((status, body.as_str()), (200, ""));
            assert!(headers.contains("content-length: 10"));
        }
    }

    /// Uses the compiled production helper and both actual artifact asset routes.
    /// Needs a GTK display, Python 3 and a working GStreamer audio sink/codecs.
    #[test]
    #[ignore = "requires WebKitGTK display and audio runtime; see docs/webkit-audio.md"]
    fn embedded_audio_plays_through_local_page_routes() {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};

        let root = tempfile::tempdir().unwrap();
        let helper = root.path().join("power-webkit");
        fs::write(&helper, super::HELPER).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let entry = root.path().join("index.html");
        fs::write(&entry, "").unwrap();
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scripts/check-webkit-audio.py");
        let check = |page: &LocalPage| {
            assert!(
                Command::new("python3")
                    .arg(&script)
                    .arg("--helper")
                    .arg(&helper)
                    .arg("--root")
                    .arg(root.path())
                    .arg("--url")
                    .arg(page.url())
                    .status()
                    .expect("run embedded audio regression harness")
                    .success(),
                "embedded playback failed through {}",
                page.url()
            );
        };

        // Built-in HTML artifacts: the entry and relative WAVs are local files.
        let folder = LocalPage::serve(&entry).unwrap();
        check(&folder);
        // Plugin documents: assets go through the mount grant, never file://.
        let (load, _) = granted_loader(&entry);
        let document = LocalPage::serve_document(
            &fs::read_to_string(&entry).unwrap(),
            Some(PageAssets {
                base: root.path().canonicalize().unwrap().display().to_string(),
                load,
            }),
        )
        .unwrap();
        check(&document);
    }
}

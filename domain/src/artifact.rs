use std::{error::Error, fmt, path::PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use {
    std::path::Path,
    url::{Host, Url},
};

pub const URI_PREFIX: &str = "pwr://artifact/";
pub const LEGACY_URI_PREFIX: &str = "power://artifact/";

pub fn artifact_id(uri: &str) -> Option<&str> {
    uri.strip_prefix(URI_PREFIX)
        .or_else(|| uri.strip_prefix(LEGACY_URI_PREFIX))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    Image(PathBuf),
    Video(PathBuf),
    Html(PathBuf),
    /// A local file no built-in viewer handles. The GUI looks for a plugin that previews
    /// its extension; the daemon doesn't need to know which one.
    File(PathBuf),
    Loopback(String),
}

impl Target {
    /// Picks the built-in viewer for a local file by its extension, or `File` for any other
    /// extension.
    pub fn from_file(path: PathBuf) -> Self {
        match path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "png" | "jpg" | "jpeg" | "webp" => Self::Image(path),
            "mp4" | "webm" => Self::Video(path),
            "htm" | "html" => Self::Html(path),
            _ => Self::File(path),
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Image(path) | Self::Video(path) | Self::Html(path) | Self::File(path) => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            Self::Loopback(url) => url.clone(),
        }
    }
}

pub enum TargetLocation {
    File(PathBuf),
    Loopback(String),
}

#[cfg(not(target_arch = "wasm32"))]
impl TargetLocation {
    pub fn parse(value: &str, cwd: &Path) -> Result<Self, TargetError> {
        let Ok(url) = Url::parse(value) else {
            return Ok(Self::File(cwd.join(value)));
        };
        match url.scheme() {
            "file" => url
                .to_file_path()
                .map(Self::File)
                .map_err(|_| TargetError::RemoteFile),
            "http" | "https" if is_loopback(&url) => Ok(Self::Loopback(url.into())),
            _ => Err(TargetError::RemotePreview),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_loopback(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.host() {
        Some(Host::Domain(host)) => host == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[derive(Debug)]
pub enum TargetError {
    RemoteFile,
    RemotePreview,
}

impl fmt::Display for TargetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::RemoteFile => "Expected a local file URL",
            Self::RemotePreview => "Preview links must point to a local file or a loopback URL",
        })
    }
}

impl Error for TargetError {}

#[derive(Debug)]
pub struct ResolvedArtifact {
    pub target: Target,
    pub title: String,
}

pub struct ArtifactRecord {
    pub id: String,
    pub session: String,
    pub worktree: PathBuf,
    pub artifact: ResolvedArtifact,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn preserves_the_artifact_target_rules() {
        for url in [
            "http://localhost:3000/",
            "https://127.1/",
            "http://[::1]:80/",
        ] {
            assert!(matches!(
                TargetLocation::parse(url, Path::new("/workspace")),
                Ok(TargetLocation::Loopback(_))
            ));
        }
        for url in ["http://example.com/", "http://user@localhost/"] {
            assert!(matches!(
                TargetLocation::parse(url, Path::new("/workspace")),
                Err(TargetError::RemotePreview)
            ));
        }
        let path = PathBuf::from("/workspace/report.HTML");
        assert_eq!(Target::from_file(path.clone()), Target::Html(path));
        let notes = PathBuf::from("/workspace/notes.md");
        assert_eq!(Target::from_file(notes.clone()), Target::File(notes));
        let bare = PathBuf::from("/workspace/Makefile");
        assert_eq!(Target::from_file(bare.clone()), Target::File(bare));
        assert_eq!(
            Target::File("/workspace/notes.md".into()).title(),
            "notes.md"
        );
    }
}

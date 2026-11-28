//! Which capability each host call needs, and which files a mount may read.

use super::{
    event::Topic,
    manifest::{Capability, MountKind},
};
use std::{
    error::Error,
    fmt,
    path::{Component, Path, PathBuf},
};

/// A host import a plugin calls, as far as capability checks care.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostCall {
    Overview,
    ActiveView,
    StatusFields,
    Palette,
    Settings,
    /// `now-ms` and `local-time`.
    Clock,
    RunCommand,
    ReadFile,
    StartTimer,
    StopTimer,
    Subscribe(Topic),
    Unsubscribe,
    Storage,
    Log,
}

impl HostCall {
    /// The capability the manifest must list for this call, or none for calls every
    /// plugin may make.
    pub fn required(self) -> Option<Capability> {
        match self {
            Self::Overview | Self::Subscribe(Topic::Overview) => Some(Capability::QueryOverview),
            Self::ActiveView | Self::StatusFields | Self::Subscribe(Topic::ActiveView) => {
                Some(Capability::QueryActiveView)
            }
            Self::RunCommand => Some(Capability::RunCommands),
            Self::ReadFile => Some(Capability::ReadMountFiles),
            Self::StartTimer => Some(Capability::Timers),
            Self::Storage => Some(Capability::Storage),
            Self::Palette
            | Self::Settings
            | Self::Clock
            | Self::StopTimer
            | Self::Subscribe(Topic::Theme)
            | Self::Unsubscribe
            | Self::Log => None,
        }
    }
}

/// The files one mount may read, for `files.read`, image paths and html base folders.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileScope {
    /// Panels and the bottom bar read no files.
    None,
    /// A preview reads its target and anything under the target's folder, so relative
    /// links and images work.
    Folder(PathBuf),
}

/// Why a path was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileScopeError {
    /// The mount has no file scope.
    NoScope,
    /// The path leaves the scope's folder.
    OutsideScope(PathBuf),
    /// A preview target must be an absolute path to a file.
    InvalidTarget(PathBuf),
}

impl fmt::Display for FileScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoScope => write!(f, "This mount can't read files"),
            Self::OutsideScope(path) => {
                write!(
                    f,
                    "{} is outside the files this mount may read",
                    path.display()
                )
            }
            Self::InvalidTarget(path) => {
                write!(
                    f,
                    "Preview target {} isn't an absolute file path",
                    path.display()
                )
            }
        }
    }
}

impl Error for FileScopeError {}

impl FileScope {
    /// The scope of a mount of `kind`. A preview's scope is its target's folder; `target`
    /// should already be canonical.
    pub fn for_mount(kind: &MountKind, target: Option<&Path>) -> Result<Self, FileScopeError> {
        match (kind, target) {
            (MountKind::Preview { .. }, Some(target)) => {
                let normal = normalize(target)
                    .filter(|path| path.is_absolute() && path.file_name().is_some())
                    .ok_or_else(|| FileScopeError::InvalidTarget(target.to_owned()))?;
                let folder = normal
                    .parent()
                    .ok_or_else(|| FileScopeError::InvalidTarget(target.to_owned()))?;
                Ok(Self::Folder(folder.to_owned()))
            }
            _ => Ok(Self::None),
        }
    }

    /// Resolves a path a plugin named: relative paths join the scope's folder, `.` and `..`
    /// are applied lexically, and the result must stay inside the folder. Symlinks are the
    /// caller's job: canonicalize the result and check it again with `contains`.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, FileScopeError> {
        let Self::Folder(folder) = self else {
            return Err(FileScopeError::NoScope);
        };
        let joined = folder.join(path);
        match normalize(&joined) {
            Some(normal) if normal.starts_with(folder) => Ok(normal),
            _ => Err(FileScopeError::OutsideScope(joined)),
        }
    }

    /// Whether an absolute, canonical path lies inside the scope.
    pub fn contains(&self, path: &Path) -> bool {
        match self {
            Self::None => false,
            Self::Folder(folder) => {
                path.is_absolute()
                    && path.starts_with(folder)
                    && !path
                        .components()
                        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
            }
        }
    }
}

/// Applies `.` and `..` without touching the file system. None when `..` would climb
/// past the start of the path.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normal.pop() || normal.as_os_str().is_empty() {
                    return None;
                }
            }
            other => normal.push(other),
        }
    }
    Some(normal)
}

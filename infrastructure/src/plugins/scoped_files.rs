use anyhow::{Context, Result, ensure};
use application::plugins::ScopedFiles;
use rustix::{
    fd::OwnedFd,
    fs::{CWD, FileType, Mode, OFlags, ResolveFlags, fstat, openat2},
};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

/// Pins the containing directory of a host-selected preview target. The returned
/// handle is the only authority a plugin has to open files in that directory.
pub fn open_preview_files(target: &Path) -> Result<(PathBuf, Box<dyn ScopedFiles>)> {
    let target = target.canonicalize().context("Resolve preview target")?;
    let folder = target.parent().context("Preview target has no directory")?;
    let file = target
        .file_name()
        .context("Preview target has no filename")?;
    let directory = openat2(
        CWD,
        folder,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .context("Open preview scope")?;
    let files = Directory(directory);
    let selected = files.open(Path::new(file), OFlags::PATH)?;
    ensure!(
        file_type(&selected)? == FileType::RegularFile,
        "Preview target is not a regular file"
    );
    Ok((target, Box::new(files)))
}

struct Directory(OwnedFd);

impl Directory {
    fn open(&self, relative: &Path, flags: OFlags) -> Result<OwnedFd> {
        openat2(
            &self.0,
            relative,
            flags | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
        )
        .with_context(|| format!("Open {} inside preview scope", relative.display()))
    }
}

impl ScopedFiles for Directory {
    fn check_path(&self, relative: &Path) -> Result<()> {
        let fd = self.open(relative, OFlags::PATH)?;
        ensure!(
            matches!(file_type(&fd)?, FileType::RegularFile | FileType::Directory),
            "Preview resource is not a regular file or directory"
        );
        Ok(())
    }

    fn read(&self, relative: &Path, max_bytes: u64) -> Result<Vec<u8>> {
        let fd = self.open(relative, OFlags::RDONLY | OFlags::NONBLOCK)?;
        ensure!(
            file_type(&fd)? == FileType::RegularFile,
            "Preview resource is not a regular file"
        );
        let mut bytes = Vec::new();
        File::from(fd)
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= max_bytes,
            "Preview resource exceeds {max_bytes} bytes"
        );
        Ok(bytes)
    }
}

fn file_type(fd: &OwnedFd) -> Result<FileType> {
    Ok(FileType::from_raw_mode(fstat(fd)?.st_mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn each_open_enforces_scope_after_path_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("preview");
        let outside = temp.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(root.join("target"), b"target").unwrap();
        fs::write(root.join("asset"), b"safe").unwrap();
        fs::write(outside.join("asset"), b"secret").unwrap();
        symlink("asset", root.join("in-scope")).unwrap();

        let (_, files) = open_preview_files(&root.join("target")).unwrap();
        let asset = Path::new("asset");
        files.check_path(Path::new(".")).unwrap();
        files.check_path(asset).unwrap();
        assert_eq!(files.read(Path::new("in-scope"), 4).unwrap(), b"safe");
        assert!(files.read(asset, 3).is_err());

        fs::remove_file(root.join(asset)).unwrap();
        symlink("../outside/asset", root.join(asset)).unwrap();
        assert!(files.read(asset, 100).is_err());
        assert!(files.check_path(asset).is_err());

        let moved = temp.path().join("moved");
        fs::rename(&root, &moved).unwrap();
        symlink(&outside, &root).unwrap();
        assert_eq!(files.read(Path::new("target"), 6).unwrap(), b"target");
        assert!(files.read(asset, 100).is_err());
        assert!(files.check_path(Path::new("missing")).is_err());
    }
}

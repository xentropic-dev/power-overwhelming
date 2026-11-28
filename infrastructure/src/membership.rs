//! Whether a process belongs to a session, read from the session's ownership boundary
//! rather than only its terminal's ancestry. A session's boundary holds the processes in
//! the cgroups its launches recorded and, without cgroups, every descendant of its
//! fallback reaper, which adopts what the program detaches. Neither can be entered by
//! a process started elsewhere. `POWER_SESSION` can be set by anyone, so it never proves
//! that a process is inside, but a process carrying it is never confirmed outside.
//! Anything that cannot be read is `Unknown`, never `NotOwned`.

use application::Ownership;
use std::{fs, path::Path};

const MARKER: &[u8] = b"POWER_SESSION=";
/// Ancestors checked before giving up, which proves nothing.
const MAX_DEPTH: usize = 64;

/// Where the boundary of a session puts process `pid`. `scopes` are the cgroups its
/// launches recorded, as `/sys/fs/cgroup/...` paths, and `reaper` its fallback reaper.
/// `Owned` and `Unknown` are final. `NotOwned` only says this boundary does not hold it,
/// so the caller may still ask the terminal.
pub(crate) fn boundary(pid: u32, scopes: &[impl AsRef<Path>], reaper: Option<u32>) -> Ownership {
    boundary_in(Path::new("/proc"), pid, scopes, reaper)
}

fn boundary_in(
    proc: &Path,
    pid: u32,
    scopes: &[impl AsRef<Path>],
    reaper: Option<u32>,
) -> Ownership {
    let Ok(cgroup) = fs::read_to_string(proc.join(pid.to_string()).join("cgroup")) else {
        return Ownership::Unknown;
    };
    let Some(cgroup) = cgroup.lines().find_map(|line| line.strip_prefix("0::")) else {
        return Ownership::Unknown;
    };
    let cgroup = Path::new("/sys/fs/cgroup").join(cgroup.trim_start_matches('/'));
    if scopes.iter().any(|scope| cgroup.starts_with(scope)) {
        return Ownership::Owned;
    }
    let Some(reaper) = reaper else {
        return Ownership::NotOwned;
    };
    let mut current = pid;
    for _ in 0..MAX_DEPTH {
        let Some(parent) = parent(proc, current) else {
            // The chain broke before init, so the process may have just been reparented.
            return Ownership::Unknown;
        };
        if parent == reaper {
            return Ownership::Owned;
        }
        if parent <= 1 {
            return Ownership::NotOwned;
        }
        current = parent;
    }
    Ownership::Unknown
}

/// Whether `pid` or an ancestor carries `session`'s mark: `Unknown` if so, since it
/// claims the session without proving it, otherwise `NotOwned`. An ancestor that cannot
/// be read runs as someone else, so it carries no mark of this user's sessions.
pub(crate) fn marked_for(pid: u32, session: &str) -> Ownership {
    marked_for_in(Path::new("/proc"), pid, session)
}

fn marked_for_in(proc: &Path, pid: u32, session: &str) -> Ownership {
    let marker = [MARKER, session.as_bytes()].concat();
    let mut current = pid;
    for _ in 0..MAX_DEPTH {
        let Ok(environ) = fs::read(proc.join(current.to_string()).join("environ")) else {
            // A process that vanished proves nothing. One that exists but cannot be read
            // runs as someone else.
            if current == pid || !proc.join(current.to_string()).exists() {
                return Ownership::Unknown;
            }
            return Ownership::NotOwned;
        };
        if environ.split(|byte| *byte == 0).any(|item| item == marker) {
            return Ownership::Unknown;
        }
        match parent(proc, current) {
            Some(parent) if parent > 1 => current = parent,
            Some(_) => return Ownership::NotOwned,
            None => return Ownership::Unknown,
        }
    }
    Ownership::Unknown
}

/// Whether process `pid` carries any session's mark. Only a readable environment
/// without one is `NotOwned`.
pub(crate) fn marked(pid: u32) -> Ownership {
    marked_in(Path::new("/proc"), pid)
}

fn marked_in(proc: &Path, pid: u32) -> Ownership {
    match fs::read(proc.join(pid.to_string()).join("environ")) {
        Ok(environ)
            if environ
                .split(|byte| *byte == 0)
                .any(|item| item.starts_with(MARKER)) =>
        {
            Ownership::Owned
        }
        Ok(_) => Ownership::NotOwned,
        Err(_) => Ownership::Unknown,
    }
}

fn parent(proc: &Path, pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A fake `/proc`, inside the build directory.
    struct Fake(PathBuf);

    impl Fake {
        fn new(name: &str) -> Self {
            let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../target"))
                .join(format!("membership-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn process(&self, pid: u32, parent: u32, cgroup: &str, environ: Option<&str>) {
            let dir = self.0.join(pid.to_string());
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("stat"), format!("{pid} (a b) S {parent} 0")).unwrap();
            fs::write(dir.join("cgroup"), format!("0::{cgroup}\n")).unwrap();
            if let Some(environ) = environ {
                fs::write(dir.join("environ"), environ.replace(' ', "\0")).unwrap();
            }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const NONE: &[&str] = &[];
    const SCOPE: &[&str] = &["/sys/fs/cgroup/power.slice/s.scope"];

    #[test]
    fn a_detached_descendant_that_cleared_its_environment_stays_owned() {
        let proc = Fake::new("detached");
        // Without cgroups: the reaper adopted a process that left the program's tree
        // and cleared its environment, so terminal ancestry no longer finds it.
        proc.process(10, 1, "/user.slice", Some("POWER_SESSION=s"));
        proc.process(12, 10, "/user.slice", Some("HOME=/h"));
        proc.process(13, 12, "/user.slice", Some("HOME=/h"));
        assert_eq!(boundary_in(&proc.0, 13, NONE, Some(10)), Ownership::Owned);
        // With cgroups: init adopted it, but it stays in the session's scope.
        proc.process(20, 1, "/power.slice/s.scope/sub", Some("HOME=/h"));
        assert_eq!(boundary_in(&proc.0, 20, SCOPE, None), Ownership::Owned);
        assert_eq!(
            boundary_in(&proc.0, 20, NONE, Some(10)),
            Ownership::NotOwned
        );
    }

    #[test]
    fn a_session_mark_never_proves_ownership_and_never_proves_absence() {
        let proc = Fake::new("mark");
        // A process outside the boundary that sets the mark, or whose parent did.
        proc.process(30, 1, "/user.slice", Some("POWER_SESSION=s"));
        proc.process(31, 30, "/user.slice", Some("HOME=/h"));
        for pid in [30, 31] {
            assert_eq!(boundary_in(&proc.0, pid, SCOPE, None), Ownership::NotOwned);
            assert_eq!(marked_for_in(&proc.0, pid, "s"), Ownership::Unknown);
        }
        assert_eq!(marked_for_in(&proc.0, 31, "other"), Ownership::NotOwned);
        assert_eq!(marked_in(&proc.0, 30), Ownership::Owned);
        assert_eq!(marked_in(&proc.0, 31), Ownership::NotOwned);
    }

    #[test]
    fn an_unreadable_process_is_unknown_never_outside() {
        let proc = Fake::new("unknown");
        assert_eq!(
            boundary_in(&proc.0, 40, SCOPE, Some(10)),
            Ownership::Unknown
        );
        proc.process(41, 1, "/user.slice", None);
        assert_eq!(marked_in(&proc.0, 41), Ownership::Unknown);
        assert_eq!(marked_for_in(&proc.0, 41, "s"), Ownership::Unknown);
        // A parent that vanished mid-walk proves nothing.
        proc.process(42, 99, "/user.slice", Some("HOME=/h"));
        assert_eq!(boundary_in(&proc.0, 42, NONE, Some(10)), Ownership::Unknown);
        assert_eq!(marked_for_in(&proc.0, 42, "s"), Ownership::Unknown);
    }
}

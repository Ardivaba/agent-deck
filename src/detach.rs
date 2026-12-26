//! Keeps the `agent-deck.exe` in the repository root replaceable while the app is running.
//!
//! Windows locks the file of a running program, so rebuilding, `git pull` and `git checkout` would
//! fail for as long as a window is open. The root copy therefore only starts a cached copy of itself.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Tells the copy which folder it was started from.
pub const ROOT: &str = "AGENT_DECK_ROOT";
pub const EXE: &str = if cfg!(windows) { "agent-deck.exe" } else { "agent-deck" };

static STARTED_FROM: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Keep the folder this window was started from, before panes could inherit the variable.
pub fn remember_root() {
    let _ = STARTED_FROM.set(std::env::var_os(ROOT).map(PathBuf::from));
    // SAFETY: called first thing in `main`, before any other thread exists.
    unsafe { std::env::remove_var(ROOT) };
}

/// The folder with the repository's executable, if this window was started by it.
pub fn root() -> Option<&'static Path> {
    STARTED_FROM.get().and_then(Option::as_deref)
}

/// The executable there is another version than the one that runs.
pub fn is_behind() -> bool {
    let read = |p: PathBuf| std::fs::read(p).ok();
    let (Some(there), Some(here)) = (root().and_then(|r| read(r.join(EXE))), std::env::current_exe().ok().and_then(read)) else {
        return false;
    };
    there != here
}

/// Hand over to a cached copy if this is the repository's executable.
/// Returns true if the copy was started and this process should end.
pub fn hand_over(args: &[String]) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    if !cfg!(windows) || !exe.parent().is_some_and(|dir| dir.join("Cargo.toml").is_file()) {
        return false;
    }
    let Some(cache) = std::env::var_os("LOCALAPPDATA") else { return false };
    let cache = PathBuf::from(cache).join("agent-deck").join("run");
    // If anything goes wrong, running in place still works; the file is just locked then.
    cached_copy(&exe, &cache)
        .and_then(|copy| std::process::Command::new(copy).args(args).env(ROOT, exe.parent().unwrap_or(Path::new(""))).spawn())
        .is_ok()
}

/// Copy `exe` into a folder named after its content, and drop copies of other versions.
fn cached_copy(exe: &Path, cache: &Path) -> io::Result<PathBuf> {
    let bytes = std::fs::read(exe)?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let version = format!("{:016x}", hasher.finish());
    let dir = cache.join(&version);
    let copy = dir.join("agent-deck.exe");
    if std::fs::read(&copy).ok().as_ref() != Some(&bytes) {
        std::fs::create_dir_all(&dir)?;
        // Renamed into place, so two windows starting together never see half a file.
        let partial = dir.join(format!("{}.partial", std::process::id()));
        std::fs::write(&partial, &bytes)?;
        std::fs::rename(&partial, &copy)?;
    }
    for old in std::fs::read_dir(cache)?.flatten().filter(|e| e.file_name() != *version) {
        // Fails for versions that still have a window open, which is what we want.
        if std::fs::remove_file(old.path().join("agent-deck.exe")).is_ok() {
            let _ = std::fs::remove_dir(old.path());
        }
    }
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_each_version_and_removes_old_ones() {
        let root = std::env::temp_dir().join(format!("agent-deck-detach-{}", std::process::id()));
        let (exe, cache) = (root.join("app.exe"), root.join("run"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&exe, "one").unwrap();
        let first = cached_copy(&exe, &cache).unwrap();
        assert_eq!(cached_copy(&exe, &cache).unwrap(), first);
        std::fs::write(&exe, "two").unwrap();
        let second = cached_copy(&exe, &cache).unwrap();
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        assert!(!first.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}

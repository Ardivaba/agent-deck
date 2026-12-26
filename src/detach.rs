//! Keeps the `agent-deck.exe` in the repository root replaceable while the app is running.
//!
//! Windows locks the file of a running program, so rebuilding, `git pull` and `git checkout` would
//! fail for as long as a window is open. The root copy therefore only starts a cached copy of itself.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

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
        .and_then(|copy| std::process::Command::new(copy).args(args).spawn())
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

//! `link.json`, beside the window's own settings: the switch, the name, the paired PC and its key.
//! Only the user changes it, in the window or by hand. No tool of the agents and no message reaches it.

use super::helper::Allowed;
use super::notes;
use crate::theme::Config;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const PORT: u16 = 47417;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paired {
    pub name: String,
    pub key: String,
    /// Where the other PC listens. None: this one listens, and gives out the jobs.
    pub address: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub on: bool,
    pub name: String,
    pub port: u16,
    pub other: Option<Paired>,
    /// The folder with chat.json and said.json, on the PC that has the conversation.
    pub talk_folder: Option<PathBuf>,
    pub talk_seen: Option<String>,
    /// What the helper may do, on the PC that takes jobs.
    pub helper: Allowed,
    /// The folder with a game's notes and tasks, and what of it goes to the other PC.
    pub notes: notes::Allowed,
    /// What a newer version has written stays.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { on: false, name: String::new(), port: PORT, other: None, talk_folder: None, talk_seen: None, helper: Allowed::default(), notes: notes::Allowed::default(), rest: Map::new() }
    }
}

/// The folder all of the link's files are in.
pub fn home() -> PathBuf {
    Config::path().parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Write beside it and rename, so that nobody ever reads half a file.
pub fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(format!(".{}.part", std::process::id()));
    std::fs::write(&part, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&part, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

impl Settings {
    /// Returns the settings, and a message if there are some that can't be read. Those are kept aside.
    pub fn load(home: &Path) -> (Self, Option<String>) {
        let path = home.join("link.json");
        let Ok(text) = std::fs::read_to_string(&path) else { return (Self::default(), None) };
        match serde_json::from_str(&text) {
            Ok(s) => (s, None),
            Err(e) => {
                let aside = path.with_extension("json.broken");
                let _ = std::fs::rename(&path, &aside);
                (Self::default(), Some(format!("link.json was invalid ({e}); moved to {}", aside.display())))
            }
        }
    }

    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        write_whole(&home.join("link.json"), &serde_json::to_string_pretty(self)?)
    }
}

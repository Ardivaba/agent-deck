//! The conversation with the agent that leads the others. It lies in two files, so that other programs
//! can show and continue the same one: `chat.json`, written by the agent, and `said.json`, by the people.

use super::settings::write_whole;
use super::wire::Spoken;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How much of it is shown and sent.
const LINES: usize = 150;
const BYTES: usize = 200_000;
/// The longest line, in bytes. Other programs that show the conversation have no room for more.
pub const LONGEST: usize = 2_200;

type Stamp = [Option<(SystemTime, u64)>; 2];

pub struct Files {
    folder: PathBuf,
    stamp: Option<Stamp>,
}

fn read(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(json!({})),
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{} can't be read: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("{} can't be read: {e}", path.display())),
    }
}

/// An id made by the other PC, as it may stand in the file.
pub fn is_id(id: &str) -> bool {
    id.len() < 48 && id.starts_with("said-") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Files {
    pub fn new(folder: PathBuf) -> Self {
        Self { folder, stamp: None }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn stamp(&self) -> Stamp {
        ["chat.json", "said.json"].map(|n| {
            let m = std::fs::metadata(self.folder.join(n)).ok()?;
            Some((m.modified().ok()?, m.len()))
        })
    }

    /// The conversation, if it has changed since the last call. While a file is being written it
    /// can't be read for a moment; then the next call does it.
    pub fn news(&mut self) -> Option<Vec<Spoken>> {
        let stamp = self.stamp();
        if self.stamp == Some(stamp) {
            return None;
        }
        let (chat, said) = (read(&self.folder.join("chat.json")).ok()?, read(&self.folder.join("said.json")).ok()?);
        self.stamp = Some(stamp);
        let mut lines = Vec::new();
        for (list, who, person) in [(&chat["messages"], "from", false), (&said["said"], "player", true)] {
            for v in list.as_array().into_iter().flatten() {
                let text = |k: &str, most: usize| v[k].as_str().unwrap_or("").chars().take(most).collect::<String>();
                let line = Spoken { id: text("id", 60), from: text(who, 40), text: text("text", 4000), time: text("time", 32), person };
                if !line.text.is_empty() {
                    lines.push(line);
                }
            }
        }
        // Both lists are in order already; a stable sort keeps lines of the same second as they were.
        lines.sort_by(|a, b| a.time.cmp(&b.time));
        let mut room = BYTES;
        let from = lines.iter().rposition(|l| {
            let need = l.text.len() + 200;
            let full = room < need;
            room = room.saturating_sub(need);
            full
        });
        lines.drain(..from.map_or(0, |i| i + 1).max(lines.len().saturating_sub(LINES)));
        Some(lines)
    }

    /// Add what a person said. The file is read anew each time, as another program may have added to it.
    pub fn add(&self, line: &Spoken) -> Result<(), String> {
        let path = self.folder.join("said.json");
        for _ in 0..20 {
            let before = self.stamp()[1];
            let mut all = read(&path)?;
            if !all.is_object() {
                return Err(format!("{} isn't what was expected", path.display()));
            }
            if !all["said"].is_array() {
                all["said"] = json!([]);
            }
            let list = all["said"].as_array_mut().ok_or("said.json: no list")?;
            if list.iter().any(|v| v["id"] == *line.id) {
                return Ok(());
            }
            list.push(json!({"id": line.id, "player": line.from, "text": line.text, "time": line.time}));
            let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
            if self.stamp()[1] == before && write_whole(&path, &text).is_ok() {
                // Another program may have read the file just before and write it just after.
                std::thread::sleep(std::time::Duration::from_millis(60));
                if read(&path).is_ok_and(|v| v["said"].as_array().is_some_and(|l| l.iter().any(|v| v["id"] == *line.id))) {
                    return Ok(());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        Err(format!("{} can't be written", path.display()))
    }
}

/// Cut a long text into lines that fit, at a space if there is one.
pub fn pieces(text: &str) -> Vec<String> {
    let mut rest = text.trim();
    let mut out = Vec::new();
    while rest.len() > LONGEST {
        let mut at = LONGEST;
        while !rest.is_char_boundary(at) {
            at -= 1;
        }
        let cut = rest[..at].rfind(char::is_whitespace).filter(|c| *c > at / 2).unwrap_or(at);
        out.push(rest[..cut].trim_end().to_owned());
        rest = rest[cut..].trim_start();
    }
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

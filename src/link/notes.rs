//! The folder with a game's notes and tasks, on both PCs, also when each of the two plays alone.
//!
//! Each side says what it has (name, size, checksum), the other one asks for what it lacks. So nothing comes twice,
//! nothing is lost while the line is down, and nobody has to remember what was sent. There are two sorts of files:
//!
//! - *Tasks*: written by the agent on the first PC. They go into the folder itself on the other PC, where the game looks
//!   for them, under four fixed names and with the pictures they name.
//! - *Notes*: what a PC's players have written. They go into `from <name>/` on the other PC. So no file ever has two
//!   writers.
//!
//! Nothing but these files is read or written, nothing is ever deleted, and only the user chooses the folder and what goes out.

use super::parcel::{hex, is_plain_name};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const TASKS: [&str; 4] = ["board.json", "questions.json", "chat.json", "changelog.json"];
const NOTES: [&str; 5] = ["feedback.json", "answers.json", "replies.json", "said.json", "removed.json"];
const PICTURES: [&str; 3] = ["jpg", "jpeg", "png"];
pub const LARGEST: u64 = 8 << 20;
/// Pictures in one list; of more than these the oldest stay behind.
const MOST: usize = 2000;

/// What the user has chosen, on this PC.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Allowed {
    /// Where they lie. None: nothing comes and nothing goes.
    pub folder: Option<PathBuf>,
    /// On the first PC: the tasks go to the other one. There: they are taken into the folder.
    pub tasks: bool,
    /// What was written on this PC goes to the other one.
    pub mine: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub tasks: bool,
}

fn kind(name: &str) -> String {
    name.rsplit_once('.').map(|(_, k)| k.to_ascii_lowercase()).unwrap_or_default()
}

fn is_picture(name: &str) -> bool {
    PICTURES.contains(&kind(name).as_str()) && is_plain_name(name)
}

impl Entry {
    /// May this come from the other PC?
    pub fn is_allowed(&self) -> bool {
        let known = if self.tasks { TASKS.contains(&self.name.as_str()) } else { NOTES.contains(&self.name.as_str()) };
        let sum = self.sha256.len() == 64 && self.sha256.bytes().all(|b| b.is_ascii_hexdigit());
        (known || is_picture(&self.name)) && sum && self.size <= LARGEST
    }
}

/// Every text in there that names a picture, in the order in which they stand.
fn pictures(v: &Value, found: &mut Vec<String>) {
    match v {
        Value::String(s) if is_picture(s) => found.push(s.clone()),
        Value::Array(all) => all.iter().for_each(|v| pictures(v, found)),
        Value::Object(all) => all.values().for_each(|v| pictures(v, found)),
        _ => {}
    }
}

/// What a file was when it was last read, and the pictures it names.
struct Known {
    size: u64,
    time: Option<SystemTime>,
    sha256: String,
    names: Vec<String>,
    /// A text that isn't whole just now isn't offered.
    whole: bool,
}

pub struct Files {
    allowed: Allowed,
    /// This PC has the agent that writes the tasks.
    leads: bool,
    other: String,
    known: HashMap<PathBuf, Known>,
    /// The tasks this program has written, by their checksums: what somebody else put there is laid aside first.
    record: PathBuf,
    written: HashMap<String, String>,
}

impl Files {
    pub fn new(allowed: Allowed, leads: bool, other: &str, record: PathBuf) -> Self {
        let written = std::fs::read_to_string(&record).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Self { allowed, leads, other: other.into(), known: HashMap::new(), record, written }
    }

    pub fn other(&self) -> &str {
        &self.other
    }

    pub fn allowed(&self) -> &Allowed {
        &self.allowed
    }

    /// Where a file of the other PC's belongs. None: it isn't wanted here.
    fn place(&self, entry: &Entry) -> Option<PathBuf> {
        let folder = self.allowed.folder.as_ref()?;
        if entry.tasks {
            return (self.allowed.tasks && !self.leads).then(|| folder.join(&entry.name));
        }
        Some(folder.join(format!("from {}", self.other)).join(&entry.name))
    }

    /// The file as it is now. Read anew only if it has changed.
    fn look(&mut self, path: &Path) -> Option<&Known> {
        let data = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
        let (size, time) = (data.len(), data.modified().ok());
        if size > LARGEST {
            return None;
        }
        if !self.known.get(path).is_some_and(|k| k.size == size && k.time == time) {
            // Read at once and closed: whoever wants to replace it isn't held up.
            let bytes = std::fs::read(path).ok()?;
            let (mut names, mut whole) = (Vec::new(), true);
            if kind(&path.to_string_lossy()) == "json" {
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(v) => pictures(&v, &mut names),
                    Err(_) => whole = false,
                }
            }
            let new = Known { size: bytes.len() as u64, time, sha256: hex(&Sha256::digest(&bytes)), names, whole };
            self.known.insert(path.into(), new);
        }
        self.known.get(path)
    }

    fn entries(&mut self, texts: &[&str], tasks: bool, all: &mut Vec<Entry>) {
        let Some(folder) = self.allowed.folder.clone() else { return };
        let (mut named, mut last) = (Vec::new(), Vec::new());
        for name in texts {
            if let Some(k) = self.look(&folder.join(name)).filter(|k| k.whole) {
                named.extend(k.names.iter().cloned());
                last.push(Entry { name: (*name).into(), size: k.size, sha256: k.sha256.clone(), tasks });
            }
        }
        // The newest stand last.
        named.drain(..named.len().saturating_sub(MOST));
        named.sort();
        named.dedup();
        for name in named {
            if let Some(k) = self.look(&folder.join(&name)) {
                all.push(Entry { size: k.size, sha256: k.sha256.clone(), name, tasks });
            }
        }
        // The texts come after the pictures they name.
        all.extend(last);
    }

    /// What goes to the other PC, as it is now.
    pub fn offers(&mut self) -> Vec<Entry> {
        let mut all = Vec::new();
        if self.allowed.tasks && self.leads {
            self.entries(&TASKS, true, &mut all);
        }
        if self.allowed.mine {
            self.entries(&NOTES, false, &mut all);
        }
        all
    }

    /// Which of these isn't here yet, or is another one here?
    pub fn wants(&mut self, offered: &[Entry]) -> Vec<Entry> {
        let mut all = Vec::new();
        for entry in offered.iter().filter(|e| e.is_allowed()) {
            let Some(path) = self.place(entry) else { continue };
            // A picture of the same name that is there already is somebody's own: it stays.
            let taken = entry.tasks && is_picture(&entry.name) && path.exists();
            if !taken && self.look(&path).is_none_or(|k| k.sha256 != entry.sha256) {
                all.push(entry.clone());
            }
        }
        all
    }

    /// The bytes of a file that was offered, if they are still the same.
    pub fn read(&self, entry: &Entry) -> Option<Vec<u8>> {
        let bytes = std::fs::read(self.allowed.folder.as_ref()?.join(&entry.name)).ok()?;
        (bytes.len() as u64 == entry.size && hex(&Sha256::digest(&bytes)) == entry.sha256).then_some(bytes)
    }

    /// Put it where it belongs, whole or not at all.
    pub fn store(&mut self, entry: &Entry, bytes: &[u8]) -> io::Result<()> {
        let path = self.place(entry).ok_or_else(|| io::Error::other("it isn't wanted here any more"))?;
        if hex(&Sha256::digest(bytes)) != entry.sha256 {
            return Err(io::Error::other("it arrived different from what the list says"));
        }
        let text = kind(&entry.name) == "json";
        if text && serde_json::from_slice::<Value>(bytes).is_err() {
            return Err(io::Error::other("it can't be read"));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if entry.tasks && text {
            let there = self.look(&path).map(|k| k.sha256.clone());
            let ours = self.written.get(&entry.name).cloned();
            let aside = path.with_file_name(format!("{} before {}.json", entry.name.trim_end_matches(".json"), self.other));
            if there.is_some() && there != ours && !aside.exists() {
                std::fs::rename(&path, aside)?;
            }
        }
        let part = path.with_file_name(format!("{}.part", entry.name));
        std::fs::write(&part, bytes)?;
        // The game may be reading it just now.
        let mut tries = 0;
        while let Err(e) = std::fs::rename(&part, &path) {
            tries += 1;
            if tries == 10 {
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if entry.tasks && text {
            self.written.insert(entry.name.clone(), entry.sha256.clone());
            super::settings::write_whole(&self.record, &serde_json::to_string_pretty(&self.written)?)?;
        }
        Ok(())
    }
}

/// A file on its way in. What nobody has asked for is counted off and thrown away.
pub struct Coming {
    pub entry: Entry,
    pub wanted: bool,
    pub bytes: Vec<u8>,
    left: u64,
}

impl Coming {
    pub fn new(entry: Entry, wanted: bool) -> Self {
        let left = entry.size;
        Self { entry, wanted, bytes: Vec::new(), left }
    }

    pub fn unwanted(self) -> Self {
        Self { wanted: false, bytes: Vec::new(), ..self }
    }

    pub fn whole(&self) -> bool {
        self.left == 0
    }

    /// False: more than was said.
    pub fn take(&mut self, bytes: &[u8]) -> bool {
        let Some(left) = self.left.checked_sub(bytes.len() as u64) else { return false };
        self.left = left;
        if self.wanted {
            self.bytes.extend_from_slice(bytes);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Room(PathBuf);

    impl Drop for Room {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn two(name: &str) -> (Room, Files, Files) {
        let room = std::env::temp_dir().join(format!("agent-deck-notes-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&room);
        for pc in ["one", "two"] {
            std::fs::create_dir_all(room.join(pc)).unwrap();
        }
        let files = |me: &str, other: &str, leads| {
            let allowed = Allowed { folder: Some(room.join(me)), tasks: true, mine: true };
            Files::new(allowed, leads, other, room.join(format!("{me}.record")))
        };
        let (one, two) = (files("one", "two", true), files("two", "one", false));
        (Room(room), one, two)
    }

    /// Everything one side wants of the other, as the keeper would carry it.
    fn carry(from: &mut Files, to: &mut Files) -> Vec<String> {
        let wanted = to.wants(&from.offers());
        for e in &wanted {
            to.store(e, &from.read(e).unwrap()).unwrap();
        }
        wanted.into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn tasks_go_into_the_folder_and_notes_beside_it() {
        let (room, mut one, mut two) = two("both");
        let at = |p: &str| room.0.join(p);
        std::fs::write(at("one/board.json"), r#"{"tasks":[{"id":"t1","after":"new hat.png"}]}"#).unwrap();
        std::fs::write(at("one/new hat.png"), "hat").unwrap();
        std::fs::write(at("one/secret.png"), "nobody names it").unwrap();
        std::fs::write(at("one/passwords.json"), "{}").unwrap();
        std::fs::write(at("one/feedback.json"), r#"[{"picture":"2026-12-27 15-00-00 1 Jõmm.jpg"}]"#).unwrap();
        std::fs::write(at("one/2026-12-27 15-00-00 1 Jõmm.jpg"), "one's").unwrap();
        std::fs::write(at("two/feedback.json"), r#"[{"text":"two's own"}]"#).unwrap();
        assert_eq!(carry(&mut one, &mut two), ["new hat.png", "board.json", "2026-12-27 15-00-00 1 Jõmm.jpg", "feedback.json"]);
        assert_eq!(carry(&mut two, &mut one), ["feedback.json"]);
        assert_eq!(std::fs::read_to_string(at("two/new hat.png")).unwrap(), "hat");
        assert!(std::fs::read_to_string(at("two/feedback.json")).unwrap().contains("two's own"), "nobody else writes there");
        assert!(std::fs::read_to_string(at("one/from two/feedback.json")).unwrap().contains("two's own"));
        assert_eq!(std::fs::read_to_string(at("two/from one/2026-12-27 15-00-00 1 Jõmm.jpg")).unwrap(), "one's");
        assert!(!at("two/secret.png").exists() && !at("two/from one/secret.png").exists() && !at("two/passwords.json").exists());
        // Nothing comes twice; what has changed comes again.
        assert!(carry(&mut one, &mut two).is_empty() && carry(&mut two, &mut one).is_empty());
        std::fs::write(at("one/board.json"), r#"{"tasks":[]}"#).unwrap();
        assert_eq!(carry(&mut one, &mut two), ["board.json"]);
        assert_eq!(std::fs::read_to_string(at("two/board.json")).unwrap(), r#"{"tasks":[]}"#);
        // Half a text isn't offered, and what was there stays.
        std::fs::write(at("one/board.json"), r#"{"tasks":[{"#).unwrap();
        assert!(carry(&mut one, &mut two).is_empty());
        // Nothing is deleted.
        std::fs::remove_file(at("one/feedback.json")).unwrap();
        assert!(carry(&mut one, &mut two).is_empty() && at("two/from one/feedback.json").exists());
    }

    #[test]
    fn what_was_there_before_is_laid_aside_and_pictures_stay() {
        let (room, mut one, mut two) = two("before");
        let at = |p: &str| room.0.join(p);
        std::fs::write(at("one/questions.json"), r#"{"questions":[{"picture":"a.jpg"}]}"#).unwrap();
        std::fs::write(at("one/a.jpg"), "one's a").unwrap();
        std::fs::write(at("two/a.jpg"), "two's a").unwrap();
        std::fs::write(at("two/questions.json"), r#"{"mine":1}"#).unwrap();
        assert_eq!(carry(&mut one, &mut two), ["questions.json"]);
        assert_eq!(std::fs::read_to_string(at("two/a.jpg")).unwrap(), "two's a");
        assert_eq!(std::fs::read_to_string(at("two/questions before one.json")).unwrap(), r#"{"mine":1}"#);
        std::fs::write(at("one/questions.json"), "{}").unwrap();
        assert_eq!(carry(&mut one, &mut two), ["questions.json"]);
        assert_eq!(std::fs::read_to_string(at("two/questions before one.json")).unwrap(), r#"{"mine":1}"#);
    }

    #[test]
    fn only_what_the_user_has_chosen_goes_out_or_comes_in() {
        let (room, mut one, mut two) = two("chosen");
        std::fs::write(room.0.join("one/board.json"), "{}").unwrap();
        std::fs::write(room.0.join("one/feedback.json"), "[]").unwrap();
        one.allowed.mine = false;
        assert_eq!(one.offers().len(), 1);
        one.allowed.tasks = false;
        assert!(one.offers().is_empty());
        (one.allowed.mine, one.allowed.tasks) = (true, true);
        let all = one.offers();
        two.allowed.tasks = false;
        assert_eq!(two.wants(&all).iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["feedback.json"]);
        two.allowed.folder = None;
        assert!(two.wants(&all).is_empty() && two.offers().is_empty());
        // The first PC takes nobody's tasks, whatever is said.
        let task = Entry { name: "board.json".into(), size: 2, sha256: hex(&Sha256::digest("{}")), tasks: true };
        assert!(one.wants(std::slice::from_ref(&task)).is_empty() && one.store(&task, b"{}").is_err());
    }

    #[test]
    fn names_that_lead_elsewhere_are_refused() {
        let entry = |name: &str, tasks| Entry { name: name.into(), size: 1, sha256: "0".repeat(64), tasks };
        for bad in ["../a.jpg", "a/b.jpg", "a\\b.jpg", "C:a.jpg", "a.exe", "a.jpg.exe", "con.jpg", ".jpg", " a.jpg", "a.jpg ", "a\n.jpg", "x.json", "run.sav", "feedback.json:x.jpg", ""] {
            assert!(!entry(bad, false).is_allowed() && !entry(bad, true).is_allowed(), "{bad:?}");
        }
        assert!(entry("feedback.json", false).is_allowed() && !entry("feedback.json", true).is_allowed());
        assert!(entry("board.json", true).is_allowed() && !entry("board.json", false).is_allowed());
        assert!(entry("2026-12-27 15-00-00 1 Jõmm.jpg", false).is_allowed());
        assert!(!Entry { size: LARGEST + 1, ..entry("a.jpg", false) }.is_allowed());
        assert!(!Entry { sha256: "z".repeat(64), ..entry("a.jpg", false) }.is_allowed());
    }

    #[test]
    fn what_nobody_asked_for_is_counted_off() {
        let entry = Entry { name: "a.jpg".into(), size: 5, sha256: "0".repeat(64), tasks: false };
        let mut c = Coming::new(entry, false);
        assert!(c.take(b"abc") && !c.whole() && !c.take(b"def") && c.take(b"de") && c.whole() && c.bytes.is_empty());
    }
}

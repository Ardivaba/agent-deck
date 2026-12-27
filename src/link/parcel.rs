//! Jobs and results: one folder each, a description (`job.json` or `result.json`) and `files/`.
//! What is written here is checked twice, before it leaves and before it becomes visible on the other PC.

use super::wire::{What, steers};
use chrono::{DateTime, Local};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAX_JSON: usize = 64 << 10;
const MAX_FILE: u64 = 64 << 20;
const MAX_ALL: u64 = 256 << 20;
const MAX_FILES: usize = 200;
/// Nothing that runs by itself.
const KINDS: [&str; 10] = ["json", "txt", "log", "md", "csv", "png", "jpg", "mp4", "patch", "bundle"];

type Check<T = ()> = Result<T, String>;

impl What {
    pub fn file(self) -> &'static str {
        match self {
            What::Job => "job.json",
            What::Result => "result.json",
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            What::Job => "job",
            What::Result => "result",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// A description that has passed every check that needs no files.
#[derive(Clone, Debug)]
pub struct Parcel {
    pub what: What,
    pub id: String,
    pub json: String,
    pub value: Value,
    pub items: Vec<Item>,
}

/// What a PC is called: short, so that it can stand in an id.
pub fn is_name(s: &str) -> bool {
    (2..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase())
}

/// `<from>-<date>-<time>-<four letters>`; returns the first part.
pub fn id_from(id: &str) -> Option<&str> {
    let parts: Vec<&str> = id.split('-').collect();
    let [from, date, time, letters] = parts[..] else { return None };
    let digits = |s: &str, n| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let good = is_name(from) && digits(date, 8) && digits(time, 6);
    (good && letters.len() == 4 && letters.bytes().all(|b| b.is_ascii_lowercase())).then_some(from)
}

pub fn moment(v: &Value) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|t| t.with_timezone(&Local))
}

/// A path inside a parcel: below `files/`, plain letters, a harmless kind, and nothing Windows reads differently.
fn check_path(path: &str) -> Check {
    let wrong = |why: &str| Err(format!("{}: {why}", path.chars().take(120).collect::<String>()));
    let Some(below) = path.strip_prefix("files/") else { return wrong("not below files/") };
    if path.len() > 160 {
        return wrong("too long");
    }
    for part in below.split('/') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)) {
            return wrong("only letters, digits, _ - . and / are allowed");
        }
        if part.starts_with('.') || part.ends_with('.') {
            return wrong("a name can't begin or end with a dot");
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_lowercase();
        let numbered = |s: &str| stem.strip_prefix(s).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
        if ["con", "prn", "aux", "nul"].contains(&stem.as_str()) || numbered("com") || numbered("lpt") {
            return wrong("Windows keeps this name for itself");
        }
    }
    let kind = below.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|(_, k)| k.to_ascii_lowercase());
    match kind {
        Some(k) if KINDS.contains(&k.as_str()) => Ok(()),
        _ => wrong("this kind of file isn't carried"),
    }
}

/// A file's own name as people write it, with spaces and letters of every language, that leads nowhere else and that Windows reads as it stands.
pub fn is_plain_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim().to_ascii_lowercase();
    let numbered = |s: &str| stem.strip_prefix(s).is_some_and(|n| n.chars().count() == 1 && n.chars().all(char::is_numeric));
    let edge = |c: Option<char>| c.is_none_or(|c| c == ' ' || c == '.');
    name.len() <= 200
        && !edge(name.chars().next())
        && !edge(name.chars().last())
        && !name.chars().any(|c| c.is_control() || super::wire::steers(c) || super::wire::unseen(c) || "/\\:*?\"<>|".contains(c))
        && !["con", "prn", "aux", "nul", "conin$", "conout$"].contains(&stem.as_str())
        && !numbered("com")
        && !numbered("lpt")
}

/// May this file be in a parcel?
pub fn check_file(path: &str, size: u64) -> Check {
    check_path(path)?;
    if size > MAX_FILE { Err(format!("{path}: larger than {} MB", MAX_FILE >> 20)) } else { Ok(()) }
}

fn items(v: &Value) -> Check<Vec<Item>> {
    let list = v["files"].as_array().ok_or("files: a list is needed, it may be empty")?;
    if list.len() > MAX_FILES {
        return Err(format!("{} files, at most {MAX_FILES}", list.len()));
    }
    let (mut names, mut folders, mut all) = (HashSet::new(), HashSet::new(), 0);
    let mut items = Vec::new();
    for f in list {
        let path = f["path"].as_str().ok_or("files: a path is missing")?;
        let size = f["size"].as_u64().ok_or(format!("{path}: the size is missing"))?;
        let sha256 = f["sha256"].as_str().unwrap_or("").to_ascii_lowercase();
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("{path}: the SHA-256 is missing"));
        }
        check_file(path, size)?;
        all += size;
        let lower = path.to_ascii_lowercase();
        folders.extend(lower.match_indices('/').map(|(i, _)| lower[..i].to_owned()));
        if !names.insert(lower) {
            return Err(format!("{path}: listed twice"));
        }
        items.push(Item { path: path.into(), size, sha256 });
    }
    if let Some(both) = names.intersection(&folders).next() {
        return Err(format!("{both}: a file and a folder at once"));
    }
    if all > MAX_ALL {
        return Err(format!("larger than {} MB together", MAX_ALL >> 20));
    }
    Ok(items)
}

fn text(v: &Value, key: &str, most: usize) -> Check {
    match v[key].as_str() {
        Some(s) if !s.trim().is_empty() && s.chars().count() <= most => Ok(()),
        Some(s) if !s.trim().is_empty() => Err(format!("{key}: longer than {most} letters")),
        _ => Err(format!("{key} is missing")),
    }
}

fn one_of(v: &Value, key: &str, words: &[&str]) -> Check {
    match v[key].as_str() {
        Some(s) if words.contains(&s) => Ok(()),
        _ => Err(format!("{key}: one of {}", words.join(", "))),
    }
}

pub const FINAL: [&str; 4] = ["passed", "failed", "unclear", "declined"];

fn check_job(v: &Value, items: &[Item]) -> Check {
    text(v, "title", 100)?;
    if v["title"].as_str().is_some_and(|t| t.contains(['\n', '\r'])) {
        return Err("title: one line".into());
    }
    text(v, "try", 4000)?;
    text(v, "project", 40)?;
    for part in ["game", "engine"] {
        let hash = v["base"][part].as_str().unwrap_or("");
        if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("base.{part}: a commit's 40 hex digits"));
        }
    }
    match v["change"]["kind"].as_str() {
        Some("none") => {}
        Some("patch" | "bundle") => {
            let file = v["change"]["file"].as_str().unwrap_or("");
            if !items.iter().any(|i| i.path == file) {
                return Err("change.file: isn't in files".into());
            }
        }
        _ => return Err("change.kind: one of none, patch, bundle".into()),
    }
    let right = v["right_if"].as_array().ok_or("right_if is missing")?;
    if !(1..=10).contains(&right.len()) {
        return Err("right_if: 1 to 10 sentences".into());
    }
    if !right.iter().all(|s| s.as_str().is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 300)) {
        return Err("right_if: each a sentence of at most 300 letters".into());
    }
    let wants = v["wants"].as_array().ok_or("wants is missing")?;
    if !wants.iter().all(|w| ["numbers", "log", "pictures", "film"].iter().any(|k| w == k)) {
        return Err("wants: any of numbers, log, pictures, film".into());
    }
    one_of(v, "urgent", &["now", "today", "night"])?;
    super::helper::Wish::read(&v["helper"])?;
    let needs = &v["needs"];
    if needs["minutes"].as_u64().is_none() || needs["games"].as_u64().is_none() || !needs["alone"].is_boolean() {
        return Err("needs: minutes, games, card and alone".into());
    }
    one_of(needs, "card", &["any", "nvidia", "amd"]).map_err(|e| format!("needs.{e}"))?;
    if !v["until"].is_null() && moment(&v["until"]).is_none() {
        return Err("until: a time such as 2026-12-26T20:15:00+02:00".into());
    }
    if !v["replaces"].is_null() && v["replaces"].as_str().and_then(id_from).is_none() {
        return Err("replaces: an id".into());
    }
    Ok(())
}

fn check_result(v: &Value) -> Check {
    let state = v["state"].as_str().unwrap_or("");
    if state == "taken" || state == "declined" {
        return Ok(());
    }
    one_of(v, "state", &["taken", "passed", "failed", "unclear", "declined"])?;
    text(v, "tried", 4000)?;
    text(v, "not_tried", 4000)?;
    let answers = v["answers"].as_array().ok_or("answers is missing")?;
    if answers.is_empty() || answers.len() > 10 {
        return Err("answers: one for each sentence of right_if".into());
    }
    for a in answers {
        if !(a["ok"].is_boolean() || a["ok"].is_null()) || a["said"].as_str().is_none_or(|s| s.chars().count() > 300) {
            return Err("answers: each with ok (true, false, null) and said (at most 300 letters)".into());
        }
    }
    if state == "passed" && answers.iter().any(|a| a["ok"] != true) {
        return Err("passed, but not every answer is true".into());
    }
    match &v["numbers"] {
        Value::Null => {}
        Value::Object(n) if n.len() <= 50 && n.values().all(Value::is_number) => {}
        _ => return Err("numbers: names and numbers, at most 50".into()),
    }
    Ok(())
}

/// No text in it may steer a terminal: agents read these in one.
fn check_letters(v: &Value) -> Check {
    match v {
        Value::String(s) if s.chars().any(|c| steers(c) && !matches!(c, '\r' | '\t')) => {
            Err(format!("control characters aren't allowed, but there are some in: {}", super::wire::plain(s, 60, false)))
        }
        Value::Array(list) => list.iter().try_for_each(check_letters),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| check_letters(&Value::from(k.as_str())).and_then(|()| check_letters(v))),
        _ => Ok(()),
    }
}

impl Parcel {
    /// Check a description. `from` and `to` are the two PCs as the link knows them, not as the text says.
    pub fn read(what: What, id: &str, json: String, from: &str, to: &str) -> Check<Self> {
        if json.len() > MAX_JSON {
            return Err(format!("{} is larger than {} KB", what.file(), MAX_JSON >> 10));
        }
        let value: Value = serde_json::from_str(&json).map_err(|e| format!("{}: {e}", what.file()))?;
        let v = &value;
        let format = format!("{}/1", what.word());
        if v["format"] != *format {
            return Err(format!("format: only {format} is known here"));
        }
        check_letters(v)?;
        // A result carries the id of its job, which the receiver of the result made.
        let maker = if what == What::Job { from } else { to };
        if v["id"] != *id || id_from(id) != Some(maker) {
            return Err("id: doesn't fit the folder or the PC it comes from".into());
        }
        if v["from"] != *from || v["to"] != *to {
            return Err(format!("from and to: have to be {from} and {to}"));
        }
        text(v, "by", 40)?;
        if moment(&v["made"]).is_none() {
            return Err("made: a time such as 2026-12-26T20:15:00+02:00".into());
        }
        let items = items(v)?;
        match what {
            What::Job => check_job(v, &items)?,
            What::Result => check_result(v)?,
        }
        Ok(Self { what, id: id.into(), json, value, items })
    }

    /// Read a folder that is to be sent: also that every file is there, right, and in the list.
    pub fn open(dir: &Path, from: &str, to: &str) -> Check<Self> {
        let id = dir.file_name().and_then(|n| n.to_str()).ok_or("a strange name")?;
        let found: Vec<What> = [What::Job, What::Result].into_iter().filter(|w| dir.join(w.file()).is_file()).collect();
        let [what] = found[..] else { return Err("either a job.json or a result.json has to be in it".into()) };
        let path = dir.join(what.file());
        if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_JSON as u64) {
            return Err(format!("{} is larger than {} KB", what.file(), MAX_JSON >> 10));
        }
        let json = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", what.file()))?;
        let parcel = Self::read(what, id, json, from, to)?;
        let mut there = Vec::new();
        list(dir, "", &mut there)?;
        let listed: HashSet<&str> = parcel.items.iter().map(|i| i.path.as_str()).collect();
        if let Some(extra) = there.iter().find(|p| *p != what.file() && !listed.contains(p.as_str())) {
            return Err(format!("{extra}: isn't in the list of files"));
        }
        for item in &parcel.items {
            let path = dir.join(&item.path);
            let size = fs::metadata(&path).map_err(|_| format!("{}: isn't there", item.path))?.len();
            if size != item.size || hash(&path).map_err(|e| format!("{}: {e}", item.path))? != item.sha256 {
                return Err(format!("{}: isn't what the list says", item.path));
            }
        }
        Ok(parcel)
    }

    pub fn str(&self, key: &str) -> &str {
        self.value[key].as_str().unwrap_or("")
    }
}

/// Every file below `dir`, with `/` between the parts. Links are not followed, they are refused.
fn list(dir: &Path, below: &str, found: &mut Vec<String>) -> Check {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let name = format!("{below}{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_symlink() {
            return Err(format!("{name}: a link"));
        } else if kind.is_dir() {
            list(&entry.path(), &format!("{name}/"), found)?;
        } else {
            found.push(name);
        }
        if found.len() > MAX_FILES + 1 {
            return Err(format!("more than {MAX_FILES} files"));
        }
    }
    Ok(())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash(path: &Path) -> io::Result<String> {
    let (mut file, mut sum, mut buffer) = (File::open(path)?, Sha256::new(), vec![0; 1 << 16]);
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(hex(&sum.finalize())),
            n => sum.update(&buffer[..n]),
        }
    }
}

/// A parcel on its way in. It lies in `<id>.part` until everything has been checked.
pub struct Arriving {
    pub parcel: Parcel,
    part: PathBuf,
    place: PathBuf,
    at: usize,
    file: Option<(File, Sha256, u64)>,
}

impl Arriving {
    pub fn begin(parcel: Parcel, inbox: &Path) -> io::Result<Self> {
        let part = inbox.join(format!("{}.part", parcel.id));
        if part.exists() {
            fs::remove_dir_all(&part)?;
        }
        fs::create_dir_all(&part)?;
        fs::write(part.join(parcel.what.file()), &parcel.json)?;
        let place = inbox.join(&parcel.id);
        let mut new = Self { parcel, part, place, at: 0, file: None };
        new.open()?;
        Ok(new)
    }

    /// Open the next file that has something in it; empty ones are made on the way.
    fn open(&mut self) -> io::Result<()> {
        while let Some(item) = self.parcel.items.get(self.at) {
            let path = self.part.join(&item.path);
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            let file = File::create_new(&path)?;
            if item.size > 0 {
                self.file = Some((file, Sha256::new(), item.size));
                return Ok(());
            }
            if hex(&Sha256::digest([])) != item.sha256 {
                return Err(io::Error::other(format!("{}: isn't what the list says", item.path)));
            }
            self.at += 1;
        }
        Ok(())
    }

    pub fn whole(&self) -> bool {
        self.at == self.parcel.items.len()
    }

    pub fn take(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some((file, sum, left)) = &mut self.file else { return Err(io::Error::other("more than was listed")) };
        let item = &self.parcel.items[self.at];
        *left = left.checked_sub(bytes.len() as u64).ok_or_else(|| io::Error::other(format!("{}: larger than listed", item.path)))?;
        file.write_all(bytes)?;
        sum.update(bytes);
        if *left == 0 {
            if hex(&sum.clone().finalize()) != item.sha256 {
                return Err(io::Error::other(format!("{}: arrived different from what the list says", item.path)));
            }
            file.sync_all()?;
            self.file = None;
            self.at += 1;
            self.open()?;
        }
        Ok(())
    }

    /// Make it visible. A "taken" that lies there makes room for the real answer.
    pub fn finish(mut self) -> io::Result<Parcel> {
        self.file = None;
        if self.place.exists() {
            fs::remove_dir_all(&self.place)?;
        }
        fs::rename(&self.part, &self.place)?;
        Ok(self.parcel)
    }

    pub fn give_up(mut self) {
        self.file = None;
        let _ = fs::remove_dir_all(&self.part);
    }
}

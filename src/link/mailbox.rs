//! The mailbox: `out` for what is to be sent, `in` for what has come, `sent` for what has left, and
//! `jobs.json` with what became of each. Whoever writes or reads jobs needs only these folders.

use super::parcel::{FINAL, Parcel, id_from, moment};
use super::settings::write_whole;
use super::wire::What;
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const WAITING: usize = 50;
const KEPT: usize = 1000;
/// How much may lie in `in` altogether.
const FULL: u64 = if cfg!(test) { 3 << 20 } else { 2 << 30 };

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub title: String,
    pub by: String,
    /// waiting, delivered, taken, passed, failed, unclear, declined, refused, late
    pub state: String,
    #[serde(default)]
    pub why: String,
    /// `2026-12-26 20:15:00`
    pub when: String,
    /// It came from the other PC, else it was given out here.
    #[serde(default)]
    pub theirs: bool,
    /// For the program that runs the fixed tests, not for an agent.
    #[serde(default)]
    pub helper: bool,
    /// now, today, night
    #[serde(default)]
    pub urgent: String,
}

impl Job {
    /// The smaller, the sooner. A job from before this was kept is for today.
    pub fn rank(&self) -> usize {
        URGENT.iter().position(|u| self.urgent == *u).unwrap_or(1)
    }
}

const URGENT: [&str; 3] = ["now", "today", "night"];

pub enum Answer {
    Have,
    Refuse(String),
    Take(Parcel),
}

pub struct Mailbox {
    root: PathBuf,
    me: String,
    other: String,
    /// This PC gives out jobs and gets results; else the other way round.
    gives: bool,
    jobs: BTreeMap<String, Job>,
}

pub fn now() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Everything below a folder, in bytes.
fn size_of(dir: &Path) -> u64 {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|e| e.metadata().map_or(0, |m| if m.is_dir() { size_of(&e.path()) } else { m.len() })).sum()
}

impl Mailbox {
    pub fn new(root: PathBuf, me: &str, other: &str, gives: bool) -> std::io::Result<Self> {
        for dir in ["out", "in", "sent"] {
            fs::create_dir_all(root.join(dir))?;
        }
        let jobs = fs::read_to_string(root.join("jobs.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
        Ok(Self { root, me: me.into(), other: other.into(), gives, jobs: jobs.unwrap_or_default() })
    }

    pub fn inbox(&self) -> PathBuf {
        self.root.join("in")
    }

    /// The newest first.
    pub fn list(&self) -> Vec<Job> {
        let mut all: Vec<Job> = self.jobs.values().cloned().collect();
        all.sort_by(|a, b| b.when.cmp(&a.when).then_with(|| b.id.cmp(&a.id)));
        all
    }

    fn save(&mut self) {
        while self.jobs.len() > KEPT {
            let Some(oldest) = self.jobs.values().min_by(|a, b| a.when.cmp(&b.when)).map(|j| j.id.clone()) else { break };
            self.jobs.remove(&oldest);
        }
        if let Ok(text) = serde_json::to_string_pretty(&self.jobs) {
            let _ = write_whole(&self.root.join("jobs.json"), &text);
        }
    }

    fn note(&mut self, id: &str, state: &str, why: &str) {
        if let Some(job) = self.jobs.get_mut(id) && (job.state != state || job.why != why) {
            (job.state, job.why) = (state.into(), why.into());
            self.save();
        }
    }

    fn put_away(&self, id: &str) {
        let (from, to) = (self.root.join("out").join(id), self.root.join("sent").join(id));
        if to.exists() {
            let _ = fs::remove_dir_all(&to);
        }
        let _ = fs::rename(from, to);
    }

    fn sends(&self) -> What {
        if self.gives { What::Job } else { What::Result }
    }

    /// Look through `out`: list what is new there, take out what can't or needn't go any more. If the
    /// line is free, say what goes next.
    pub fn next(&mut self, free: bool) -> Option<Parcel> {
        let mut ready = Vec::new();
        for entry in fs::read_dir(self.root.join("out")).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // `.part` is being written. Whatever else isn't an id is none of ours.
            if id_from(&name).is_none() || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let dir = entry.path();
            let what = self.sends();
            let fresh = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if !dir.join(what.file()).is_file() && fresh.is_none_or(|f| f < Duration::from_secs(30)) {
                continue;
            }
            // Not checked against its files yet: that costs time, and only what goes next needs it.
            let read = fs::read_to_string(dir.join(what.file())).map_err(|e| format!("{}: {e}", what.file()));
            match read.and_then(|json| Parcel::read(what, &name, json, &self.me, &self.other)) {
                Ok(parcel) => {
                    if what == What::Job {
                        let known = self.jobs.get(&name).map(|j| j.state.clone());
                        if known.as_deref().is_some_and(|s| s != "waiting") {
                            self.put_away(&name);
                            continue;
                        }
                        if known.is_none() {
                            self.enter(&parcel, false);
                        }
                        if moment(&parcel.value["until"]).is_some_and(|t| t < Local::now()) {
                            self.note(&name, "late", "past its time before it could be delivered");
                            self.put_away(&name);
                            continue;
                        }
                    }
                    ready.push(parcel);
                }
                Err(why) => self.refused(what, &name, &why),
            }
        }
        for old in ready.iter().filter_map(|p| p.value["replaces"].as_str().map(str::to_owned)).collect::<Vec<_>>() {
            if let Some(at) = ready.iter().position(|p| p.id == old) {
                ready.remove(at);
                self.note(&old, "late", "a newer job took its place");
                self.put_away(&old);
            }
        }
        let rank = |p: &Parcel| URGENT.iter().position(|u| p.value["urgent"] == *u);
        ready.sort_by_key(|p| (rank(p), p.str("made").to_owned()));
        for extra in ready.iter().skip(WAITING) {
            let why = format!("{WAITING} jobs wait already: it goes when there is room");
            if let Some(job) = self.jobs.get_mut(&extra.id) {
                job.why = why;
            }
        }
        for first in ready.into_iter().filter(|_| free) {
            match Parcel::open(&self.root.join("out").join(&first.id), &self.me, &self.other) {
                Ok(parcel) => return Some(parcel),
                Err(why) => self.refused(first.what, &first.id, &why),
            }
        }
        None
    }

    pub fn file(&self, parcel: &Parcel, path: &str) -> PathBuf {
        self.root.join("out").join(&parcel.id).join(path)
    }

    fn enter(&mut self, parcel: &Parcel, theirs: bool) {
        let job = Job {
            id: parcel.id.clone(),
            title: parcel.str("title").into(),
            by: parcel.str("by").into(),
            state: "waiting".into(),
            why: String::new(),
            when: now(),
            theirs,
            helper: !parcel.value["helper"].is_null(),
            urgent: parcel.str("urgent").into(),
        };
        self.jobs.insert(parcel.id.clone(), job);
        self.save();
    }

    /// Does this still lie in `out`? In the meantime an answer may have taken the place of a "taken".
    fn lies_there(&self, parcel: &Parcel) -> bool {
        let path = self.root.join("out").join(&parcel.id).join(parcel.what.file());
        fs::read_to_string(path).is_ok_and(|t| t == parcel.json)
    }

    /// The other side has it.
    pub fn delivered(&mut self, parcel: &Parcel) {
        if !self.lies_there(parcel) {
            return;
        }
        match parcel.what {
            What::Job => self.note(&parcel.id, "delivered", ""),
            What::Result => self.note(&parcel.id, parcel.str("state"), ""),
        }
        self.put_away(&parcel.id);
    }

    pub fn refused(&mut self, what: What, id: &str, why: &str) {
        if what == What::Job && !self.jobs.contains_key(id) {
            let job = Job { id: id.into(), title: id.into(), when: now(), ..Default::default() };
            self.jobs.insert(id.into(), job);
        }
        match what {
            What::Job => self.note(id, "refused", why),
            // The job is still to be answered.
            What::Result => self.note(id, "taken", &format!("the result wasn't accepted: {why}")),
        }
        self.put_away(id);
    }

    /// What to answer to an offer.
    pub fn offered(&self, what: What, id: &str, json: String) -> Answer {
        let known = self.jobs.get(id);
        if what == self.sends() {
            return Answer::Refuse(format!("this PC takes no {}s", what.word()));
        }
        let parcel = match Parcel::read(what, id, json, &self.other, &self.me) {
            Ok(p) => p,
            Err(why) => return Answer::Refuse(why),
        };
        let coming: u64 = parcel.items.iter().map(|i| i.size).sum();
        match (what, known) {
            (What::Job, Some(_)) => Answer::Have,
            (What::Job, None) if self.jobs.values().filter(|j| j.theirs && j.state == "waiting").count() >= WAITING => {
                Answer::Refuse(format!("{WAITING} jobs wait there already"))
            }
            _ if size_of(&self.inbox()) + coming > FULL => {
                Answer::Refuse(format!("the mailbox there is full ({} MB): old jobs have to be deleted from its folder in", FULL >> 20))
            }
            (What::Job, None) if moment(&parcel.value["until"]).is_some_and(|t| t < Local::now()) => {
                Answer::Refuse("past its time".into())
            }
            (What::Job, None) => Answer::Take(parcel),
            (What::Result, None) => Answer::Refuse("no such job was given out".into()),
            (What::Result, Some(job)) if job.theirs => Answer::Refuse("no such job was given out".into()),
            (What::Result, Some(job)) if FINAL.contains(&job.state.as_str()) => Answer::Have,
            (What::Result, Some(job)) => {
                let state = parcel.str("state");
                if state == job.state {
                    return Answer::Have;
                }
                let asked = self.asked(id);
                let said = parcel.value["answers"].as_array().map_or(0, Vec::len);
                if !["taken", "declined"].contains(&state) && asked.is_some_and(|n| n != said) {
                    return Answer::Refuse(format!("{said} answers to {} sentences", asked.unwrap_or(0)));
                }
                Answer::Take(parcel)
            }
        }
    }

    /// How many sentences a job wants answered.
    pub fn asked(&self, id: &str) -> Option<usize> {
        let read = |dir: &&str| fs::read_to_string(self.root.join(dir).join(id).join("job.json")).ok();
        let places: &[&str] = if self.gives { &["sent", "out"] } else { &["in"] };
        let job: Value = serde_json::from_str(&places.iter().find_map(read)?).ok()?;
        job["right_if"].as_array().map(Vec::len)
    }

    /// It lies in `in` now, whole and checked.
    pub fn arrived(&mut self, parcel: &Parcel) {
        match parcel.what {
            What::Job => {
                self.enter(parcel, true);
                if let Some(old) = parcel.value["replaces"].as_str() && self.jobs.get(old).is_some_and(|j| j.theirs && j.state == "waiting") {
                    self.note(old, "late", "a newer job took its place");
                }
            }
            What::Result => {
                self.note(&parcel.id, parcel.str("state"), "");
                self.put_away(&parcel.id);
            }
        }
    }

    pub fn me(&self) -> &str {
        &self.me
    }

    pub fn other(&self) -> &str {
        &self.other
    }

    pub fn gives(&self) -> bool {
        self.gives
    }

    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.get(id)
    }

    /// Jobs from the other PC in this state, the oldest first.
    pub fn theirs(&self, state: &str) -> Vec<Job> {
        let mut all: Vec<Job> = self.jobs.values().filter(|j| j.theirs && j.state == state).cloned().collect();
        all.sort_by(|a, b| a.when.cmp(&b.when).then_with(|| a.id.cmp(&b.id)));
        all
    }

    /// The description of a job that has come.
    pub fn read(&self, id: &str) -> Option<Value> {
        serde_json::from_str(&fs::read_to_string(self.inbox().join(id).join("job.json")).ok()?).ok()
    }

    /// Jobs that still have to go out.
    pub fn waiting(&self) -> usize {
        self.jobs.values().filter(|j| !j.theirs && j.state == "waiting").count()
    }

    /// An agent here has answered; the answer lies in `out`.
    pub fn answered(&mut self, id: &str, state: &str) {
        self.note(id, state, "");
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

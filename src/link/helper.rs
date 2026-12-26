//! The helper on the PC that takes jobs: it runs tests from a fixed list and updates chosen folders.
//!
//! What may be run stands in this PC's own `link.json` and gets there by a click of its user, nothing else. A
//! job can only name something on that list. A chosen folder may propose tests in its `agent-deck.json`; one that
//! is new or has changed since it was allowed waits for a click, and until then the allowed one stays as it was.

use super::parcel::{Item, hash};
use super::wire::plain;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Longer than this no test may run.
const MOST_MINUTES: u32 = 60;
/// How much of what a test prints is kept, from its end.
const PRINTED: u64 = 2 << 20;
const GIT_WAITS: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Test {
    pub name: String,
    /// The chosen folder that proposed it, where it runs.
    #[serde(default)]
    pub folder: String,
    /// Program and arguments, and in front of them `NAME=value` for its environment. `{name}` stands for a chosen
    /// folder, `{out}` for a folder whose files go back.
    pub run: Vec<String>,
    pub minutes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    pub path: PathBuf,
}

/// Something that waits for a click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub id: String,
    pub title: String,
    pub by: String,
    pub what: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub id: String,
    pub what: String,
    pub since: Instant,
    pub minutes: u32,
}

/// What the window shows of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Helper {
    /// This PC takes jobs; on the other one there is nothing to show.
    pub here: bool,
    pub folders: Vec<Folder>,
    /// The fixed list.
    pub tests: Vec<Test>,
    /// Proposed by a chosen folder, but not allowed, or not in this form.
    pub offered: Vec<Test>,
    pub tests_by_itself: bool,
    pub updates_by_itself: bool,
    pub asks: Vec<Ask>,
    pub running: Option<Running>,
}

/// Its part of `link.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Allowed {
    pub folders: BTreeMap<String, PathBuf>,
    pub tests: Vec<Test>,
    pub tests_by_itself: bool,
    pub updates_by_itself: bool,
    /// Folders an update has changed since the user last said yes to a test that uses them.
    pub changed: BTreeSet<String>,
}

/// What a job wants from the helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wish {
    Test(String),
    Update(Vec<String>),
}

impl Wish {
    /// The field `helper` of a job: `{"test": name}` or `{"update": [names]}`, and nothing else in it.
    pub fn read(v: &Value) -> Result<Option<Self>, String> {
        let Value::Object(map) = v else {
            return if v.is_null() { Ok(None) } else { Err("helper: {\"test\": name} or {\"update\": [folders]}".into()) };
        };
        let name = |v: &Value| v.as_str().filter(|s| !s.trim().is_empty() && s.chars().count() <= 60).map(str::to_owned);
        let mut fields = map.iter();
        match (fields.next(), fields.next()) {
            (Some((key, v)), None) if key == "test" => Ok(Some(Self::Test(name(v).ok_or("helper.test: a name")?))),
            (Some((key, Value::Array(list))), None) if key == "update" && (1..=10).contains(&list.len()) => {
                let names: Option<Vec<String>> = list.iter().map(name).collect();
                Ok(Some(Self::Update(names.ok_or("helper.update: names of folders")?)))
            }
            _ => Err("helper: {\"test\": name} or {\"update\": [folders]}, and nothing else".into()),
        }
    }

    pub fn words(&self) -> String {
        match self {
            Self::Test(name) => plain(name, 60, false),
            Self::Update(names) => format!("Update {}", plain(&names.join(", "), 200, false)),
        }
    }
}

/// How it went, for a result.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub state: &'static str,
    pub said: String,
    pub tried: String,
    pub not_tried: String,
    pub numbers: Value,
    /// What the test itself says to each sentence of the job, if it does.
    pub answers: Value,
    /// A folder whose files go back.
    pub out: Option<PathBuf>,
    /// Agent Deck itself has a new version now, so its window has to be started again.
    pub restart: bool,
    /// Folders that have got something new.
    pub changed: Vec<String>,
}

impl Outcome {
    pub fn new(state: &'static str, said: impl Into<String>) -> Self {
        let said = said.into();
        Self { state, tried: said.clone(), said, not_tried: "nothing".into(), numbers: Value::Null, answers: Value::Null, out: None, restart: false, changed: Vec::new() }
    }
}

impl Allowed {
    /// Folders of this test that an update has changed since the user last said yes to it: it may do something
    /// else now than what was allowed, so it asks again, whatever the switches say.
    pub fn changed_for(&self, name: &str) -> Vec<String> {
        let Some(test) = self.tests.iter().find(|t| t.name == name) else { return Vec::new() };
        let uses = |folder: &&String| test.folder == **folder || test.run.iter().any(|a| a.contains(&format!("{{{folder}}}")));
        self.changed.iter().filter(uses).cloned().collect()
    }

    /// What the chosen folders propose, without what is allowed in just this form.
    pub fn offered(&self) -> Vec<Test> {
        let mut all: Vec<Test> = Vec::new();
        for (name, path) in &self.folders {
            let file = path.join("agent-deck.json");
            if fs::metadata(&file).map_or(true, |m| m.len() > 64 << 10) {
                continue;
            }
            let Some(v) = fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
            for v in v["tests"].as_array().into_iter().flatten().take(30) {
                let Ok(mut test) = serde_json::from_value::<Test>(v.clone()) else { continue };
                test.folder.clone_from(name);
                let fits = |s: &str, most| !s.trim().is_empty() && s == plain(s, most, false);
                let good = fits(&test.name, 60) && (1..=60).contains(&test.run.len()) && test.run.iter().all(|a| fits(a, 1000));
                let new = !self.tests.contains(&test) && !all.iter().any(|t| t.name == test.name);
                if good && new && (1..=MOST_MINUTES).contains(&test.minutes) {
                    all.push(test);
                }
            }
        }
        all
    }

    /// Two folders can't share a name, as jobs and tests know them by it.
    pub fn add_folder(&mut self, path: PathBuf) -> Result<(), String> {
        let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
        // Without Windows' `\\?\`, which many programs don't understand.
        let path = path.to_str().and_then(|p| p.strip_prefix(r"\\?\")).filter(|p| !p.starts_with("UNC")).map_or(path.clone(), PathBuf::from);
        let name = path.file_name().map(|n| plain(&n.to_string_lossy().to_lowercase(), 60, false)).ok_or("this folder has no name")?;
        if name == "out" || self.folders.get(&name).is_some_and(|p| *p != path) {
            return Err(format!("there is already a folder called {name}"));
        }
        self.folders.insert(name, path);
        Ok(())
    }

    /// Put `{name}` and `{out}` into an argument.
    fn fill(&self, text: &str, out: &Path) -> Result<String, String> {
        let mut done = String::new();
        let mut rest = text;
        while let Some(at) = rest.find('{') {
            let Some(end) = rest[at..].find('}') else { break };
            let name = &rest[at + 1..at + end];
            let path = if name == "out" { Some(out) } else { self.folders.get(name).map(PathBuf::as_path) };
            let path = path.ok_or(format!("the folder {name} hasn't been chosen on this PC"))?;
            done.push_str(&rest[..at]);
            // Many programs on Windows take a / inside a path for a switch.
            let path = path.display().to_string();
            done.push_str(&if cfg!(windows) { path.replace('/', "\\") } else { path });
            rest = &rest[at + end + 1..];
        }
        done.push_str(rest);
        Ok(done)
    }

    pub fn do_it(&self, wish: &Wish, out: &Path, stop: &Arc<AtomicBool>) -> Outcome {
        match wish {
            Wish::Test(name) => match self.tests.iter().find(|t| t.name == *name) {
                Some(test) => self.test(test, out, stop).unwrap_or_else(|why| {
                    let mut o = Outcome::new("unclear", format!("It couldn't be started: {why}"));
                    o.not_tried = "The test".into();
                    o
                }),
                None => {
                    let known: Vec<&str> = self.tests.iter().map(|t| t.name.as_str()).collect();
                    Outcome::new("declined", format!("No test of this name is allowed here. There are: {}", known.join(", ")))
                }
            },
            Wish::Update(names) => self.update(names, stop),
        }
    }

    fn test(&self, test: &Test, out: &Path, stop: &Arc<AtomicBool>) -> Result<Outcome, String> {
        let here = self.folders.get(&test.folder).ok_or(format!("the folder {} hasn't been chosen on this PC", test.folder))?;
        let line: Vec<String> = test.run.iter().map(|a| self.fill(a, out)).collect::<Result<_, _>>()?;
        let names = line.iter().take_while(|a| variable(a).is_some()).count();
        let (names, line) = line.split_at(names);
        let program = find_program(line.first().ok_or("it names no program")?, here)?;
        fs::create_dir_all(out).map_err(|e| e.to_string())?;
        let busy = || others_running(&program, &[]);
        if busy() {
            return Err(format!("{} is running on this PC just now, so somebody may be using it", name_of(&program)));
        }
        let printed = out.join("printed.txt");
        let file = File::create(&printed).map_err(|e| e.to_string())?;
        let mut command = Command::new(&program);
        command.args(&line[1..]).current_dir(here).env("AGENT_DECK_OUT", out).envs(names.iter().filter_map(|n| variable(n)));
        command.stdin(Stdio::null()).stderr(file.try_clone().map_err(|e| e.to_string())?).stdout(file);
        let mut group = Group::start(command).map_err(|e| format!("{}: {e}", program.display()))?;
        let begun = Instant::now();
        let limit = Duration::from_secs(u64::from(test.minutes.min(MOST_MINUTES)) * if cfg!(test) { 1 } else { 60 });
        let mut looked = Instant::now();
        let (state, said) = loop {
            if let Some(code) = group.done() {
                let code = code.map_or_else(|| "no number".to_owned(), |c| c.to_string());
                let state = match code.as_str() {
                    "0" => "passed",
                    "3" => "unclear",
                    _ => "failed",
                };
                let more = if code == "3" { ", which says that it couldn't be tried" } else { "" };
                break (state, format!("It ended with {code} after {:.0} s{more}", begun.elapsed().as_secs_f32()));
            }
            if stop.load(Ordering::Relaxed) {
                break ("unclear", "It was stopped on this PC before it was done".to_owned());
            }
            if begun.elapsed() > limit {
                break ("failed", format!("It wasn't done after {} minutes and was ended", test.minutes));
            }
            if looked.elapsed() > Duration::from_secs(1) {
                looked = Instant::now();
                if others_running(&program, &group.pids()) {
                    break ("unclear", format!("{} was started on this PC, so the test made room", name_of(&program)));
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        group.end();
        let _ = keep_end(&printed);
        let mut o = Outcome::new(state, said);
        o.tried = format!("The test \"{}\" from the fixed list. {}.", test.name, o.said);
        if state == "unclear" {
            o.not_tried = "The rest of the test".into();
        }
        // The test may say more itself: numbers, and an answer to each sentence.
        let own = out.join("answers.json");
        if let Some(v) = fs::read_to_string(&own).ok().filter(|t| t.len() < 64 << 10).and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            (o.numbers, o.answers) = (v["numbers"].clone(), v["answers"].clone());
        }
        o.out = Some(out.to_path_buf());
        Ok(o)
    }

    /// Bring folders to what their own upstream has, only forward and only where nothing of the user's is touched.
    fn update(&self, names: &[String], stop: &Arc<AtomicBool>) -> Outcome {
        let mut lines = Vec::new();
        let mut changed = Vec::new();
        let mut good = true;
        for name in names {
            let done = match self.folders.get(name) {
                None => Err("hasn't been chosen on this PC".to_owned()),
                Some(_) if stop.load(Ordering::Relaxed) => Err("stopped before its turn".to_owned()),
                Some(path) => update_one(path, stop),
            };
            good &= done.is_ok();
            if done.as_ref().is_ok_and(|(_, new)| *new) {
                changed.push(name.clone());
            }
            lines.push(format!("{name}: {}", done.map_or_else(|e| e, |(said, _)| said)));
        }
        let mut o = Outcome::new(if good { "passed" } else { "failed" }, plain(&lines.join("; "), 300, false));
        o.tried = plain(&lines.join("\n"), 4000, true);
        let own = |name: &String| self.folders.get(name).is_some_and(|p| crate::detach::root().is_some_and(|r| r == p));
        o.changed = changed;
        o.restart = names.iter().any(own) && crate::detach::is_behind();
        o
    }
}

/// `NAME=value`
fn variable(text: &str) -> Option<(&str, &str)> {
    let good = |n: &str| n.starts_with(|c: char| c.is_ascii_uppercase()) && n.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    text.split_once('=').filter(|(name, _)| good(name))
}

fn name_of(program: &Path) -> String {
    program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A program by its path, or by its name in the PATH. Never one that happens to lie in the folder it runs in.
fn find_program(name: &str, here: &Path) -> Result<PathBuf, String> {
    let path = Path::new(name);
    let ends = |p: &Path| !cfg!(windows) || p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if path.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(format!("{name} leads out of the folder"));
    }
    if path.is_absolute() || path.components().count() > 1 {
        let path = here.join(path);
        return if path.is_file() && ends(&path) { Ok(path) } else { Err(format!("{} isn't a program", path.display())) };
    }
    let file = if cfg!(windows) && path.extension().is_none() { format!("{name}.exe") } else { name.to_owned() };
    let places = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&places).filter(|p| p.is_absolute()).map(|p| p.join(&file)).find(|p| p.is_file() && ends(p));
    found.ok_or(format!("{name} wasn't found on this PC"))
}

fn keep_end(path: &Path) -> std::io::Result<()> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > PRINTED {
        let mut end = Vec::new();
        file.seek(SeekFrom::Start(len - PRINTED))?;
        file.read_to_end(&mut end)?;
        drop(file);
        fs::write(path, end)?;
    }
    Ok(())
}

/// The files a test left in its folder, as a parcel lists them, and how many a parcel can't carry.
pub fn files_of(out: &Path) -> (Vec<(PathBuf, Item)>, usize) {
    let mut found = Vec::new();
    let mut left = 0;
    let mut room = 200u64 << 20;
    let mut folders = vec![(out.to_path_buf(), String::from("files"))];
    while let Some((dir, below)) = folders.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = format!("{below}/{}", entry.file_name().to_string_lossy());
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                folders.push((entry.path(), name));
            } else if kind.is_file()
                && let Ok(size) = entry.metadata().map(|m| m.len())
                && size <= room
                && found.len() < 150
                && super::parcel::check_file(&name, size).is_ok()
                && let Ok(sha256) = hash(&entry.path())
            {
                room -= size;
                found.push((entry.path(), Item { path: name, size, sha256 }));
            } else {
                left += 1;
            }
        }
    }
    (found, left)
}

/// The answers of a result: the test's own if they fit the job's sentences, else the same for each.
pub fn answers(o: &Outcome, asked: usize) -> Value {
    let fits = |a: &Value| (a["ok"].is_boolean() || a["ok"].is_null()) && a["said"].as_str().is_some_and(|s| s.chars().count() <= 300);
    match o.answers.as_array() {
        // They have to agree with how it ended.
        Some(own) if own.len() == asked && own.iter().all(fits) && (o.state == "passed") == own.iter().all(|a| a["ok"] == true) => {
            o.answers.clone()
        }
        _ => {
            let ok = match o.state {
                "passed" => json!(true),
                "failed" => json!(false),
                _ => Value::Null,
            };
            json!(vec![json!({"ok": ok, "said": plain(&o.said, 300, false)}); asked])
        }
    }
}

// ---- Git ---------------------------------------------------------------------------------------

fn git(program: &Path, dir: &Path, hooks: &Path, args: &[&str], stop: &Arc<AtomicBool>) -> Result<String, String> {
    let mut command = Command::new(program);
    // The folder's own hooks don't run, and nobody is asked for a password.
    command.arg("-C").arg(dir).arg("-c").arg(format!("core.hooksPath={}", hooks.display()));
    command.args(["-c", "core.fsmonitor=false", "-c", "credential.interactive=false", "-c", "submodule.recurse=false"]).args(args);
    command.env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never").env("LC_ALL", "C");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    let printed = hooks.with_extension("txt");
    let file = File::create(&printed).map_err(|e| e.to_string())?;
    command.stdin(Stdio::null()).stderr(file.try_clone().map_err(|e| e.to_string())?).stdout(file);
    let mut group = Group::start(command).map_err(|e| format!("git couldn't be started: {e}"))?;
    let begun = Instant::now();
    let code = loop {
        if let Some(code) = group.done() {
            break code;
        }
        if stop.load(Ordering::Relaxed) || begun.elapsed() > GIT_WAITS {
            group.end();
            return Err(if stop.load(Ordering::Relaxed) { "stopped" } else { "git took too long" }.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = fs::read(&printed).map(|b| String::from_utf8_lossy(&b).trim().to_owned()).unwrap_or_default();
    if code == Some(0) { Ok(text) } else { Err(plain(text.lines().last().unwrap_or("git failed"), 200, false)) }
}

/// What was done, and whether something new has come.
fn update_one(path: &Path, stop: &Arc<AtomicBool>) -> Result<(String, bool), String> {
    let program = find_program("git", path)?;
    let mut mark = [0u8; 6];
    getrandom::fill(&mut mark).map_err(|e| e.to_string())?;
    let hooks = std::env::temp_dir().join(format!("agent-deck-git-{}", super::parcel::hex(&mark)));
    fs::create_dir_all(&hooks).map_err(|e| e.to_string())?;
    let run = |args: &[&str]| git(&program, path, &hooks, args, stop);
    let done = (|| {
        run(&["rev-parse", "--is-inside-work-tree"]).map_err(|_| "isn't a git folder")?;
        if !run(&["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
            return Err("has changes of its own that aren't committed; nothing was touched".to_owned());
        }
        let branch = run(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]).map_err(|_| "its branch follows none on a server")?;
        let before = run(&["rev-parse", "HEAD"])?;
        run(&["fetch", "--no-tags", "--quiet"]).map_err(|e| format!("couldn't fetch: {e}"))?;
        let there = run(&["rev-parse", "@{upstream}"])?;
        if before == there {
            return Ok((format!("was at {} already, the newest of {branch}", &before[..12.min(before.len())]), false));
        }
        if run(&["merge-base", "--is-ancestor", "HEAD", "@{upstream}"]).is_err() {
            return Err(format!("has commits of its own that {branch} doesn't have; nothing was touched"));
        }
        let many = run(&["rev-list", "--count", "HEAD..@{upstream}"])?;
        run(&["merge", "--ff-only", "--quiet", "@{upstream}"]).map_err(|e| format!("couldn't be brought forward: {e}"))?;
        let after = run(&["rev-parse", "HEAD"])?;
        Ok((format!("{many} new commits of {branch}, now at {}", &after[..12.min(after.len())]), true))
    })();
    let _ = fs::remove_file(hooks.with_extension("txt"));
    let _ = fs::remove_dir_all(&hooks);
    done
}

// ---- Programs ----------------------------------------------------------------------------------

/// A program with everything it starts, at low priority. All of it ends with this.
struct Group {
    child: Child,
    code: Option<Option<i32>>,
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Group {
    fn start(mut command: Command) -> std::io::Result<Self> {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        use windows_sys::Win32::System::JobObjects::*;
        use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
        // SAFETY: plain calls with values that live as long as the calls; the handle is closed in `drop`.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of_val(&limits) as u32;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size);
            let child = command.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW).spawn();
            let mut child = match child {
                Ok(c) => c,
                Err(e) => {
                    windows_sys::Win32::Foundation::CloseHandle(job);
                    return Err(e);
                }
            };
            if AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
                let e = std::io::Error::last_os_error();
                let _ = child.kill();
                windows_sys::Win32::Foundation::CloseHandle(job);
                return Err(e);
            }
            Ok(Self { child, code: None, job })
        }
    }

    fn pids(&self) -> Vec<u32> {
        use windows_sys::Win32::System::JobObjects::*;
        #[repr(C)]
        struct List {
            assigned: u32,
            listed: u32,
            ids: [usize; 256],
        }
        let mut list = List { assigned: 0, listed: 0, ids: [0; 256] };
        // SAFETY: the buffer is as large as said, and the handle is open.
        let ok = unsafe {
            let size = size_of::<List>() as u32;
            QueryInformationJobObject(self.job, JobObjectBasicProcessIdList, (&raw mut list).cast(), size, std::ptr::null_mut())
        };
        if ok == 0 { vec![self.child.id()] } else { list.ids[..(list.listed as usize).min(256)].iter().map(|p| *p as u32).collect() }
    }

    fn end(&mut self) {
        // SAFETY: the handle is open.
        unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1) };
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: closed once, here. Windows ends what still runs in it.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.job) };
    }
}

/// Does somebody use the same program apart from these?
#[cfg(windows)]
fn others_running(program: &Path, ours: &[u32]) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let name = name_of(program).to_lowercase();
    // Tools that are always running somewhere say nothing about somebody using them.
    if ["cmd.exe", "powershell.exe", "pwsh.exe", "python.exe", "node.exe", "git.exe", "bash.exe", "dotnet.exe", "cargo.exe"].contains(&name.as_str()) {
        return false;
    }
    let mut found = false;
    // SAFETY: the entry is as large as it says, and the handle is closed below.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(all, &mut entry);
        while more != 0 && !found {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            found = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase() == name && !ours.contains(&entry.th32ProcessID);
            more = Process32NextW(all, &mut entry);
        }
        CloseHandle(all);
    }
    found
}

#[cfg(not(windows))]
impl Group {
    fn start(mut command: Command) -> std::io::Result<Self> {
        use std::os::unix::process::CommandExt;
        Ok(Self { child: command.process_group(0).spawn()?, code: None })
    }

    fn pids(&self) -> Vec<u32> {
        vec![self.child.id()]
    }

    fn end(&mut self) {
        let _ = Command::new("kill").args(["-9", &format!("-{}", self.child.id())]).status();
        let _ = self.child.wait();
    }
}

#[cfg(not(windows))]
impl Drop for Group {
    fn drop(&mut self) {
        if self.done().is_none() {
            self.end();
        }
    }
}

#[cfg(not(windows))]
fn others_running(_program: &Path, _ours: &[u32]) -> bool {
    false
}

impl Group {
    /// The program's number once it has ended (None inside: it had none).
    fn done(&mut self) -> Option<Option<i32>> {
        if self.code.is_none() {
            self.code = self.child.try_wait().ok().flatten().map(|s| s.code());
        }
        self.code
    }
}

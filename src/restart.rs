//! Restarting this window for an update that came over the link, with a way back.
//!
//! The window writes down what is to happen, starts a guard and closes. The guard is a second process of the
//! version that ran until now. It starts the new version, which opens the panes again and connects. If that isn't
//! done in time, or the new version dies, the guard ends it and starts the old one again.

use crate::link::settings::{home, write_whole};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// The new version is there. As soon as nobody works in this window, it closes.
    Wanted,
    Starting,
    /// The new version runs, and has its panes and the line to open.
    Opened,
    Done,
    /// The old version runs again; `why` says why.
    Back,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    /// The job that asked for the update, and what has been done for it so far.
    pub id: String,
    pub tried: String,
    pub stage: Stage,
    /// The folder with the new agent-deck.exe.
    pub root: PathBuf,
    /// Panes that were open.
    pub panes: usize,
    pub dir: Option<PathBuf>,
    pub window: u32,
    #[serde(default)]
    pub why: String,
}

fn place(home: &Path) -> PathBuf {
    home.join("restart.json")
}

impl Plan {
    pub fn load(home: &Path) -> Option<Self> {
        serde_json::from_str(&std::fs::read_to_string(place(home)).ok()?).ok()
    }

    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        write_whole(&place(home), &serde_json::to_string_pretty(self)?)
    }

    pub fn remove(home: &Path) {
        let _ = std::fs::remove_file(place(home));
    }

    /// Start the guard. This window has to close now.
    pub fn begin(mut self, home: &Path) -> std::io::Result<()> {
        self.stage = Stage::Starting;
        self.window = std::process::id();
        self.save(home)?;
        let mut guard = Command::new(std::env::current_exe()?);
        guard.arg("guard").arg(home).arg(std::process::id().to_string());
        quiet(&mut guard).spawn().map(drop).inspect_err(|_| Self::remove(home))
    }
}

/// Called first thing by a window that was started with `--reopen`.
pub fn opened() {
    let home = home();
    if let Some(mut plan) = Plan::load(&home).filter(|p| p.stage == Stage::Starting) {
        plan.stage = Stage::Opened;
        plan.window = std::process::id();
        let _ = plan.save(&home);
    }
}

fn quiet(command: &mut Command) -> &mut Command {
    use std::process::Stdio;
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    command
}

/// `agent-deck guard HOME PID`
pub fn guard(args: &[String]) -> Result<(), String> {
    let (Some(home), Some(old)) = (args.first().map(PathBuf::from), args.get(1).and_then(|p| p.parse().ok())) else {
        return Err("guard: a folder and a process are needed".into());
    };
    let seconds = std::env::var("AGENT_DECK_PATIENCE").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    let plan = Plan::load(&home).filter(|p| p.stage == Stage::Starting).ok_or("guard: nothing to do")?;
    // Its workspace is saved and nobody works in it; a window that hangs while closing doesn't keep the new one out.
    let begun = Instant::now();
    while alive(old) && begun.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(100));
    }
    end(old);

    let start = |exe: &Path| {
        let mut window = Command::new(exe);
        window.arg("--reopen").args(plan.dir.as_ref()).env(crate::detach::ROOT, &plan.root);
        quiet(&mut window).spawn()
    };
    let mut why = String::new();
    match start(&plan.root.join(crate::detach::EXE)) {
        Err(e) => why = format!("the new version can't be started: {e}"),
        Ok(mut first) => {
            // It starts a copy of itself and ends, so only the window's own number counts.
            let begun = Instant::now();
            while why.is_empty() {
                std::thread::sleep(Duration::from_millis(200));
                let _ = first.try_wait();
                let now = Plan::load(&home);
                match now.as_ref().map(|p| (p.stage, p.window)) {
                    Some((Stage::Done, _)) => {
                        Plan::remove(&home);
                        return Ok(());
                    }
                    Some((Stage::Opened, window)) if !alive(window) => why = "the new version ended by itself".into(),
                    Some((stage, _)) if begun.elapsed() > Duration::from_secs(seconds) => {
                        let what = if stage == Stage::Opened { "didn't open the panes and connect" } else { "didn't open" };
                        why = format!("the new version {what} within {seconds} seconds");
                    }
                    None if begun.elapsed() > Duration::from_secs(seconds) => return Ok(()),
                    _ => {}
                }
            }
            if let Some(p) = Plan::load(&home).filter(|p| p.stage == Stage::Opened) {
                end(p.window);
            }
            let _ = first.kill();
        }
    }
    Plan { stage: Stage::Back, why, ..plan.clone() }.save(&home).map_err(|e| e.to_string())?;
    let old = std::env::current_exe().map_err(|e| e.to_string())?;
    start(&old).map(drop).map_err(|e| e.to_string())
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    use windows_sys::Win32::System::Threading::*;

    fn with<T>(pid: u32, rights: u32, none: T, f: impl FnOnce(HANDLE) -> T) -> T {
        // SAFETY: the handle is checked, used while it is open, and closed once.
        unsafe {
            let handle = OpenProcess(rights, 0, pid);
            if handle.is_null() {
                return none;
            }
            let t = f(handle);
            CloseHandle(handle);
            t
        }
    }

    pub fn alive(pid: u32) -> bool {
        // SAFETY: as above.
        pid != 0 && with(pid, PROCESS_SYNCHRONIZE, false, |h| unsafe { WaitForSingleObject(h, 0) == WAIT_TIMEOUT })
    }

    /// Every running program: its number, its parent's, and its file.
    fn programs() -> Vec<(u32, u32, String)> {
        let mut all = Vec::new();
        // SAFETY: the entry is as large as it says, and the handle is closed below.
        unsafe {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if list == INVALID_HANDLE_VALUE {
                return all;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(list, &mut entry);
            while more != 0 {
                let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
                all.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
                more = Process32NextW(list, &mut entry);
            }
            CloseHandle(list);
        }
        all
    }

    /// End a window of Agent Deck; a number that belongs to another program by now is left alone.
    pub fn end(pid: u32) {
        if programs().iter().any(|(p, _, name)| *p == pid && name.starts_with("agent-deck")) {
            // SAFETY: as above.
            with(pid, PROCESS_TERMINATE, (), |h| unsafe {
                TerminateProcess(h, 1);
            });
        }
    }

    /// When a program was begun, in tenths of a microsecond.
    fn begun(pid: u32) -> Option<u64> {
        // SAFETY: the handle is open.
        with(pid, PROCESS_QUERY_LIMITED_INFORMATION, None, |h| unsafe { begun_of(h) })
    }

    /// The same of an open handle, which belongs to one program whatever becomes of its number.
    ///
    /// # Safety
    /// The handle has to be open.
    pub unsafe fn begun_of(h: HANDLE) -> Option<u64> {
        let mut t = [windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [a, b, c, d] = &mut t;
        // SAFETY: four places for four times, and an open handle.
        let ok = unsafe { GetProcessTimes(h, a, b, c, d) } != 0;
        ok.then(|| u64::from(t[0].dwHighDateTime) << 32 | u64::from(t[0].dwLowDateTime))
    }

    /// Does an agent have something running in the background? What was begun with it are its own servers.
    pub fn agent_runs_something(pid: u32) -> bool {
        let all = programs();
        let Some(first) = begun(pid) else { return false };
        let below = below_in(&all, pid, begun);
        let own = ["conhost.exe", "openconsole.exe", "agent-deck.exe", "deckctl.exe"];
        let named = |p: u32| all.iter().any(|(q, _, name)| *q == p && own.contains(&name.as_str()));
        // (test builds don't want to wait)
        let settled = if cfg!(debug_assertions) && std::env::var_os("AGENT_DECK_HASTE").is_some() { 3 } else { 60 };
        below.iter().any(|p| !named(*p) && begun(*p).is_some_and(|t| t > first + settled * 10_000_000))
    }

    /// Windows gives the numbers of programs out again, soon. One whose parent ended long ago still names its number, and would
    /// count as the child of whoever has it now: this window itself is such a program, and so is a game that a script started. So a
    /// child is only who is younger than its parent. Who can't be asked for its age isn't one.
    pub(super) fn below_in(all: &[(u32, u32, String)], pid: u32, begun: impl Fn(u32) -> Option<u64>) -> Vec<u32> {
        let mut below = vec![pid];
        let mut at = 0;
        while at < below.len() {
            let parent = below[at];
            at += 1;
            let Some(since) = begun(parent) else { continue };
            let named = all.iter().filter(|(p, up, _)| *up == parent && *p != parent && !below.contains(p));
            let own: Vec<u32> = named.filter(|(p, ..)| begun(*p).is_some_and(|t| t >= since)).map(|(p, ..)| *p).collect();
            below.extend(own);
        }
        below.remove(0);
        below
    }

    /// All programs a program has started, and they, as far as their parents are still there; and when each was begun.
    pub fn below(pid: u32) -> Vec<(u32, u64)> {
        let ages = std::cell::RefCell::new(std::collections::HashMap::new());
        let all = below_in(&programs(), pid, |p| *ages.borrow_mut().entry(p).or_insert_with(|| begun(p)));
        all.into_iter().filter_map(|p| Some((p, (*ages.borrow().get(&p)?)?))).collect()
    }

    pub fn runs_something(pid: u32) -> bool {
        let all = programs();
        let own = below_in(&all, pid, begun);
        all.iter().any(|(p, parent, name)| *parent == pid && own.contains(p) && name != "conhost.exe" && name != "openconsole.exe")
    }
}

#[cfg(not(windows))]
mod system {
    use std::process::Command;

    pub fn alive(pid: u32) -> bool {
        pid != 0 && Command::new("kill").args(["-0", &pid.to_string()]).status().is_ok_and(|s| s.success())
    }

    pub fn end(pid: u32) {
        if pid != 0 {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
    }

    pub fn agent_runs_something(_pid: u32) -> bool {
        false
    }

    pub fn runs_something(pid: u32) -> bool {
        Command::new("pgrep").args(["-P", &pid.to_string()]).status().is_ok_and(|s| s.success())
    }
}

/// Does a shell with this number run a program just now?
#[cfg(windows)]
pub use system::{begun_of, below};
pub use system::{agent_runs_something, runs_something};
use system::{alive, end};

#[cfg(all(test, windows))]
mod tests {
    use super::system::below_in;

    #[test]
    fn a_number_given_out_again_makes_no_children() {
        // A window (10) and a game (30) whose starters, 7 and 8, are gone for long; the game has a program of its own (31).
        // Then a helper begins and gets the number 7, and what it starts gets the number 8.
        let all: Vec<(u32, u32, String)> = [
            (10, 7, "agent-deck.exe"), (30, 8, "game.exe"), (31, 30, "cache.exe"),
            (7, 10, "claude.exe"), (8, 7, "node.exe"), (12, 8, "ping.exe"), (13, 12, "conhost.exe"), (14, 7, "no-age.exe"), (99, 5, "other.exe"),
        ].map(|(p, up, name)| (p, up, name.to_owned())).into();
        let begun = |p| [(10, 100), (30, 200), (31, 210), (7, 500), (8, 510), (12, 510), (13, 530), (99, 600)].iter().find(|(q, _)| *q == p).map(|(_, t)| *t);
        assert_eq!(below_in(&all, 7, begun), [8, 12, 13]);
        assert_eq!(below_in(&all, 30, begun), [31]);
        // Everything the window has started, but not itself, round about by its own helper.
        assert_eq!(below_in(&all, 10, begun), [7, 8, 12, 13]);
        // Of a program that is gone nobody knows who its children were.
        assert!(below_in(&all, 5, begun).is_empty());
    }
}

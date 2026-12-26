//! Helpers: Claude panes that take jobs from the other PC without anybody's hand.
//!
//! A helper has a line of its owner's. When a job waits, its Claude is started afresh with this line as first
//! words; nothing is ever typed into a running pane. The line is confirmed by the owner in the window, and each
//! pane keeps its own copy. `Start helpers.bat` only makes the window ask.

use crate::link::Job;
use crate::link::parcel::id_from;
use crate::link::settings::{home, write_whole};
use crate::link::wire::plain;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const MOST: u8 = 8;
/// With this in the root folder the project proposes a line.
const FILE: &str = "helpers.txt";
/// A wish older than this is forgotten: somebody clicked, and the window came much later.
const FRESH: Duration = Duration::from_secs(120);
const LONGEST: usize = 2000;

/// What makes a pane a helper. Saved with the workspace; no tool and no message sets it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Helper {
    pub number: u8,
    pub line: String,
    /// The job it was started for.
    #[serde(default)]
    pub job: Option<String>,
}

pub fn name(number: u8) -> String {
    format!("Helper {number}")
}

/// What `Start helpers.bat` leaves for the window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wish {
    pub count: u8,
    pub line: String,
    /// They start in here, and each has a folder of its own below it.
    pub folder: PathBuf,
}

fn place(home: &Path) -> PathBuf {
    home.join("helpers.json")
}

/// `agent-deck --helpers N`: returns whether a window runs that will ask. Else this process becomes it.
pub fn wish(count: &str) -> Result<bool, String> {
    let count = count.parse().ok().filter(|n| (1..=MOST).contains(n)).ok_or(format!("--helpers: 1 to {MOST}"))?;
    let root = crate::detach::root().ok_or("--helpers: start the agent-deck.exe of the project's folder")?;
    let file = root.join(FILE);
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let folder = root.parent().unwrap_or(root).join("helpers");
    let wish = Wish { count, line: tidy(&text), folder };
    let home = home();
    write_whole(&place(&home), &serde_json::to_string_pretty(&wish).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    // The window with the link holds this lock.
    let lock = std::fs::File::options().read(true).write(true).open(home.join("mailbox/lock"));
    Ok(lock.is_ok_and(|f| f.try_lock().is_err()))
}

/// The wish somebody has just made. It is taken away, so that it is asked about once.
pub fn take_wish(home: &Path) -> Option<Wish> {
    let path = place(home);
    let when = std::fs::metadata(&path).ok()?.modified().ok()?;
    let wish = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Wish>(&t).ok());
    let _ = std::fs::remove_file(path);
    let new = SystemTime::now().duration_since(when).is_ok_and(|d| d < FRESH);
    wish.filter(|w| new && (1..=MOST).contains(&w.count) && !w.line.is_empty())
}

/// One line, without what the command line reads as something else.
pub fn tidy(text: &str) -> String {
    let words = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect::<Vec<_>>().join(" ");
    plain(&words.replace('"', "'").replace('%', ""), LONGEST, false).trim_end_matches('\\').trim().to_owned()
}

impl Helper {
    /// Its first words for a job. Only the job's number goes in, and that has one form only.
    pub fn words(&self, job: &str, name: &str, folder: &Path) -> Option<String> {
        id_from(job)?;
        let folder = folder.join(self.number.to_string()).display().to_string();
        Some(tidy(&self.line.replace("{job}", job).replace("{name}", name).replace("{folder}", &folder)))
    }

    /// Claude's command for a helper: the user's own flags, but never one that lets it do anything unasked.
    pub fn command(&self, base: &str) -> Result<String, String> {
        let mut words = base.split_whitespace().peekable();
        let mut kept = Vec::new();
        while let Some(word) = words.next() {
            match word {
                "--dangerously-skip-permissions" | "--allow-dangerously-skip-permissions" => {}
                "--permission-mode" => {
                    words.next();
                }
                w if w.starts_with("--permission-mode=") => {}
                w => kept.push(w),
            }
        }
        let kept = kept.join(" ");
        if kept.contains("bypassPermissions") || kept.contains("dangerously") {
            return Err("claude_command lets Claude do anything without asking; a helper isn't started like that".into());
        }
        // Claude's auto mode: it judges itself what is safe, and asks nobody.
        Ok(format!("{kept} --permission-mode auto"))
    }
}

/// Which helper is to do a job: the one named at the beginning of its title in brackets, or anybody.
#[derive(Debug, PartialEq, Eq)]
pub enum For {
    Anybody,
    Number(u8),
    /// Somebody else, or the program that runs the fixed tests.
    Nobody,
}

pub fn meant_for(job: &Job) -> For {
    if job.helper || !job.theirs {
        return For::Nobody;
    }
    let Some(rest) = job.title.trim_start().strip_prefix('[') else { return For::Anybody };
    let who = rest.split(']').next().unwrap_or("").trim().to_ascii_lowercase();
    match who.strip_prefix("helper").map(|n| n.trim().parse()) {
        Some(Ok(n)) => For::Number(n),
        _ => For::Nobody,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helper() -> Helper {
        Helper { number: 2, line: "Take {job}, {name}.".into(), job: None }
    }

    #[test]
    fn a_line_is_one_line_and_holds_nothing_of_the_job_but_its_number() {
        let h = helper();
        assert_eq!(h.words("one-20261226-201500-kwtz", "Helper 2", Path::new("f")).unwrap(), "Take one-20261226-201500-kwtz, Helper 2.");
        for evil in ["", "x & calc", "one-20261226-201500-kwtz\" & calc", "one-20261226-201500-KWTZ"] {
            assert!(h.words(evil, "Helper 2", Path::new("f")).is_none(), "{evil}");
        }
        assert_eq!(tidy("# a remark\n  Say \"hi\"\r\n and %PATH%\u{1b}[2J \\\\\n"), "Say 'hi' and PATH[2J");
        // A pane's name can come from an agent.
        assert_eq!(h.words("one-20261226-201500-kwtz", "a\" & calc \"", Path::new("f")).unwrap(), "Take one-20261226-201500-kwtz, a' & calc '.");
    }

    #[test]
    fn a_helper_never_starts_without_its_mode() {
        let auto = helper();
        for base in ["claude", "claude --dangerously-skip-permissions", "claude --permission-mode bypassPermissions", "claude --permission-mode=plan"] {
            assert_eq!(auto.command(base).unwrap(), "claude --permission-mode auto");
        }
        assert_eq!(auto.command("claude --model opus").unwrap(), "claude --model opus --permission-mode auto");
        assert!(auto.command("claude --settings {\"defaultMode\":\"bypassPermissions\"}").is_err());
    }

    #[test]
    fn a_title_says_who_is_meant() {
        let job = |title: &str| Job { title: title.into(), theirs: true, ..Default::default() };
        assert_eq!(meant_for(&job("[Helper 3] Does it hold?")), For::Number(3));
        assert_eq!(meant_for(&job(" [helper 3]x")), For::Number(3));
        assert_eq!(meant_for(&job("Does it hold?")), For::Anybody);
        assert_eq!(meant_for(&job("[Claude 2] x")), For::Nobody);
        assert_eq!(meant_for(&job("[Helper x] y")), For::Nobody);
        assert_eq!(meant_for(&Job { helper: true, ..job("Room 1") }), For::Nobody);
        assert_eq!(meant_for(&Job { theirs: false, ..job("mine") }), For::Nobody);
    }

    #[test]
    fn a_wish_is_taken_once() {
        let home = std::env::temp_dir().join(format!("agent-deck-wish-{}", std::process::id()));
        let wish = Wish { count: 4, line: "x".into(), folder: "f".into() };
        write_whole(&place(&home), &serde_json::to_string(&wish).unwrap()).unwrap();
        assert_eq!(take_wish(&home), Some(wish));
        assert_eq!(take_wish(&home), None);
        std::fs::remove_dir_all(home).unwrap();
    }
}

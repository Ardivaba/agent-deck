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
    /// Its first words for a job. Only the job's number goes in, and that has one form only. {name} is what the
    /// helper is, not what its pane is called: agents may rename panes, and must not put words in here.
    pub fn words(&self, job: &str, folder: &Path) -> Option<String> {
        id_from(job)?;
        let folder = folder.join(self.number.to_string()).display().to_string();
        Some(tidy(&self.line.replace("{job}", job).replace("{name}", &name(self.number)).replace("{folder}", &folder)))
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

/// Which helper is to do a job, by the beginning of its title in brackets.
#[derive(Debug, PartialEq, Eq)]
pub enum For {
    Anybody,
    /// `[Helper 2]`: that one if it is free, else any other.
    First(u8),
    /// `[only Helper 2]`: it waits for that one.
    Only(u8),
    /// Somebody else, or the program that runs the fixed tests.
    Nobody,
}

pub fn meant_for(job: &Job) -> For {
    if job.helper || !job.theirs {
        return For::Nobody;
    }
    let Some(rest) = job.title.trim_start().strip_prefix('[') else { return For::Anybody };
    let who = rest.split(']').next().unwrap_or("").trim().to_ascii_lowercase();
    let (only, who) = who.strip_prefix("only ").map_or((false, who.as_str()), |w| (true, w.trim_start()));
    match who.strip_prefix("helper").map(|n| n.trim().parse()) {
        Some(Ok(n)) if only => For::Only(n),
        Some(Ok(n)) => For::First(n),
        _ => For::Nobody,
    }
}

/// Who of the free ones begins which of the waiting jobs. What is urgent comes first, then what has waited longest. A
/// job waits for a busy helper only if it says so: with others idle beside it, it would wait for nothing.
pub fn share<'a>(waiting: &[&'a Job], free: &[u8]) -> Vec<(u8, &'a Job)> {
    let mut free = free.to_vec();
    free.sort_unstable();
    let mut order: Vec<&Job> = waiting.to_vec();
    order.sort_by(|a, b| (a.rank(), &a.when).cmp(&(b.rank(), &b.when)));
    let mut given: Vec<(u8, &Job)> = Vec::new();
    for urgency in order.chunk_by(|a, b| a.rank() == b.rank()) {
        // Those that are named get theirs first, so that nobody else's job takes a helper from them.
        for named in [true, false] {
            for job in urgency {
                let at = match meant_for(job) {
                    _ if given.iter().any(|(_, g)| g.id == job.id) => None,
                    For::First(n) | For::Only(n) if named => free.iter().position(|f| *f == n),
                    For::Anybody | For::First(_) if !named && !free.is_empty() => Some(0),
                    _ => None,
                };
                if let Some(at) = at {
                    given.push((free.remove(at), job));
                }
            }
        }
    }
    given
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
        assert_eq!(h.words("one-20261226-201500-kwtz", Path::new("f")).unwrap(), "Take one-20261226-201500-kwtz, Helper 2.");
        for evil in ["", "x & calc", "one-20261226-201500-kwtz\" & calc", "one-20261226-201500-KWTZ"] {
            assert!(h.words(evil, Path::new("f")).is_none(), "{evil}");
        }
        assert_eq!(tidy("# a remark\n  Say \"hi\"\r\n and %PATH%\u{1b}[2J \\\\\n"), "Say 'hi' and PATH[2J");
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
        assert_eq!(meant_for(&job("[Helper 3] Does it hold?")), For::First(3));
        assert_eq!(meant_for(&job(" [helper 3]x")), For::First(3));
        assert_eq!(meant_for(&job("[only Helper 3] x")), For::Only(3));
        assert_eq!(meant_for(&job("[Only  helper 3] x")), For::Only(3));
        assert_eq!(meant_for(&job("[only] x")), For::Nobody);
        assert_eq!(meant_for(&job("Does it hold?")), For::Anybody);
        assert_eq!(meant_for(&job("[Claude 2] x")), For::Nobody);
        assert_eq!(meant_for(&job("[Helper x] y")), For::Nobody);
        assert_eq!(meant_for(&Job { helper: true, ..job("Room 1") }), For::Nobody);
        assert_eq!(meant_for(&Job { theirs: false, ..job("mine") }), For::Nobody);
    }

    #[test]
    fn nobody_waits_for_a_busy_one_while_another_is_free() {
        let job = |id: &str, title: &str, urgent: &str| Job { id: id.into(), title: title.into(), urgent: urgent.into(), when: id.into(), theirs: true, ..Default::default() };
        let shared = |jobs: &[Job], free: &[u8]| -> Vec<String> { share(&jobs.iter().collect::<Vec<_>>(), free).iter().map(|(n, j)| format!("{}:{n}", j.id)).collect() };
        // Its own helper is free: that one, whoever else is; and a job for anybody leaves it alone.
        assert_eq!(shared(&[job("a", "any", "today"), job("b", "[Helper 1] x", "today")], &[2, 1]), ["b:1", "a:2"]);
        // It is busy: another one, unless the job wants to wait.
        assert_eq!(shared(&[job("a", "[Helper 2] x", "today")], &[1, 3]), ["a:1"]);
        assert_eq!(shared(&[job("a", "[only Helper 2] x", "today")], &[1, 3]), [""; 0]);
        // Two for the same: the older one gets it, the other goes elsewhere.
        assert_eq!(shared(&[job("b", "[Helper 2] x", "today"), job("a", "[Helper 2] x", "today")], &[1, 2]), ["a:2", "b:1"]);
        // What is urgent takes the last free one, even from a named job for the night.
        assert_eq!(shared(&[job("a", "[Helper 1] x", "night"), job("b", "any", "now")], &[1]), ["b:1"]);
        // From before jobs said how urgent they are: like today.
        assert_eq!(shared(&[job("a", "any", "night"), job("b", "any", ""), job("c", "any", "today")], &[1, 2]), ["b:1", "c:2"]);
        assert_eq!(shared(&[job("a", "[Claude 2] x", "now")], &[1]), [""; 0]);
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

//! Finds the conversations that Claude Code and Codex keep on disk, so reopened panes can continue them.

use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How a pane's agent should start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    Fresh,
    /// Continue a known conversation.
    Session(String),
    /// Continue whatever was last active in the folder.
    Latest,
    /// A helper's first words for a job. The conversation's number is given to Claude, not learned from it: so it
    /// is saved before anything is done, and after a crash the helper goes on instead of beginning anew.
    Say { session: String, new: bool, words: String },
}

/// A number for a conversation that doesn't exist yet (a random UUID).
pub fn new_session_id() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the system gives random numbers");
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Session ids end up on a command line, so nothing but a plain UUID is ever accepted.
pub fn is_session_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() }
        })
}

fn agent_home(variable: &str, folder: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(folder)))
        .unwrap_or_default()
}

pub fn claude_projects() -> PathBuf {
    agent_home("CLAUDE_CONFIG_DIR", ".claude").join("projects")
}

pub fn codex_sessions() -> PathBuf {
    agent_home("CODEX_HOME", ".codex").join("sessions")
}

/// Claude only writes a conversation once something was said; resuming an unwritten one fails.
pub fn claude_has_session(projects: &Path, id: &str) -> bool {
    let file = format!("{id}.jsonl");
    entries(projects).iter().any(|project| project.join(&file).is_file())
}

pub fn claude_has_any(projects: &Path, cwd: &Path) -> bool {
    let name: String =
        cwd.display().to_string().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    entries(&projects.join(name)).iter().any(|f| f.extension().is_some_and(|e| e == "jsonl"))
}

/// The newest interactive Codex conversation in `cwd`, skipping those other panes already have.
pub fn codex_latest(sessions: &Path, cwd: &Path, since: Option<SystemTime>, taken: &[String]) -> Option<String> {
    // sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl: names sort by age.
    let newest_first = |dir: &Path| {
        let mut all = entries(dir);
        all.sort();
        all.reverse();
        all
    };
    let files = newest_first(sessions)
        .into_iter()
        .flat_map(|year| newest_first(&year))
        .flat_map(|month| newest_first(&month))
        .flat_map(|day| newest_first(&day));
    files
        .take(400)
        .take_while(|f| {
            let created = || f.metadata().and_then(|m| m.created().or_else(|_| m.modified())).ok();
            since.is_none_or(|since| created().is_some_and(|c| c >= since))
        })
        .find_map(|f| codex_session(&f, cwd).filter(|id| !taken.contains(id)))
}

fn codex_session(file: &Path, cwd: &Path) -> Option<String> {
    let mut line = String::new();
    BufReader::new(File::open(file).ok()?.take(1 << 20)).read_line(&mut line).ok()?;
    let meta: Value = serde_json::from_str(&line).ok()?;
    let meta = &meta["payload"];
    let plain = |p: &str| p.trim_start_matches(r"\\?\").trim_end_matches(['\\', '/']).to_lowercase();
    let interactive = meta["source"] == "cli";
    let here = plain(meta["cwd"].as_str()?) == plain(&cwd.display().to_string());
    let id = meta["id"].as_str().filter(|id| is_session_id(id))?;
    (interactive && here).then(|| id.to_owned())
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "01a2a9a6-8079-7e53-b276-5ac1675dc49d";
    const B: &str = "01a2a9a6-8079-7e53-b276-5ac1675dc49e";

    #[test]
    fn only_uuids_are_session_ids() {
        let (a, b) = (new_session_id(), new_session_id());
        assert!(is_session_id(&a) && a != b && a.as_bytes()[14] == b'4', "{a}");
        assert!(is_session_id(A));
        assert!(!is_session_id("01a2a9a6-8079-7e53-b276-5ac1675dc49 "));
        assert!(!is_session_id("x\" & calc & \"xxxxxxxxxxxxxxxxxxxxxxx"));
    }

    #[test]
    fn finds_conversations_on_disk() {
        let root = std::env::temp_dir().join(format!("agent-deck-resume-{}", std::process::id()));
        let project = root.join("projects").join("D--my-app");
        std::fs::create_dir_all(&project).unwrap();
        let projects = root.join("projects");
        assert!(!claude_has_any(&projects, Path::new("D:\\my app")));
        std::fs::write(project.join(format!("{A}.jsonl")), "").unwrap();
        assert!(claude_has_any(&projects, Path::new("D:\\my app")));
        assert!(claude_has_session(&projects, A) && !claude_has_session(&projects, B));

        let day = root.join("sessions/2026/12/26");
        std::fs::create_dir_all(&day).unwrap();
        let write = |time: &str, id: &str, source: &str, cwd: &str| {
            let meta = serde_json::json!({"payload": {"id": id, "source": source, "cwd": cwd}});
            std::fs::write(day.join(format!("rollout-{time}-{id}.jsonl")), format!("{meta}\n{{}}\n")).unwrap();
        };
        write("10", A, "cli", "D:\\App");
        write("11", B, "cli", "\\\\?\\d:\\app");
        write("12", "01a2a9a6-8079-7e53-b276-5ac1675dc49f", "exec", "D:\\App");
        let sessions = root.join("sessions");
        let app = Path::new("D:\\app");
        assert_eq!(codex_latest(&sessions, app, None, &[]).as_deref(), Some(B));
        assert_eq!(codex_latest(&sessions, app, None, &[B.into()]).as_deref(), Some(A));
        assert_eq!(codex_latest(&sessions, Path::new("D:\\other"), None, &[]), None);
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(codex_latest(&sessions, app, Some(later), &[]), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

//! `link.log`, beside `link.json`: when the line stood, when it broke and why. Never what went over it.

use super::mailbox::now;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

/// When it is larger, the older half goes.
const LARGE: u64 = 200 << 10;

pub struct Log {
    path: PathBuf,
    /// The last line without its time, and how often it has come since.
    last: String,
    again: u32,
}

impl Log {
    pub fn new(path: PathBuf) -> Self {
        Self { path, last: String::new(), again: 0 }
    }

    pub fn add(&mut self, text: &str) {
        // What comes again and again, such as calls nobody answers, is counted instead of repeated.
        if text == self.last {
            self.again += 1;
            return;
        }
        let mut lines = String::new();
        if self.again > 0 {
            lines = format!("{}  the same {} more times\n", now(), self.again);
        }
        lines.push_str(&format!("{}  {}\n", now(), super::wire::plain(text, 400, false)));
        (self.last, self.again) = (text.into(), 0);
        if fs::metadata(&self.path).is_ok_and(|m| m.len() > LARGE)
            && let Ok(all) = fs::read_to_string(&self.path)
        {
            let half = all.len() / 2;
            let from = all.as_bytes()[half..].iter().position(|b| *b == b'\n').map_or(all.len(), |i| half + i + 1);
            let _ = super::settings::write_whole(&self.path, &all[from..]);
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = file.write_all(lines.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_counts_repetitions_and_stays_small() {
        let path = std::env::temp_dir().join(format!("agent-deck-log-{}.log", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut log = Log::new(path.clone());
        for text in ["called", "no answer", "no answer", "no answer", "connected\nto it"] {
            log.add(text);
        }
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().map(|l| &l[21..]).collect();
        assert_eq!(lines, ["called", "no answer", "the same 2 more times", "connected to it"]);
        for i in 0..9000 {
            log.add(&format!("line {i} that is as long as many of the lines in it are"));
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.len() < 230 << 10 && text.contains("line 8999") && !text.contains("line 10 "));
        fs::remove_file(path).unwrap();
    }
}

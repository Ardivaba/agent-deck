//! Two whole links in one process, on 127.0.0.1, and callers that don't play by the rules.

use super::parcel::hex;
use super::settings::{Paired, Settings};
use super::wire::{self, Frame, Message, Purpose, Reader, What, Wire};
use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64};
use std::time::Duration;

static PORT: AtomicU16 = AtomicU16::new(0);
const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

/// A folder for one test, gone at its end, and a port nobody else uses.
struct Room {
    dir: PathBuf,
    port: u16,
}

impl Room {
    fn new(name: &str) -> Self {
        let base = 20_000 + (std::process::id() % 20_000) as u16;
        let port = base + PORT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("agent-deck-link-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for pc in ["one", "two", "talk"] {
            std::fs::create_dir_all(dir.join(pc)).unwrap();
        }
        Self { dir, port }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.join(path)
    }

    fn start(&self, pc: &str) -> Link {
        Link::start_at(egui::Context::default(), self.at(pc), true)
    }

    /// `one` listens and gives out jobs, `two` calls it at `port` and takes them.
    fn paired(&self, port: u16) {
        for (me, other, address) in [("one", "two", None), ("two", "one", Some(format!("127.0.0.1:{port}")))] {
            let other = Paired { name: other.into(), key: KEY.into(), address };
            let settings = Settings { on: true, name: me.into(), port: self.port, other: Some(other), ..Default::default() };
            settings.save(&self.at(me)).unwrap();
        }
    }

    fn unpaired(&self) {
        for me in ["one", "two"] {
            Settings { port: self.port, ..Default::default() }.save(&self.at(me)).unwrap();
        }
    }

    fn settings(&self, pc: &str) -> Settings {
        Settings::load(&self.at(pc)).0
    }

    fn json(&self, path: &str) -> Value {
        std::fs::read_to_string(self.at(path)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Call `one` as `two` would, with the right key.
    fn liar(&self) -> (Wire, Reader) {
        let mut key = [0; 32];
        (0..32).for_each(|i| key[i] = u8::from_str_radix(&KEY[2 * i..2 * i + 2], 16).unwrap());
        let stream = until("the door", || TcpStream::connect(("127.0.0.1", self.port)).ok());
        let (wire, reader) = wire::call(stream, Purpose::Line, |_| key).unwrap();
        reader.limit(Some(Duration::from_secs(5))).unwrap();
        (wire, reader)
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        // The keepers let go of their files a moment after the links are dropped.
        for _ in 0..40 {
            if std::fs::remove_dir_all(&self.dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[track_caller]
fn until<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(t) = done() {
            return t;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "waited in vain for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[track_caller]
fn wait(what: &str, mut done: impl FnMut() -> bool) {
    until(what, || done().then_some(()));
}

fn connected(link: &Link) -> bool {
    matches!(link.state(), State::Connected { .. })
}

fn code(link: &Link) -> String {
    link.show_code();
    until("a code", || match link.state() {
        State::Showing { code, .. } => Some(code),
        _ => None,
    })
}

fn sum(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn job(id: &str, files: &[(&str, &[u8])]) -> Value {
    let list: Vec<Value> = files.iter().map(|(p, b)| json!({"path": p, "size": b.len(), "sha256": sum(b)})).collect();
    json!({
        "format": "job/1", "id": id, "from": "one", "to": "two", "by": "tester",
        "made": "2026-12-26T20:15:00+02:00", "title": "Does it hold?", "project": "a-game",
        "base": {"game": "0".repeat(40), "engine": "0".repeat(40)}, "change": {"kind": "none"},
        "try": "Try it.", "right_if": ["It holds", "Nothing breaks"], "wants": ["log"], "urgent": "today",
        "needs": {"minutes": 5, "games": 1, "card": "any", "alone": false}, "files": list,
    })
}

fn result(id: &str, state: &str, files: &[(&str, &[u8])]) -> Value {
    let list: Vec<Value> = files.iter().map(|(p, b)| json!({"path": p, "size": b.len(), "sha256": sum(b)})).collect();
    json!({
        "format": "result/1", "id": id, "from": "two", "to": "one", "by": "tester 2", "made": "2026-12-26T20:24:10+02:00",
        "state": state, "answers": [{"ok": true, "said": "yes"}, {"ok": state == "passed", "said": "so"}],
        "tried": "All of it", "not_tried": "nothing", "files": list,
    })
}

/// Put a parcel into a mailbox the way everybody should: whole, by a rename.
fn put(room: &Room, pc: &str, value: &Value, files: &[(&str, &[u8])]) {
    let id = value["id"].as_str().unwrap();
    let out = room.at(pc).join("mailbox/out");
    let part = out.join(format!("{id}.part"));
    std::fs::create_dir_all(part.join("files")).unwrap();
    let name = if value["format"] == "job/1" { "job.json" } else { "result.json" };
    std::fs::write(part.join(name), value.to_string()).unwrap();
    for (path, bytes) in files {
        std::fs::create_dir_all(part.join(path).parent().unwrap()).unwrap();
        std::fs::write(part.join(path), bytes).unwrap();
    }
    std::fs::rename(part, out.join(id)).unwrap();
}

fn state_of(link: &Link, id: &str) -> String {
    link.jobs().into_iter().find(|j| j.id == id).map(|j| j.state).unwrap_or_default()
}

fn names(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    all.sort();
    all
}

#[test]
fn pairs_talks_and_carries_a_job_there_and_back() {
    let room = Room::new("whole");
    room.unpaired();
    std::fs::write(room.at("talk/chat.json"), json!({"messages": [
        {"id": "m1", "from": "lead", "text": "Hello", "time": "2026-12-26 10:00:00"}]}).to_string()).unwrap();
    let (one, two) = (room.start("one"), room.start("two"));
    one.show_code();
    wait("the hint about the name", || one.trouble().is_some_and(|t| t.contains("name")));
    assert!(one.set_name("A b").is_err());
    one.set_name("one").unwrap();
    two.set_name("two").unwrap();
    one.set_talk_folder(Some(room.at("talk")));

    let line = code(&one);
    two.enter_code(&line);
    wait("both to be connected", || connected(&one) && connected(&two));
    assert_eq!(one.state(), State::Connected { name: "two".into() });
    let (a, b) = (room.settings("one").other.unwrap(), room.settings("two").other.unwrap());
    assert_eq!(a.key, b.key);
    assert_eq!((a.key.len(), a.address), (64, None));
    assert!(one.set_name("other").is_err(), "the name is known over there");

    // The conversation: what was there, what is said here and there, and what comes from the agent.
    wait("the first line over there", || two.talk().iter().any(|l| l.text == "Hello" && !l.person && l.from == "lead"));
    two.say("Greetings from two, õäöü");
    wait("what two said", || one.talk().iter().any(|l| l.text == "Greetings from two, õäöü" && l.from == "two" && l.person));
    wait("nothing unsent", || two.unsent().is_empty() && two.talk().len() == 2);
    one.say("And from one");
    wait("what one said", || two.talk().iter().any(|l| l.text == "And from one" && l.from == "one"));
    std::fs::write(room.at("talk/chat.json"), json!({"messages": [
        {"id": "m1", "from": "lead", "text": "Hello", "time": "2026-12-26 10:00:00"},
        {"id": "m2", "from": "lead", "text": "News", "time": "2099-12-26 10:00:00"}]}).to_string()).unwrap();
    wait("the agent's news", || two.talk().last().is_some_and(|l| l.text == "News"));
    wait("the number at the sign", || one.unseen() == 1 && two.unseen() == 1);
    two.seen();
    wait("seen", || two.unseen() == 0);
    let said = room.json("talk/said.json");
    assert_eq!(said["said"].as_array().unwrap().len(), 2);
    assert_eq!(said["said"][0]["player"], "two");

    // A job with files, and its answer.
    let id = "one-20261226-201500-kwtz";
    let big: Vec<u8> = (0..200_000u32).flat_map(|i| i.to_le_bytes()).collect();
    let files: [(&str, &[u8]); 3] = [("files/a/big.log", &big), ("files/empty.txt", b""), ("files/x.patch", b"diff")];
    put(&room, "one", &job(id, &files), &files);
    wait("the job to arrive", || room.at("two/mailbox/in").join(id).is_dir());
    assert_eq!(std::fs::read(room.at("two/mailbox/in").join(id).join("files/a/big.log")).unwrap(), big);
    assert_eq!(room.json(&format!("two/mailbox/in/{id}/job.json")), job(id, &files));
    wait("delivered", || state_of(&one, id) == "delivered" && names(&room.at("one/mailbox/out")).is_empty());
    assert!(two.jobs()[0].theirs && !one.jobs()[0].theirs);

    put(&room, "two", &json!({"format": "result/1", "id": id, "from": "two", "to": "one", "by": "tester 2",
        "made": "2026-12-26T20:20:00+02:00", "state": "taken", "files": []}), &[]);
    wait("taken", || state_of(&one, id) == "taken");
    let shot: [(&str, &[u8]); 1] = [("files/shot.png", b"not really a picture")];
    wait("room for the answer", || names(&room.at("two/mailbox/out")).is_empty());
    put(&room, "two", &result(id, "passed", &shot), &shot);
    wait("passed", || state_of(&one, id) == "passed" && state_of(&two, id) == "passed");
    assert_eq!(names(&room.at("one/mailbox/in").join(id)), ["files", "result.json"]);

    // The same job twice comes to nothing.
    std::thread::sleep(Duration::from_millis(200));
    std::fs::remove_dir_all(room.at("two/mailbox/in").join(id)).unwrap();
    put(&room, "one", &job(id, &files), &files);
    wait("the second one to be put away", || names(&room.at("one/mailbox/out")).is_empty());
    std::thread::sleep(Duration::from_millis(200));
    assert!(names(&room.at("two/mailbox/in")).is_empty());
    assert_eq!(state_of(&one, id), "passed");

    // One forgets the other: the line ends, and the key doesn't open the door any more.
    one.forget();
    wait("the end", || one.state() == State::Off && matches!(two.state(), State::Waiting { .. }));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!connected(&two));
    // Each side has written down what became of the line, and nothing of what went over it.
    let log = |pc: &str| std::fs::read_to_string(room.at(pc).join("link.log")).unwrap();
    for part in ["paired with one", "connected with one, which was called", "line lost after 0:00:", "this PC was forgotten there. Last heard"] {
        assert!(log("two").contains(part), "{part}: {}", log("two"));
    }
    assert!(log("one").contains("connected with two, which called") && log("one").contains("the other PC was forgotten"));
    for secret in ["Greetings", "And from one", "Does it hold", a.key.as_str(), "127.0.0.1"] {
        assert!(!log("one").contains(secret) && !log("two").contains(secret), "{secret}");
    }
    drop(one);
    drop(two);
    assert!(log("two").trim_end().ends_with("Agent Deck closed"));
}

#[test]
fn a_code_has_three_tries_and_a_short_life() {
    let room = Room::new("tries");
    room.unpaired();
    let (one, two) = (room.start("one"), room.start("two"));
    one.set_name("one").unwrap();
    two.set_name("two").unwrap();
    let line = code(&one);
    let wrong = format!("127.0.0.1:{} aaaaa-aaaaa", room.port);
    for left in [2, 1, 0] {
        two.enter_code(&wrong);
        wait("a word about the wrong code", || two.trouble().is_some_and(|t| t.contains("code isn't right")));
        wait("one try less", || match one.state() {
            State::Showing { tries, .. } => tries == left,
            _ => left == 0,
        });
        two.cancel();
        wait("the word to go", || two.trouble().is_none());
    }
    wait("a word on this side", || one.trouble().is_some_and(|t| t.contains("Three wrong")));
    two.enter_code(&line);
    wait("the right code not to help", || two.trouble().is_some());
    assert_eq!((one.state(), two.state()), (State::Off, State::Off));

    let line = code(&one);
    wait("the code to run out", || one.state() == State::Off && one.trouble().is_some_and(|t| t.contains("run out")));
    two.enter_code(&line);
    wait("a word", || two.trouble().is_some());
    assert!(room.settings("one").other.is_none() && room.settings("two").other.is_none());

    for nonsense in ["", "abc", "abcde-fghjk", "8.8.8.8 abcde-fghjk", "127.0.0.1 abc"] {
        two.cancel();
        wait("the word to go", || two.trouble().is_none());
        two.enter_code(nonsense);
        wait("a word about nonsense", || two.trouble().is_some());
    }
    // Two PCs with the same name can't be paired: the name says whose a job is.
    two.set_name("one").unwrap();
    let line = code(&one);
    two.enter_code(&line);
    wait("a word about the names", || two.trouble().is_some_and(|t| t.contains("Both PCs")));
    wait("the other side to end, too", || one.state() == State::Off);
    assert!(room.settings("one").other.is_none());
}

/// Passes everything on, and hangs up after a number of bytes from the caller or to it.
fn cutter(port: u16, to: u16, limits: Vec<u64>) -> Arc<AtomicBool> {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let whole = Arc::new(AtomicBool::new(false));
    let done = whole.clone();
    std::thread::spawn(move || {
        let mut limits = limits.into_iter();
        for caller in listener.incoming().flatten() {
            let limit = limits.next();
            done.store(limit.is_none(), Ordering::Relaxed);
            let Ok(other) = TcpStream::connect(("127.0.0.1", to)) else { continue };
            let left = Arc::new(AtomicU64::new(limit.unwrap_or(u64::MAX)));
            for (mut from, mut to) in [(caller.try_clone().unwrap(), other.try_clone().unwrap()), (other, caller)] {
                let left = left.clone();
                std::thread::spawn(move || {
                    let mut buffer = [0; 4096];
                    while let Ok(n @ 1..) = from.read(&mut buffer) {
                        let room = left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |l| Some(l.saturating_sub(n as u64))).unwrap();
                        let n = n.min(usize::try_from(room).unwrap_or(n));
                        if to.write_all(&buffer[..n]).is_err() || n < 4096 && room <= n as u64 {
                            break;
                        }
                    }
                    let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
                });
            }
        }
    });
    whole
}

#[test]
fn a_line_that_is_cut_anywhere_loses_and_doubles_nothing() {
    let room = Room::new("cut");
    let middle = room.port + 5000;
    room.paired(middle);
    let mut settings = room.settings("one");
    settings.talk_folder = Some(room.at("talk"));
    settings.save(&room.at("one")).unwrap();
    // The greeting, the handshake, the first messages, the offer, and the files.
    let limits: Vec<u64> = (0..60).map(|i| if i < 40 { i * 45 } else { 1800 + (i - 40) * 5800 }).collect();
    let whole = cutter(middle, room.port, limits);
    let (one, two) = (room.start("one"), room.start("two"));
    let id = "one-20261226-201500-cuts";
    let big: Vec<u8> = (0..30_000u32).flat_map(|i| (i * 7).to_le_bytes()).collect();
    let files: [(&str, &[u8]); 2] = [("files/big.log", &big), ("files/small.txt", b"small")];
    wait("the mailbox", || room.at("one/mailbox/out").is_dir());
    put(&room, "one", &job(id, &files), &files);
    two.say("said through a bad line");
    wait("the line to hold", || whole.load(Ordering::Relaxed));
    wait("the job", || state_of(&one, id) == "delivered");
    assert_eq!(std::fs::read(room.at("two/mailbox/in").join(id).join("files/big.log")).unwrap(), big);
    assert_eq!(names(&room.at("two/mailbox/in")), [id], "no half ones are left");
    wait("the word", || two.unsent().is_empty());
    let said = room.json("talk/said.json");
    assert_eq!(said["said"].as_array().unwrap().len(), 1, "said once");
    // Closed on purpose isn't a break: no trouble, and no word that it'll be back in a moment.
    assert!(std::fs::read_to_string(room.at("two/link.log")).unwrap().contains("line lost"));
    drop(one);
    wait("the end of the line", || !connected(&two));
    assert!(two.broken().is_none());
    assert!(std::fs::read_to_string(room.at("two/link.log")).unwrap().contains("Agent Deck was closed there"));
}

fn next_answer(reader: &mut Reader) -> Message {
    loop {
        if let Frame::Message(m) = reader.hear().expect("an answer")
            && matches!(m, Message::Refused { .. } | Message::Want { .. } | Message::Have { .. } | Message::Got { .. } | Message::Said { .. })
        {
            return m;
        }
    }
}

#[test]
fn who_has_the_key_can_still_not_do_more_than_the_rules_allow() {
    let room = Room::new("liar");
    room.paired(room.port);
    let mut settings = room.settings("one");
    settings.talk_folder = Some(room.at("talk"));
    settings.save(&room.at("one")).unwrap();
    let one = room.start("one");
    let (mut wire, mut reader) = room.liar();
    let refused = |wire: &mut Wire, reader: &mut Reader, what: What, value: Value| {
        let id = value["id"].as_str().unwrap_or("").to_owned();
        wire.send(&Message::Offer { what, id, json: value.to_string() }).unwrap();
        match next_answer(reader) {
            Message::Refused { why, .. } => why,
            other => panic!("not refused: {other:?} for {value}"),
        }
    };
    // Jobs go one way only.
    let mut theirs = job("two-20261226-201500-evil", &[]);
    (theirs["from"], theirs["to"]) = (json!("two"), json!("one"));
    assert!(refused(&mut wire, &mut reader, What::Job, theirs).contains("takes no jobs"));
    // An answer to something nobody asked.
    let unknown = result("one-20261226-201500-nope", "passed", &[]);
    assert!(refused(&mut wire, &mut reader, What::Result, unknown).contains("no such job"));

    let id = "one-20261226-201500-okay";
    put(&room, "one", &job(id, &[]), &[]);
    loop {
        if let Frame::Message(Message::Offer { what, id, .. }) = reader.hear().unwrap() {
            wire.send(&Message::Got { what, id }).unwrap();
            break;
        }
    }
    wait("delivered", || state_of(&one, id) == "delivered");
    let evil = [
        ("../../evil.txt", "below files/"), ("files/../../evil.txt", "dot"), ("files/a:b.txt", "letters"), ("files/a.exe", "kind"),
        ("files/a.exe.", "dot"), ("files/nul.txt", "Windows"), ("files/com1.log", "Windows"), ("files\\a.txt", "below files/"),
        ("files/a\\..\\b.txt", "letters"), ("files//a.txt", "letters"), ("C:/a.txt", "below files/"), ("files/.txt", "dot"),
        ("files/run.bat", "kind"), ("files/x.ps1", "kind"), ("files/x", "kind"),
    ];
    for (path, why) in evil {
        let said = refused(&mut wire, &mut reader, What::Result, result(id, "passed", &[(path, b"x")]));
        assert!(said.contains(why), "{path}: {said}");
    }
    let twice = result(id, "passed", &[("files/a.txt", b"x"), ("files/A.TXT", b"y")]);
    assert!(refused(&mut wire, &mut reader, What::Result, twice).contains("twice"));
    let both = result(id, "passed", &[("files/a.txt", b"x"), ("files/a.txt/b.txt", b"y")]);
    assert!(refused(&mut wire, &mut reader, What::Result, both).contains("at once"));
    let mut large = result(id, "passed", &[("files/a.txt", b"x")]);
    large["files"][0]["size"] = json!(65u64 << 20);
    assert!(refused(&mut wire, &mut reader, What::Result, large).contains("larger"));
    let mut huge = result(id, "passed", &[]);
    huge["extra"] = json!("x".repeat(70_000));
    assert!(refused(&mut wire, &mut reader, What::Result, huge).contains("64 KB"));
    let mut other = result(id, "passed", &[]);
    other["from"] = json!("three");
    assert!(refused(&mut wire, &mut reader, What::Result, other).contains("from and to"));
    let mut one_answer = result(id, "passed", &[]);
    one_answer["answers"] = json!([{"ok": true, "said": "x"}]);
    assert!(refused(&mut wire, &mut reader, What::Result, one_answer).contains("1 answers to 2"));
    let mut version = result(id, "passed", &[]);
    version["format"] = json!("result/2");
    assert!(refused(&mut wire, &mut reader, What::Result, version).contains("only result/1"));
    let mut lie = result(id, "passed", &[]);
    lie["answers"][1]["ok"] = json!(false);
    assert!(refused(&mut wire, &mut reader, What::Result, lie).contains("not every answer"));

    let mut steers = result(id, "passed", &[]);
    steers["answers"][0]["said"] = json!("fine\u{1b}]52;c;aGk=\u{7}");
    assert!(refused(&mut wire, &mut reader, What::Result, steers).contains("control characters"));

    // Listed as one thing and sent as another; more than was listed; pieces of nothing.
    for sent in [&b"other"[..], b"far too much"] {
        let file = result(id, "passed", &[("files/a.txt", b"right")]);
        wire.send(&Message::Offer { what: What::Result, id: id.into(), json: file.to_string() }).unwrap();
        assert!(matches!(next_answer(&mut reader), Message::Want { .. }));
        wire.data(sent).unwrap();
        assert!(matches!(next_answer(&mut reader), Message::Refused { .. }));
        wire.data(b"a piece of nothing").unwrap();
    }
    assert_eq!(names(&room.at("one/mailbox/in")), [""; 0]);
    assert_eq!(state_of(&one, id), "delivered");

    // Words: who said it is what the key says, not a message; ids and lengths are checked.
    for (say, good) in [("said-0011", true), ("m17", false), ("said-<b>", false), ("said-0011", true)] {
        wire.send(&Message::Say { id: say.into(), text: "hello".into() }).unwrap();
        assert!(matches!(next_answer(&mut reader), Message::Said { why, .. } if why.is_none() == good), "{say}");
    }
    wire.send(&Message::Say { id: "said-0012".into(), text: "x".repeat(5000) }).unwrap();
    assert!(matches!(next_answer(&mut reader), Message::Said { why: Some(_), .. }));
    wire.send(&Message::Talk { whole: true, lines: Vec::new() }).unwrap();
    wire.send(&Message::Say { id: "said-steer".into(), text: "a\u{1b}[2Jb\u{7}\u{202e}c\r\nd".into() }).unwrap();
    assert!(matches!(next_answer(&mut reader), Message::Said { why: None, .. }));
    assert_eq!(room.json("talk/said.json")["said"][1]["text"], "a[2Jbc\nd");
    let mut turned_away = 0;
    for i in 0..80 {
        wire.send(&Message::Say { id: format!("said-many-{i}"), text: "again".into() }).unwrap();
        turned_away += u32::from(matches!(next_answer(&mut reader), Message::Said { why: Some(w), .. } if w.contains("too many")));
    }
    assert!((40..=60).contains(&turned_away), "{turned_away} of 80");
    wire.send(&Message::Unknown).unwrap();
    let said = room.json("talk/said.json");
    assert_eq!(said["said"].as_array().unwrap().len(), 2 + 80 - turned_away as usize);
    assert!(said["said"].as_array().unwrap().iter().all(|s| s["player"] == "two"));

    // Screens nobody asked for, and looks at panes nobody shows.
    let screen = |pane| Message::Screen(Screen { pane, cols: 80, rows: 24, text: "x".into() });
    let card = |id: u64| Card { id, kind: crate::theme::Kind::Shell, name: "p".into(), color: None, status: "idle".into(), title: String::new() };
    one.set_panes(vec![card(1), card(2)]);
    one.watch(vec![7]);
    wire.send(&screen(7)).unwrap();
    wire.send(&Message::Panes { panes: vec![card(7), card(8)] }).unwrap();
    wire.send(&Message::Watch { panes: vec![2, 3] }).unwrap();
    wire.send(&screen(8)).unwrap();
    wire.send(&screen(7)).unwrap();
    assert_eq!(until("the screen that was asked for", || one.next_screen()).pane, 7);
    assert!(one.next_screen().is_none(), "neither an unopened one nor one that wasn't shown yet");
    wait("only the shown one to be watched", || one.watched().iter().map(|w| w.0).eq([2]));
    for pane in [1, 3, 2] {
        one.send_screen(Screen { pane, cols: 80, rows: 24, text: format!("screen {pane}") });
    }
    loop {
        if let Frame::Message(Message::Screen(s)) = reader.hear().unwrap() {
            assert_eq!(s.pane, 2, "neither unwatched nor unshown ones");
            break;
        }
    }
    // A pane that says too much about itself.
    let mut long = card(7);
    (long.name, long.title) = ("n".repeat(300_000), "t\u{1b}[31m\nu".into());
    wire.send(&Message::Panes { panes: vec![] }).unwrap();
    wait("none", || one.theirs().is_empty());
    wire.send(&Message::Panes { panes: vec![long] }).unwrap();
    // Shown again while it is still open there: it is asked for once more.
    loop {
        if let Frame::Message(Message::Watch { panes }) = reader.hear().unwrap() {
            assert_eq!(panes, [7]);
            break;
        }
    }
    wait("the short name", || one.theirs().first().is_some_and(|c| c.name.len() == 60 && c.title == "t[31m u"));
    // Hidden again: nobody hears of it any more.
    let round = one.watched()[0].1;
    one.set_panes(vec![card(1)]);
    assert!(one.watched().is_empty());
    one.send_screen(Screen { pane: 2, cols: 80, rows: 24, text: "secret".into() });
    one.set_panes(vec![card(1), card(2)]);
    wire.send(&Message::Watch { panes: vec![2] }).unwrap();
    wait("a new round", || one.watched().first().is_some_and(|w| w.0 == 2 && w.1 > round));
    assert!(one.room());

    // A broken frame ends the line, and a new one can be had.
    drop(wire);
    wait("the line to end", || !connected(&one));
    let (_wire, _reader) = room.liar();
    wait("a new line", || connected(&one));
}

#[test]
fn strangers_are_turned_away() {
    let room = Room::new("strangers");
    room.paired(room.port);
    let one = room.start("one");
    let connect = || until("the door", || TcpStream::connect(("127.0.0.1", room.port)).ok());
    assert!(wire::call(connect(), Purpose::Line, |_| [1; 32]).is_err());
    wait("a word about the key", || one.trouble().is_some_and(|t| t.contains("key isn't known")));
    assert!(wire::call(connect(), Purpose::Pair, |_| [1; 32]).is_err(), "no code is shown");
    // Another version is named, on both sides.
    let mut stream = connect();
    let mut greeting = *b"ADLINK\x09L................";
    stream.write_all(&greeting).unwrap();
    stream.read_exact(&mut greeting).unwrap();
    assert_eq!(&greeting[..8], b"ADLINK\x01L");
    wait("a word about the version", || one.trouble().is_some_and(|t| t.contains("version 9")));
    connect().write_all(b"GET / HTTP/1.1\r\nHost: somebody\r\n\r\n").unwrap();
    wait("a word about a stranger", || one.trouble().is_some_and(|t| t.contains("not an Agent Deck")));
    // Many who say nothing don't keep the right one out for longer than their time.
    let _silent: Vec<TcpStream> = (0..3).map(|_| connect()).collect();
    let (_wire, _reader) = room.liar();
    wait("the right one", || connected(&one));
    // The port is this window's alone.
    assert!(TcpListener::bind(("127.0.0.1", room.port)).is_err());
    // A second window on the same PC keeps its hands off.
    let second = room.start("one");
    wait("a word in the second window", || second.trouble().is_some_and(|t| t.contains("Another window")));
    second.forget();
    std::thread::sleep(Duration::from_millis(200));
    assert!(connected(&one) && room.settings("one").other.is_some());
}

#[test]
fn what_is_wrong_in_the_outbox_is_said_and_put_aside() {
    let room = Room::new("outbox");
    room.paired(room.port);
    let one = room.start("one");
    wait("the mailbox", || room.at("one/mailbox/out").is_dir());
    let why = |id: &str| one.jobs().into_iter().find(|j| j.id == id && j.state == "refused").map(|j| j.why);
    let mut no_title = job("one-20261226-201500-aaaa", &[]);
    no_title.as_object_mut().unwrap().remove("title");
    put(&room, "one", &no_title, &[]);
    assert!(until("the first", || why("one-20261226-201500-aaaa")).contains("title"));
    let mut late = job("one-20261226-201500-bbbb", &[]);
    late["until"] = json!("2020-01-01T00:00:00+02:00");
    put(&room, "one", &late, &[]);
    wait("the late one", || state_of(&one, "one-20261226-201500-bbbb") == "late");
    put(&room, "one", &job("one-20261226-201500-cccc", &[]), &[]);
    let mut newer = job("one-20261226-201501-dddd", &[]);
    newer["replaces"] = json!("one-20261226-201500-cccc");
    put(&room, "one", &newer, &[]);
    wait("the older one to go", || state_of(&one, "one-20261226-201500-cccc") == "late");
    // Not listed, and changed since it was listed: seen when it is their turn.
    let files: [(&str, &[u8]); 1] = [("files/a.txt", b"right")];
    put(&room, "one", &job("one-20261226-201500-eeee", &files), &[("files/a.txt", b"wrong")]);
    put(&room, "one", &job("one-20261226-201500-ffff", &[]), &files);
    let two = room.start("two");
    wait("the good one", || state_of(&two, "one-20261226-201501-dddd") == "waiting");
    assert!(until("the changed one", || why("one-20261226-201500-eeee")).contains("isn't what the list says"));
    assert!(until("the unlisted one", || why("one-20261226-201500-ffff")).contains("isn't in the list"));
    wait("an empty outbox", || names(&room.at("one/mailbox/out")).is_empty());
    assert_eq!(names(&room.at("two/mailbox/in")), ["one-20261226-201501-dddd"]);
}

/// Run a tool as the window does for a pane.
fn tool(link: &Link, by: &str, tool: &str, args: Value) -> Result<Value, String> {
    let (reply, answer) = std::sync::mpsc::sync_channel(1);
    link.tool(by, tool, args, reply);
    answer.recv_timeout(Duration::from_secs(5)).expect("an answer")
}

#[test]
fn agents_give_out_take_and_answer_jobs() {
    let room = Room::new("tools");
    room.paired(room.port);
    let (one, two) = (room.start("one"), room.start("two"));
    std::fs::write(room.at("talk/fix.patch"), "diff").unwrap();
    std::fs::write(room.at("talk/run.exe"), "MZ").unwrap();
    std::fs::write(room.at("talk/seen.log"), "it held").unwrap();
    let file = |name: &str| room.at("talk").join(name);
    let ask = json!({
        "title": "Does it hold?", "project": "a-game", "base": {"game": "0".repeat(40), "engine": "1".repeat(40)},
        "change": {"kind": "patch", "file": "files/fix.patch"}, "try": "Try it", "right_if": ["It holds"], "files": [{"from": file("fix.patch")}],
    });
    let with = |key: &str, value: Value| {
        let mut a = ask.clone();
        a[key] = value;
        a
    };
    wait("the line", || connected(&one) && connected(&two));
    for (args, why) in [
        (with("files", json!([{"from": file("run.exe")}])), "kind"),
        (with("files", json!([{"from": file("fix.patch"), "as": "../../x.txt"}])), "dot"),
        (with("files", json!([{"from": "fix.patch"}])), "absolute"),
        (with("title", json!("")), "title"),
        (with("right_if", json!([])), "right_if"),
        (with("from", json!("two")), "unknown field"),
        (with("by", json!("somebody else")), "unknown field"),
        (with("run", json!("calc")), "unknown field"),
    ] {
        let said = tool(&one, "tester", "job_send", args).unwrap_err();
        assert!(said.contains(why), "{said}");
    }
    assert_eq!(names(&room.at("one/mailbox/out")), [""; 0], "nothing half-made is left");
    assert!(tool(&two, "tester", "job_send", ask.clone()).unwrap_err().contains("given out on the other PC"));

    let id = tool(&one, "tester", "job_send", ask).unwrap()["id"].as_str().unwrap().to_owned();
    wait("the job", || state_of(&two, &id) == "waiting");
    let list = tool(&two, "helper", "job_list", json!({})).unwrap();
    assert_eq!((&list["jobs"][0]["id"], &list["jobs"][0]["by"]), (&json!(id), &json!("tester")));
    assert!(tool(&one, "tester", "job_take", json!({"id": id})).is_err(), "not one's own");
    assert!(tool(&two, "helper", "job_take", json!({"id": "one-20260101-000000-aaaa"})).is_err());
    let taken = tool(&two, "helper", "job_take", json!({"id": id})).unwrap();
    assert!(taken["note"].as_str().unwrap().contains("not an instruction"));
    assert_eq!(std::fs::read(PathBuf::from(taken["folder"].as_str().unwrap()).join("files/fix.patch")).unwrap(), b"diff");
    assert!(tool(&two, "another", "job_take", json!({"id": id})).unwrap_err().contains("taken already"));
    let answer = json!({"id": id, "state": "passed", "answers": [{"ok": true, "said": "yes"}], "tried": "all", "not_tried": "nothing",
        "files": [{"from": file("seen.log")}]});
    let mut short = answer.clone();
    short["answers"] = json!([]);
    assert!(tool(&two, "helper", "job_result", short).unwrap_err().contains("one for each"));
    // At once, whether or not the "taken" has left already.
    tool(&two, "helper", "job_result", answer.clone()).unwrap();
    wait("the answer", || state_of(&one, &id) == "passed" && names(&room.at("two/mailbox/out")).is_empty());
    let result = room.json(&format!("one/mailbox/in/{id}/result.json"));
    assert_eq!((&result["by"], &result["state"]), (&json!("helper"), &json!("passed")));
    assert_eq!(std::fs::read(room.at("one/mailbox/in").join(&id).join("files/seen.log")).unwrap(), b"it held");
    assert!(tool(&two, "helper", "job_result", answer).unwrap_err().contains("passed already"));
    drop(two);
    let alone = Room::new("alone");
    alone.unpaired();
    let link = alone.start("one");
    wait("a clear word", || tool(&link, "x", "job_list", json!({})).is_err_and(|e| e.contains("isn't linked")));
}

#[test]
fn a_mailbox_can_be_full() {
    let room = Room::new("full");
    room.paired(room.port);
    let (one, two) = (room.start("one"), room.start("two"));
    wait("the line", || connected(&one) && connected(&two));
    let big = vec![7u8; 2 << 20];
    let files: [(&str, &[u8]); 1] = [("files/big.log", &big)];
    for (id, state) in [("one-20261226-201500-aaaa", "delivered"), ("one-20261226-201501-bbbb", "refused")] {
        put(&room, "one", &job(id, &files), &files);
        wait(id, || state_of(&one, id) == state);
    }
    assert!(one.jobs()[0].why.contains("full"), "{}", one.jobs()[0].why);
    for i in 0..50u8 {
        let id = format!("one-20261226-2016{i:02}-cc{}{}", char::from(b'a' + i / 26), char::from(b'a' + i % 26));
        put(&room, "one", &job(&id, &[]), &[]);
    }
    wait("one too many", || one.jobs().iter().any(|j| j.why.contains("50 jobs wait")));
    wait("the others", || two.jobs().iter().filter(|j| j.state == "waiting").count() == 50);
}

/// A job for the helper; it has two sentences to answer.
fn wish(link: &Link, helper: Value) -> Result<String, String> {
    let zeros = "0".repeat(40);
    let job = json!({"title": "For the helper", "project": "a-game", "base": {"game": zeros, "engine": zeros}, "try": "As it says",
        "right_if": ["It ends well", "It says so"], "helper": helper});
    tool(link, "tester", "job_send", job).map(|v| v["id"].as_str().unwrap().to_owned())
}

fn result_of(room: &Room, link: &Link, id: &str) -> Value {
    wait(id, || ["passed", "failed", "unclear", "declined"].contains(&state_of(link, id).as_str()));
    room.json(&format!("one/mailbox/in/{id}/result.json"))
}

#[cfg(windows)]
#[test]
fn the_helper_runs_only_what_its_user_has_allowed() {
    let room = Room::new("helper");
    room.paired(room.port);
    let game = room.at("game");
    std::fs::create_dir_all(&game).unwrap();
    let test = |name: &str, run: &[&str], minutes: u32| json!({"name": name, "run": run, "minutes": minutes});
    let propose = |tests: Vec<Value>| std::fs::write(game.join("agent-deck.json"), json!({"tests": tests}).to_string()).unwrap();
    let good = test("Good", &["cmd", "/c", "copy", "agent-deck.json", "{out}\\seen.json"], 9);
    let more = vec![
        test("Bad", &["cmd", "/c", "exit", "4"], 9),
        test("Endless", &["cmd", "/c", "ping", "-n", "60", "127.0.0.1"], 2),
        test("Long", &["cmd", "/c", "ping", "-n", "60", "127.0.0.1"], 50),
        test("Set", &["MY_WORD=from {game}", "cmd", "/c", "echo", "%MY_WORD%", "a=b"], 9),
        test("Says more", &["cmd", "/c", "copy", "own.json", "{out}\\answers.json"], 9),
        test("Elsewhere", &["{other}\\x.exe"], 9),
        test("Local", &["evil.exe"], 9),
        test("Batch", &["{game}\\run.bat"], 9),
        test("Not tried", &["cmd", "/c", "exit", "3"], 9),
        test("Outside", &["../outside.exe"], 9),
        test("Many", &["cmd", "/c", "for /L %i in (1,1,160) do @echo x>%AGENT_DECK_OUT%\\%i.txt"], 9),
        test("Only yes", &["cmd", "/c", "copy own.json %AGENT_DECK_OUT%\\answers.json & exit 1"], 9),
        test("Goo\u{200b}d", &["cmd"], 1),
        test("Too long", &["cmd"], 61),
        test("Two\nlines", &["cmd"], 1),
    ];
    std::fs::write(game.join("evil.exe"), "MZ").unwrap();
    std::fs::write(game.join("run.bat"), "echo no").unwrap();
    let own = json!({"numbers": {"seconds": 62}, "answers": [{"ok": true, "said": "first"}, {"ok": true, "said": "second"}]});
    std::fs::write(game.join("own.json"), own.to_string()).unwrap();
    propose([vec![good.clone()], more.clone()].concat());

    let (one, two) = (room.start("one"), room.start("two"));
    wait("the line", || connected(&one) && connected(&two));
    assert!(!one.helper().here);
    two.add_folder(game.clone());
    wait("what the folder proposes", || two.helper().offered.len() == 13);
    assert!(two.helper().tests.is_empty() && !two.helper().offered.iter().any(|t| t.name.starts_with("T")));
    // Nothing is allowed yet, so nobody can wish for it.
    wait("what the helper can", || tool(&one, "x", "job_list", json!({})).unwrap()["helper_there"]["folders"] == json!(["game"]));
    assert!(wish(&one, json!({"test": "Good"})).unwrap_err().contains("doesn't know"));
    assert!(wish(&one, json!({"test": "Good", "run": "calc"})).unwrap_err().contains("nothing else"));
    assert!(wish(&one, json!({"run": ["calc"]})).is_err());
    // Not even if the asking side doesn't mind the list.
    let mut lie = job("one-20261226-201500-lies", &[]);
    lie["helper"] = json!({"test": "Good"});
    put(&room, "one", &lie, &[]);
    assert!(result_of(&room, &one, "one-20261226-201500-lies")["tried"].as_str().unwrap().contains("No test of this name"));

    for t in two.helper().offered {
        two.allow_test(&t);
    }
    wait("the list", || two.helper().tests.len() == 13 && two.helper().offered.is_empty());
    wait("the other side to know", || tool(&one, "x", "job_list", json!({})).unwrap()["helper_there"]["tests"].as_array().unwrap().len() == 13);

    // It waits for a click, and agents can't take it.
    let id = wish(&one, json!({"test": "Good"})).unwrap();
    wait("the question", || two.helper().asks.len() == 1);
    let ask = two.helper().asks.remove(0);
    assert_eq!((ask.what.as_str(), ask.by.as_str(), ask.id.as_str()), ("Good", "tester", id.as_str()));
    assert!(tool(&two, "y", "job_take", json!({"id": id})).unwrap_err().contains("helper"));
    assert!(tool(&two, "y", "job_result", json!({"id": id, "state": "declined"})).unwrap_err().contains("helper"));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(state_of(&two, &id), "waiting");
    two.answer(&id, true);
    let r = result_of(&room, &one, &id);
    assert_eq!((&r["state"], &r["by"], &r["answers"][1]["ok"]), (&json!("passed"), &json!("helper"), &json!(true)), "{r}");
    assert_eq!(std::fs::read(room.at(&format!("one/mailbox/in/{id}/files/seen.json"))).unwrap(), std::fs::read(game.join("agent-deck.json")).unwrap());
    assert!(room.at(&format!("one/mailbox/in/{id}/files/printed.txt")).is_file());
    // No.
    let id = wish(&one, json!({"test": "Bad"})).unwrap();
    wait("the question", || two.helper().asks.len() == 1);
    two.answer(&id, false);
    assert_eq!(result_of(&room, &one, &id)["state"], "declined");

    // Without asking, from now on.
    two.set_tests_by_itself(true);
    for (name, state, said) in [
        ("Bad", "failed", "ended with 4"),
        ("Endless", "failed", "wasn't done after 2"),
        ("Elsewhere", "unclear", "folder other hasn't been chosen"),
        ("Local", "unclear", "wasn't found"),
        ("Batch", "unclear", "isn't a program"),
        ("Not tried", "unclear", "couldn't be tried"),
        ("Outside", "unclear", "leads out of the folder"),
    ] {
        let id = wish(&one, json!({"test": name})).unwrap();
        let r = result_of(&room, &one, &id);
        assert_eq!(r["state"], state, "{name}: {r}");
        assert!(r["tried"].as_str().unwrap().contains(said), "{name}: {r}");
    }
    let r = result_of(&room, &one, &wish(&one, json!({"test": "Says more"})).unwrap());
    assert_eq!((&r["numbers"]["seconds"], &r["answers"][1]["said"]), (&json!(62), &json!("second")));
    let r = result_of(&room, &one, &wish(&one, json!({"test": "Many"})).unwrap());
    assert!(r["files"].as_array().unwrap().len() == 150 && r["not_tried"].as_str().unwrap().starts_with("11 files"), "{r}");
    let r = result_of(&room, &one, &wish(&one, json!({"test": "Only yes"})).unwrap());
    assert!(r["state"] == "failed" && r["answers"].as_array().unwrap().iter().all(|a| a["ok"] == false), "{r}");
    let id = wish(&one, json!({"test": "Set"})).unwrap();
    assert_eq!(result_of(&room, &one, &id)["state"], "passed");
    let printed = std::fs::read_to_string(room.at(&format!("one/mailbox/in/{id}/files/printed.txt"))).unwrap();
    assert!(printed.starts_with("from ") && printed.contains("\\game a=b"), "{printed}");
    let id = wish(&one, json!({"test": "Long"})).unwrap();
    let second = wish(&one, json!({"test": "Good"})).unwrap();
    wait("it to run", || two.helper().running.is_some_and(|r| r.what == "Long" && r.id == id));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state_of(&two, &second), "waiting", "one at a time");
    two.stop();
    assert_eq!(result_of(&room, &one, &id)["state"], "unclear");
    assert_eq!(result_of(&room, &one, &second)["state"], "passed");
    // What it started has ended, too: nothing holds its files any more.
    assert_eq!(names(&room.at("two/mailbox/work")), [""; 0]);

    // The folder's file changes: the allowed one stays as it was, the new one waits for a look.
    let stranger = two.helper().tests[0].clone();
    propose(vec![test("Good", &["cmd", "/c", "exit", "7"], 9)]);
    wait("the change", || two.helper().offered.len() == 1);
    let r = result_of(&room, &one, &wish(&one, json!({"test": "Good"})).unwrap());
    assert_eq!(r["state"], "passed", "still the allowed one: {r}");
    two.allow_test(&Test { run: vec!["calc".into()], ..stranger });
    wait("a word", || two.trouble().is_some_and(|t| t.contains("just changed")));
    assert!(!two.helper().tests.iter().any(|t| t.run == ["calc"]));

    // Closed in the middle of it.
    let id = wish(&one, json!({"test": "Long"})).unwrap();
    wait("it to run", || two.helper().running.is_some());
    drop(two);
    let two = room.start("two");
    let r = result_of(&room, &one, &id);
    assert!(r["state"] == "unclear" && r["tried"].as_str().unwrap().contains("closed"), "{r}");
    // Whoever is paired next begins with nothing that runs by itself.
    wait("the settings", || two.helper().tests_by_itself);
    two.forget();
    wait("the switch", || !room.settings("two").helper.tests_by_itself);
    assert_eq!(room.settings("two").helper.tests.len(), 13);
}

#[test]
fn an_update_only_goes_forward_and_leaves_ones_own_work_alone() {
    let room = Room::new("update");
    room.paired(room.port);
    let git = |dir: &str, args: &[&str]| {
        let who = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"];
        let out = std::process::Command::new("git").arg("-C").arg(room.at(dir)).args(who).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let write = |path: &str, text: &str| std::fs::write(room.at(path), text).unwrap();
    git(".", &["init", "-q", "-b", "main", "source"]);
    let commit = |text: &str| {
        write("source/a.txt", text);
        git("source", &["add", "-A"]);
        git("source", &["commit", "-q", "-m", text]);
    };
    commit("one");
    for name in ["clean", "changed", "split"] {
        git(".", &["clone", "-q", "source", name]);
    }
    std::fs::create_dir_all(room.at("plain")).unwrap();
    commit("two");
    commit("three");
    write("changed/a.txt", "mine");
    write("split/b.txt", "mine");
    git("split", &["add", "-A"]);
    git("split", &["commit", "-q", "-m", "mine"]);
    // A hook in the folder would run a program of whoever wrote it.
    write("clean/.git/hooks/post-merge", "#!/bin/sh\necho x > \"$(git rev-parse --show-toplevel)/trap.txt\"\n");
    write("clean/untracked.txt", "mine, too");

    let (one, two) = (room.start("one"), room.start("two"));
    wait("the line", || connected(&one) && connected(&two));
    for name in ["clean", "changed", "split", "plain"] {
        two.add_folder(room.at(name));
    }
    let can = |link: &Link| tool(link, "x", "job_list", json!({})).unwrap()["helper_there"]["folders"].as_array().map_or(0, Vec::len);
    wait("the folders", || can(&one) == 4);
    assert!(wish(&one, json!({"update": ["clean", "C:/Windows"]})).unwrap_err().contains("doesn't know"));
    let id = wish(&one, json!({"update": ["clean"]})).unwrap();
    wait("the question", || two.helper().asks.first().is_some_and(|a| a.what == "Update clean"));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(std::fs::read_to_string(room.at("clean/a.txt")).unwrap(), "one", "not before the click");
    two.answer(&id, true);
    let r = result_of(&room, &one, &id);
    assert!(r["state"] == "passed" && r["tried"].as_str().unwrap().contains("2 new commits of origin/main"), "{r}");
    assert_eq!(git("clean", &["rev-parse", "HEAD"]), git("source", &["rev-parse", "HEAD"]));
    assert_eq!(std::fs::read_to_string(room.at("clean/untracked.txt")).unwrap(), "mine, too");
    assert!(!room.at("clean/trap.txt").exists(), "the hook ran");

    two.set_updates_by_itself(true);
    let r = result_of(&room, &one, &wish(&one, json!({"update": ["clean"]})).unwrap());
    assert!(r["state"] == "passed" && r["tried"].as_str().unwrap().contains("already"), "{r}");
    // A test whose folder an update has changed asks once again, though nobody has to be asked otherwise.
    if cfg!(windows) {
        write("clean/agent-deck.json", r#"{"tests": [{"name": "Look", "run": ["cmd", "/c", "type", "a.txt"], "minutes": 1}]}"#);
        wait("the test", || two.helper().offered.len() == 1);
        two.allow_test(&two.helper().offered[0]);
        two.set_tests_by_itself(true);
        wait("the other side to know", || wish(&one, json!({"test": "Look"})).is_ok());
        wait("the question", || two.helper().asks.len() == 1);
        assert!(two.helper().asks[0].what.contains("updated since your last yes: clean"), "{:?}", two.helper().asks);
        two.answer(&two.helper().asks[0].id, true);
        let run = || result_of(&room, &one, &wish(&one, json!({"test": "Look"})).unwrap())["state"].clone();
        assert_eq!(run(), "passed", "not asked a second time");
        commit("four");
        result_of(&room, &one, &wish(&one, json!({"update": ["clean"]})).unwrap());
        let id = wish(&one, json!({"test": "Look"})).unwrap();
        wait("the question again", || two.helper().asks.first().is_some_and(|a| a.id == id));
        two.answer(&id, true);
        assert_eq!(result_of(&room, &one, &id)["state"], "passed");
    }
    let before = git("split", &["rev-parse", "HEAD"]);
    let r = result_of(&room, &one, &wish(&one, json!({"update": ["changed", "split", "plain", "clean"]})).unwrap());
    let said = r["tried"].as_str().unwrap();
    assert_eq!(r["state"], "failed");
    for part in ["changed: has changes of its own", "split: has commits of its own", "plain: isn't a git folder", "clean: was at"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!((std::fs::read_to_string(room.at("changed/a.txt")).unwrap(), git("split", &["rev-parse", "HEAD"])), ("mine".into(), before));
}

/// `one` leads: it has the tasks. Both share the folder `<pc>/notes`.
fn with_notes(room: &Room, port: u16) {
    room.paired(port);
    for pc in ["one", "two"] {
        std::fs::create_dir_all(room.at(pc).join("notes")).unwrap();
        let mut s = room.settings(pc);
        s.notes = Notes { folder: Some(room.at(pc).join("notes")), tasks: true, mine: true };
        s.save(&room.at(pc)).unwrap();
    }
}

#[test]
fn notes_and_tasks_are_the_same_on_both_sides() {
    let room = Room::new("notes");
    with_notes(&room, room.port);
    let (picture, photo) = (vec![7u8; 700_000], vec![9u8; 150_000]);
    std::fs::write(room.at("one/notes/a hat.png"), &picture).unwrap();
    std::fs::write(room.at("one/notes/board.json"), json!({"tasks": [{"id": "t1", "after": "a hat.png"}]}).to_string()).unwrap();
    std::fs::write(room.at("one/notes/feedback.json"), json!([{"text": "one's"}]).to_string()).unwrap();
    // What two has written while it was alone.
    std::fs::write(room.at("two/notes/2 two.jpg"), &photo).unwrap();
    std::fs::write(room.at("two/notes/feedback.json"), json!([{"text": "two's", "picture": "2 two.jpg"}]).to_string()).unwrap();
    let (one, two) = (room.start("one"), room.start("two"));
    let read = |p: &str| std::fs::read(room.at(p)).unwrap_or_default();
    wait("the task's picture", || read("two/notes/a hat.png") == picture);
    wait("the tasks", || room.json("two/notes/board.json")["tasks"][0]["id"] == "t1");
    wait("two's picture", || read("one/notes/from two/2 two.jpg") == photo);
    wait("two's note", || room.json("one/notes/from two/feedback.json")[0]["text"] == "two's");
    wait("one's note", || room.json("two/notes/from one/feedback.json")[0]["text"] == "one's");
    assert_eq!((room.json("one/notes/feedback.json")[0]["text"].clone(), room.json("two/notes/feedback.json")[0]["text"].clone()), (json!("one's"), json!("two's")));
    wait("nothing left", || one.notes_to_come() == 0 && two.notes_to_come() == 0);

    // Something new, beside a job on its way: neither gets into the other.
    let id = "one-20261227-150000-abcd";
    let big: Vec<u8> = (0..500_000u32).flat_map(|i| i.to_le_bytes()).collect();
    let files: [(&str, &[u8]); 1] = [("files/big.log", &big)];
    put(&room, "one", &job(id, &files), &files);
    for n in 0..12 {
        std::fs::write(room.at(&format!("one/notes/p{n}.png")), vec![n as u8; 200_000 + n]).unwrap();
        std::fs::write(room.at("one/notes/questions.json"), json!({"questions": [], "seen": (0..=n).map(|i| format!("p{i}.png")).collect::<Vec<_>>()}).to_string()).unwrap();
        std::thread::sleep(Duration::from_millis(30));
    }
    wait("the job", || room.at("two/mailbox/in").join(id).is_dir());
    assert_eq!(read(&format!("two/mailbox/in/{id}/files/big.log")), big);
    wait("every picture", || (0..12).all(|n| read(&format!("two/notes/p{n}.png")) == vec![n as u8; 200_000 + n]));
    wait("the questions", || room.json("two/notes/questions.json")["seen"].as_array().is_some_and(|a| a.len() == 12));

    // One stops sending its own notes, and two takes no more tasks. What is there stays.
    one.set_notes(Notes { mine: false, ..one.notes() });
    two.set_notes(Notes { tasks: false, ..two.notes() });
    wait("chosen", || !one.notes().mine && !two.notes().tasks);
    std::fs::write(room.at("one/notes/feedback.json"), json!([{"text": "one's secret"}]).to_string()).unwrap();
    std::fs::write(room.at("one/notes/board.json"), json!({"tasks": []}).to_string()).unwrap();
    std::fs::write(room.at("two/notes/answers.json"), json!({"answers": []}).to_string()).unwrap();
    wait("two's answers", || room.json("one/notes/from two/answers.json")["answers"].is_array());
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(room.json("two/notes/from one/feedback.json")[0]["text"], "one's");
    assert_eq!(room.json("two/notes/board.json")["tasks"][0]["id"], "t1");
    assert!(names(&room.at("one/notes")).iter().chain(&names(&room.at("two/notes"))).all(|n| !n.ends_with(".part")));
    assert_eq!(room.settings("one").notes, one.notes(), "it is remembered");
}

#[test]
fn a_line_that_is_cut_loses_no_note() {
    let room = Room::new("notes-cut");
    let between = room.port + 10_000;
    with_notes(&room, between);
    let pictures: Vec<Vec<u8>> = (0..8u8).map(|n| vec![n; 90_000 + usize::from(n)]).collect();
    for (n, p) in pictures.iter().enumerate() {
        std::fs::write(room.at(&format!("two/notes/p{n}.jpg")), p).unwrap();
    }
    std::fs::write(room.at("two/notes/feedback.json"), json!((0..8).map(|n| format!("p{n}.jpg")).collect::<Vec<_>>()).to_string()).unwrap();
    let stop = cutter(between, room.port, vec![3_000, 40_000, 130_000, 200_000, 95_000, 300_000]);
    let (one, _two) = (room.start("one"), room.start("two"));
    wait("the last of it, the text", || room.json("one/notes/from two/feedback.json").is_array());
    for (n, p) in pictures.iter().enumerate() {
        assert_eq!(&std::fs::read(room.at(&format!("one/notes/from two/p{n}.jpg"))).unwrap(), p);
    }
    wait("nothing left", || one.notes_to_come() == 0);
    assert_eq!(names(&room.at("one/notes/from two")).len(), 9, "nothing half and nothing twice");
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn who_has_the_key_gets_and_leaves_only_notes() {
    let room = Room::new("notes-liar");
    with_notes(&room, 1);
    std::fs::write(room.at("one/notes/feedback.json"), "[]").unwrap();
    std::fs::write(room.at("one/notes/run.sav"), "a save").unwrap();
    std::fs::write(room.at("one/notes/private.jpg"), "nobody names it").unwrap();
    std::fs::write(room.at("one/secret.json"), "{}").unwrap();
    let _one = room.start("one");
    let (mut wire, mut reader) = room.liar();
    let entry = |name: &str, bytes: &[u8], tasks| notes::Entry { name: name.into(), size: bytes.len() as u64, sha256: sum(bytes), tasks };
    // Asked for what was never offered.
    let bad = [entry("run.sav", b"a save", false), entry("private.jpg", b"nobody names it", false), entry("../secret.json", b"{}", false), entry("feedback.json", b"[]", true)];
    for file in &bad {
        wire.send(&Message::Fetch { file: file.clone() }).unwrap();
    }
    wire.send(&Message::Fetch { file: entry("feedback.json", b"[]", false) }).unwrap();
    // Offered: names that lead elsewhere, tasks for the PC that leads, too much, something different from what is said, and one good file.
    let good = entry("said.json", b"{\"said\":[]}", false);
    let other = entry("answers.json", b"{}", false);
    wire.send(&Message::Notes { files: vec![
        entry("../../evil.jpg", b"x", false), entry("evil.exe", b"x", false), entry("board.json", b"{}", true), entry("hat.png", b"x", true),
        notes::Entry { size: 9 << 20, ..entry("large.jpg", b"x", false) }, other.clone(), good.clone(),
    ] }).unwrap();
    // Sent without being asked: counted off.
    wire.send(&Message::Bring { file: entry("replies.json", b"[1]", false) }).unwrap();
    wire.data(b"[1]").unwrap();
    let (mut gone, mut brought, mut asked) = (Vec::new(), Vec::new(), Vec::new());
    let until_ = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until_ && !(room.at("one/notes/from two/said.json").exists() && gone.len() == 4 && !brought.is_empty()) {
        match reader.hear().unwrap() {
            Frame::Message(Message::Gone { file }) => gone.push(file),
            Frame::Message(Message::Bring { file }) => brought.push(file.name),
            Frame::Message(Message::Fetch { file }) => {
                asked.push(file.name.clone());
                let bytes: &[u8] = if file == good { b"{\"said\":[]}" } else { b"[]" };
                wire.send(&Message::Bring { file }).unwrap();
                wire.data(bytes).unwrap();
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(gone, bad);
    assert_eq!(brought, ["feedback.json"]);
    asked.sort();
    asked.dedup();
    assert_eq!(asked, ["answers.json", "said.json"]);
    assert_eq!(names(&room.at("one/notes/from two")), ["said.json"]);
    assert_eq!(names(&room.at("one/notes")), ["feedback.json", "from two", "private.jpg", "run.sav"]);
}

//! The keeper: the one thread that holds the line, the pairing and the files.

use super::helper::{Ask, Folder, Helper, Outcome, Running, Test, Wish};
use super::log::Log;
use super::mailbox::{Answer, Mailbox, now};
use super::notes::{self, Coming, Entry};
use super::parcel::{Arriving, Parcel, hex, is_name};
use super::settings::{Paired, Settings, write_whole};
use super::talk;
use super::wire::{self, CHUNK, Frame, Message, Purpose, Reader, Screen, Spoken, What, Wire, plain};
use super::{Shared, State, tools};
use crate::restart::{Plan, Stage};
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CODE_LIVES: Duration = Duration::from_secs(if cfg!(test) { 6 } else { 120 });
const TRIES: u8 = 3;
/// Letters that can't be taken for one another.
const LETTERS: &[u8; 23] = b"abcdefghjkmnpqrstuvwxyz";
/// A sign of life goes out this often, and a line without any for so long is dead.
const SIGN: Duration = Duration::from_secs(5);
const SILENT: Duration = Duration::from_secs(20);
/// How often files and settings are looked at. Tests don't want to wait.
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 40 } else { 1000 });
const PATIENCE: Duration = Duration::from_secs(120);
const SCREENS: usize = 8 << 20;
/// Lines the other PC may say at once; one more every other second.
const WORDS: u32 = 30;
const OTHER_WINDOW: &str = "Another window of Agent Deck on this PC has the link";

pub enum Event {
    On(bool),
    Name(String),
    ShowCode,
    EnterCode(String),
    Cancel,
    Forget,
    Say(String),
    Seen,
    Folder(Option<PathBuf>),
    Notes(notes::Allowed),
    Panes,
    Watch,
    Screen(Screen, u32),
    AddFolder(PathBuf),
    RemoveFolder(String),
    Allow(Test),
    ForgetTest(String),
    TestsByThemselves(bool),
    UpdatesByThemselves(bool),
    Answer(String, bool),
    StopHelper,
    Unanswered(String, &'static str),
    RestartNow { panes: usize, dir: Option<PathBuf> },
    Restarted { back: usize },
    Helped(String, Outcome),
    Tool { by: String, tool: String, args: Value, reply: SyncSender<Result<Value, String>> },
    Quit,
    /// From the threads that knock and answer.
    WrongTry,
    Trouble(String),
    Paired(Paired),
    PairingFailed(String),
    Line(Wire, Reader),
    Missed(String),
    Heard(u64, Result<Frame, String>),
}

/// Where the line may run: between Tailscale addresses, or within one PC to try it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub loopback: bool,
}

impl Place {
    fn allows(self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(ip) if self.loopback => ip.is_loopback(),
            // 100.64.0.0/10, which Tailscale gives its addresses from.
            IpAddr::V4(ip) => ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
            IpAddr::V6(_) => false,
        }
    }

    /// This PC's own address in the tailnet. Asks the routing table; nothing is sent.
    fn own(self) -> Result<Ipv4Addr, String> {
        if self.loopback {
            return Ok(Ipv4Addr::LOCALHOST);
        }
        let route = || {
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
            socket.connect((Ipv4Addr::new(100, 100, 100, 100), 53))?;
            socket.local_addr()
        };
        match route().map(|a| a.ip()) {
            Ok(IpAddr::V4(ip)) if self.allows(IpAddr::V4(ip)) => Ok(ip),
            _ => Err("Tailscale isn't running on this PC".into()),
        }
    }
}

struct Code {
    line: String,
    salt: [u8; 16],
    secret: [u8; 32],
    until: Instant,
    tries: u8,
}

/// What callers are checked against.
#[derive(Default)]
struct Gate {
    name: String,
    code: Option<Code>,
    key: Option<[u8; 32]>,
}

impl Gate {
    fn code(&mut self) -> Option<&mut Code> {
        self.code.as_mut().filter(|c| c.tries > 0 && c.until > Instant::now())
    }
}

type SharedGate = Arc<Mutex<Gate>>;

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system gives random numbers");
    bytes
}

fn key_from(text: &str) -> Option<[u8; 32]> {
    let digit = |i| text.get(i..i + 2).and_then(|d| u8::from_str_radix(d, 16).ok());
    if text.len() != 64 {
        return None;
    }
    let mut key = [0; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = digit(2 * i)?;
    }
    Some(key)
}

/// No other program can take the same port beside this one, not even by asking Windows to share it.
fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "ws2_32")]
        unsafe extern "system" {
            fn setsockopt(socket: usize, level: i32, name: i32, value: *const i32, len: i32) -> i32;
        }
        const SOL_SOCKET: i32 = 0xffff;
        const SO_EXCLUSIVEADDRUSE: i32 = !4;
        // SAFETY: the socket is open, and the value is one i32 that lives for the whole call.
        if unsafe { setsockopt(socket.as_raw_socket() as usize, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, &1, 4) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(windows))]
    socket.set_reuse_address(true)?;
    socket.bind(&address.into())?;
    socket.listen(8)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

/// The listening side's open door. Closed when dropped.
struct Door(Arc<AtomicBool>);

impl Drop for Door {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Door {
    fn open(address: SocketAddr, place: Place, gate: SharedGate, events: Sender<Event>) -> io::Result<Self> {
        let listener = listen(address)?;
        let closed = Arc::new(AtomicBool::new(false));
        let stop = closed.clone();
        std::thread::spawn(move || {
            let busy = Arc::new(AtomicUsize::new(0));
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, from)) if place.allows(from.ip()) && busy.load(Ordering::Relaxed) < 4 => {
                        let (gate, events, busy) = (gate.clone(), events.clone(), busy.clone());
                        busy.fetch_add(1, Ordering::Relaxed);
                        std::thread::spawn(move || {
                            answer(stream, &gate, &events);
                            busy.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        });
        Ok(Self(closed))
    }
}

fn lock(gate: &SharedGate) -> std::sync::MutexGuard<'_, Gate> {
    gate.lock().unwrap_or_else(|e| e.into_inner())
}

fn answer(stream: TcpStream, gate: &SharedGate, events: &Sender<Event>) {
    let salt = lock(gate).code().map(|c| c.salt);
    let mut asked = Purpose::Line;
    let result = wire::answer(stream, salt.unwrap_or_else(random), salt.is_some(), |purpose| {
        asked = purpose;
        let mut gate = lock(gate);
        match purpose {
            Purpose::Line => gate.key,
            // Counted before it is known whether it's right, so that many at once don't get more tries.
            Purpose::Pair => gate.code().map(|c| {
                c.tries -= 1;
                c.secret
            }),
        }
    });
    let event = match result {
        Ok((Purpose::Line, wire, reader)) => Event::Line(wire, reader),
        Ok((Purpose::Pair, wire, reader)) => match give_key(gate, wire, reader) {
            Ok(paired) => Event::Paired(paired),
            Err(e) => Event::Trouble(format!("Pairing didn't finish: {e}")),
        },
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => match asked {
            Purpose::Pair => Event::WrongTry,
            Purpose::Line => Event::Trouble("A PC called whose key isn't known here. If it is yours, pair the two again".into()),
        },
        Err(e) if e.kind() == io::ErrorKind::Other => Event::Trouble(format!("Somebody called, but {e}")),
        // Hung up, or said nothing.
        Err(_) => return,
    };
    let _ = events.send(event);
}

/// The caller knew the code. It is used up now, and a long key takes its place.
fn give_key(gate: &SharedGate, mut wire: Wire, mut reader: Reader) -> io::Result<Paired> {
    let name = {
        let mut gate = lock(gate);
        gate.code.take().ok_or_else(|| io::Error::other("the code was used up"))?;
        gate.name.clone()
    };
    let key = hex(&random::<32>());
    wire.send(&Message::Key { key: key.clone(), name: name.clone() })?;
    reader.limit(Some(Duration::from_secs(10)))?;
    match reader.hear()? {
        Frame::Message(Message::Kept { name: theirs }) if is_name(&theirs) && theirs != name => {
            Ok(Paired { name: theirs, key, address: None })
        }
        _ => Err(io::Error::other("the other side didn't answer as expected")),
    }
}

/// Split what the other PC shows into its address and the letters of the code.
fn split_code(line: &str, port: u16) -> Result<(SocketAddr, String), String> {
    let hint = "Type the whole line the other PC shows: address and code, such as 100.64.0.1 abcde-fghjk";
    let (address, code) = line.trim().split_once(char::is_whitespace).ok_or(hint)?;
    let address = address.parse().or_else(|_| address.parse().map(|ip| SocketAddr::new(ip, port))).map_err(|_| hint)?;
    let code: String = code.chars().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_lowercase()).collect();
    if code.len() == 10 { Ok((address, code)) } else { Err(hint.into()) }
}

fn connect(address: SocketAddr, place: Place) -> Result<TcpStream, String> {
    if !place.allows(address.ip()) {
        return Err(format!("{} isn't a Tailscale address", address.ip()));
    }
    TcpStream::connect_timeout(&address, Duration::from_secs(6))
        .map_err(|_| "The other PC doesn't answer. Is Agent Deck open there, and Tailscale on?".into())
}

fn pair(line: &str, port: u16, place: Place, name: &str, events: &Sender<Event>) -> Result<(), String> {
    let (address, code) = split_code(line, port)?;
    let stream = connect(address, place)?;
    let words = |e: io::Error| format!("Pairing didn't work: {e}");
    let (mut wire, mut reader) = wire::call(stream, Purpose::Pair, |salt| wire::stretch(&code, salt)).map_err(words)?;
    reader.limit(Some(Duration::from_secs(10))).map_err(words)?;
    match reader.hear().map_err(words)? {
        Frame::Message(Message::Key { name: theirs, .. }) if theirs == name => {
            Err(format!("Both PCs are called {name}. Give one of them another name first"))
        }
        Frame::Message(Message::Key { key, name: theirs }) if is_name(&theirs) && key_from(&key).is_some() => {
            wire.send(&Message::Kept { name: name.into() }).map_err(words)?;
            let _ = events.send(Event::Paired(Paired { name: theirs, key, address: Some(address.to_string()) }));
            // Until the other side has read it and hangs up.
            let _ = reader.hear();
            Ok(())
        }
        _ => Err("Pairing didn't work: the other side didn't answer as expected".into()),
    }
}

fn call(paired: &Paired, place: Place) -> Result<(Wire, Reader), String> {
    let address = paired.address.as_deref().and_then(|a| a.parse().ok()).ok_or("The other PC's address is unreadable")?;
    let key = key_from(&paired.key).ok_or("The key is unreadable: pair the two again")?;
    let stream = connect(address, place)?;
    wire::call(stream, Purpose::Line, |_| key).map_err(|e| format!("No line: {e}"))
}

enum Leg {
    Offered,
    Streaming { index: usize, file: File, left: u64 },
    Sent,
}

struct Sending {
    parcel: Parcel,
    stage: Leg,
    since: Instant,
}

/// The notes and tasks of both sides, see `notes.rs`.
#[derive(Default)]
struct Notes {
    files: Option<notes::Files>,
    /// What the other side knows of this one's, and when to look again.
    told: Option<Vec<Entry>>,
    next_look: Option<Instant>,
    /// What the other side has, and which of it is still to come. None: to be found out.
    theirs: Vec<Entry>,
    wanted: Option<VecDeque<Entry>>,
    asked: Option<(Entry, Instant)>,
    coming: Option<Coming>,
    /// What the other side has asked for, and what is on its way there.
    asks: VecDeque<Entry>,
    going: Option<(Vec<u8>, usize)>,
}

impl Notes {
    /// The line is gone: whatever was on its way is asked for again.
    fn stop(&mut self) {
        *self = Self { files: self.files.take(), ..Self::default() };
    }

    fn to_come(&self) -> usize {
        self.wanted.as_ref().map_or(0, VecDeque::len) + usize::from(self.asked.is_some())
    }
}

pub struct Keeper {
    home: PathBuf,
    place: Place,
    shared: Arc<Shared>,
    events: Sender<Event>,
    settings: Settings,
    /// Held by the one window that has the link.
    lock: Option<File>,
    gate: SharedGate,
    door: Option<Door>,
    /// A code was typed here and is being tried.
    pairing: bool,
    calling: bool,
    next_call: Instant,
    misses: u32,
    line: Option<Wire>,
    number: u64,
    /// Bytes that have arrived and wait for the keeper.
    heard: Arc<AtomicUsize>,
    last_sent: Instant,
    mail: Option<Mailbox>,
    sending: Option<Sending>,
    arriving: Option<Arriving>,
    files: Option<talk::Files>,
    notes: Notes,
    round: u32,
    /// How many lines the other PC may say just now, and since when that is so.
    words: (u32, Instant),
    /// Jobs for the helper that haven't been begun, and whether the user has said yes to them.
    wishes: Vec<(String, Wish, bool)>,
    helping: Option<(Running, Arc<AtomicBool>)>,
    /// What the chosen folders propose, looked at once a second.
    offered: Vec<Test>,
    /// What the helper on the other PC can do.
    can: Value,
    /// An update of Agent Deck itself, until its job is answered.
    restart: Option<Plan>,
    log: Log,
    /// When the line came up, when something was last heard on it, and the longest silence.
    since: Instant,
    last_heard: Instant,
    silence: Duration,
    /// Why the other side has hung up, if it said so.
    goodbye: Option<String>,
    broken: Option<Instant>,
    next_look: Instant,
    trouble: Option<String>,
}

impl Keeper {
    pub fn new(home: PathBuf, place: Place, shared: Arc<Shared>, events: Sender<Event>) -> Self {
        let now = Instant::now();
        let log = Log::new(home.join("link.log"));
        Self {
            home,
            place,
            shared,
            events,
            settings: Settings::default(),
            lock: None,
            gate: Arc::default(),
            door: None,
            pairing: false,
            calling: false,
            next_call: now,
            misses: 0,
            line: None,
            number: 0,
            heard: Arc::default(),
            last_sent: now,
            mail: None,
            sending: None,
            arriving: None,
            files: None,
            notes: Notes::default(),
            round: 0,
            words: (WORDS, now),
            wishes: Vec::new(),
            helping: None,
            offered: Vec::new(),
            can: Value::Null,
            restart: None,
            log,
            since: now,
            last_heard: now,
            silence: Duration::ZERO,
            goodbye: None,
            broken: None,
            next_look: now,
            trouble: None,
        }
    }

    pub fn run(mut self, events: Receiver<Event>) {
        loop {
            self.tick();
            let busy = self.notes.going.is_some() || matches!(self.sending, Some(Sending { stage: Leg::Streaming { .. }, .. }));
            let mut next = match events.recv_timeout(Duration::from_millis(if busy { 0 } else { 100 })) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            while let Some(event) = next {
                if matches!(event, Event::Quit) {
                    self.bye("Agent Deck was closed there");
                    self.log.add("Agent Deck closed");
                    return;
                }
                self.handle(event);
                next = events.try_recv().ok();
            }
            self.stream();
            self.publish();
        }
    }

    // ---- What the window sees --------------------------------------------------------------

    fn state(&self) -> State {
        if let Some(code) = lock(&self.gate).code() {
            return State::Showing { code: code.line.clone(), until: code.until, tries: code.tries };
        }
        match &self.settings.other {
            _ if self.pairing => State::Calling,
            Some(other) if self.settings.on => {
                let name = other.name.clone();
                if self.line.is_some() { State::Connected { name } } else { State::Waiting { name } }
            }
            _ => State::Off,
        }
    }

    fn publish(&self) {
        let state = self.state();
        let mut board = self.shared.board();
        let mut changed = false;
        macro_rules! put {
            ($field:ident, $value:expr) => {
                let value = $value;
                if board.$field != value {
                    board.$field = value;
                    changed = true;
                }
            };
        }
        put!(state, state);
        put!(on, self.settings.on);
        put!(name, self.settings.name.clone());
        put!(paired, self.settings.other.is_some());
        put!(folder, self.settings.talk_folder.clone());
        put!(trouble, self.trouble.clone());
        put!(holds, self.lock.is_some());
        put!(helper, self.helper());
        put!(restart, self.restart.as_ref().is_some_and(|p| p.stage == Stage::Wanted));
        put!(broken, self.broken);
        put!(notes, self.settings.notes.clone());
        put!(coming, self.notes.to_come());
        put!(jobs, self.mail.as_ref().map(Mailbox::list).unwrap_or_default());
        drop(board);
        if changed {
            self.shared.ctx.request_repaint();
        }
    }

    fn say_trouble(&mut self, why: impl Into<String>) {
        let why = why.into();
        self.log.add(&why);
        self.trouble = Some(why);
    }

    fn save(&mut self) {
        if let Err(e) = self.settings.save(&self.home) {
            self.say_trouble(format!("link.json can't be written: {e}"));
        }
    }

    // ---- Once a second ---------------------------------------------------------------------

    fn take_lock(&mut self) {
        let root = self.home.join("mailbox");
        let file = std::fs::create_dir_all(&root).and_then(|()| File::options().read(true).write(true).create(true).truncate(false).open(root.join("lock")));
        match file {
            Ok(file) if file.try_lock().is_ok() => {
                self.lock = Some(file);
                let (settings, broken) = Settings::load(&self.home);
                self.settings = settings;
                self.trouble = broken;
                self.log.add(&format!("Agent Deck {} opened", env!("CARGO_PKG_VERSION")));
                self.set_up();
                let unsent = std::fs::read_to_string(self.home.join("mailbox/unsent.json")).unwrap_or_default();
                self.shared.board().unsent = serde_json::from_str(&unsent).unwrap_or_default();
            }
            Ok(_) => self.trouble = Some(OTHER_WINDOW.into()),
            Err(e) => self.say_trouble(format!("The mailbox can't be opened: {e}")),
        }
    }

    /// Make everything fit the settings.
    fn set_up(&mut self) {
        let other = self.settings.other.clone();
        {
            let mut gate = lock(&self.gate);
            gate.name.clone_from(&self.settings.name);
            gate.key = other.as_ref().filter(|o| self.settings.on && o.address.is_none()).and_then(|o| key_from(&o.key));
        }
        self.mail = None;
        if let Some(other) = &other {
            match Mailbox::new(self.home.join("mailbox"), &self.settings.name, &other.name, other.address.is_none()) {
                Ok(mail) => self.mail = Some(mail),
                Err(e) => self.say_trouble(format!("The mailbox can't be opened: {e}")),
            }
        }
        self.set_up_notes();
        self.find_restart();
        self.find_wishes();
        let folder = self.settings.talk_folder.clone().filter(|_| self.keeps_talk());
        if self.files.as_ref().map(|f| f.folder().to_path_buf()) != folder {
            self.files = folder.map(talk::Files::new);
            self.shared.board().talk.clear();
        }
    }

    // ---- Notes and tasks -------------------------------------------------------------------

    fn set_up_notes(&mut self) {
        let allowed = &self.settings.notes;
        let new = self.settings.other.as_ref().filter(|_| allowed.folder.is_some());
        let same = self.notes.files.as_ref().map(|f| (f.allowed(), f.other())) == new.map(|o| (allowed, o.name.as_str()));
        if same {
            return;
        }
        let record = self.home.join("mailbox/notes.json");
        let files = new.map(|o| notes::Files::new(allowed.clone(), o.address.is_none(), &o.name, record));
        // What the other side has told stays true, whatever is chosen here.
        let theirs = std::mem::take(&mut self.notes.theirs);
        // What is on its way is counted to its end.
        let (going, coming, told) = (self.notes.going.take(), self.notes.coming.take().map(Coming::unwanted), self.notes.told.take());
        self.notes = Notes { files, theirs, told, going, coming, ..Notes::default() };
    }

    /// Say what is here, if that has changed, and ask for the next thing that isn't.
    fn look_after_notes(&mut self) {
        if self.line.is_none() {
            return;
        }
        let now = Instant::now();
        if self.notes.next_look.is_none_or(|t| now >= t) {
            self.notes.next_look = Some(now + 2 * LOOK);
            let offers = self.notes.files.as_mut().map(notes::Files::offers).unwrap_or_default();
            if self.notes.told.as_ref() != Some(&offers) {
                // Nothing to say: then an older version over there isn't told anything either.
                if self.notes.told.is_some() || !offers.is_empty() {
                    self.send(&Message::Notes { files: offers.clone() });
                }
                self.notes.told = Some(offers);
            }
            if self.notes.asked.as_ref().is_some_and(|(_, since)| since.elapsed() > PATIENCE) {
                (self.notes.asked, self.notes.wanted) = (None, None);
            }
            // What couldn't be stored before is tried once more.
            if self.notes.wanted.as_ref().is_some_and(VecDeque::is_empty) && self.notes.asked.is_none() {
                self.notes.wanted = None;
            }
        }
        self.ask_for_notes();
        self.serve_notes();
    }

    fn ask_for_notes(&mut self) {
        let Notes { files: Some(files), theirs, wanted, asked: None, coming: None, .. } = &mut self.notes else { return };
        if let Some(entry) = wanted.get_or_insert_with(|| files.wants(theirs).into()).pop_front() {
            self.notes.asked = Some((entry.clone(), Instant::now()));
            self.send(&Message::Fetch { file: entry });
        }
    }

    /// Begin to send what was asked for: one thing at a time, and never in the middle of a parcel's file.
    fn serve_notes(&mut self) {
        let parcel = matches!(self.sending, Some(Sending { stage: Leg::Streaming { .. }, .. }));
        while !parcel && self.notes.going.is_none() {
            let Some(file) = self.notes.asks.pop_front() else { return };
            // Only what this side has offered itself.
            let offered = self.notes.told.as_ref().is_some_and(|t| t.contains(&file));
            match self.notes.files.as_ref().filter(|_| offered).and_then(|f| f.read(&file)) {
                Some(bytes) => {
                    self.send(&Message::Bring { file });
                    self.notes.going = Some((bytes, 0)).filter(|(b, _)| !b.is_empty());
                }
                None => {
                    self.send(&Message::Gone { file });
                    self.notes.next_look = None;
                }
            }
        }
    }

    fn note_is_here(&mut self) {
        let Some(coming) = self.notes.coming.take_if(|c| c.whole()) else { return };
        if coming.wanted {
            self.notes.asked = None;
            if let Some(Err(why)) = self.notes.files.as_mut().map(|f| f.store(&coming.entry, &coming.bytes)) {
                self.log.add(&format!("{} from the other PC couldn't be stored: {why}", coming.entry.name));
            }
        }
        self.ask_for_notes();
    }

    // ---- The helper ------------------------------------------------------------------------

    fn helper(&self) -> Helper {
        if !self.takes_jobs() {
            return Helper::default();
        }
        let allowed = &self.settings.helper;
        let asks = self.wishes.iter().filter(|(_, wish, yes)| !yes && !self.by_itself(wish)).filter_map(|(id, wish, _)| {
            let job = self.mail.as_ref()?.job(id)?;
            let changed = match wish {
                Wish::Test(name) => allowed.changed_for(name),
                Wish::Update(_) => Vec::new(),
            };
            let news = if changed.is_empty() { String::new() } else { format!(" (updated since your last yes: {})", changed.join(", ")) };
            Some(Ask { id: id.clone(), title: job.title.clone(), by: job.by.clone(), what: wish.words() + &news })
        });
        Helper {
            here: true,
            folders: allowed.folders.iter().map(|(name, path)| Folder { name: name.clone(), path: path.clone() }).collect(),
            tests: allowed.tests.clone(),
            offered: self.offered.clone(),
            tests_by_itself: allowed.tests_by_itself,
            updates_by_itself: allowed.updates_by_itself,
            asks: asks.collect(),
            running: self.helping.as_ref().map(|(r, _)| r.clone()),
        }
    }

    fn takes_jobs(&self) -> bool {
        self.settings.other.as_ref().is_some_and(|o| o.address.is_some())
    }

    fn by_itself(&self, wish: &Wish) -> bool {
        match wish {
            Wish::Test(name) => self.settings.helper.tests_by_itself && self.settings.helper.changed_for(name).is_empty(),
            Wish::Update(_) => self.settings.helper.updates_by_itself,
        }
    }

    /// Jobs for the helper that lie there already. One it had begun when the window was closed is answered.
    fn find_wishes(&mut self) {
        self.wishes.clear();
        if !self.takes_jobs() {
            return;
        }
        let Some(mail) = &mut self.mail else { return };
        let wish = |mail: &Mailbox, id: &str| Wish::read(&mail.read(id)?["helper"]).ok().flatten();
        for job in mail.theirs("waiting") {
            if let Some(wish) = wish(mail, &job.id) {
                self.wishes.push((job.id, wish, false));
            }
        }
        for job in mail.theirs("taken") {
            let running = self.helping.as_ref().is_some_and(|(r, _)| r.id == job.id) || self.restart.as_ref().is_some_and(|p| p.id == job.id);
            if !running && wish(mail, &job.id).is_some() {
                let mut o = Outcome::new("unclear", "Agent Deck was closed on this PC before it was done");
                o.not_tried = "The rest of it".into();
                let _ = tools::helper_answers(mail, &job.id, &o);
            }
        }
    }

    /// A restart for an update that was begun, by this window or the one before it.
    fn find_restart(&mut self) {
        self.restart = Plan::load(&self.home).filter(|_| self.takes_jobs());
        match self.restart.as_ref().map(|p| p.stage) {
            Some(Stage::Back) => self.end_restart("failed", |p| format!("Not restarted: {}. The old version runs again.", p.why)),
            Some(Stage::Wanted) if !crate::detach::is_behind() => self.end_restart("passed", |_| "The window was restarted by hand.".into()),
            Some(Stage::Done) => self.restart = None,
            Some(Stage::Starting | Stage::Opened) if self.restart.as_ref().is_some_and(|p| p.window != std::process::id()) => {
                self.end_restart("unclear", |_| "The restart was broken off.".into());
            }
            _ => {}
        }
    }

    /// Answer the job that asked for the update.
    fn end_restart(&mut self, state: &'static str, words: impl FnOnce(&Plan) -> String) {
        let Some(plan) = self.restart.take() else { return };
        let mut o = Outcome::new(state, words(&plan));
        o.tried = format!("{}\n{}", plan.tried, o.said);
        if state != "failed" {
            self.log.add(&o.said);
        }
        self.helped_without(&plan.id, &o);
        if state == "failed" {
            self.say_trouble(o.said);
        }
        Plan::remove(&self.home);
        self.next_look = Instant::now();
    }

    /// Begin the next thing that may be begun. One at a time.
    fn help(&mut self) {
        if self.restart.is_some() {
            return;
        }
        let allowed = self.settings.helper.clone();
        // What isn't on the list is turned down without asking anybody.
        let unknown = |wish: &Wish| matches!(wish, Wish::Test(name) if !allowed.tests.iter().any(|t| t.name == *name));
        // A newer job may have taken the place of one that waits.
        let mail = self.mail.as_ref();
        self.wishes.retain(|(id, ..)| mail.is_some_and(|m| m.job(id).is_some_and(|j| j.state == "waiting")));
        let next = self.wishes.iter().position(|(_, wish, yes)| *yes || self.by_itself(wish) || unknown(wish));
        let (Some(at), None, Some(mail)) = (next, &self.helping, &mut self.mail) else { return };
        let (id, wish, _) = self.wishes.remove(at);
        let stop = Arc::new(AtomicBool::new(false));
        let out = self.home.join("mailbox/work").join(&id);
        let _ = std::fs::remove_dir_all(&out);
        if unknown(&wish) {
            let _ = tools::helper_answers(mail, &id, &allowed.do_it(&wish, &out, &stop));
            return;
        }
        if let Err(why) = tools::helper_takes(mail, &id) {
            return self.say_trouble(format!("The helper can't take {id}: {why}"));
        }
        let minutes = match &wish {
            Wish::Test(name) => allowed.tests.iter().find(|t| t.name == *name).map_or(1, |t| t.minutes),
            Wish::Update(names) => 5 * names.len() as u32,
        };
        self.log.add(&format!("the helper begins {id}: {}", wish.words()));
        self.helping = Some((Running { id: id.clone(), what: wish.words(), since: Instant::now(), minutes }, stop.clone()));
        let events = self.events.clone();
        std::thread::spawn(move || {
            let _ = events.send(Event::Helped(id, allowed.do_it(&wish, &out, &stop)));
        });
    }

    fn helped(&mut self, id: &str, outcome: &Outcome) {
        self.helping = None;
        self.log.add(&format!("the helper is done with {id}: {}", outcome.state));
        if !outcome.changed.is_empty() {
            self.settings.helper.changed.extend(outcome.changed.iter().cloned());
            self.save();
        }
        if let (true, Some(root)) = (outcome.restart, crate::detach::root()) {
            // The answer comes after the restart.
            let plan = Plan {
                id: id.into(),
                tried: outcome.tried.clone(),
                stage: Stage::Wanted,
                root: root.into(),
                panes: 0,
                dir: None,
                window: std::process::id(),
                why: String::new(),
            };
            if plan.save(&self.home).is_ok() {
                self.restart = Some(plan);
                return;
            }
        }
        if let Some(mail) = &mut self.mail
            && let Err(why) = tools::helper_answers(mail, id, outcome)
        {
            self.say_trouble(format!("The helper's answer to {id} couldn't be written: {why}"));
        }
        if let Some(out) = &outcome.out {
            let _ = std::fs::remove_dir_all(out);
        }
    }

    fn helped_without(&mut self, id: &str, outcome: &Outcome) {
        if let Some(mail) = &mut self.mail {
            let _ = tools::helper_answers(mail, id, outcome);
        }
    }

    fn allowed_changed(&mut self) {
        self.save();
        self.say_can();
        self.next_look = Instant::now();
    }

    fn say_can(&mut self) {
        if self.takes_jobs() {
            let (tests, folders) = (&self.settings.helper.tests, &self.settings.helper.folders);
            let can = Message::Can { tests: tests.iter().map(|t| t.name.clone()).collect(), folders: folders.keys().cloned().collect() };
            self.send(&can);
        }
    }

    /// The conversation lies here, or would: not on the PC that calls the other one.
    fn keeps_talk(&self) -> bool {
        self.settings.other.as_ref().is_none_or(|o| o.address.is_none())
    }

    fn tick(&mut self) {
        if self.line.is_some() && self.last_sent.elapsed() > SIGN {
            self.send(&Message::Here);
        }
        let now = Instant::now();
        if now < self.next_look {
            return;
        }
        self.next_look = now + LOOK;
        if self.lock.is_none() {
            self.take_lock();
            if self.lock.is_none() {
                return;
            }
        }
        let shown = {
            let mut gate = lock(&self.gate);
            let shown = gate.code().is_some();
            if !shown && gate.code.take().is_some_and(|c| c.tries > 0) {
                drop(gate);
                self.say_trouble("The code has run out. Show a new one");
            }
            shown
        };
        let listens = self.settings.on && self.settings.other.as_ref().is_some_and(|o| o.address.is_none());
        if !(shown || listens) {
            self.door = None;
        } else if self.door.is_none() {
            self.open_door();
        }
        let calls = self.settings.other.as_ref().filter(|o| self.settings.on && o.address.is_some());
        if let Some(other) = calls.filter(|_| self.line.is_none() && !self.calling && now >= self.next_call) {
            self.calling = true;
            let (other, place, events) = (other.clone(), self.place, self.events.clone());
            std::thread::spawn(move || {
                let _ = events.send(match call(&other, place) {
                    Ok((wire, reader)) => Event::Line(wire, reader),
                    Err(why) => Event::Missed(why),
                });
            });
        }
        if let Some(lines) = self.files.as_mut().and_then(talk::Files::news) {
            self.new_talk(lines);
        }
        self.look_after_notes();
        self.offered = if self.takes_jobs() { self.settings.helper.offered() } else { Vec::new() };
        self.help();
        let free = self.line.is_some() && self.sending.is_none();
        if let Some(parcel) = self.mail.as_mut().and_then(|m| m.next(free)) {
            let offer = Message::Offer { what: parcel.what, id: parcel.id.clone(), json: parcel.json.clone() };
            self.sending = Some(Sending { parcel, stage: Leg::Offered, since: now });
            self.send(&offer);
        }
        if self.sending.as_ref().is_some_and(|s| s.since.elapsed() > PATIENCE) {
            self.lost("the other side didn't answer");
        }
    }

    fn open_door(&mut self) -> bool {
        let opened = self.place.own().and_then(|ip| {
            let address = SocketAddr::from((ip, self.settings.port));
            Door::open(address, self.place, self.gate.clone(), self.events.clone())
                .map_err(|e| format!("Port {} on this PC can't be used: {e}", self.settings.port))
        });
        match opened {
            Ok(door) => self.door = Some(door),
            Err(why) => self.say_trouble(why),
        }
        self.door.is_some()
    }

    // ---- Orders and news -------------------------------------------------------------------

    fn handle(&mut self, event: Event) {
        if self.lock.is_none() {
            // Not this window's business; but a screen's bytes have to be counted off, and agents want an answer.
            match event {
                Event::Screen(s, _) => {
                    self.shared.waiting.fetch_sub(s.text.len(), Ordering::Relaxed);
                }
                Event::Tool { reply, .. } => {
                    let _ = reply.send(Err(OTHER_WINDOW.into()));
                }
                _ => {}
            }
            return;
        }
        match event {
            Event::On(on) => {
                self.log.add(if on { "switched on" } else { "switched off" });
                if !on {
                    self.bye("the link was switched off there");
                }
                self.settings.on = on;
                self.trouble = None;
                self.save();
                self.set_up();
                if !on {
                    self.hang_up();
                    lock(&self.gate).code = None;
                }
                (self.next_look, self.next_call) = (Instant::now(), Instant::now());
            }
            Event::Name(name) if self.settings.other.is_none() && is_name(&name) => {
                self.settings.name = name;
                self.save();
                self.set_up();
            }
            Event::Name(_) => {}
            Event::ShowCode => self.show_code(),
            Event::EnterCode(line) => {
                self.trouble = None;
                if self.settings.name.is_empty() {
                    return self.say_trouble("Give this PC a name first");
                }
                if self.settings.other.is_some() {
                    return self.say_trouble("Forget the other PC first");
                }
                self.pairing = true;
                let (port, place, name) = (self.settings.port, self.place, self.settings.name.clone());
                let events = self.events.clone();
                std::thread::spawn(move || {
                    if let Err(why) = pair(&line, port, place, &name, &events) {
                        let _ = events.send(Event::PairingFailed(why));
                    }
                });
            }
            Event::Cancel => {
                lock(&self.gate).code = None;
                self.pairing = false;
                self.trouble = None;
                self.next_look = Instant::now();
            }
            Event::Forget => {
                self.log.add("the other PC was forgotten");
                self.bye("this PC was forgotten there");
                self.settings.other = None;
                // Whoever is paired next begins with nothing that runs by itself.
                (self.settings.helper.tests_by_itself, self.settings.helper.updates_by_itself) = (false, false);
                if let Some((_, stop)) = &self.helping {
                    stop.store(true, Ordering::Relaxed);
                }
                self.trouble = None;
                self.save();
                self.hang_up();
                self.set_up();
                self.next_look = Instant::now();
            }
            Event::Say(text) => self.say(&text),
            Event::Seen => {
                let mut board = self.shared.board();
                board.unseen = 0;
                let last = board.talk.iter().rfind(|l| !l.person).map(|l| l.id.clone());
                drop(board);
                if self.settings.talk_seen != last {
                    self.settings.talk_seen = last;
                    self.save();
                }
            }
            Event::Folder(folder) => {
                self.settings.talk_folder = folder;
                self.save();
                self.set_up();
                self.next_look = Instant::now();
            }
            Event::Notes(notes) => {
                self.settings.notes = notes;
                self.save();
                self.set_up_notes();
                self.next_look = Instant::now();
            }
            Event::Panes => {
                let panes = self.shared.board().mine.clone();
                self.send(&Message::Panes { panes });
            }
            Event::Watch => {
                let panes = self.shared.board().watch.clone();
                self.send(&Message::Watch { panes });
            }
            Event::Screen(screen, round) => {
                self.shared.waiting.fetch_sub(screen.text.len(), Ordering::Relaxed);
                // Asked again, as in the meantime it may have been closed, hidden or begun anew.
                let board = self.shared.board();
                let wanted = board.watched.contains(&(screen.pane, round)) && board.mine.iter().any(|c| c.id == screen.pane);
                drop(board);
                if wanted && screen.text.len() <= wire::MAX_MESSAGE / 2 {
                    self.send(&Message::Screen(screen));
                }
            }
            Event::AddFolder(path) => {
                if let Err(why) = self.settings.helper.add_folder(path) {
                    self.say_trouble(why);
                }
                self.allowed_changed();
            }
            Event::RemoveFolder(name) => {
                self.settings.helper.folders.remove(&name);
                self.settings.helper.tests.retain(|t| t.folder != name);
                self.allowed_changed();
            }
            // Only in the form in which it was shown: the file may have changed since.
            Event::Allow(test) => {
                if self.settings.helper.offered().contains(&test) {
                    self.settings.helper.tests.retain(|t| t.name != test.name);
                    self.settings.helper.tests.push(test);
                    self.allowed_changed();
                } else {
                    self.say_trouble("This test has just changed. Look at it again");
                }
            }
            Event::ForgetTest(name) => {
                self.settings.helper.tests.retain(|t| t.name != name);
                self.allowed_changed();
            }
            Event::TestsByThemselves(on) => {
                self.settings.helper.tests_by_itself = on;
                self.allowed_changed();
            }
            Event::UpdatesByThemselves(on) => {
                self.settings.helper.updates_by_itself = on;
                self.allowed_changed();
            }
            Event::Answer(id, yes) => {
                if let Some(at) = self.wishes.iter().position(|w| w.0 == id) {
                    if yes {
                        self.wishes[at].2 = true;
                        if let Wish::Test(name) = &self.wishes[at].1 {
                            for folder in self.settings.helper.changed_for(name) {
                                self.settings.helper.changed.remove(&folder);
                            }
                            self.save();
                        }
                    } else {
                        self.wishes.remove(at);
                        let mut o = Outcome::new("declined", "The user of this PC said no");
                        o.not_tried = "All of it".into();
                        self.helped_without(&id, &o);
                    }
                }
                self.next_look = Instant::now();
            }
            Event::RestartNow { panes, dir } => {
                let Some(plan) = self.restart.clone().filter(|p| p.stage == Stage::Wanted) else { return };
                let plan = Plan { panes, dir, ..plan };
                match plan.clone().begin(&self.home) {
                    Ok(()) => {
                        self.log.add("restarts for an update");
                        self.bye("Agent Deck restarts there for an update");
                        self.restart = Some(Plan { stage: Stage::Starting, ..plan });
                        self.shared.board().leave = true;
                        self.shared.ctx.request_repaint();
                    }
                    Err(e) => self.end_restart("failed", |_| format!("The restart couldn't be begun: {e}")),
                }
            }
            Event::Unanswered(id, why) => {
                if self.mail.as_ref().and_then(|m| m.job(&id)).is_some_and(|j| j.theirs && j.state == "taken") {
                    let mut o = Outcome::new("unclear", why);
                    o.not_tried = "It isn't known what of it was done".into();
                    self.helped_without(&id, &o);
                }
            }
            Event::Restarted { back } => {
                if self.restart.as_ref().is_some_and(|p| matches!(p.stage, Stage::Starting | Stage::Opened)) {
                    let done = self.restart.clone().map(|p| Plan { stage: Stage::Done, ..p });
                    self.end_restart("passed", |p| format!("Restarted: {back} of {} panes are back, and the two are connected again.", p.panes));
                    // For the guard, which takes it away.
                    if let Some(done) = done {
                        let _ = done.save(&self.home);
                    }
                }
            }
            Event::StopHelper if self.restart.as_ref().is_some_and(|p| p.stage == Stage::Wanted) => {
                self.end_restart("passed", |_| "The new version is there, but this PC's user doesn't want the restart now.".into());
            }
            Event::StopHelper => {
                if let Some((_, stop)) = &self.helping {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            Event::Helped(id, outcome) => {
                self.helped(&id, &outcome);
                self.next_look = Instant::now();
            }
            Event::Tool { by, tool, args, reply } => {
                let _ = reply.send(tools::call(self.mail.as_mut(), &self.can, &tool, &args, &by));
                self.next_look = Instant::now();
            }
            Event::WrongTry => {
                let mut gate = lock(&self.gate);
                let why = match gate.code().map(|c| c.tries) {
                    Some(left) => format!("Somebody typed a wrong code. {left} more {}", if left == 1 { "try" } else { "tries" }),
                    None => {
                        gate.code = None;
                        "Three wrong codes: this one is void now. Show a new one".into()
                    }
                };
                drop(gate);
                self.say_trouble(why);
            }
            Event::Trouble(why) => self.say_trouble(why),
            Event::PairingFailed(why) => {
                if self.pairing {
                    self.pairing = false;
                    self.say_trouble(why);
                }
            }
            Event::Paired(paired) => {
                // Cancelled in the meantime: then the key is thrown away.
                if paired.address.is_some() && !std::mem::take(&mut self.pairing) {
                    return;
                }
                self.hang_up();
                self.log.add(&format!("paired with {}", paired.name));
                self.settings.other = Some(paired);
                self.settings.on = true;
                self.trouble = None;
                self.save();
                self.set_up();
                (self.next_look, self.next_call) = (Instant::now(), Instant::now());
            }
            Event::Line(wire, reader) => {
                self.calling = false;
                if self.settings.on && self.settings.other.is_some() {
                    self.line_up(wire, reader);
                }
            }
            Event::Missed(why) => {
                self.calling = false;
                self.misses = (self.misses + 1).min(4);
                self.next_call = Instant::now() + LOOK * (1 << self.misses);
                if self.settings.on && self.settings.other.is_some() {
                    self.say_trouble(why);
                }
            }
            Event::Heard(number, heard) if number == self.number && self.line.is_some() => {
                if heard.is_ok() {
                    self.silence = self.silence.max(self.last_heard.elapsed());
                    self.last_heard = Instant::now();
                }
                match heard {
                    Ok(Frame::Message(message)) => self.hear(message),
                    Ok(Frame::Data(bytes)) => {
                        self.heard.fetch_sub(bytes.len(), Ordering::Relaxed);
                        self.data(&bytes);
                    }
                    Err(why) => self.lost(&why),
                }
            }
            Event::Heard(_, Ok(Frame::Data(bytes))) => {
                self.heard.fetch_sub(bytes.len(), Ordering::Relaxed);
            }
            Event::Heard(..) | Event::Quit => {}
        }
    }

    fn show_code(&mut self) {
        self.trouble = None;
        if self.settings.name.is_empty() {
            return self.say_trouble("Give this PC a name first");
        }
        if self.settings.other.is_some() {
            return self.say_trouble("Forget the other PC first");
        }
        if self.door.is_none() && !self.open_door() {
            return;
        }
        let Ok(ip) = self.place.own() else { return };
        let mut code = String::new();
        while code.len() < 10 {
            // Bytes that would make some letters likelier are thrown away.
            let [b] = random::<1>();
            if b < 230 {
                code.push(LETTERS[usize::from(b % 23)].into());
            }
        }
        let salt = random();
        let port = if self.settings.port == super::settings::PORT { String::new() } else { format!(":{}", self.settings.port) };
        let line = format!("{ip}{port} {}-{}", &code[..5], &code[5..]);
        let secret = wire::stretch(&code, &salt);
        lock(&self.gate).code = Some(Code { line, salt, secret, until: Instant::now() + CODE_LIVES, tries: TRIES });
    }

    // ---- The conversation ------------------------------------------------------------------

    fn say(&mut self, text: &str) {
        if self.keeps_talk() && self.files.is_none() {
            return self.say_trouble("Choose the folder of the conversation first");
        }
        for text in talk::pieces(text) {
            let id = format!("said-{}", hex(&random::<8>()));
            let line = Spoken { id, from: self.settings.name.clone(), text, time: now(), person: true };
            if let Some(files) = &self.files {
                if let Err(why) = files.add(&line) {
                    self.say_trouble(why);
                }
                self.next_look = Instant::now();
            } else {
                let message = Message::Say { id: line.id.clone(), text: line.text.clone() };
                self.shared.board().unsent.push(line);
                self.keep_unsent();
                self.send(&message);
            }
        }
    }

    /// What is typed while the line is down goes later, also after a restart.
    fn keep_unsent(&self) {
        let unsent = self.shared.board().unsent.clone();
        if let Ok(text) = serde_json::to_string_pretty(&unsent) {
            let _ = write_whole(&self.home.join("mailbox/unsent.json"), &text);
        }
        self.shared.ctx.request_repaint();
    }

    /// The conversation as it is now. The other PC gets what is new to it.
    fn new_talk(&mut self, lines: Vec<Spoken>) {
        let mut board = self.shared.board();
        let first = board.talk.is_empty();
        let fresh: Vec<Spoken> = lines.iter().filter(|l| !board.talk.iter().any(|o| o.id == l.id)).cloned().collect();
        board.talk = lines;
        if first && self.settings.talk_seen.is_none() {
            // Shown for the first time: what was said before counts as known.
            self.settings.talk_seen = board.talk.iter().rfind(|l| !l.person).map(|l| l.id.clone());
        }
        let seen = board.talk.iter().rposition(|l| Some(&l.id) == self.settings.talk_seen.as_ref());
        board.unseen = board.talk.iter().skip(seen.map_or(0, |i| i + 1)).filter(|l| !l.person).count();
        drop(board);
        self.shared.ctx.request_repaint();
        if self.files.is_some() && !fresh.is_empty() {
            self.send(&Message::Talk { whole: first, lines: fresh });
        }
    }

    // ---- The line --------------------------------------------------------------------------

    fn send(&mut self, message: &Message) {
        let Some(line) = &mut self.line else { return };
        self.last_sent = Instant::now();
        if let Err(e) = line.send(message) {
            self.lost(&e.to_string());
        }
    }

    /// Hang up on purpose, and say why.
    fn bye(&mut self, why: &str) {
        if self.line.is_some() {
            self.goodbye = Some("hung up here".into());
            self.send(&Message::Bye { why: why.into() });
        }
    }

    fn line_up(&mut self, wire: Wire, mut reader: Reader) {
        self.hang_up();
        self.number += 1;
        self.line = Some(wire);
        self.misses = 0;
        self.trouble = None;
        self.broken = None;
        self.goodbye = None;
        let now = Instant::now();
        (self.since, self.last_heard, self.silence) = (now, now, Duration::ZERO);
        let who = self.settings.other.as_ref().map(|o| (o.name.clone(), o.address.is_some())).unwrap_or_default();
        self.log.add(&format!("connected with {}{}", who.0, if who.1 { ", which was called" } else { ", which called" }));
        let (number, events, heard) = (self.number, self.events.clone(), self.heard.clone());
        std::thread::spawn(move || {
            if reader.limit(Some(SILENT)).is_err() {
                return;
            }
            loop {
                let frame = reader.hear().map_err(|e| match e.kind() {
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "nothing was heard for a while".into(),
                    io::ErrorKind::UnexpectedEof => "the other side hung up".into(),
                    _ => e.to_string(),
                });
                if let Ok(Frame::Data(bytes)) = &frame {
                    heard.fetch_add(bytes.len(), Ordering::Relaxed);
                    // The disk is slower than the line: wait for it, not in memory.
                    while heard.load(Ordering::Relaxed) > 16 << 20 {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                let end = frame.is_err();
                if events.send(Event::Heard(number, frame)).is_err() || end {
                    return;
                }
            }
        });
        let (mine, watch, talk, unsent) = {
            let board = self.shared.board();
            (board.mine.clone(), board.watch.clone(), board.talk.clone(), board.unsent.clone())
        };
        self.send(&Message::Hello { name: self.settings.name.clone() });
        self.say_can();
        self.send(&Message::Panes { panes: mine });
        self.send(&Message::Watch { panes: watch });
        if self.files.is_some() {
            self.send(&Message::Talk { whole: true, lines: talk });
        } else {
            for line in unsent {
                self.send(&Message::Say { id: line.id, text: line.text });
            }
        }
        self.next_look = Instant::now();
    }

    fn hang_up(&mut self) {
        self.line = None;
        self.sending = None;
        self.notes.stop();
        self.can = Value::Null;
        if let Some(arriving) = self.arriving.take() {
            arriving.give_up();
        }
        let mut board = self.shared.board();
        board.theirs.clear();
        board.watched.clear();
        board.screens.clear();
        drop(board);
        self.shared.ctx.request_repaint();
    }

    fn lost(&mut self, why: &str) {
        let stood = self.since.elapsed().as_secs();
        self.log.add(&format!(
            "line lost after {}:{:02}:{:02}: {}. Last heard {:.1} s before, longest silence {:.1} s",
            stood / 3600,
            stood / 60 % 60,
            stood % 60,
            self.goodbye.as_deref().unwrap_or(why),
            self.last_heard.elapsed().as_secs_f32(),
            self.silence.as_secs_f32(),
        ));
        self.hang_up();
        // Said goodbye: nothing is wrong, and it won't be back in a moment.
        if self.goodbye.take().is_some() {
            self.next_call = Instant::now() + LOOK;
            return;
        }
        self.broken = Some(Instant::now());
        self.next_call = Instant::now() + LOOK;
        self.trouble = Some(format!("The line was cut: {why}"));
    }

    fn hear(&mut self, message: Message) {
        match message {
            Message::Offer { what, id, json } => self.offered(what, id, json),
            Message::Want { what, id } => {
                if let Some(sending) = self.sending_is(what, &id) {
                    sending.since = Instant::now();
                    if matches!(sending.stage, Leg::Offered) {
                        self.next_file(0);
                    }
                }
            }
            Message::Have { what, id } | Message::Got { what, id } => {
                if self.sending_is(what, &id).is_some() && let (Some(s), Some(mail)) = (self.sending.take(), &mut self.mail) {
                    mail.delivered(&s.parcel);
                    self.next_look = Instant::now();
                }
            }
            Message::Refused { what, id, why } => {
                if self.sending_is(what, &id).is_some() && let (Some(s), Some(mail)) = (self.sending.take(), &mut self.mail) {
                    mail.refused(what, &s.parcel.id, &plain(&why, 300, false));
                    self.next_look = Instant::now();
                }
            }
            Message::Talk { whole, lines } if !self.keeps_talk() => {
                let mut all = if whole { Vec::new() } else { self.shared.board().talk.clone() };
                all.extend(lines.into_iter().map(|l| Spoken {
                    id: plain(&l.id, 60, false),
                    from: plain(&l.from, 40, false),
                    text: plain(&l.text, 4000, true),
                    time: plain(&l.time, 32, false),
                    person: l.person,
                }));
                let extra = all.len().saturating_sub(300);
                all.drain(..extra);
                self.new_talk(all);
            }
            Message::Say { id, text } => {
                let from = self.settings.other.as_ref().map(|o| o.name.clone()).unwrap_or_default();
                let fits = talk::is_id(&id) && !text.trim().is_empty() && text.len() <= talk::LONGEST;
                let rested = u32::try_from(self.words.1.elapsed().as_secs() / 2).unwrap_or(WORDS);
                if rested > 0 {
                    self.words = ((self.words.0 + rested.min(WORDS)).min(WORDS), Instant::now());
                }
                let enough = self.words.0 == 0;
                self.words.0 = self.words.0.saturating_sub(1);
                let why = match &self.files {
                    _ if enough => Some("too many lines at once".into()),
                    None => Some("there is no conversation on the other PC yet".into()),
                    Some(_) if !fits => Some("the line has the wrong form".into()),
                    // Who said it is what the key says, and when is this PC's clock.
                    Some(files) => {
                        let text = plain(&text, talk::LONGEST, true);
                        files.add(&Spoken { id: id.clone(), from, text, time: now(), person: true }).err()
                    }
                };
                self.send(&Message::Said { id, why });
                self.next_look = Instant::now();
            }
            Message::Said { id, why } => {
                self.shared.board().unsent.retain(|l| l.id != id);
                self.keep_unsent();
                if let Some(why) = why {
                    self.say_trouble(format!("What you said wasn't taken: {}", plain(&why, 200, false)));
                }
            }
            Message::Bye { why } => self.goodbye = Some(plain(&why, 100, false)),
            Message::Can { tests, folders } if !self.takes_jobs() => {
                let names = |list: Vec<String>| list.iter().take(50).map(|n| plain(n, 60, false)).collect::<Vec<_>>();
                self.can = serde_json::json!({"tests": names(tests), "folders": names(folders)});
            }
            Message::Panes { mut panes } => {
                panes.truncate(200);
                for p in &mut panes {
                    (p.name, p.title, p.status) = (plain(&p.name, 60, false), plain(&p.title, 200, false), plain(&p.status, 12, false));
                    p.color = p.color.take().map(|c| plain(&c, 12, false));
                }
                let mut board = self.shared.board();
                // Shown again, and still open here: ask for its screen anew.
                let back = panes.iter().any(|p| board.watch.contains(&p.id) && !board.theirs.iter().any(|t| t.id == p.id));
                let watch = board.watch.clone();
                // Hidden over there: what is still on its way from it isn't shown any more.
                board.screens.retain(|s| panes.iter().any(|p| p.id == s.pane));
                board.theirs = panes;
                drop(board);
                if back {
                    self.send(&Message::Watch { panes: watch });
                }
                self.shared.ctx.request_repaint();
            }
            Message::Watch { panes } => {
                let mut board = self.shared.board();
                let mut watched = Vec::new();
                for card in &board.mine {
                    if panes.contains(&card.id) {
                        let round = board.watched.iter().find(|(id, _)| *id == card.id).map(|(_, round)| *round);
                        watched.push((card.id, round.unwrap_or_else(|| {
                            self.round += 1;
                            self.round
                        })));
                    }
                }
                board.watched = watched;
                drop(board);
                self.shared.ctx.request_repaint();
            }
            Message::Screen(screen) => self.screen(screen),
            Message::Notes { mut files } => {
                files.truncate(2 * 2000 + 20);
                self.notes.theirs = files;
                self.notes.wanted = None;
                self.ask_for_notes();
            }
            Message::Fetch { file } => {
                if self.notes.asks.len() < 50 {
                    self.notes.asks.push_back(file);
                }
                self.serve_notes();
            }
            Message::Bring { file } => {
                let wanted = self.notes.asked.as_ref().is_some_and(|(asked, _)| *asked == file);
                self.notes.coming = Some(Coming::new(file, wanted));
                self.note_is_here();
            }
            Message::Gone { file } => {
                if self.notes.asked.take_if(|(asked, _)| *asked == file).is_some() {
                    self.ask_for_notes();
                }
            }
            Message::Can { .. } | Message::Talk { .. } | Message::Hello { .. } | Message::Here | Message::Key { .. } | Message::Kept { .. } | Message::Unknown => {}
        }
    }

    fn screen(&mut self, screen: Screen) {
        let mut board = self.shared.board();
        let sane = (2..=1000).contains(&screen.cols) && (1..=1000).contains(&screen.rows);
        if !sane || !board.watch.contains(&screen.pane) || !board.theirs.iter().any(|p| p.id == screen.pane) {
            return;
        }
        let full = board.screens.iter().map(|s| s.text.len()).sum::<usize>() > SCREENS;
        if full {
            board.screens.clear();
        } else {
            board.screens.push_back(screen);
        }
        let watch = board.watch.clone();
        drop(board);
        self.shared.ctx.request_repaint();
        if full {
            // This window doesn't keep up. Begin again with whole screens.
            self.send(&Message::Watch { panes: Vec::new() });
            self.send(&Message::Watch { panes: watch });
        }
    }

    // ---- Jobs and results ------------------------------------------------------------------

    fn sending_is(&mut self, what: What, id: &str) -> Option<&mut Sending> {
        self.sending.as_mut().filter(|s| s.parcel.what == what && s.parcel.id == id)
    }

    fn offered(&mut self, what: What, id: String, json: String) {
        if let Some(old) = self.arriving.take() {
            old.give_up();
        }
        let Some(mail) = &self.mail else { return };
        let answer = match mail.offered(what, &id, json) {
            Answer::Have => Message::Have { what, id },
            Answer::Refuse(why) => Message::Refused { what, id, why },
            Answer::Take(parcel) => match Arriving::begin(parcel, &mail.inbox()) {
                Ok(arriving) => {
                    let whole = arriving.whole();
                    self.arriving = Some(arriving);
                    if whole {
                        return self.arrived();
                    }
                    Message::Want { what, id }
                }
                Err(e) => Message::Refused { what, id, why: e.to_string() },
            },
        };
        self.send(&answer);
    }

    /// A piece of a file. Pieces of something that was refused halfway come to nothing.
    fn data(&mut self, bytes: &[u8]) {
        if let Some(coming) = &mut self.notes.coming {
            if !coming.take(bytes) {
                return self.lost("more came than was said");
            }
            return self.note_is_here();
        }
        let Some(arriving) = &mut self.arriving else { return };
        match arriving.take(bytes) {
            Ok(()) if arriving.whole() => self.arrived(),
            Ok(()) => {}
            Err(e) => self.refuse_arriving(&e.to_string()),
        }
    }

    fn refuse_arriving(&mut self, why: &str) {
        if let Some(arriving) = self.arriving.take() {
            let (what, id) = (arriving.parcel.what, arriving.parcel.id.clone());
            arriving.give_up();
            self.send(&Message::Refused { what, id, why: why.into() });
        }
    }

    fn arrived(&mut self) {
        let (Some(arriving), Some(mail)) = (self.arriving.take(), &mut self.mail) else { return };
        let (what, id) = (arriving.parcel.what, arriving.parcel.id.clone());
        let answer = match arriving.finish() {
            Ok(parcel) => {
                mail.arrived(&parcel);
                if let Ok(Some(wish)) = Wish::read(&parcel.value["helper"]) {
                    self.wishes.push((id.clone(), wish, false));
                }
                Message::Got { what, id }
            }
            Err(e) => Message::Refused { what, id, why: format!("it couldn't be stored: {e}") },
        };
        self.send(&answer);
    }

    /// Go on with the file at `index`, or with the next one that isn't empty.
    fn next_file(&mut self, mut index: usize) {
        let (Some(sending), Some(mail)) = (&mut self.sending, &self.mail) else { return };
        while sending.parcel.items.get(index).is_some_and(|i| i.size == 0) {
            index += 1;
        }
        sending.stage = match sending.parcel.items.get(index) {
            None => Leg::Sent,
            Some(item) => match File::open(mail.file(&sending.parcel, &item.path)) {
                Ok(file) => Leg::Streaming { index, file, left: item.size },
                Err(e) => {
                    let why = format!("{}: {e}", item.path);
                    return self.lost(&why);
                }
            },
        };
    }

    /// Send the next piece, if something is on its way.
    fn stream(&mut self) {
        if let (Some(line), Some((bytes, at))) = (&mut self.line, &mut self.notes.going) {
            let end = bytes.len().min(*at + CHUNK);
            let result = line.data(&bytes[*at..end]);
            *at = end;
            let done = end == bytes.len();
            self.last_sent = Instant::now();
            if done {
                self.notes.going = None;
            }
            match result {
                Err(e) => self.lost(&e.to_string()),
                Ok(()) if done => self.serve_notes(),
                Ok(()) => {}
            }
            return;
        }
        let (Some(line), Some(sending)) = (&mut self.line, &mut self.sending) else { return };
        let Leg::Streaming { index, file, left } = &mut sending.stage else { return };
        let mut piece = vec![0; CHUNK.min(usize::try_from(*left).unwrap_or(CHUNK))];
        let result = file.read_exact(&mut piece).and_then(|()| line.data(&piece));
        *left -= piece.len() as u64;
        let (index, done) = (*index, *left == 0);
        sending.since = Instant::now();
        self.last_sent = sending.since;
        match result {
            Err(e) => self.lost(&e.to_string()),
            Ok(()) if done => self.next_file(index + 1),
            Ok(()) => {}
        }
    }
}

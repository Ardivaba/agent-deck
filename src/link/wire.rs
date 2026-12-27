//! The line between two PCs: a greeting with the version, a Noise handshake, and sealed frames.
//!
//! `Noise_NNpsk0` proves with its first message that the other side knows the shared secret. For
//! pairing the secret comes from a short code, afterwards it is a random key. Every frame is sealed with
//! a counter that only grows, so a changed, repeated, missing or swapped frame ends the line.

use super::notes::Entry;
use crate::theme::Kind;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use snow::{Builder, HandshakeState, StatelessTransportState};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::Duration;

pub const VERSION: u8 = 1;
const MAGIC: &[u8; 6] = b"ADLINK";
const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
const TAG: usize = 16;
/// Bytes of a file in one frame.
pub const CHUNK: usize = 60_000;
/// The longest message: a whole screen.
pub const MAX_MESSAGE: usize = 1 << 20;
const HANDSHAKE: Duration = Duration::from_secs(8);
const WRITE: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Pair,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    Job,
    Result,
}

/// A line of the conversation, as it is shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spoken {
    pub id: String,
    pub from: String,
    pub text: String,
    pub time: String,
    /// Said by one of the two people, not by the agent.
    #[serde(default)]
    pub person: bool,
}

/// A pane as the other PC may know it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: u64,
    pub kind: Kind,
    pub name: String,
    pub color: Option<String>,
    /// working, turn, idle, exited
    pub status: String,
    pub title: String,
}

/// What has changed on a pane's screen, as terminal text. The first after a new round is the whole screen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    pub pane: u64,
    pub cols: u16,
    pub rows: u16,
    pub text: String,
}

/// Characters that steer a terminal or turn the direction of writing. What comes from the other PC is read
/// in terminals here, too, so none of them gets through, except in a `Screen`.
pub fn steers(c: char) -> bool {
    c.is_control() && c != '\n' || matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Letters nobody sees: two names could look alike with them.
pub fn unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{200b}'..='\u{200d}' | '\u{2060}'..='\u{2064}' | '\u{feff}' | '\u{115f}' | '\u{1160}' | '\u{3164}')
}

/// Plain words of at most `most` letters, in one line or several. One line is a name or a title, and holds
/// nothing that can't be seen; several lines are what somebody says, where such letters join pictures.
pub fn plain(text: &str, most: usize, lines: bool) -> String {
    let text = text.replace("\r\n", "\n").replace('\t', " ");
    text.chars().filter(|c| !steers(*c) && (lines || !unseen(*c))).map(|c| if c == '\n' && !lines { ' ' } else { c }).take(most).collect()
}

/// All there is. Nothing here can start a program, change a setting or type into a pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Message {
    /// Pairing only: the long key, and what its maker is called.
    Key { key: String, name: String },
    /// Pairing only: the key is stored, and what this side is called.
    Kept { name: String },
    Hello { name: String },
    Here,
    /// This side hangs up on purpose, and why.
    Bye { why: String },
    /// A job or a result waits. `json` is its whole description, with the list of files.
    Offer { what: What, id: String, json: String },
    /// Answers to an offer: send its files; it came before; it was refused; it has arrived whole.
    Want { what: What, id: String },
    Have { what: What, id: String },
    Refused { what: What, id: String, why: String },
    Got { what: What, id: String },
    /// The conversation: all of it, or what is new.
    Talk { whole: bool, lines: Vec<Spoken> },
    Say { id: String, text: String },
    Said { id: String, why: Option<String> },
    /// What the helper on this side can do: names only.
    Can { tests: Vec<String>, folders: Vec<String> },
    /// The panes this side shows; empty if it shows none.
    Panes { panes: Vec<Card> },
    /// The panes of the other side that are open here. Only their screens are sent.
    Watch { panes: Vec<u64> },
    Screen(Screen),
    /// The notes and tasks this side has. Then: one of them is asked for; it follows, in as many bytes; it has changed.
    Notes { files: Vec<Entry> },
    Fetch { file: Entry },
    Bring { file: Entry },
    Gone { file: Entry },
    #[serde(other)]
    Unknown,
}

pub enum Frame {
    Message(Message),
    Data(Vec<u8>),
}

fn bad(why: impl Into<String>) -> io::Error {
    io::Error::other(why.into())
}

/// The sending half. The reading half is `Reader`; both know when the line has ended.
pub struct Wire {
    stream: TcpStream,
    seal: Arc<StatelessTransportState>,
    sent: u64,
}

pub struct Reader {
    stream: TcpStream,
    seal: Arc<StatelessTransportState>,
    read: u64,
}

/// The first bytes, not secret: who speaks which version, and what for. Pairing adds a salt.
fn greeting(purpose: Purpose, salt: &[u8; 16]) -> [u8; 24] {
    let mut g = [0; 24];
    g[..6].copy_from_slice(MAGIC);
    g[6] = VERSION;
    g[7] = if purpose == Purpose::Pair { b'P' } else { b'L' };
    g[8..].copy_from_slice(salt);
    g
}

fn read_greeting(stream: &mut TcpStream) -> io::Result<(Purpose, [u8; 24])> {
    let mut g = [0; 24];
    stream.read_exact(&mut g)?;
    if &g[..6] != MAGIC {
        return Err(bad("this is not an Agent Deck"));
    }
    if g[6] != VERSION {
        return Err(bad(format!("the other Agent Deck speaks version {} of the link, this one {VERSION}", g[6])));
    }
    match g[7] {
        b'P' => Ok((Purpose::Pair, g)),
        b'L' => Ok((Purpose::Line, g)),
        _ => Err(bad("an unknown greeting")),
    }
}

fn prepare(stream: &TcpStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    // Small, so that files on their way don't hold up screens and words for seconds.
    socket2::SockRef::from(stream).set_send_buffer_size(128 << 10)?;
    stream.set_read_timeout(Some(HANDSHAKE))?;
    stream.set_write_timeout(Some(WRITE))
}

/// The secret a pairing code stands for. Slow on purpose: a code is short.
pub fn stretch(code: &str, salt: &[u8]) -> [u8; 32] {
    let rounds = if cfg!(test) { 1000 } else { 100_000 };
    pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(code.as_bytes(), salt, rounds)
}

fn noise(prologue: &[u8], secret: &[u8; 32], initiator: bool) -> Result<HandshakeState, snow::Error> {
    let builder = Builder::new(PATTERN.parse()?).prologue(prologue)?.psk(0, secret)?;
    if initiator { builder.build_initiator() } else { builder.build_responder() }
}

fn send_raw(stream: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(bytes.len() + 2);
    frame.extend(u16::try_from(bytes.len()).map_err(|_| bad("a frame is too long"))?.to_be_bytes());
    frame.extend(bytes);
    stream.write_all(&frame)
}

fn read_raw(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0; 2];
    stream.read_exact(&mut len)?;
    let mut frame = vec![0; u16::from_be_bytes(len).into()];
    stream.read_exact(&mut frame)?;
    Ok(frame)
}

fn halves(stream: TcpStream, state: HandshakeState) -> io::Result<(Wire, Reader)> {
    let seal = Arc::new(state.into_stateless_transport_mode().map_err(io::Error::other)?);
    stream.set_read_timeout(None)?;
    let reader = Reader { stream: stream.try_clone()?, seal: seal.clone(), read: 0 };
    Ok((Wire { stream, seal, sent: 0 }, reader))
}

/// The calling side. `secret` gets the salt the other side chose.
pub fn call(
    mut stream: TcpStream,
    purpose: Purpose,
    secret: impl FnOnce(&[u8]) -> [u8; 32],
) -> io::Result<(Wire, Reader)> {
    prepare(&stream)?;
    let mine = greeting(purpose, &[0; 16]);
    stream.write_all(&mine)?;
    let (answered, theirs) = read_greeting(&mut stream)?;
    if answered != purpose {
        return Err(bad("the other Agent Deck shows no code at the moment"));
    }
    let mut state = noise(&[mine, theirs].concat(), &secret(&theirs[8..]), true).map_err(io::Error::other)?;
    let mut buffer = [0; 256];
    let n = state.write_message(&[], &mut buffer).map_err(io::Error::other)?;
    send_raw(&mut stream, &buffer[..n])?;
    let answer = read_raw(&mut stream).map_err(|_| match purpose {
        Purpose::Pair => bad("the code isn't right"),
        Purpose::Line => bad("the other PC doesn't know this one any more: pair them again"),
    })?;
    state.read_message(&answer, &mut buffer).map_err(|_| bad("the other side doesn't know the key"))?;
    halves(stream, state)
}

/// The answering side. `secret` gets what the caller wants and the salt sent to it; None turns it away.
/// `proven` hears whether the caller knew the secret; the secret of a code is used up by that.
pub fn answer(
    mut stream: TcpStream,
    salt: [u8; 16],
    pairing: bool,
    secret: impl FnOnce(Purpose) -> Option<[u8; 32]>,
) -> io::Result<(Purpose, Wire, Reader)> {
    prepare(&stream)?;
    let theirs = read_greeting(&mut stream);
    // Answered in any case, so that the other side can say which version it met.
    let purpose = theirs.as_ref().map_or(Purpose::Line, |t| t.0);
    let shown = if purpose == Purpose::Pair && !pairing { Purpose::Line } else { purpose };
    let mine = greeting(shown, &salt);
    stream.write_all(&mine)?;
    let (_, theirs) = theirs?;
    if shown != purpose {
        return Err(bad("somebody wanted to pair, but no code is shown"));
    }
    let first = read_raw(&mut stream)?;
    // Only now, so that a caller who says nothing doesn't use up one of the tries.
    let secret = secret(purpose).ok_or_else(|| bad("turned away"))?;
    let mut state = noise(&[theirs, mine].concat(), &secret, false).map_err(io::Error::other)?;
    let mut buffer = [0; 256];
    state.read_message(&first, &mut buffer).map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
    let n = state.write_message(&[], &mut buffer).map_err(io::Error::other)?;
    send_raw(&mut stream, &buffer[..n])?;
    let (wire, reader) = halves(stream, state)?;
    Ok((purpose, wire, reader))
}

const MORE: u8 = 1;
const LAST: u8 = 2;
const DATA: u8 = 3;

impl Wire {
    fn seal(&mut self, kind: u8, bytes: &[u8]) -> io::Result<()> {
        let mut plain = Vec::with_capacity(bytes.len() + 1);
        plain.push(kind);
        plain.extend(bytes);
        let mut sealed = vec![0; plain.len() + TAG];
        let n = self.seal.write_message(self.sent, &plain, &mut sealed).map_err(io::Error::other)?;
        self.sent += 1;
        send_raw(&mut self.stream, &sealed[..n])
    }

    pub fn send(&mut self, message: &Message) -> io::Result<()> {
        let text = serde_json::to_vec(message)?;
        let mut parts = text.chunks(CHUNK).peekable();
        while let Some(part) = parts.next() {
            self.seal(if parts.peek().is_some() { MORE } else { LAST }, part)?;
        }
        Ok(())
    }

    pub fn data(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.seal(DATA, bytes)
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl Reader {
    pub fn limit(&self, wait: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(wait)
    }

    pub fn hear(&mut self) -> io::Result<Frame> {
        let mut text = Vec::new();
        loop {
            let sealed = read_raw(&mut self.stream)?;
            let mut plain = vec![0; sealed.len()];
            let n = self.seal.read_message(self.read, &sealed, &mut plain).map_err(|_| bad("a broken frame"))?;
            self.read += 1;
            let (kind, body) = plain[..n].split_first().ok_or_else(|| bad("an empty frame"))?;
            match *kind {
                DATA if text.is_empty() => return Ok(Frame::Data(body.to_vec())),
                MORE | LAST if text.len() + body.len() <= MAX_MESSAGE => {
                    text.extend(body);
                    if *kind == LAST {
                        return Ok(Frame::Message(serde_json::from_slice(&text)?));
                    }
                }
                _ => return Err(bad("a frame that doesn't belong here")),
            }
        }
    }
}

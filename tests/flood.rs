//! A program that writes a lot at once must get all of it onto its terminal, without anybody typing or clicking there.
//!
//! What happened (27 December 2026): agents stood still for hours, using no time at all, and went on the moment somebody
//! clicked into their pane. alacritty_terminal reads at most 64 KB before it lets go of the terminal. When more than that
//! lay ready, it had not found its pipe empty, so nothing would ever wake it again (Windows only). The program behind it
//! then hung in writing to its screen, until a click wrote something to it. See src/flowing.rs.
//!
//! `cargo test --test flood -- --nocapture` says how each round went; FLOOD_ROUNDS sets how many, FLOOD_BARE=1 takes the
//! console as alacritty_terminal has it: then it stands still in about every third round.
#![cfg(windows)]

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, Notify, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, Msg, Notifier};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::tty::{self, Options, Shell};

use agent_deck::flowing::Flowing;

const COLS: usize = 160;
const ROWS: usize = 50;

#[derive(Clone, Default)]
struct Ears {
    wakes: Arc<AtomicUsize>,
    ended: Arc<AtomicBool>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl EventListener for Ears {
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup => {
                self.wakes.fetch_add(1, Ordering::SeqCst);
            }
            Event::ChildExit(_) | Event::Exit => self.ended.store(true, Ordering::SeqCst),
            // (what the console asks its terminal at the start has to be answered, as the app does)
            Event::PtyWrite(text) => self.asked.lock().unwrap().push(text),
            _ => {}
        }
    }
}

struct Size;
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        ROWS
    }
    fn screen_lines(&self) -> usize {
        ROWS
    }
    fn columns(&self) -> usize {
        COLS
    }
}

/// The program behind the terminal: this very test, started once more. Each cell has a colour of its own, so that a
/// screen is many bytes; it writes as an agent does that draws its whole conversation anew.
#[test]
fn writes_much() {
    if std::env::var_os("FLOOD_CHILD").is_none() {
        return;
    }
    let mut out = Vec::with_capacity(6 << 20);
    for line in 0..1500u32 {
        for cell in 0..150u32 {
            let c = (line * 7 + cell * 13) % 200 + 20;
            write!(out, "\x1b[38;5;{c}m\x1b[48;5;{}m{}", 255 - c, (b'a' + (cell % 26) as u8) as char).unwrap();
        }
        out.extend_from_slice(b"\x1b[0m\r\n");
    }
    out.extend_from_slice(b"\r\nALL-OF-IT-IS-HERE\r\n");
    let mut screen = std::io::stdout().lock();
    screen.write_all(&out).unwrap();
    screen.flush().unwrap();
}

/// How long the program took to get rid of it all; None: it stood still.
fn round(hold: bool) -> (Option<Duration>, bool) {
    let ears = Ears::default();
    let term = Arc::new(FairMutex::new(Term::new(Config::default(), &Size, ears.clone())));
    let me = std::env::current_exe().unwrap();
    let options = Options {
        shell: Some(Shell::new(
            me.to_string_lossy().into_owned(),
            ["writes_much", "--exact", "--nocapture"].map(String::from).to_vec(),
        )),
        env: HashMap::from([("FLOOD_CHILD".to_owned(), "1".to_owned())]),
        ..Default::default()
    };
    let size = WindowSize { num_lines: ROWS as u16, num_cols: COLS as u16, cell_width: 8, cell_height: 16 };
    let pty = tty::new(&options, size, 0).unwrap();
    // (two kinds of the same loop: its type has the console's in it)
    let (notifier, end): (_, Box<dyn FnOnce()>) = if std::env::var_os("FLOOD_BARE").is_some() {
        let events = EventLoop::new(term.clone(), ears.clone(), pty, false, false).unwrap();
        let to = Notifier(events.channel());
        let thread = events.spawn();
        (to, Box::new(move || drop(thread.join())))
    } else {
        let events = EventLoop::new(term.clone(), ears.clone(), Flowing::new(pty), false, false).unwrap();
        let to = Notifier(events.channel());
        let thread = events.spawn();
        (to, Box::new(move || drop(thread.join())))
    };

    let begun = Instant::now();
    let mut last = (0, Instant::now());
    let mut result = None;
    let mut woke = false;
    while begun.elapsed() < Duration::from_secs(40) {
        for text in ears.asked.lock().unwrap().drain(..) {
            notifier.notify(text.into_bytes());
        }
        if ears.ended.load(Ordering::SeqCst) {
            result = Some(begun.elapsed());
            break;
        }
        if hold {
            // (somebody draws the terminal)
            let kept = term.lock();
            std::thread::sleep(Duration::from_millis(12));
            drop(kept);
        }
        std::thread::sleep(Duration::from_millis(4));
        let wakes = ears.wakes.load(Ordering::SeqCst);
        if wakes != last.0 {
            last = (wakes, Instant::now());
        } else if wakes > 0 && last.1.elapsed() > Duration::from_secs(4) {
            // Four seconds of nothing. Does it go on by a click, which writes to it? (That is how one knew it.)
            notifier.notify(b"\x1b[I".to_vec());
            let click = Instant::now();
            while click.elapsed() < Duration::from_secs(3) && !woke {
                std::thread::sleep(Duration::from_millis(20));
                woke = ears.wakes.load(Ordering::SeqCst) != wakes || ears.ended.load(Ordering::SeqCst);
            }
            break;
        }
    }
    let _ = notifier.0.send(Msg::Shutdown);
    end();
    (result, woke)
}

#[test]
fn a_flood_gets_through_without_a_click() {
    if std::env::var_os("FLOOD_CHILD").is_some() {
        return;
    }
    let rounds: usize = std::env::var("FLOOD_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(12);
    let (mut stood, mut clicked, mut slowest) = (0, 0, Duration::ZERO);
    for n in 0..rounds {
        let (took, woke) = round(n % 3 != 2);
        match took {
            Some(t) => slowest = slowest.max(t),
            None => {
                stood += 1;
                clicked += usize::from(woke);
            }
        }
        println!("round {n}: {}", took.map_or(format!("STOOD STILL, a click moved it: {woke}"), |t| format!("{t:.1?}")));
    }
    assert_eq!(stood, 0, "stood still in {stood} of {rounds} rounds; in {clicked} of them a click moved it (slowest of the others {slowest:.1?})");
}

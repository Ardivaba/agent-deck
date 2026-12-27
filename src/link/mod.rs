//! The link with one other PC: pairing, jobs and results, the conversation, and each other's screens.
//!
//! One thread, the keeper, holds the line and the files. The window calls the functions of `Link`, which
//! never wait: they read what the keeper has written down, or leave it an order.
//!
//! What a message can do is all in `wire::Message`. Nothing that arrives is run, typed into a pane or
//! taken as a setting: words are shown, jobs and results become files, screens are pictures.

pub mod helper;
mod keeper;
pub(crate) mod log;
pub mod mailbox;
pub mod notes;
pub mod parcel;
pub mod settings;
mod talk;
pub mod tools;
#[cfg(test)]
mod tests;
pub mod wire;

pub use helper::{Helper, Test};
pub use mailbox::Job;
pub use notes::Allowed as Notes;
pub use wire::{Card, Screen, Spoken};

use eframe::egui;
use serde_json::Value;
use keeper::{Event, Keeper, Place};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Not paired, or switched off.
    #[default]
    Off,
    /// `code` is the whole line to type on the other PC: address and code.
    Showing { code: String, until: Instant, tries: u8 },
    /// A code was typed here, and the other PC is being asked.
    Calling,
    Waiting { name: String },
    Connected { name: String },
}

/// What the keeper has written down for the window.
#[derive(Default)]
struct Board {
    on: bool,
    paired: bool,
    name: String,
    state: State,
    trouble: Option<String>,
    talk: Vec<Spoken>,
    unsent: Vec<Spoken>,
    unseen: usize,
    folder: Option<PathBuf>,
    jobs: Vec<Job>,
    helper: Helper,
    holds: bool,
    restart: bool,
    leave: bool,
    broken: Option<Instant>,
    notes: Notes,
    /// Files of the other PC's notes and tasks that are still to come.
    coming: usize,
    /// What this PC shows, and which of it the other one has open, each with its round.
    mine: Vec<Card>,
    watched: Vec<(u64, u32)>,
    /// What the other PC shows, and which of it is open here.
    theirs: Vec<Card>,
    watch: Vec<u64>,
    screens: VecDeque<Screen>,
}

struct Shared {
    board: Mutex<Board>,
    /// Bytes of screens that wait to be sent.
    waiting: AtomicUsize,
    ctx: egui::Context,
}

impl Shared {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Link {
    shared: Arc<Shared>,
    orders: Sender<Event>,
    /// Ends when the keeper has.
    ended: Receiver<()>,
}

impl Link {
    pub fn start(ctx: egui::Context) -> Self {
        Self::start_at(ctx, settings::home(), std::env::var_os("AGENT_DECK_LINK_LOOPBACK").is_some())
    }

    /// With files of its own in `home`. `loopback`: within this PC only, to try the link; otherwise only
    /// between Tailscale addresses.
    pub fn start_at(ctx: egui::Context, home: PathBuf, loopback: bool) -> Self {
        let shared = Arc::new(Shared { board: Mutex::default(), waiting: AtomicUsize::new(0), ctx });
        let (orders, events) = channel();
        let keeper = Keeper::new(home, Place { loopback }, shared.clone(), orders.clone());
        let (alive, ended) = channel();
        std::thread::spawn(move || {
            keeper.run(events);
            drop(alive);
        });
        Self { shared, orders, ended }
    }

    fn order(&self, event: Event) {
        let _ = self.orders.send(event);
    }

    pub fn state(&self) -> State {
        self.shared.board().state.clone()
    }

    /// The newest thing that went wrong, in words for the user.
    pub fn trouble(&self) -> Option<String> {
        self.shared.board().trouble.clone()
    }

    pub fn on(&self) -> bool {
        self.shared.board().on
    }

    pub fn set_on(&self, on: bool) {
        self.order(Event::On(on));
    }

    /// Two PCs know each other, whether or not the link is on.
    pub fn paired(&self) -> bool {
        self.shared.board().paired
    }

    /// What this PC is called; empty until the user has said it.
    pub fn name(&self) -> String {
        self.shared.board().name.clone()
    }

    pub fn set_name(&self, name: &str) -> Result<(), String> {
        let name = name.trim().to_ascii_lowercase();
        if !parcel::is_name(&name) {
            return Err("2 to 16 letters from a to z".into());
        }
        let mut board = self.shared.board();
        if board.paired && board.name != name {
            return Err("The other PC knows this one by its name. Forget it first".into());
        }
        board.name.clone_from(&name);
        drop(board);
        self.order(Event::Name(name));
        Ok(())
    }

    /// Listen, and show a code for the other PC. The PC that does this gives out the jobs.
    pub fn show_code(&self) {
        self.order(Event::ShowCode);
    }

    /// Call the PC that shows this line. The PC that does this takes the jobs.
    pub fn enter_code(&self, line: &str) {
        self.order(Event::EnterCode(line.into()));
    }

    pub fn cancel(&self) {
        self.order(Event::Cancel);
    }

    pub fn forget(&self) {
        self.order(Event::Forget);
    }

    pub fn talk(&self) -> Vec<Spoken> {
        self.shared.board().talk.clone()
    }

    /// Typed here, and not yet where the conversation is kept.
    pub fn unsent(&self) -> Vec<Spoken> {
        self.shared.board().unsent.clone()
    }

    pub fn say(&self, text: &str) {
        self.order(Event::Say(text.into()));
    }

    /// Lines of the agent since the conversation was last on this screen.
    pub fn unseen(&self) -> usize {
        self.shared.board().unseen
    }

    pub fn seen(&self) {
        if self.unseen() > 0 {
            self.order(Event::Seen);
        }
    }

    pub fn talk_folder(&self) -> Option<PathBuf> {
        self.shared.board().folder.clone()
    }

    pub fn set_talk_folder(&self, folder: Option<PathBuf>) {
        self.order(Event::Folder(folder));
    }

    /// The folder with a game's notes and tasks, and what of it goes to the other PC. Only the window sets it.
    pub fn notes(&self) -> Notes {
        self.shared.board().notes.clone()
    }

    pub fn set_notes(&self, notes: Notes) {
        self.order(Event::Notes(notes));
    }

    /// How many of the other PC's files are still to come.
    pub fn notes_to_come(&self) -> usize {
        self.shared.board().coming
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.shared.board().jobs.clone()
    }

    // ---- The helper, on the PC that takes jobs. Only the window calls these; no tool and no message does. ----

    pub fn helper(&self) -> Helper {
        self.shared.board().helper.clone()
    }

    pub fn add_folder(&self, path: PathBuf) {
        self.order(Event::AddFolder(path));
    }

    pub fn remove_folder(&self, name: &str) {
        self.order(Event::RemoveFolder(name.into()));
    }

    /// Put a test on the fixed list, just as `Helper::offered` showed it.
    pub fn allow_test(&self, test: &Test) {
        self.order(Event::Allow(test.clone()));
    }

    pub fn forget_test(&self, name: &str) {
        self.order(Event::ForgetTest(name.into()));
    }

    pub fn set_tests_by_itself(&self, on: bool) {
        self.order(Event::TestsByThemselves(on));
    }

    pub fn set_updates_by_itself(&self, on: bool) {
        self.order(Event::UpdatesByThemselves(on));
    }

    /// Agent Deck has got a new version and wants to start again; in words for the user. `stop` puts it off.
    pub fn restart(&self) -> Option<String> {
        let wanted = self.shared.board().restart;
        wanted.then(|| "Agent Deck has a new version. It starts again by itself as soon as nobody works here".into())
    }

    /// Nobody works here: start again, with this many panes to be opened. Then the window has to close (`leave`).
    pub fn restart_now(&self, panes: usize, dir: Option<PathBuf>) {
        self.order(Event::RestartNow { panes, dir });
    }

    pub fn leave(&self) -> bool {
        self.shared.board().leave
    }

    /// After such a start: so many panes are back, and the line stands.
    pub fn restarted(&self, back: usize) {
        self.order(Event::Restarted { back });
    }

    /// How long ago the line broke, while it is being called again.
    pub fn broken(&self) -> Option<Duration> {
        self.shared.board().broken.map(|t| t.elapsed())
    }

    /// This window has the link of this PC; another one may be open beside it.
    pub fn holds(&self) -> bool {
        self.shared.board().holds
    }

    /// This PC takes jobs, and this window has the link.
    pub fn here(&self) -> bool {
        self.shared.board().helper.here
    }

    /// An agent took this job and won't answer it any more. Nothing happens if it has.
    pub fn unanswered(&self, id: &str, why: &'static str) {
        self.order(Event::Unanswered(id.into(), why));
    }

    /// Yes or no to something in `Helper::asks`.
    pub fn answer(&self, id: &str, yes: bool) {
        self.order(Event::Answer(id.into(), yes));
    }

    pub fn stop(&self) {
        self.order(Event::StopHelper);
    }

    /// Run one of the agents' tools (`tools::NAMES`) for the pane called `by`, and send what came of it.
    pub fn tool(&self, by: &str, tool: &str, args: Value, reply: SyncSender<Result<Value, String>>) {
        self.order(Event::Tool { by: by.into(), tool: tool.into(), args, reply });
    }

    /// The panes the other PC may see. What isn't in this list isn't known there, not even by name.
    pub fn set_panes(&self, panes: Vec<Card>) {
        let mut board = self.shared.board();
        if board.mine != panes {
            board.watched.retain(|(id, _)| panes.iter().any(|c| c.id == *id));
            board.mine = panes;
            drop(board);
            self.order(Event::Panes);
        }
    }

    pub fn theirs(&self) -> Vec<Card> {
        self.shared.board().theirs.clone()
    }

    /// The other PC's panes that are open here.
    pub fn watch(&self, panes: Vec<u64>) {
        let mut board = self.shared.board();
        if board.watch != panes {
            board.screens.retain(|s| panes.contains(&s.pane));
            board.watch = panes;
            drop(board);
            self.order(Event::Watch);
        }
    }

    /// My panes that are open on the other PC. A new round wants the whole screen.
    pub fn watched(&self) -> Vec<(u64, u32)> {
        self.shared.board().watched.clone()
    }

    /// False while the line is busy: a screen made later holds the same changes and more.
    pub fn room(&self) -> bool {
        self.shared.waiting.load(Ordering::Relaxed) < 48_000
    }

    pub fn send_screen(&self, screen: Screen) {
        let board = self.shared.board();
        let round = board.watched.iter().find(|(id, _)| *id == screen.pane).map(|(_, round)| *round);
        if let Some(round) = round.filter(|_| board.mine.iter().any(|c| c.id == screen.pane)) {
            self.shared.waiting.fetch_add(screen.text.len(), Ordering::Relaxed);
            drop(board);
            self.order(Event::Screen(screen, round));
        }
    }

    pub fn next_screen(&self) -> Option<Screen> {
        self.shared.board().screens.pop_front()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.order(Event::Quit);
        // It says goodbye to the other side; the program may end right after this.
        let _ = self.ended.recv_timeout(Duration::from_millis(700));
    }
}

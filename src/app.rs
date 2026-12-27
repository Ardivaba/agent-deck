//! The window: toolbar, sidebar, tiled panes, and the actions agents can call.

use crate::control::{Call, INSTRUCTIONS, Reply, SESSION_REPORT, Server};
use crate::fonts::Fonts;
use crate::ghost::{Ghost, Stop, Target};
use crate::link::{self, Card, State};
use crate::layout::{Dir, Handle, Node, PRESETS, PaneId, Side, neighbor};
use crate::resume::{self, Start};
use crate::session::{self, Session, SessionEvent, Status};
use crate::mirror::Seen;
use crate::together::{self, Together, called};
use crate::theme::{Config, Kind, PANE_COLORS, PaneSpec, Palette, Scheme, Workspace, hex, mix, parse_color};
use crate::view;
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Popup,
    PopupCloseBehavior, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

const HEADER: f32 = 28.0;

// Nerd Font (Material Design / Codicons) glyphs.
const I_CLAUDE: &str = "✳";
const I_CODEX: &str = "\u{f06a9}";
const I_SHELL: &str = "\u{ea85}";
const I_FOLDER: &str = "\u{f07c}";
const I_CLOSE: &str = "\u{ea76}";
const I_MAX: &str = "\u{eb4c}";
const I_RESTORE: &str = "\u{eb4d}";
const I_MAGIC: &str = "\u{f0674}";
const I_SETTINGS: &str = "\u{f0493}";
const I_SIDEBAR: &str = "\u{ebf3}";
const I_ADD: &str = "\u{ea60}";
const I_GRID: &str = "\u{f0570}";
const I_COLUMNS: &str = "\u{f056d}";
const I_ROWS: &str = "\u{f0572}";
const I_MAIN: &str = "\u{f056e}";
const I_EYE: &str = "\u{f0208}";
const I_LOCK: &str = "\u{f033e}";

/// Panes of the other PC get numbers of their own here, far above ours.
const GUEST: PaneId = 1 << 40;
/// Nobody has touched the window and no agent has worked for so long: then it may be restarted for an update.
const CALM: Duration = Duration::from_secs(20);
/// The other PC gets a pane's changes at most this often.
const EVERY: Duration = Duration::from_millis(100);

fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => I_CLAUDE,
        Kind::Codex => I_CODEX,
        Kind::Shell => I_SHELL,
    }
}

mod helpers;

struct Pane {
    spec: PaneSpec,
    session: Result<Session, String>,
    started: SystemTime,
    close_armed: Option<Instant>,
    /// Its agent was started with leave to do anything without asking.
    asks_nobody: bool,
    /// For a helper: since when it hasn't been working, and what that means.
    stands_since: Instant,
    stands: helpers::Stands,
}

impl Pane {
    fn status(&self) -> Status {
        match &self.session {
            Ok(session) if self.spec.helper.is_some() => self.stands.status(session.status()),
            Ok(session) => session.status(),
            Err(e) if helpers::waits(e) => Status::Idle,
            Err(_) => Status::Exited,
        }
    }

    fn title(&self) -> &str {
        self.session.as_ref().map_or("", Session::clean_title)
    }

    fn color(&self) -> Option<Color32> {
        self.spec.color.as_deref().and_then(parse_color)
    }
}

/// A pane of the other PC, open here to be looked at.
struct Guest {
    /// Its number over there.
    number: u64,
    card: Card,
    screen: Session,
    /// It is shown over there just now.
    here: bool,
}

/// Things to do once the panes are no longer borrowed by the drawing code.
enum Action {
    Open(Kind),
    OpenGuest(u64),
    Close(PaneId),
    Restart(PaneId),
    Focus(PaneId),
    Maximize(PaneId),
    Split(PaneId, Side),
    Paste(PaneId),
    Copy(String),
    Rename(PaneId, RenameIn),
    ToggleSidebar,
    Preset(&'static str),
    PickFolder,
    SetFolder(PathBuf),
    RestoreWorkspace,
    Ask(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameIn {
    Header,
    Sidebar,
}

/// A pane name being edited in place.
struct Rename {
    id: PaneId,
    place: RenameIn,
    text: String,
    started: bool,
}

struct Ask {
    text: String,
    running: Option<Receiver<Result<String, String>>>,
    answer: Option<Result<String, String>>,
}

pub struct App {
    config: Config,
    /// Folder given on the command line: used by this window without changing the default.
    start_dir: Option<PathBuf>,
    /// The last workspace is to be opened by itself, or was, and when.
    reopen: Option<Option<Instant>>,
    /// Since when nobody has worked in this window.
    calm_since: Instant,
    /// When somebody last typed in it, if anybody has.
    typed: Option<Instant>,
    next_restart_look: Instant,
    saved: Config,
    next_save: Instant,
    fonts: Fonts,
    server: Option<Server>,
    events: (Sender<SessionEvent>, Receiver<SessionEvent>),
    clipboard: Option<arboard::Clipboard>,
    panes: BTreeMap<PaneId, Pane>,
    layout: Option<Node>,
    focused: Option<PaneId>,
    maximized: Option<PaneId>,
    next_id: PaneId,
    generation: u64,
    rects: Vec<(PaneId, Rect)>,
    /// The divider being dragged, identified by its place in the tree.
    resizing: Option<(Vec<usize>, usize)>,
    dragging: Option<PaneId>,
    ask: Option<Ask>,
    renaming: Option<Rename>,
    ghost: Ghost,
    /// Where the toolbar's layout and appearance buttons are, for the AI pointer.
    button_spots: [Pos2; 2],
    appearance_open: bool,
    toast: Option<(String, Instant)>,
    folder_dialog: Option<Receiver<Option<PathBuf>>>,
    together: Together,
    question: Option<helpers::Question>,
    guests: BTreeMap<PaneId, Guest>,
    /// The other PC's panes as last heard, for the moment in which a broken line is called again.
    their_cards: Vec<Card>,
    /// There is another PC that knows this one.
    paired: bool,
    /// What the other PC has seen of each pane it looks at: the round, the screen, and when.
    seen: HashMap<PaneId, (u32, Seen, Instant)>,
    #[cfg(debug_assertions)]
    demo: Option<Demo>,
}

/// Only in test builds: show something made up, take a picture of the window, and leave.
#[cfg(debug_assertions)]
struct Demo {
    demo: crate::together::Demo,
    started: Instant,
    asked: bool,
}

impl App {
    /// `reopen`: a restart after an update, which goes on with the last workspace.
    pub fn new(cc: &eframe::CreationContext<'_>, dir: Option<PathBuf>, reopen: bool) -> Result<Self, String> {
        let (mut config, warning) = Config::load();
        let saved = config.clone();
        config.directory = config.directory.filter(|d| d.is_dir()).or_else(std::env::home_dir);
        let (server, server_warning) = match Server::start(cc.egui_ctx.clone()) {
            Ok(s) => (Some(s), None),
            Err(e) => (None, Some(format!("AI control is off: {e}"))),
        };
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        #[cfg(debug_assertions)]
        let (demo, together) = match crate::together::Demo::start(&cc.egui_ctx) {
            Some((demo, together)) => {
                config.talk = demo.what != "unpaired";
                (Some(Demo { demo, started: Instant::now(), asked: false }), together)
            }
            None => (None, Together::new(crate::link::Link::start(cc.egui_ctx.clone()))),
        };
        #[cfg(not(debug_assertions))]
        let together = Together::new(crate::link::Link::start(cc.egui_ctx.clone()));
        let mut fonts = Fonts::new();
        fonts.faces(config.font_family.as_deref());
        fonts.sync(&cc.egui_ctx);
        Ok(Self {
            config,
            start_dir: dir,
            reopen: reopen.then_some(None),
            calm_since: Instant::now(),
            typed: None,
            next_restart_look: Instant::now(),
            saved,
            next_save: Instant::now(),
            fonts,
            server,
            events: channel(),
            clipboard: arboard::Clipboard::new().ok(),
            panes: BTreeMap::new(),
            layout: None,
            focused: None,
            maximized: None,
            next_id: 1,
            generation: 0,
            rects: Vec::new(),
            resizing: None,
            dragging: None,
            ask: None,
            renaming: None,
            ghost: Ghost::default(),
            button_spots: [Pos2::ZERO; 2],
            appearance_open: false,
            toast: warning.or(server_warning).map(|w| (w, Instant::now())),
            folder_dialog: None,
            together,
            question: None,
            guests: BTreeMap::new(),
            their_cards: Vec::new(),
            paired: false,
            seen: HashMap::new(),
            #[cfg(debug_assertions)]
            demo,
        })
    }

    /// The window was opened anew around this app: the new one has none of the letters yet.
    pub fn moved(&mut self, ctx: &egui::Context) {
        self.fonts.anew(ctx);
        self.say("The graphics card was gone for a moment. The window was opened again");
    }

    fn directory(&self) -> PathBuf {
        self.start_dir.clone().or_else(|| self.config.directory.clone()).unwrap_or_default()
    }

    fn say(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), Instant::now()));
    }

    // ---- Panes -----------------------------------------------------------------------------

    fn spawn(&mut self, spec: &PaneSpec, start: &Start, ctx: &egui::Context) -> Result<Session, String> {
        self.generation += 1;
        let events = self.events.0.clone();
        Session::spawn(spec, &self.config, start, self.server.as_ref(), events, ctx.clone(), self.generation)
    }

    /// The least used pane color, so new panes are easy to tell apart.
    fn next_color(&self) -> String {
        const ORDER: [&str; 11] =
            ["orange", "blue", "green", "pink", "teal", "yellow", "purple", "coral", "cyan", "lime", "indigo"];
        let used = |name: &str| {
            let c = parse_color(name);
            self.panes.values().filter(|p| p.color() == c).count()
        };
        ORDER.iter().min_by_key(|n| used(n)).unwrap_or(&"blue").to_string()
    }

    fn open(&mut self, kind: Kind, cwd: PathBuf, place: Option<(PaneId, Side)>, ctx: &egui::Context) -> PaneId {
        let id = self.next_id;
        let count = self.panes.values().filter(|p| p.spec.kind == kind).count();
        let name = if count == 0 { kind.label().to_owned() } else { format!("{} {}", kind.label(), count + 1) };
        let spec = PaneSpec {
            id,
            kind,
            cwd,
            name,
            color: Some(self.next_color()),
            scheme: None,
            font_family: None,
            font_size: None,
            session: None,
            private: false,
            helper: None,
        };
        self.add(spec, &Start::Fresh, ctx);
        self.dock(id, place);
        id
    }

    /// Give a pane its place: where it was asked for, or beside the one in focus.
    fn dock(&mut self, id: PaneId, place: Option<(PaneId, Side)>) {
        let place = place.or_else(|| {
            let target = self.focused?;
            let rect = self.rects.iter().find(|(p, _)| *p == target).map(|(_, r)| *r);
            let wide = rect.is_none_or(|r| r.width() > r.height() * 1.3);
            Some((target, if wide { Side::Right } else { Side::Down }))
        });
        match &mut self.layout {
            Some(tree) => {
                if !place.is_some_and(|(target, side)| tree.insert(target, id, side)) {
                    *tree = Node::split(Dir::Row, [tree.clone(), Node::Leaf(id)]);
                }
            }
            none => *none = Some(Node::Leaf(id)),
        }
        self.maximized = None;
        self.focused = Some(id);
    }

    fn add(&mut self, spec: PaneSpec, start: &Start, ctx: &egui::Context) {
        self.next_id = self.next_id.max(spec.id + 1);
        let started = SystemTime::now();
        let session = self.spawn(&spec, start, ctx);
        let asks_nobody = session::asks_nobody(&spec, &self.config);
        self.panes.insert(spec.id, Pane { spec, session, started, close_armed: None, asks_nobody, stands_since: Instant::now(), stands: helpers::Stands::Still });
    }

    /// Start a pane again where its agent left off.
    fn reopen(&mut self, mut spec: PaneSpec, ctx: &egui::Context) {
        if spec.helper.is_some() && (!self.panes.contains_key(&spec.id) || !self.together.link().holds()) {
            // It starts as soon as this window has the link: a second window with the same panes mustn't do its job once more.
            return self.helper_waits(spec);
        }
        let start = self.helper_goes_on(&spec, self.continuation(&spec));
        spec.session = match &start {
            Start::Session(id) | Start::Say { session: id, .. } => Some(id.clone()),
            _ => None,
        };
        self.add(spec, &start, ctx);
    }

    fn continuation(&self, spec: &PaneSpec) -> Start {
        let known = spec.session.clone().filter(|id| resume::is_session_id(id));
        let mut others = self.panes.values().filter(|p| p.spec.id != spec.id && p.spec.kind == spec.kind);
        match spec.kind {
            Kind::Shell => Start::Fresh,
            Kind::Claude => {
                let projects = resume::claude_projects();
                match known {
                    Some(id) if resume::claude_has_session(&projects, &id) => Start::Session(id),
                    Some(_) => Start::Fresh,
                    // Saved without a session id: only one pane per folder can take "the latest".
                    None if others.any(|p| p.spec.cwd == spec.cwd) => Start::Fresh,
                    None if resume::claude_has_any(&projects, &spec.cwd) => Start::Latest,
                    None => Start::Fresh,
                }
            }
            Kind::Codex => {
                let taken: Vec<String> = others.filter_map(|p| p.spec.session.clone()).collect();
                known
                    .or_else(|| resume::codex_latest(&resume::codex_sessions(), &spec.cwd, None, &taken))
                    .map_or(Start::Fresh, Start::Session)
            }
        }
    }

    /// Codex has no way to report its conversation, so look for the file it creates on the first prompt.
    fn find_codex_sessions(&mut self) {
        let mut taken: Vec<String> = self.panes.values().filter_map(|p| p.spec.session.clone()).collect();
        for pane in self.panes.values_mut() {
            if pane.spec.kind == Kind::Codex && pane.spec.session.is_none() {
                let sessions = resume::codex_sessions();
                pane.spec.session = resume::codex_latest(&sessions, &pane.spec.cwd, Some(pane.started), &taken);
                taken.extend(pane.spec.session.clone());
            }
        }
    }

    fn close(&mut self, id: PaneId) {
        let order = self.layout.as_ref().map(Node::panes).unwrap_or_default();
        if let Some(job) = self.panes.remove(&id).and_then(|p| p.spec.helper?.job) {
            self.together.link().unanswered(&job, "The helper took it, and then its pane was closed");
        }
        self.guests.remove(&id);
        if let Some(server) = &self.server {
            server.forget(id);
        }
        self.layout = self.layout.take().and_then(|l| l.remove(id));
        if self.maximized == Some(id) {
            self.maximized = None;
        }
        if self.focused == Some(id) {
            let at = order.iter().position(|p| *p == id).unwrap_or(0);
            let left = self.layout.as_ref().map(Node::panes).unwrap_or_default();
            self.focused = left.get(at.saturating_sub(1)).copied();
        }
    }

    /// Close from the UI: a pane that is busy needs a second request, as closing kills its work.
    fn request_close(&mut self, id: PaneId) {
        if self.guests.contains_key(&id) {
            return self.close(id);
        }
        let Some(pane) = self.panes.get_mut(&id) else { return };
        let armed = pane.close_armed.is_some_and(|t| t.elapsed() < Duration::from_secs(3));
        if pane.status() == Status::Working && !armed {
            pane.close_armed = Some(Instant::now());
            let name = pane.spec.name.clone();
            self.say(format!("{name} is still working. Close again to end it."));
        } else {
            self.close(id);
        }
    }

    fn restore_workspace(&mut self, ctx: &egui::Context) {
        let Some(ws) = self.config.workspace.clone() else { return };
        let ids: Vec<PaneId> = ws.panes.iter().map(|p| p.id).collect();
        let tree = Node::from_json(&ws.layout, &ids).ok().or_else(|| Node::preset("grid", &ids));
        // Panes with a known conversation go first, so a guess never takes theirs.
        let (known, unknown): (Vec<_>, Vec<_>) = ws.panes.into_iter().partition(|p| p.session.is_some());
        for spec in known.into_iter().chain(unknown) {
            self.reopen(spec, ctx);
        }
        self.focused = ids.first().copied();
        self.layout = tree;
    }

    fn run(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Open(kind) => {
                self.open(kind, self.directory(), None, ctx);
            }
            Action::OpenGuest(number) => self.open_guest(number, ctx),
            Action::Close(id) => self.request_close(id),
            Action::Restart(id) => {
                if let Some(spec) = self.panes.get(&id).map(|p| p.spec.clone()) {
                    self.reopen(spec, ctx);
                }
            }
            Action::Focus(id) => {
                self.focused = Some(id);
                if self.maximized.is_some() {
                    self.maximized = Some(id);
                }
            }
            Action::Maximize(id) => {
                self.focused = Some(id);
                self.maximized = if self.maximized.is_none() { Some(id) } else { None };
            }
            Action::Split(id, side) => {
                if let Some((kind, cwd)) = self.panes.get(&id).map(|p| (p.spec.kind, p.spec.cwd.clone())) {
                    self.open(kind, cwd, Some((id, side)), ctx);
                }
            }
            Action::Paste(id) => {
                let text = self.clipboard.as_mut().and_then(|c| c.get_text().ok());
                if let (Some(text), Some(Ok(s))) = (text, self.panes.get_mut(&id).map(|p| p.session.as_mut())) {
                    s.paste(&text);
                }
            }
            Action::Copy(text) => self.copy(text),
            Action::Rename(id, place) => {
                if let Some(p) = self.panes.get(&id) {
                    let place = if self.config.sidebar { place } else { RenameIn::Header };
                    self.renaming = Some(Rename { id, place, text: p.spec.name.clone(), started: false });
                }
            }
            Action::ToggleSidebar => self.config.sidebar = !self.config.sidebar,
            Action::Preset(name) => {
                let panes = self.layout.as_ref().map(Node::panes).unwrap_or_default();
                self.layout = Node::preset(name, &panes);
                self.maximized = None;
            }
            Action::PickFolder if self.folder_dialog.is_none() => {
                let (tx, rx) = channel();
                let (dir, ctx) = (self.directory(), ctx.clone());
                // On its own thread, so the terminals stay live while the dialog is open.
                std::thread::spawn(move || {
                    let _ = tx.send(rfd::FileDialog::new().set_directory(dir).pick_folder());
                    ctx.request_repaint();
                });
                self.folder_dialog = Some(rx);
            }
            Action::PickFolder => {}
            Action::SetFolder(dir) => {
                let recent = &mut self.config.recent_directories;
                recent.retain(|d| *d != dir);
                recent.insert(0, dir.clone());
                recent.truncate(10);
                self.config.directory = Some(dir);
                self.start_dir = None;
            }
            Action::RestoreWorkspace => self.restore_workspace(ctx),
            Action::Ask(prompt) => self.start_ask(prompt, ctx),
        }
    }

    fn copy(&mut self, text: String) {
        if let Some(Err(e)) = self.clipboard.as_mut().map(|c| c.set_text(text)) {
            self.say(format!("Could not copy: {e}"));
        }
    }

    // ---- AI control ------------------------------------------------------------------------

    /// Run a headless Claude that can only use this window's own tools.
    fn start_ask(&mut self, prompt: String, ctx: &egui::Context) {
        let config = match self.server.as_ref().map(|s| s.claude_mcp_config(None)) {
            Some(Ok(path)) => path,
            Some(Err(e)) => return self.say(e.to_string()),
            None => return self.say("AI control is off"),
        };
        let command = format!(
            "{} -p --model sonnet --strict-mcp-config --mcp-config=\"{}\" --tools \"\" \
             --allowedTools=mcp__agent-deck --no-session-persistence --system-prompt \"{INSTRUCTIONS} \
             Do what the user asks right away without asking back, then reply with one short plain sentence.\"",
            self.config.claude_command,
            config.display(),
        );
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(run_headless(&command, &prompt));
            ctx.request_repaint();
        });
        if let Some(ask) = &mut self.ask {
            ask.running = Some(rx);
            ask.answer = None;
        }
    }

    /// Jobs are the link's business: its own thread answers, in the name of the pane that asks.
    fn job_tool(&self, call: Call) {
        let refuse = match call.pane.and_then(|id| self.panes.get(&id)) {
            None => "only an agent in a pane can do this",
            Some(p) if p.asks_nobody && call.tool != "job_list" => {
                "this pane's agent was started so that it never asks for permission. Jobs from another PC need one that asks"
            }
            Some(p) => {
                let name = p.spec.helper.as_ref().map_or_else(|| p.spec.name.clone(), |h| crate::helpers::name(h.number));
                return self.together.link().tool(&name, &call.tool, call.args, call.reply);
            }
        };
        let _ = call.reply.send(Err(refuse.into()));
    }

    fn resolve_pane(&self, value: &Value, caller: Option<PaneId>) -> Result<PaneId, String> {
        let id = match value {
            Value::Null => caller.ok_or("say which pane: give its id or name")?,
            Value::String(s) if s == "self" => caller.ok_or("\"self\" only works from inside a pane")?,
            Value::String(s) => {
                let mut hits = self.panes.values().filter(|p| p.spec.name.eq_ignore_ascii_case(s.trim()));
                match (hits.next(), hits.next()) {
                    (Some(p), None) => p.spec.id,
                    (Some(_), Some(_)) => return Err(format!("several panes are named '{s}'; use the id")),
                    _ => s.trim().parse().map_err(|_| format!("no pane is named '{s}'"))?,
                }
            }
            v => v.as_u64().ok_or("pane must be an id or a name")?,
        };
        if self.panes.contains_key(&id) { Ok(id) } else { Err(format!("there is no pane {id}")) }
    }

    /// A point on a pane as it is shown now: on its name, or in its middle.
    fn pane_spot(&self, id: PaneId, header: bool) -> Option<Pos2> {
        let rect = self.rects.iter().find(|(p, _)| *p == id)?.1;
        Some(if header { rect.min + vec2(46.0, HEADER / 2.0 + 4.0) } else { rect.center() })
    }

    /// Send the AI pointer to what a successful tool call changed.
    fn point_at(&mut self, call: &Call, result: &Value, closing: Option<Pos2>) {
        let pane = || self.resolve_pane(&call.args["pane"], call.pane).ok();
        let has = |k: &str| call.args.get(k).is_some();
        let (target, what) = match call.tool.as_str() {
            "set_pane" => {
                let what = match (has("name"), has("color"), has("scheme"), has("font_family") || has("font_size")) {
                    (true, false, false, false) => "renaming",
                    (false, true, false, false) => "coloring",
                    (false, false, true, false) => "changing colors",
                    (false, false, false, true) => "changing font",
                    _ => "styling",
                };
                (pane().map(Target::Header), what)
            }
            "set_layout" => (Some(Target::LayoutButton), "arranging panes"),
            "set_appearance" | "define_scheme" => (Some(Target::AppearanceButton), "changing the look"),
            "focus_pane" => (pane().map(Target::Body), "focusing"),
            "open_pane" => (result["pane"].as_u64().map(Target::Header), "opening a pane"),
            "close_pane" => (closing.map(Target::At), "closing a pane"),
            _ => return,
        };
        let caller = call.pane.and_then(|id| self.panes.get(&id));
        let name = caller.map_or("AI", |p| p.spec.name.as_str());
        let accent = self.config.palette(None).ansi[12];
        let color = caller.and_then(Pane::color).unwrap_or(accent);
        if let Some(target) = target {
            self.ghost.go(Stop { target, label: format!("{name}: {what}"), color });
        }
    }

    fn state(&self, caller: Option<PaneId>) -> Value {
        let panes: Vec<Value> = self
            .panes
            .values()
            .map(|p| {
                json!({
                    "id": p.spec.id,
                    "name": p.spec.name,
                    "title": p.title(),
                    "kind": p.spec.kind,
                    "directory": p.spec.cwd,
                    "status": p.status().label(),
                    "color": p.color().map(hex),
                    "scheme": p.spec.scheme,
                    "font_family": p.spec.font_family,
                    "font_size": p.spec.font_size,
                })
            })
            .collect();
        json!({
            "you_are_in_pane": caller,
            "panes": panes,
            "layout": self.own_layout().as_ref().map(Node::to_json),
            "focused": self.focused,
            "maximized": self.maximized,
            "appearance": {
                "scheme": self.config.scheme,
                "font_family": self.config.font_family.clone().unwrap_or_else(|| self.fonts.default_family()),
                "font_size": self.config.font_size,
                "border_width": self.config.border_width,
                "gap": self.config.gap,
                "sidebar": self.config.sidebar,
            },
            "available_schemes": self.config.schemes().iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
            "available_fonts": self.fonts.families,
        })
    }

    fn check_scheme(&self, v: &Value) -> Result<Option<String>, String> {
        optional_text(v, "scheme")?
            .map(|n| self.config.find_scheme(&n).map(|s| s.name).ok_or(format!("no color scheme named '{n}'")))
            .transpose()
    }

    fn check_font(&self, v: &Value) -> Result<Option<String>, String> {
        optional_text(v, "font_family")?
            .map(|n| self.fonts.find(&n).cloned().ok_or(format!("no monospace font named '{n}' is installed")))
            .transpose()
    }

    fn call_tool(&mut self, call: &Call, ctx: &egui::Context) -> Reply {
        let empty = Map::new();
        let args = match &call.args {
            Value::Object(m) => m,
            Value::Null => &empty,
            _ => return Err("arguments must be an object".into()),
        };
        let get = |k: &str| args.get(k).unwrap_or(&Value::Null);
        match call.tool.as_str() {
            "get_state" => return Ok(self.state(call.pane)),
            SESSION_REPORT => {
                let id = get("session").as_str().filter(|id| resume::is_session_id(id)).ok_or("bad session id")?;
                let pane = call.pane.and_then(|p| self.panes.get_mut(&p)).ok_or("no such pane")?;
                // A helper's conversation is the one it was started with; it can't name another as its own.
                if pane.spec.kind == Kind::Claude && !(pane.spec.helper.is_some() && pane.spec.session.is_some()) {
                    pane.spec.session = Some(id.to_owned());
                }
            }
            "set_pane" => {
                let id = self.resolve_pane(get("pane"), call.pane)?;
                // Validate everything on a copy first, so a bad field changes nothing.
                let mut spec = self.panes[&id].spec.clone();
                for (key, v) in args {
                    match key.as_str() {
                        "pane" => {}
                        "name" => {
                            spec.name = optional_text(v, "name")?
                                .map(|n| n.trim().chars().take(60).collect::<String>())
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| spec.kind.label().into());
                        }
                        "color" => {
                            spec.color = optional_text(v, "color")?
                                .map(|c| parse_color(&c).map(hex).ok_or(format!("'{c}' is not a color")))
                                .transpose()?;
                        }
                        "scheme" => spec.scheme = self.check_scheme(v)?,
                        "font_family" => spec.font_family = self.check_font(v)?,
                        "font_size" if v.is_null() => spec.font_size = None,
                        "font_size" => spec.font_size = Some(number(v, "font_size", 6.0, 48.0)?),
                        other => return Err(format!("unknown field '{other}'")),
                    }
                }
                if let Some(p) = self.panes.get_mut(&id) {
                    p.spec = spec;
                }
            }
            "set_layout" => {
                let current = self.own_layout().as_ref().map(Node::panes).unwrap_or_default();
                let tree = match (args.get("preset"), args.get("layout")) {
                    (Some(preset), None) => {
                        let mut order = Vec::new();
                        for v in get("order").as_array().into_iter().flatten() {
                            let id = self.resolve_pane(v, None)?;
                            if !order.contains(&id) {
                                order.push(id);
                            }
                        }
                        order.extend(current.iter().filter(|id| !order.contains(id)).copied().collect::<Vec<_>>());
                        Node::preset(preset.as_str().unwrap_or(""), &order)
                            .ok_or(format!("preset must be one of {PRESETS:?}, and a pane must be open"))?
                    }
                    (None, Some(tree)) => Node::from_json(tree, &current)?,
                    _ => return Err("give either preset or layout".into()),
                };
                self.layout = Some(tree);
                // Agents neither see nor move the other PC's panes: those go back to the right.
                let focused = self.focused;
                for id in self.guests.keys().copied().collect::<Vec<_>>() {
                    self.dock(id, None);
                }
                self.focused = focused;
                self.maximized = None;
            }
            "set_appearance" => {
                let mut c = self.config.clone();
                for (key, v) in args {
                    match key.as_str() {
                        "scheme" => c.scheme = self.check_scheme(v)?.ok_or("scheme must be a name")?,
                        "font_family" => c.font_family = self.check_font(v)?,
                        "font_size" => c.font_size = number(v, key, 6.0, 48.0)?,
                        "border_width" => c.border_width = number(v, key, 0.0, 8.0)?,
                        "gap" => c.gap = number(v, key, 0.0, 24.0)?,
                        "sidebar" => c.sidebar = v.as_bool().ok_or("sidebar must be true or false")?,
                        "clear_pane_overrides" => {}
                        other => return Err(format!("unknown field '{other}'")),
                    }
                }
                self.config = c;
                if get("clear_pane_overrides") == &json!(true) {
                    for p in self.panes.values_mut() {
                        (p.spec.scheme, p.spec.font_family, p.spec.font_size) = (None, None, None);
                    }
                }
            }
            "define_scheme" => {
                let text = |k: &str| get(k).as_str().map(str::to_owned);
                let need = |k: &str| text(k).ok_or(format!("{k} is required"));
                let scheme = Scheme {
                    name: need("name")?.trim().chars().take(60).collect(),
                    background: need("background")?,
                    foreground: need("foreground")?,
                    cursor: text("cursor").or_else(|| text("foreground")).unwrap_or_default(),
                    selection: text("selection").unwrap_or_else(|| "#44506a".into()),
                    ansi: serde_json::from_value(get("ansi").clone()).map_err(|e| format!("ansi: {e}"))?,
                };
                scheme.palette()?;
                if scheme.name.is_empty() {
                    return Err("name must not be empty".into());
                }
                self.config.custom_schemes.retain(|s| !s.name.eq_ignore_ascii_case(&scheme.name));
                self.config.custom_schemes.push(scheme);
            }
            "focus_pane" => {
                let id = self.resolve_pane(get("pane"), call.pane)?;
                self.focused = Some(id);
                match get("maximize").as_bool() {
                    Some(true) => self.maximized = Some(id),
                    Some(false) => self.maximized = None,
                    None => self.maximized = self.maximized.map(|_| id),
                }
            }
            "open_pane" => {
                let kind: Kind = serde_json::from_value(get("kind").clone())
                    .map_err(|_| "kind must be claude, codex or shell")?;
                let dir = optional_text(get("directory"), "directory")?.map_or_else(|| self.directory(), PathBuf::from);
                if !dir.is_absolute() || !dir.is_dir() {
                    return Err(format!("{} is not an existing absolute directory", dir.display()));
                }
                let color = optional_text(get("color"), "color")?
                    .map(|c| parse_color(&c).map(hex).ok_or(format!("'{c}' is not a color")))
                    .transpose()?;
                let name = optional_text(get("name"), "name")?;
                let side = match get("side").as_str() {
                    None => None,
                    Some("left") => Some(Side::Left),
                    Some("right") => Some(Side::Right),
                    Some("up") => Some(Side::Up),
                    Some("down") => Some(Side::Down),
                    Some(s) => return Err(format!("side '{s}' must be left, right, up or down")),
                };
                let beside = match get("beside") {
                    Value::Null => self.focused,
                    v => Some(self.resolve_pane(v, call.pane)?),
                };
                let place = match (beside, side, get("beside").is_null()) {
                    (_, None, true) => None,
                    (Some(b), side, _) => Some((b, side.unwrap_or(Side::Right))),
                    (None, ..) => None,
                };
                let id = self.open(kind, dir, place, ctx);
                if let Some(p) = self.panes.get_mut(&id) {
                    if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
                        p.spec.name = name.trim().chars().take(60).collect();
                    }
                    p.spec.color = color.or(p.spec.color.take());
                }
                return Ok(json!({"pane": id}));
            }
            "close_pane" => {
                let id = self.resolve_pane(get("pane"), call.pane)?;
                self.close(id);
            }
            other => return Err(format!("unknown tool '{other}'")),
        }
        Ok(json!("done"))
    }

    // ---- Drawing ---------------------------------------------------------------------------

    fn shortcuts(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        for (key, kind) in [(Key::N, Kind::Claude), (Key::X, Kind::Codex), (Key::T, Kind::Shell)] {
            if pressed(ctrl_shift, key) {
                actions.push(Action::Open(kind));
            }
        }
        if pressed(ctrl_shift, Key::P) {
            self.toggle_ask();
        }
        if pressed(ctrl_shift, Key::B) {
            actions.push(Action::ToggleSidebar);
        }
        if pressed(ctrl_shift, Key::G) {
            actions.push(Action::Preset("grid"));
        }
        if pressed(ctrl_shift, Key::E) && let Some(l) = &mut self.layout {
            l.equalize();
        }
        for (key, step) in [(Key::Plus, 1.0), (Key::Equals, 1.0), (Key::Minus, -1.0)] {
            if pressed(Modifiers::CTRL, key) || (key == Key::Plus && pressed(ctrl_shift, key)) {
                self.config.font_size = (self.config.font_size + step).clamp(6.0, 48.0);
            }
        }
        if pressed(Modifiers::CTRL, Key::Num0) {
            self.config.font_size = Config::default().font_size;
        }
        let Some(focused) = self.focused else { return };
        if pressed(ctrl_shift, Key::W) {
            actions.push(Action::Close(focused));
        }
        if pressed(ctrl_shift, Key::R) {
            actions.push(Action::Rename(focused, RenameIn::Header));
        }
        if pressed(ctrl_shift, Key::Enter) {
            actions.push(Action::Maximize(focused));
        }
        let arrows = [
            (Key::ArrowLeft, Side::Left),
            (Key::ArrowRight, Side::Right),
            (Key::ArrowUp, Side::Up),
            (Key::ArrowDown, Side::Down),
        ];
        for (key, side) in arrows {
            if pressed(ctrl_shift, key) && let Some(id) = neighbor(&self.rects, focused, side) {
                actions.push(Action::Focus(id));
            }
        }
        let order = self.layout.as_ref().map(Node::panes).unwrap_or_default();
        let at = order.iter().position(|p| *p == focused).unwrap_or(0);
        for (mods, step) in [(ctrl_shift, order.len().saturating_sub(1)), (Modifiers::CTRL, 1)] {
            if pressed(mods, Key::Tab) && !order.is_empty() {
                actions.push(Action::Focus(order[(at + step) % order.len()]));
            }
        }
    }

    fn toggle_ask(&mut self) {
        self.ask = match self.ask.take() {
            // Keep a running request alive; its answer arrives as a toast.
            Some(ask) if ask.running.is_some() => Some(ask),
            Some(_) => None,
            None => Some(Ask { text: String::new(), running: None, answer: None }),
        };
    }

    fn toolbar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            if icon_button(ui, I_SIDEBAR, "Show or hide the side panel (Ctrl+Shift+B)").clicked() {
                actions.push(Action::ToggleSidebar);
            }
            let new = icon_button(ui, I_ADD, "New pane");
            Popup::menu(&new).show(|ui| new_pane_menu(ui, actions));

            let dir = self.directory();
            let label = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into());
            let folder = ui
                .add(egui::Button::new(RichText::new(label).weak()).frame(false))
                .on_hover_text(format!("New panes open in\n{}", dir.display()))
                .on_hover_cursor(CursorIcon::PointingHand);
            Popup::menu(&folder).show(|ui| {
                ui.set_min_width(260.0);
                if ui.button(format!("{I_FOLDER}  Choose folder…")).clicked() {
                    actions.push(Action::PickFolder);
                }
                if !self.config.recent_directories.is_empty() {
                    ui.separator();
                }
                for d in &self.config.recent_directories {
                    if ui.button(d.display().to_string()).clicked() {
                        actions.push(Action::SetFolder(d.clone()));
                    }
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let look = icon_button(ui, I_SETTINGS, "Settings");
                if look.clicked() {
                    self.appearance_open = !self.appearance_open;
                }
                let layout = icon_button(ui, I_GRID, "Arrange panes");
                self.button_spots = [layout.rect.center(), look.rect.center()];
                Popup::menu(&layout).show(|ui| layout_menu(ui, actions));
                if icon_button(ui, I_MAGIC, "Ask AI to change the window (Ctrl+Shift+P)").clicked() {
                    self.toggle_ask();
                }
                ui.add_space(4.0);
                let palette = self.config.palette(None);
                self.together.sign(ui, &palette, &mut self.config.talk);
                self.helpers_sign(ui, &palette, actions);
                self.together.restart(ui, &palette);
            });
        });
    }

    /// Only in test builds: a picture of the window, once what is shown has settled.
    #[cfg(debug_assertions)]
    fn picture(&mut self, ctx: &egui::Context) {
        let Some(demo) = &mut self.demo else { return };
        demo.demo.step(&mut self.together);
        if demo.demo.what == "private" && demo.started.elapsed() > Duration::from_secs(5) && let Some(pane) = self.panes.values_mut().next() {
            pane.spec.private = true;
        }
        if matches!(demo.demo.what.as_str(), "panes" | "private") {
            if self.panes.is_empty() {
                for (name, color) in [("ui", "orange"), ("levels", "blue"), ("bank", "green")] {
                    let id = self.open(Kind::Shell, self.directory(), None, ctx);
                    if let Some(p) = self.panes.get_mut(&id) {
                        (p.spec.name, p.spec.color, p.spec.private) = (name.into(), Some(color.into()), name == "bank");
                    }
                }
                self.config.show_terminals = true;
            }
            if self.guests.is_empty() && self.together.link().theirs().len() == 3 && self.panes.values().next().is_some_and(|p| !p.spec.private) {
                self.open_guest(1, ctx);
            }
        }
        let Some(demo) = &mut self.demo else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let Some(path) = std::env::var_os("AGENT_DECK_PICTURE") else { return };
        if demo.started.elapsed() > Duration::from_secs(7) && !demo.asked {
            demo.asked = true;
            let ctx2 = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                let mut ppm = format!("P6 {} {} 255\n", image.width(), image.height()).into_bytes();
                ppm.extend(image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]));
                let _ = std::fs::write(path, ppm);
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
                ctx2.request_repaint();
            })));
        }
    }

    fn sidebar(&mut self, ui: &mut Ui, palette: &Palette, actions: &mut Vec<Action>) {
        let dim = mix(palette.fg, palette.bg, 0.45);
        // Registered first, so the entries on top of it win their own clicks.
        let background = ui.interact(ui.max_rect(), Id::unique("sidebar-background"), Sense::click());
        Popup::context_menu(&background).show(|ui| {
            new_pane_menu(ui, actions);
            ui.separator();
            ui.menu_button("Arrange", |ui| layout_menu(ui, actions));
            menu_item(ui, "Hide side panel", "Ctrl+Shift+B", actions, || Action::ToggleSidebar);
        });
        let schemes = self.config.schemes();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let other = self.together.other();
            if let Some(other) = &other {
                self.their_panes(ui, palette, other, actions);
                ui.add_space(10.0);
                ui.label(RichText::new(called(&self.together.link().name())).strong().color(together::mine(palette)));
                ui.checkbox(&mut self.config.show_terminals, format!("Show {other} my terminals"));
                // Said where the switch is, before and after it is turned on.
                let then = if self.config.show_terminals { "" } else { "then " };
                let what = format!("{other} {then}sees everything on them, passwords too, if one stands there. Not the private ones: right-click a pane.");
                ui.label(RichText::new(what).size(11.0).color(dim));
            }
            for id in self.layout.as_ref().map(Node::panes).unwrap_or_default() {
                let Some(pane) = self.panes.get_mut(&id) else { continue };
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click());
                let painter = ui.painter_at(rect);
                let selected = self.focused == Some(id);
                if selected || response.hovered() {
                    painter.rect_filled(rect, 5.0, mix(palette.bg, palette.fg, if selected { 0.12 } else { 0.06 }));
                }
                let color = pane.color().unwrap_or(dim);
                let stripe = Rect::from_min_size(rect.min + vec2(3.0, 7.0), vec2(3.0, rect.height() - 14.0));
                painter.rect_filled(stripe, 1.5, color);
                let left = rect.min.x + 14.0;
                let (status, status_color) = status_look(pane.status(), palette);
                let status = painter.text(
                    pos2(rect.max.x - 8.0, rect.min.y + 15.0),
                    Align2::RIGHT_CENTER,
                    status,
                    FontId::proportional(11.0),
                    status_color,
                );
                let watched = self.seen.contains_key(&id);
                let status = if watched || other.is_some() && pane.spec.private {
                    let (mark, color) = if watched { (I_EYE, together::theirs(palette)) } else { (I_LOCK, dim) };
                    painter.text(pos2(status.min.x - 7.0, rect.min.y + 15.0), Align2::RIGHT_CENTER, mark, FontId::proportional(13.0), color)
                } else {
                    status
                };
                let line = |y: f32, text: String, size: f32, color: Color32, right: f32| {
                    let width = (right - left).max(10.0);
                    let galley = elided(ui, text, size, color, width);
                    painter.galley(pos2(left, rect.min.y + y - galley.size().y / 2.0), galley, color);
                };
                let title = pane.title();
                let below = if title.is_empty() {
                    let dir = &pane.spec.cwd;
                    dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into())
                } else {
                    title.to_owned()
                };
                line(33.0, below, 11.5, dim, rect.max.x - 8.0);
                if self.renaming.as_ref().is_some_and(|r| r.id == id && r.place == RenameIn::Sidebar) {
                    let area = Rect::from_min_max(rect.min + vec2(10.0, 3.0), pos2(rect.max.x - 6.0, rect.min.y + 27.0));
                    rename_field(ui, area, &mut self.renaming, &mut pane.spec);
                } else {
                    let name = format!("{}  {}", kind_icon(pane.spec.kind), pane.spec.name);
                    line(15.0, name, 13.5, palette.fg, status.min.x - 6.0);
                }
                let maximized = self.maximized.is_some();
                let look = MenuLook { schemes: &schemes, families: &self.fonts.families, size: self.config.font_size, maximized };
                pane_menu(Popup::context_menu(&response), &mut pane.spec, RenameIn::Sidebar, None, &look, actions);
                if response.clicked() {
                    actions.push(Action::Focus(id));
                }
                if response.double_clicked() {
                    actions.push(Action::Rename(id, RenameIn::Sidebar));
                }
            }
        });
    }

    fn welcome(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() / 2.0 - 155.0).max(10.0));
            ui.label(RichText::new("Agent Deck").size(30.0).strong());
            ui.add_space(4.0);
            ui.label(format!("New panes open in {}", self.directory().display()));
            ui.add_space(18.0);
            for kind in [Kind::Claude, Kind::Codex, Kind::Shell] {
                let text = RichText::new(format!("{}  New {} pane", kind_icon(kind), kind.label())).size(15.0);
                if ui.add_sized([240.0, 34.0], egui::Button::new(text)).clicked() {
                    actions.push(Action::Open(kind));
                }
            }
            ui.add_space(12.0);
            let text = RichText::new(format!("{I_FOLDER}  Set default folder…")).size(15.0);
            let folder = ui.add_sized([240.0, 34.0], egui::Button::new(text));
            if folder.on_hover_text("New panes open here, also the next time you start").clicked() {
                actions.push(Action::PickFolder);
            }
            if let Some(ws) = &self.config.workspace {
                ui.add_space(12.0);
                let n = ws.panes.len();
                let text = format!("Reopen last workspace ({n} pane{})", if n == 1 { "" } else { "s" });
                if ui.link(text).clicked() {
                    actions.push(Action::RestoreWorkspace);
                }
            }
        });
    }

    fn tiles(&mut self, ui: &mut Ui, area: Rect, global: &Palette, actions: &mut Vec<Action>) {
        let Some(tree) = &self.layout else {
            ui.scope_builder(UiBuilder::new().max_rect(area), |ui| self.welcome(ui, actions));
            return;
        };
        let gap = self.config.gap;
        let (rects, handles) = tree.arrange(area, gap);
        let shown = match self.maximized {
            Some(id) => vec![(id, area)],
            None => rects.clone(),
        };
        self.rects = rects;
        let popup_open = Popup::is_any_open(ui.ctx());
        let keyboard_free = self.ask.is_none() && self.renaming.is_none() && !popup_open && ui.memory(|m| {
            m.focused().is_none_or(|f| self.panes.keys().chain(self.guests.keys()).any(|p| f == terminal_id(*p)))
        });
        for (id, rect) in &shown {
            if self.guests.contains_key(id) {
                self.guest(ui, *id, *rect, global, actions);
            } else {
                self.pane(ui, *id, *rect, global, keyboard_free, actions);
            }
        }
        if self.renaming.as_ref().is_some_and(|r| !self.panes.contains_key(&r.id)) {
            self.renaming = None;
        }
        // Dividers come last: their grab area overlaps the panes' edges and must win there.
        if self.maximized.is_none() {
            for handle in handles {
                self.divider(ui, &handle, global);
            }
        }
        self.drag_and_drop(ui, global);
        self.dropped_files(ui, &shown);
    }

    /// The layout without the other PC's panes: what is saved, and what agents know.
    fn own_layout(&self) -> Option<Node> {
        self.guests.keys().fold(self.layout.clone(), |tree, id| tree.and_then(|t| t.remove(*id)))
    }

    // ---- The other PC's panes ---------------------------------------------------------------

    /// Tell the other PC which panes it may see, send what it looks at, and take what comes from there.
    fn share(&mut self, ctx: &egui::Context) {
        // Whoever is connected next begins with nothing shown, whichever side ended it.
        let paired = self.together.link().paired();
        if self.paired && !paired {
            self.config.show_terminals = false;
        }
        self.paired = paired;
        let state = self.together.link().state();
        let connected = matches!(state, State::Connected { .. });
        if self.together.other().is_none() {
            for id in self.guests.keys().copied().collect::<Vec<_>>() {
                self.close(id);
            }
        }

        // Ours. A private pane isn't in the list, so nothing over there knows of it.
        let mut cards = Vec::new();
        if connected && self.config.show_terminals {
            for id in self.own_layout().as_ref().map(Node::panes).unwrap_or_default() {
                let Some(pane) = self.panes.get(&id).filter(|p| !p.spec.private) else { continue };
                let status = match pane.status() {
                    Status::Working => "working",
                    Status::Attention => "turn",
                    Status::Free => "free",
                    Status::Idle => "idle",
                    Status::Exited => "exited",
                };
                let (name, color) = (pane.spec.name.clone(), pane.spec.color.clone());
                cards.push(Card { id, kind: pane.spec.kind, name, color, status: status.into(), title: pane.title().into() });
            }
        }
        let link = self.together.link();
        let may = |id: u64| cards.iter().any(|c| c.id == id);
        let watched: Vec<_> = link.watched().into_iter().filter(|(id, _)| may(*id)).collect();
        self.seen.retain(|id, _| watched.iter().any(|(w, _)| w == id));
        for (id, round) in watched {
            let Some(Ok(session)) = self.panes.get(&id).map(|p| p.session.as_ref()) else { continue };
            let long_ago = Instant::now() - EVERY;
            let seen = self.seen.entry(id).or_insert_with(|| (round, Seen::default(), long_ago));
            if seen.0 != round {
                *seen = (round, Seen::default(), long_ago);
            }
            let wait = EVERY.saturating_sub(seen.2.elapsed());
            if wait > Duration::ZERO || !link.room() {
                ctx.request_repaint_after(wait.max(Duration::from_millis(20)));
            } else if let Some(screen) = seen.1.changes(id, &session.term.lock()) {
                seen.2 = Instant::now();
                link.send_screen(screen);
            }
        }
        link.set_panes(cards);

        // Theirs. What is no longer shown over there is gone here at once, its last picture too.
        let theirs = link.theirs();
        if connected || !self.together.moment() {
            self.their_cards.clone_from(&theirs);
        }
        let palette = self.config.palette(None);
        for guest in self.guests.values_mut() {
            match theirs.iter().find(|c| c.id == guest.number) {
                Some(card) => {
                    guest.card.clone_from(card);
                    guest.here = true;
                }
                None => {
                    if connected && guest.here {
                        guest.screen = Session::mirror(palette.clone(), ctx.clone());
                    }
                    guest.here &= !connected;
                }
            }
        }
        link.watch(self.guests.values().filter(|g| g.here).map(|g| g.number).collect());
        while let Some(screen) = link.next_screen() {
            if let Some(guest) = self.guests.values_mut().find(|g| g.number == screen.pane && g.here) {
                guest.screen.show(&screen);
            }
        }
    }

    fn open_guest(&mut self, number: u64, ctx: &egui::Context) {
        if let Some((id, _)) = self.guests.iter().find(|(_, g)| g.number == number) {
            return self.run(Action::Focus(*id), ctx);
        }
        let Some(card) = self.together.link().theirs().into_iter().find(|c| c.id == number) else { return };
        let id = (0..).map(|n| GUEST + n).find(|id| !self.guests.contains_key(id)).unwrap_or(GUEST);
        let screen = Session::mirror(self.config.palette(None), ctx.clone());
        self.guests.insert(id, Guest { number, card, screen, here: true });
        self.dock(id, None);
    }

    /// The upper part of the side panel: what the other PC shows of itself.
    fn their_panes(&self, ui: &mut Ui, palette: &Palette, other: &str, actions: &mut Vec<Action>) {
        let dim = mix(palette.fg, palette.bg, 0.45);
        let link = self.together.link();
        ui.add_space(2.0);
        ui.label(RichText::new(other).strong().color(together::theirs(palette)));
        if !matches!(link.state(), State::Connected { .. }) && !self.together.moment() {
            ui.label(RichText::new(format!("Waiting for {other}")).size(12.0).color(dim));
            return;
        }
        let cards = self.their_cards.clone();
        if cards.is_empty() {
            ui.label(RichText::new(format!("{other} hasn't turned on showing terminals")).size(12.0).color(dim));
        }
        for card in cards {
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click());
            let painter = ui.painter_at(rect);
            let open = self.guests.iter().find(|(_, g)| g.number == card.id).map(|(id, _)| *id);
            let selected = open.is_some() && self.focused == open;
            if selected || response.hovered() {
                painter.rect_filled(rect, 5.0, mix(palette.bg, palette.fg, if selected { 0.12 } else { 0.06 }));
            }
            let color = card.color.as_deref().and_then(parse_color).unwrap_or(dim);
            painter.rect_filled(Rect::from_min_size(rect.min + vec2(3.0, 7.0), vec2(3.0, rect.height() - 14.0)), 1.5, color);
            let (status, status_color) = status_look(card_status(&card), palette);
            let right = pos2(rect.max.x - 8.0, rect.min.y + 15.0);
            let status = painter.text(right, Align2::RIGHT_CENTER, status, FontId::proportional(11.0), status_color);
            for (y, text, size, color, to) in [
                (15.0, format!("{}  {}", kind_icon(card.kind), card.name), 13.5, palette.fg, status.min.x - 6.0),
                (33.0, card.title.clone(), 11.5, dim, rect.max.x - 8.0),
            ] {
                let left = rect.min.x + 14.0;
                let galley = elided(ui, text, size, color, (to - left).max(10.0));
                painter.galley(pos2(left, rect.min.y + y - galley.size().y / 2.0), galley, color);
            }
            let response = response.on_hover_text(format!("Look at {other}'s pane"));
            if response.clicked() {
                actions.push(Action::OpenGuest(card.id));
            }
        }
    }

    /// A tile with a pane of the other PC. Nothing one does in it goes there.
    fn guest(&mut self, ui: &mut Ui, id: PaneId, rect: Rect, global: &Palette, actions: &mut Vec<Action>) {
        let focused = self.focused == Some(id);
        let maximized = self.maximized.is_some();
        let other = self.together.other().unwrap_or_default();
        let connected = matches!(self.together.link().state(), State::Connected { .. });
        let faces = self.fonts.faces(self.config.font_family.as_deref());
        let Some(guest) = self.guests.get_mut(&id) else { return };
        let mark = together::theirs(global);
        let color = guest.card.color.as_deref().and_then(parse_color).unwrap_or(mix(global.bg, global.fg, 0.3));
        ui.painter().rect_filled(rect, 6.0, global.bg);
        let body = rect.shrink(self.config.border_width.max(1.0));

        let header = Rect::from_min_max(body.min, pos2(body.max.x, body.min.y + HEADER));
        let tint = mix(global.bg, color, if focused { 0.30 } else { 0.13 });
        ui.painter().rect_filled(header, egui::CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 }, tint);
        let grip = ui.interact(header, Id::unique(("header", id)), Sense::click_and_drag());
        if grip.is_pointer_button_down_on() && !focused {
            actions.push(Action::Focus(id));
        }
        if grip.drag_started() && !maximized {
            self.dragging = Some(id);
        }
        let mut bar = ui.new_child(UiBuilder::new().max_rect(header.shrink2(vec2(8.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
        bar.set_clip_rect(header.intersect(ui.clip_rect()));
        bar.spacing_mut().item_spacing.x = 8.0;
        if icon_button(&mut bar, I_CLOSE, "Close here; it goes on over there").clicked() {
            actions.push(Action::Close(id));
        }
        let (icon, tip) = if maximized { (I_RESTORE, "Restore") } else { (I_MAX, "Maximize (Ctrl+Shift+Enter)") };
        if icon_button(&mut bar, icon, tip).clicked() {
            actions.push(Action::Maximize(id));
        }
        // (a narrow tile keeps its name; that one can only look is said by the eye and its color)
        let whose = if header.width() > 420.0 { format!("{I_EYE}  {other}'s, view only") } else { format!("{I_EYE}  {other}'s") };
        bar.label(RichText::new(whose).size(12.0).color(mark)).on_hover_text("View only: nothing you do here goes there");
        let space = bar.available_width();
        let name = elided(ui, format!("{}  {}", kind_icon(guest.card.kind), guest.card.name), 13.5, global.fg, space);
        let used = name.size().x + 12.0;
        let at = |h: f32| header.center().y - h / 2.0;
        ui.painter().galley(pos2(header.min.x + 8.0, at(name.size().y)), name, global.fg);
        if space - used > 30.0 {
            let dim = mix(global.fg, tint, 0.5);
            let title = elided(ui, guest.card.title.clone(), 12.0, dim, space - used);
            ui.painter().galley(pos2(header.min.x + 8.0 + used, at(title.size().y)), title, dim);
        }

        let body = Rect::from_min_max(pos2(body.min.x, header.max.y), body.max);
        let look = view::Look { palette: global, faces, size: self.config.font_size };
        let out = view::show(ui, body, terminal_id(id), guest.card.kind, &mut guest.screen, &look, false, false);
        if out.pressed && !focused {
            actions.push(Action::Focus(id));
        }
        actions.extend(out.copy.map(Action::Copy));
        // Said over it, so that nobody takes an old picture for a live one.
        let why = if self.together.moment() {
            None
        } else if !connected {
            Some(format!("Waiting for {other}. This is how it was."))
        } else if !guest.here {
            Some(format!("{other} no longer shows this pane."))
        } else {
            None
        };
        if let Some(why) = why {
            let strip = Rect::from_min_max(pos2(body.min.x, body.max.y - 28.0), body.max);
            ui.painter().rect_filled(strip, 0.0, mix(global.bg, global.fg, 0.15));
            ui.painter().text(strip.center(), Align2::CENTER_CENTER, why, FontId::proportional(13.0), global.fg);
        }
        let edge = if focused { mark } else { mix(mark, global.bg, 0.5) };
        ui.painter().rect_stroke(rect, 6.0, Stroke::new(self.config.border_width.max(1.0), edge), StrokeKind::Inside);
    }

    fn divider(&mut self, ui: &mut Ui, handle: &Handle, palette: &Palette) {
        let key = (handle.path.clone(), handle.index);
        let grab = match handle.dir {
            Dir::Row => handle.rect.expand2(vec2(3.0, 0.0)),
            Dir::Column => handle.rect.expand2(vec2(0.0, 3.0)),
        };
        let response = ui.interact(grab, Id::unique(("divider", &key)), Sense::click_and_drag());
        let Some(tree) = &mut self.layout else { return };
        if response.double_clicked() {
            tree.equalize_at(&handle.path);
        } else if response.dragged() && let Some(p) = response.interact_pointer_pos() {
            tree.drag_handle(handle, p);
            self.resizing = Some(key);
        } else if self.resizing.as_ref() == Some(&key) {
            self.resizing = None;
        }
        if response.hovered() || response.dragged() {
            let icon = if handle.dir == Dir::Row { CursorIcon::ResizeHorizontal } else { CursorIcon::ResizeVertical };
            ui.ctx().set_cursor_icon(icon);
            let c = handle.rect.center();
            let line = match handle.dir {
                Dir::Row => Rect::from_center_size(c, vec2(3.0, handle.rect.height())),
                Dir::Column => Rect::from_center_size(c, vec2(handle.rect.width(), 3.0)),
            };
            ui.painter().rect_filled(line, 1.5, palette.ansi[12]);
        }
    }

    fn pane(&mut self, ui: &mut Ui, id: PaneId, rect: Rect, global: &Palette, keyboard: bool, actions: &mut Vec<Action>) {
        let focused = self.focused == Some(id);
        let maximized = self.maximized.is_some();
        let Some(pane) = self.panes.get_mut(&id) else { return };
        let palette = self.config.palette(pane.spec.scheme.as_deref());
        if let Ok(s) = &pane.session {
            s.set_palette(palette.clone());
        }
        let neutral = mix(global.bg, global.fg, 0.3);
        let color = pane.color().unwrap_or(neutral);
        let edge = if focused { color } else { mix(color, global.bg, 0.45) };
        let width = self.config.border_width;
        ui.painter().rect_filled(rect, 6.0, palette.bg);
        let body = rect.shrink(width);

        // Header
        let header = Rect::from_min_max(body.min, pos2(body.max.x, body.min.y + HEADER));
        let tint = mix(palette.bg, color, if focused { 0.30 } else { 0.13 });
        let top = egui::CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 };
        ui.painter().rect_filled(header, top, tint);
        let grip = ui.interact(header, Id::unique(("header", id)), Sense::click_and_drag());
        if grip.is_pointer_button_down_on() && !focused {
            actions.push(Action::Focus(id));
        }
        if grip.double_clicked() {
            actions.push(Action::Rename(id, RenameIn::Header));
        }
        if grip.drag_started() && !maximized {
            self.dragging = Some(id);
        }
        let mut content = ui.new_child(
            UiBuilder::new().max_rect(header.shrink2(vec2(8.0, 0.0))).layout(Layout::right_to_left(Align::Center)),
        );
        let bar = &mut content;
        bar.set_clip_rect(header.intersect(ui.clip_rect()));
        bar.spacing_mut().item_spacing.x = 8.0;
        bar.visuals_mut().override_text_color = Some(palette.fg);
        let faces = self.fonts.faces(pane.spec.font_family.as_deref().or(self.config.font_family.as_deref()));
        let schemes = self.config.schemes();
        let menu = MenuLook { schemes: &schemes, families: &self.fonts.families, size: self.config.font_size, maximized };
        pane_menu(Popup::context_menu(&grip), &mut pane.spec, RenameIn::Header, None, &menu, actions);

        // Buttons stay out of the way until the pointer is on the header.
        let swatch_id = Id::unique(("swatch", id));
        let hovered = ui.rect_contains_pointer(header) && self.dragging.is_none();
        if hovered || Popup::is_id_open(ui.ctx(), swatch_id) {
            if icon_button(bar, I_CLOSE, "Close (Ctrl+Shift+W)").clicked() {
                actions.push(Action::Close(id));
            }
            let (icon, tip) = if maximized { (I_RESTORE, "Restore") } else { (I_MAX, "Maximize (Ctrl+Shift+Enter)") };
            if icon_button(bar, icon, tip).clicked() {
                actions.push(Action::Maximize(id));
            }
            let (dot, swatch) = bar.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
            bar.painter().circle_filled(dot.center(), if swatch.hovered() { 7.0 } else { 5.5 }, color);
            let swatch = swatch.on_hover_text("Color").on_hover_cursor(CursorIcon::PointingHand);
            Popup::menu(&swatch)
                .id(swatch_id)
                .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| color_picker(ui, &mut pane.spec));
        }
        let status = pane.status();
        let (label, status_color) = status_look(status, &palette);
        match status {
            Status::Working => {
                let (dot, response) = bar.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                bar.painter().circle_filled(dot.center(), 3.5, status_color);
                response.on_hover_text("Working");
            }
            Status::Attention | Status::Free | Status::Exited => {
                bar.label(RichText::new(label).size(11.0).color(status_color));
            }
            Status::Idle => {}
        }
        if let Some(other) = self.together.other() {
            if self.seen.contains_key(&id) {
                bar.label(RichText::new(I_EYE).size(14.0).color(together::theirs(global))).on_hover_text(format!("{other} is looking at this pane"));
            } else if pane.spec.private {
                bar.label(RichText::new(I_LOCK).size(12.0).weak()).on_hover_text(format!("Private: {other} doesn't know of this pane"));
            }
        }
        if self.renaming.as_ref().is_some_and(|r| r.id == id && r.place == RenameIn::Header) {
            let width = bar.available_width().min(280.0);
            let area = Rect::from_min_size(header.min + vec2(5.0, 2.0), vec2(width, HEADER - 4.0));
            rename_field(bar, area, &mut self.renaming, &mut pane.spec);
        } else {
            bar.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let painter = ui.painter();
                let left = ui.max_rect().min.x;
                let space = ui.available_width();
                let name = format!("{}  {}", kind_icon(pane.spec.kind), pane.spec.name);
                let name = elided(ui, name, 13.5, palette.fg, space);
                let used = name.size().x + 12.0;
                let y = |h: f32| header.center().y - h / 2.0;
                painter.galley(pos2(left, y(name.size().y)), name, palette.fg);
                if space - used > 30.0 {
                    let dim = mix(palette.fg, tint, 0.5);
                    let title = elided(ui, pane.title().to_owned(), 12.0, dim, space - used);
                    painter.galley(pos2(left + used, y(title.size().y)), title, dim);
                }
            });
        }

        // Terminal
        let body = Rect::from_min_max(pos2(body.min.x, header.max.y), body.max);
        match &mut pane.session {
            Err(e) => {
                let waits = helpers::waits(e);
                let text = if waits { e.clone() } else { format!("{e}\n\nPress Enter to try again") };
                let color = if waits { mix(palette.fg, palette.bg, 0.35) } else { palette.ansi[9] };
                let galley = ui.painter().layout(text, FontId::proportional(14.0), color, (body.width() - 24.0).max(40.0));
                ui.painter().galley(body.center() - galley.size() / 2.0, galley, color);
            }
            Ok(session) => {
                let look = view::Look {
                    palette: &palette,
                    faces,
                    size: pane.spec.font_size.unwrap_or(self.config.font_size),
                };
                let live = session.exited.is_none();
                let keyboard = keyboard && focused && live;
                let out = view::show(ui, body, terminal_id(id), pane.spec.kind, session, &look, focused, keyboard);
                if out.pressed && !focused {
                    actions.push(Action::Focus(id));
                }
                let popup = Popup::context_menu(&out.response);
                let popup = if out.menu_blocked { popup.open_memory(None) } else { popup };
                pane_menu(popup, &mut pane.spec, RenameIn::Header, Some(session), &menu, actions);
                actions.extend(out.copy.map(Action::Copy));
                if out.paste {
                    actions.push(Action::Paste(id));
                }
                if let Some(url) = out.open {
                    let _ = open::that_detached(url);
                }
                if out.zoom != 0.0 {
                    pane.spec.font_size = Some((look.size + out.zoom).clamp(6.0, 48.0));
                }
                if let Some(why) = &session.exited {
                    let strip = Rect::from_min_max(pos2(body.min.x, body.max.y - 28.0), body.max);
                    ui.painter().rect_filled(strip, 0.0, mix(palette.bg, palette.fg, 0.15));
                    let text = format!("{} {why}. Press Enter to restart.", pane.spec.kind.label());
                    ui.painter().text(strip.center(), Align2::CENTER_CENTER, text, FontId::proportional(13.0), palette.fg);
                }
            }
        }
        let live = pane.session.as_ref().is_ok_and(|s| s.exited.is_none());
        if !live && focused && keyboard && ui.input(|i| i.key_pressed(Key::Enter) && i.modifiers.is_none()) {
            actions.push(Action::Restart(id));
        }
        if width > 0.0 {
            ui.painter().rect_stroke(rect, 6.0, Stroke::new(width, edge), StrokeKind::Inside);
        }
    }

    /// Move a pane by dragging its header: drop on an edge to dock there, on the middle to swap.
    fn drag_and_drop(&mut self, ui: &mut Ui, palette: &Palette) {
        let Some(id) = self.dragging else { return };
        let (pointer, released) = ui.input(|i| (i.pointer.latest_pos(), !i.pointer.any_down()));
        let target = pointer.and_then(|p| {
            let (target, rect) = self.rects.iter().find(|(t, r)| *t != id && r.contains(p))?;
            Some((*target, *rect, drop_side(*rect, p)))
        });
        if released || !(self.panes.contains_key(&id) || self.guests.contains_key(&id)) {
            self.dragging = None;
            if let (Some((target, _, side)), Some(tree)) = (target, &mut self.layout) {
                match side {
                    None => tree.swap(id, target),
                    Some(side) => {
                        if let Some(mut rest) = tree.clone().remove(id)
                            && rest.insert(target, id, side)
                        {
                            *tree = rest;
                        }
                    }
                }
            }
            return;
        }
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        if let Some((_, r, side)) = target {
            let c = r.center();
            let zone = match side {
                None => r,
                Some(Side::Left) => Rect::from_min_max(r.min, pos2(c.x, r.max.y)),
                Some(Side::Right) => Rect::from_min_max(pos2(c.x, r.min.y), r.max),
                Some(Side::Up) => Rect::from_min_max(r.min, pos2(r.max.x, c.y)),
                Some(Side::Down) => Rect::from_min_max(pos2(r.min.x, c.y), r.max),
            };
            let accent = palette.ansi[12];
            ui.painter().rect(zone, 6.0, accent.gamma_multiply(0.25), Stroke::new(2.0, accent), StrokeKind::Inside);
        }
    }

    /// Files dropped on a pane are pasted as paths, which is how agents take images.
    fn dropped_files(&mut self, ui: &Ui, shown: &[(PaneId, Rect)]) {
        let (files, pointer) = ui.input(|i| (i.raw.dropped_files.clone(), i.pointer.latest_pos()));
        let paths: Vec<String> = files
            .iter()
            .map(|f| f.path().display().to_string())
            .map(|p| if p.contains(' ') { format!("\"{p}\"") } else { p })
            .collect();
        if paths.is_empty() {
            return;
        }
        let under = pointer.and_then(|p| shown.iter().find(|(_, r)| r.contains(p))).map(|(id, _)| *id);
        if let Some(id) = under.or(self.focused)
            && let Some(Ok(s)) = self.panes.get_mut(&id).map(|p| p.session.as_mut())
        {
            s.paste(&paths.join(" "));
            self.focused = Some(id);
        }
    }

    fn ask_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(ask) = &mut self.ask else { return };
        let mut close = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        egui::Window::new("ask").title_bar(false).resizable(false).anchor(Align2::CENTER_TOP, [0.0, 70.0]).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new(format!("{I_MAGIC}  Tell AI how the window should look")).strong());
            ui.add_space(4.0);
            let busy = ask.running.is_some();
            let edit = egui::TextEdit::singleline(&mut ask.text)
                .hint_text("Put Claude on the left at 60%, give each pane its own color, use Dracula…")
                .margin(Margin::symmetric(10, 8))
                .desired_width(f32::INFINITY);
            let response = ui.add_enabled(!busy, edit);
            if !busy && !response.has_focus() && !response.lost_focus() {
                response.request_focus();
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !ask.text.trim().is_empty() {
                actions.push(Action::Ask(ask.text.trim().to_owned()));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| match &ask.answer {
                _ if busy => {
                    ui.spinner();
                    ui.label("Working on it…");
                }
                Some(Ok(text)) => {
                    ui.label(text);
                }
                Some(Err(e)) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                None => {
                    ui.weak("Enter to send, Esc to close. Runs your own Claude Code login.");
                }
            });
        });
        if let Some(Ok(answer)) = ask.running.as_ref().map(|rx| rx.try_recv()) {
            ask.running = None;
            if answer.is_ok() {
                ask.text.clear();
            }
            ask.answer = Some(answer);
        }
        close &= ask.running.is_none();
        if close {
            self.ask = None;
        }
    }

    fn appearance_window(&mut self, ctx: &egui::Context) {
        let mut open = self.appearance_open;
        let schemes = self.config.schemes();
        let default_family = self.fonts.default_family();
        let corner = ctx.content_rect().right_top() + vec2(-12.0, 44.0);
        egui::Window::new("Settings").pivot(Align2::RIGHT_TOP).default_pos(corner).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            let c = &mut self.config;
            egui::Grid::new("appearance").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
                ui.label("Color scheme");
                egui::ComboBox::from_id_salt("scheme").width(200.0).selected_text(&c.scheme).show_ui(ui, |ui| {
                    for s in &schemes {
                        ui.selectable_value(&mut c.scheme, s.name.clone(), &s.name);
                    }
                });
                ui.end_row();
                ui.label("Font");
                let current = c.font_family.clone().unwrap_or_else(|| format!("Default ({default_family})"));
                egui::ComboBox::from_id_salt("font").width(200.0).selected_text(current).show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.font_family, None, format!("Default ({default_family})"));
                    for f in &self.fonts.families {
                        ui.selectable_value(&mut c.font_family, Some(f.clone()), f);
                    }
                });
                ui.end_row();
                for (label, value, range) in [
                    ("Font size", &mut c.font_size, 6.0..=32.0),
                    ("Border width", &mut c.border_width, 0.0..=8.0),
                    ("Gap", &mut c.gap, 0.0..=24.0),
                ] {
                    ui.label(label);
                    ui.add(egui::Slider::new(value, range).step_by(0.5));
                    ui.end_row();
                }
            });
            ui.separator();
            ui.checkbox(&mut c.claude_skip_permissions, "Claude skips permission prompts")
                .on_hover_text("Starts Claude with --dangerously-skip-permissions. Applies to panes opened from now on.");
        });
        self.appearance_open = open;
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        const SHOWN: Duration = Duration::from_secs(4);
        let Some((text, since)) = &self.toast else { return };
        if since.elapsed() > SHOWN {
            self.toast = None;
            return;
        }
        egui::Area::new(Id::unique("toast")).anchor(Align2::CENTER_BOTTOM, [0.0, -24.0]).interactable(false).show(ctx, |ui| {
            Frame::popup(ui.style()).inner_margin(12).show(ui, |ui| ui.label(text));
        });
        ctx.request_repaint_after(SHOWN);
    }

    /// A restart for an update: close when nobody works here, and open everything again afterwards.
    fn restart(&mut self, ctx: &egui::Context) {
        // Watched all the time: whoever typed just before the update came is at work, too.
        if ctx.input(|i| !i.events.is_empty()) {
            self.calm_since = Instant::now();
        }
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Paste(_)))) {
            self.typed = Some(Instant::now());
        }
        match self.reopen {
            None => {}
            Some(None) => {
                self.restore_workspace(ctx);
                self.reopen = Some(Some(Instant::now()));
            }
            Some(Some(since)) => {
                let connected = matches!(self.together.link().state(), State::Connected { .. });
                if connected && since.elapsed() > Duration::from_secs(4) {
                    let back = self.panes.values().filter(|p| p.status() != Status::Exited).count();
                    self.together.link().restarted(back);
                    self.reopen = None;
                }
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        if self.together.link().leave() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.together.link().restart().is_none() {
            return;
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        if self.next_restart_look > Instant::now() {
            return;
        }
        self.next_restart_look = Instant::now() + Duration::from_secs(1);
        let works = |p: &Pane| {
            let busy = |pid| if p.spec.kind == Kind::Shell { crate::restart::runs_something(pid) } else { crate::restart::agent_runs_something(pid) };
            let busy = p.session.as_ref().ok().and_then(|s| s.pid).is_some_and(busy);
            p.status() == Status::Working || busy && p.status() != Status::Exited
        };
        if self.panes.values().any(works) {
            self.calm_since = Instant::now();
        }
        if self.calm_since.elapsed() > CALM {
            self.save_if_changed();
            self.together.link().restart_now(self.panes.len(), self.start_dir.clone());
        }
    }

    fn save_if_changed(&mut self) {
        if let (Some(tree), false) = (self.own_layout(), self.panes.is_empty()) {
            let panes = self.panes.values().map(|p| p.spec.clone()).collect();
            self.config.workspace = Some(Workspace { layout: tree.to_json(), panes });
        }
        if self.config != self.saved {
            match self.config.save() {
                Ok(()) => self.saved = self.config.clone(),
                Err(e) => {
                    self.saved = self.config.clone();
                    self.say(format!("Could not save settings: {e}"));
                }
            }
        }
    }
}

impl eframe::App for App {
    // Also runs while the window is minimized, so agents and tool calls never stall.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.fonts.sync(ctx);
        while let Ok((id, generation, event)) = self.events.1.try_recv() {
            let copied = match self.panes.get_mut(&id) {
                Some(Pane { session: Ok(s), .. }) => s.handle(generation, event),
                _ => None,
            };
            if let Some(text) = copied {
                self.copy(text);
            }
        }
        while let Some(call) = self.server.as_ref().and_then(|s| s.calls.try_recv().ok()) {
            if link::tools::NAMES.contains(&call.tool.as_str()) {
                self.job_tool(call);
                continue;
            }
            let closing = (call.tool == "close_pane")
                .then(|| self.resolve_pane(&call.args["pane"], call.pane).ok())
                .flatten()
                .and_then(|id| self.pane_spot(id, false));
            let reply = self.call_tool(&call, ctx);
            if let Ok(result) = &reply {
                self.point_at(&call, result, closing);
            }
            let _ = call.reply.send(reply);
        }
        self.share(ctx);
        self.restart(ctx);
        let window_focused = ctx.input(|i| i.focused);
        let mut alert = self.together.new_question();
        for (id, pane) in &mut self.panes {
            if let Ok(s) = &mut pane.session {
                // (a helper that is done calls nobody; one that needs somebody does it in look_after_helpers)
                alert |= s.tick(window_focused && self.focused == Some(*id), ctx) && pane.spec.helper.is_none();
            }
        }
        if alert && !window_focused {
            let kind = egui::UserAttentionType::Informational;
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(kind));
        }
        if let Some(picked) = self.folder_dialog.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.folder_dialog = None;
            if let Some(dir) = picked {
                self.run(Action::SetFolder(dir), ctx);
            }
        }
        if Instant::now() > self.next_save {
            self.next_save = Instant::now() + Duration::from_secs(2);
            self.find_codex_sessions();
            self.look_after_helpers(ctx);
            self.save_if_changed();
        }
        ctx.request_repaint_after(Duration::from_secs(5));
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let palette = self.config.palette(None);
        apply_visuals(&ctx, &palette);
        let mut actions = Vec::new();
        self.shortcuts(&ctx, &mut actions);

        let chrome = mix(palette.bg, if palette.is_dark() { Color32::BLACK } else { palette.fg }, if palette.is_dark() { 0.3 } else { 0.07 });
        let bar = Frame::new().fill(chrome).inner_margin(Margin::symmetric(10, 0));
        egui::Panel::top("toolbar").exact_size(36.0).frame(bar).show_separator_line(false).show(ui, |ui| {
            self.toolbar(ui, &mut actions);
        });
        if self.config.sidebar && (!self.panes.is_empty() || self.together.other().is_some()) {
            let side = Frame::new().fill(chrome).inner_margin(Margin::symmetric(8, 4));
            egui::Panel::left("sidebar")
                .default_size(230.0)
                .size_range(150.0..=420.0)
                .frame(side)
                .show_separator_line(false)
                .show(ui, |ui| self.sidebar(ui, &palette, &mut actions));
        }
        if self.config.talk {
            let side = Frame::new().fill(chrome).inner_margin(Margin::symmetric(12, 0));
            let mut open = true;
            egui::Panel::right("talk").default_size(350.0).size_range(240.0..=700.0).frame(side).show_separator_line(false).show(ui, |ui| {
                self.together.talk(ui, &palette, &mut open);
            });
            self.config.talk = open;
        }
        egui::CentralPanel::no_frame().frame(Frame::new().fill(chrome).inner_margin(6)).show(ui, |ui| {
            let area = ui.max_rect();
            self.tiles(ui, area, &palette, &mut actions);
        });
        self.ask_window(&ctx, &mut actions);
        self.appearance_window(&ctx);
        self.together.window(&ctx, &palette);
        self.helpers_window(&ctx, &palette);
        #[cfg(debug_assertions)]
        self.picture(&ctx);
        self.show_toast(&ctx);
        let mut ghost = std::mem::take(&mut self.ghost);
        ghost.show(&ctx, |target| match target {
            Target::Header(id) => self.pane_spot(id, true),
            Target::Body(id) => self.pane_spot(id, false),
            Target::LayoutButton => Some(self.button_spots[0]),
            Target::AppearanceButton => Some(self.button_spots[1]),
            Target::At(p) => Some(p),
        });
        self.ghost = ghost;
        if !actions.is_empty() {
            ctx.request_repaint();
        }
        for action in actions {
            self.run(action, &ctx);
        }
    }

    fn on_exit(&mut self) {
        self.save_if_changed();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.config.palette(None).bg.to_normalized_gamma_f32()
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

fn terminal_id(id: PaneId) -> Id {
    Id::unique(("terminal", id))
}

fn optional_text(v: &Value, what: &str) -> Result<Option<String>, String> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(format!("{what} must be text")),
    }
}

fn number(v: &Value, what: &str, min: f32, max: f32) -> Result<f32, String> {
    v.as_f64()
        .map(|n| n as f32)
        .filter(|n| (min..=max).contains(n))
        .ok_or(format!("{what} must be a number from {min} to {max}"))
}

/// Which edge of `rect` a drop at `p` docks to, or None for the middle.
fn drop_side(rect: Rect, p: Pos2) -> Option<Side> {
    let x = (p.x - rect.min.x) / rect.width();
    let y = (p.y - rect.min.y) / rect.height();
    let edges = [(x, Side::Left), (1.0 - x, Side::Right), (y, Side::Up), (1.0 - y, Side::Down)];
    let (distance, side) = edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
    (distance < 0.28).then_some(side)
}

fn status_look(status: Status, p: &Palette) -> (&'static str, Color32) {
    match status {
        Status::Working => ("● working", p.ansi[10]),
        Status::Attention => ("● your turn", p.ansi[11]),
        Status::Idle => ("○ idle", mix(p.fg, p.bg, 0.45)),
        Status::Free => ("○ free", mix(p.fg, p.bg, 0.45)),
        Status::Exited => ("exited", p.ansi[9]),
    }
}

/// A pane of the other PC says in a word how it stands.
fn card_status(card: &Card) -> Status {
    match card.status.as_str() {
        "working" => Status::Working,
        "turn" => Status::Attention,
        "free" => Status::Free,
        "exited" => Status::Exited,
        _ => Status::Idle,
    }
}

fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(icon).size(16.0)).frame(false))
        .on_hover_text(tip)
        .on_hover_cursor(CursorIcon::PointingHand)
}

fn elided(ui: &Ui, text: String, size: f32, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text, FontId::proportional(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}

struct MenuLook<'a> {
    schemes: &'a [Scheme],
    families: &'a [String],
    size: f32,
    maximized: bool,
}

fn menu_item(ui: &mut Ui, text: &str, keys: &str, actions: &mut Vec<Action>, action: impl FnOnce() -> Action) {
    if ui.add(egui::Button::new(text).shortcut_text(keys)).clicked() {
        actions.push(action());
    }
}

fn new_pane_menu(ui: &mut Ui, actions: &mut Vec<Action>) {
    for (kind, keys) in
        [(Kind::Claude, "Ctrl+Shift+N"), (Kind::Codex, "Ctrl+Shift+X"), (Kind::Shell, "Ctrl+Shift+T")]
    {
        let text = format!("{}  New {}", kind_icon(kind), kind.label());
        menu_item(ui, &text, keys, actions, || Action::Open(kind));
    }
}

fn layout_menu(ui: &mut Ui, actions: &mut Vec<Action>) {
    for (icon, preset, name, keys) in [
        (I_GRID, "grid", "Grid", "Ctrl+Shift+G"),
        (I_COLUMNS, "columns", "Side by side", ""),
        (I_ROWS, "rows", "Stacked", ""),
        (I_MAIN, "main-left", "One large", ""),
    ] {
        menu_item(ui, &format!("{icon}  {name}"), keys, actions, || Action::Preset(preset));
    }
}

/// The right-click menu of a pane. `session` is given when the terminal itself was clicked.
fn pane_menu(
    popup: Popup<'_>,
    spec: &mut PaneSpec,
    place: RenameIn,
    session: Option<&mut Session>,
    look: &MenuLook,
    actions: &mut Vec<Action>,
) {
    popup.show(|ui| {
        ui.set_min_width(200.0);
        ui.visuals_mut().override_text_color = None;
        let id = spec.id;
        if let Some(session) = session {
            if let Some(url) = session.view.menu_link.clone() {
                if ui.button("Open link").clicked() {
                    let _ = open::that_detached(&url);
                }
                if ui.button("Copy link").clicked() {
                    actions.push(Action::Copy(url));
                }
                ui.separator();
            }
            let selected = session.term.lock().selection.as_ref().is_some_and(|s| !s.is_empty());
            if ui.add_enabled(selected, egui::Button::new("Copy").shortcut_text("Ctrl+C")).clicked() {
                actions.extend(view::copy_selection(session).map(Action::Copy));
            }
            menu_item(ui, "Paste", "Ctrl+V", actions, || Action::Paste(id));
            ui.separator();
        }
        menu_item(ui, "Rename", "Ctrl+Shift+R", actions, || Action::Rename(id, place));
        ui.menu_button("Color", |ui| color_picker(ui, spec));
        ui.menu_button("Color scheme", |ui| {
            choice(ui, &mut spec.scheme, look.schemes.iter().map(|s| &s.name));
        });
        ui.menu_button("Font", |ui| {
            ui.horizontal(|ui| {
                ui.label("Size");
                let mut size = spec.font_size.unwrap_or(look.size);
                if ui.add(egui::DragValue::new(&mut size).range(6.0..=48.0).speed(0.2)).changed() {
                    spec.font_size = Some(size);
                }
                if spec.font_size.is_some() && ui.button("Reset").clicked() {
                    spec.font_size = None;
                }
            });
            ui.separator();
            choice(ui, &mut spec.font_family, look.families.iter());
        });
        ui.checkbox(&mut spec.private, "Private").on_hover_text("The other PC never hears of this pane, not even that there is one");
        ui.separator();
        menu_item(ui, "Split right", "", actions, || Action::Split(id, Side::Right));
        menu_item(ui, "Split down", "", actions, || Action::Split(id, Side::Down));
        let text = if look.maximized { "Restore" } else { "Maximize" };
        menu_item(ui, text, "Ctrl+Shift+Enter", actions, || Action::Maximize(id));
        menu_item(ui, "Show or hide side panel", "Ctrl+Shift+B", actions, || Action::ToggleSidebar);
        ui.separator();
        menu_item(ui, "Restart", "", actions, || Action::Restart(id));
        menu_item(ui, "Close", "Ctrl+Shift+W", actions, || Action::Close(id));
    });
}

fn choice<'a>(ui: &mut Ui, value: &mut Option<String>, options: impl Iterator<Item = &'a String>) {
    ui.set_min_width(190.0);
    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
        ui.selectable_value(value, None, "Same as window");
        for o in options {
            ui.selectable_value(value, Some(o.clone()), o);
        }
    });
}

fn color_picker(ui: &mut Ui, spec: &mut PaneSpec) {
    let current = spec.color.as_deref().and_then(parse_color);
    egui::Grid::new("swatches").spacing([8.0, 8.0]).show(ui, |ui| {
        for (i, (name, value)) in PANE_COLORS.iter().enumerate() {
            let color = parse_color(value).unwrap_or_default();
            let (rect, response) = ui.allocate_exact_size(vec2(28.0, 22.0), Sense::click());
            ui.painter().rect_filled(rect, 5.0, color);
            if current == Some(color) || response.hovered() {
                let ring = Stroke::new(2.0, ui.visuals().strong_text_color());
                ui.painter().rect_stroke(rect.expand(3.0), 7.0, ring, StrokeKind::Inside);
            }
            if response.on_hover_text(*name).clicked() {
                spec.color = Some((*value).into());
            }
            if i % 6 == 5 {
                ui.end_row();
            }
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let mut rgb = current.map_or([128; 3], |c| [c.r(), c.g(), c.b()]);
        if ui.color_edit_button_srgb(&mut rgb).changed() {
            spec.color = Some(hex(Color32::from_rgb(rgb[0], rgb[1], rgb[2])));
        }
        ui.label("Custom");
        if ui.button("No color").clicked() {
            spec.color = None;
        }
    });
}

/// Edit a name in place, with the old name selected so that typing replaces it.
fn rename_field(ui: &mut Ui, area: Rect, renaming: &mut Option<Rename>, spec: &mut PaneSpec) {
    let Some(rename) = renaming else { return };
    let mut child = ui.new_child(UiBuilder::new().max_rect(area));
    child.visuals_mut().override_text_color = None;
    let mut output = egui::TextEdit::singleline(&mut rename.text)
        .id(Id::unique("rename-pane"))
        .margin(Margin::symmetric(6, 3))
        .desired_width(area.width())
        .show(&mut child);
    if !rename.started {
        rename.started = true;
        output.response.request_focus();
        let all = egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(rename.text.chars().count()),
        );
        output.state.cursor.set_char_range(Some(all));
        output.state.store(ui.ctx(), output.response.id);
    } else if !output.response.has_focus() {
        let name = rename.text.trim();
        if !name.is_empty() && !ui.input(|i| i.key_pressed(Key::Escape)) {
            spec.name = name.chars().take(60).collect();
        }
        *renaming = None;
    }
}

fn apply_visuals(ctx: &egui::Context, p: &Palette) {
    let key = Id::unique("applied-palette");
    let signature = (p.bg, p.fg, p.ansi[12]);
    if ctx.data(|d| d.get_temp(key)) == Some(signature) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(key, signature));
    let mut v = if p.is_dark() { egui::Visuals::dark() } else { egui::Visuals::light() };
    let shade = |t: f32| mix(p.bg, p.fg, t);
    v.panel_fill = p.bg;
    v.window_fill = shade(0.05);
    v.window_stroke = Stroke::new(1.0, shade(0.2));
    v.extreme_bg_color = mix(p.bg, if p.is_dark() { Color32::BLACK } else { Color32::WHITE }, 0.3);
    v.hyperlink_color = p.ansi[12];
    v.error_fg_color = p.ansi[9];
    v.selection.bg_fill = mix(p.bg, p.ansi[12], 0.45);
    v.selection.stroke = Stroke::new(1.0, p.fg);
    let w = &mut v.widgets;
    for (style, fill, text) in [
        (&mut w.noninteractive, 0.0, 0.85),
        (&mut w.inactive, 0.1, 0.95),
        (&mut w.hovered, 0.18, 1.0),
        (&mut w.active, 0.25, 1.0),
        (&mut w.open, 0.15, 1.0),
    ] {
        style.weak_bg_fill = shade(fill);
        style.bg_fill = shade(fill);
        style.fg_stroke = Stroke::new(1.0, shade(text));
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0, shade(0.18));
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.interaction.selectable_labels = false;
        s.spacing.button_padding = vec2(9.0, 5.0);
    });
}

fn run_headless(command: &str, prompt: &str) -> Result<String, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("cmd.exe");
        c.raw_arg(format!("/d /s /c \"{command}\"")).creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-lc", command]);
        c
    };
    // A neutral directory, so no project's instructions or hooks apply to this request.
    let mut child = cmd
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start Claude: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes()).map_err(|e| e.to_string())?;
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() {
        return Ok(if text.is_empty() { "Done.".into() } else { text });
    }
    let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(if error.is_empty() { text } else { error })
}

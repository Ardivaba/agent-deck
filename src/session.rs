//! One pane's program: its PTY, terminal state and activity status.

use crate::control::{HARMLESS_TOOLS, Server};
use crate::mirror::{self, Screen};
use crate::resume::{Start, is_session_id};
use crate::theme::{Config, Kind, PaneSpec, Palette};
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::Line;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Processor, Rgb};
use eframe::egui;
use std::borrow::Cow;
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Generation number and event: a restarted pane must ignore its old program's events.
pub type SessionEvent = (u64, u64, Event);

struct Shared {
    palette: Palette,
    size: WindowSize,
}

#[derive(Clone)]
pub struct Listener {
    pane: u64,
    generation: u64,
    events: Sender<SessionEvent>,
    ctx: egui::Context,
    pty: Arc<OnceLock<EventLoopSender>>,
    shared: Arc<Mutex<Shared>>,
    /// Somebody else's pane: it answers nothing, whatever stands in it.
    silent: bool,
}

impl Listener {
    fn reply(&self, text: String) {
        if let Some(pty) = self.pty.get() {
            let _ = pty.send(Msg::Input(Cow::Owned(text.into_bytes())));
        }
    }
}

impl EventListener for Listener {
    // Runs on the PTY thread. Queries are answered here so programs never wait for a frame.
    fn send_event(&self, event: Event) {
        if self.silent {
            return;
        }
        match event {
            Event::PtyWrite(text) => self.reply(text),
            Event::ColorRequest(index, format) => {
                let c = self.shared.lock().unwrap().palette.index(index);
                self.reply(format(Rgb { r: c.r(), g: c.g(), b: c.b() }));
            }
            Event::TextAreaSizeRequest(format) => {
                let size = self.shared.lock().unwrap().size;
                self.reply(format(size));
            }
            event => {
                let _ = self.events.send((self.pane, self.generation, event));
                self.ctx.request_repaint();
            }
        }
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Working,
    Idle,
    /// Finished working or rang the bell since the user last looked.
    Attention,
    /// A helper without a job: nobody is needed.
    Free,
    Exited,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Working => "working",
            Status::Idle => "idle",
            Status::Attention => "needs attention",
            Status::Free => "free",
            Status::Exited => "exited",
        }
    }
}

pub struct Session {
    pub term: Arc<FairMutex<Term<Listener>>>,
    /// None: a pane on another PC, which is only looked at.
    pty: Option<EventLoopSender>,
    /// The number of the pane's program.
    pub pid: Option<u32>,
    /// A helper's: what it started, to end with it.
    tied: Option<crate::tied::Tied>,
    /// Reads what comes from there.
    incoming: Processor,
    shared: Arc<Mutex<Shared>>,
    generation: u64,
    pub title: String,
    pub exited: Option<String>,
    attention: bool,
    was_working: bool,
    burst_start: Instant,
    last_output: Instant,
    pending_size: Option<(WindowSize, Instant)>,
    pub view: crate::view::ViewState,
}

/// How long a new size must hold before the program is told. Agents redraw everything on each
/// resize and leave the old frames in the scrollback, so a drag should cost one redraw.
const RESIZE_SETTLE: Duration = Duration::from_millis(70);
const QUIET: Duration = Duration::from_millis(1200);

impl Session {
    pub fn spawn(
        spec: &PaneSpec,
        config: &Config,
        start: &Start,
        server: Option<&Server>,
        events: Sender<SessionEvent>,
        ctx: egui::Context,
        generation: u64,
    ) -> Result<Self, String> {
        let size = WindowSize { num_lines: 30, num_cols: 100, cell_width: 8, cell_height: 16 };
        let shared = Arc::new(Mutex::new(Shared {
            palette: config.palette(spec.scheme.as_deref()),
            size,
        }));
        let listener = Listener {
            pane: spec.id,
            generation,
            events,
            ctx,
            pty: Arc::default(),
            shared: shared.clone(),
            silent: false,
        };
        let options = pty_options(spec, config, start, server).map_err(|e| e.to_string())?;
        let pty = tty::new(&options, size, spec.id)
            .map_err(|e| format!("could not start {}: {e}", spec.kind.label()))?;
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map(|p| p.get());
        #[cfg(not(windows))]
        let pid = Some(pty.child().id());
        #[cfg(windows)]
        let pty = crate::flowing::Flowing::new(pty);
        let term_config = TermConfig { scrolling_history: 20_000, ..Default::default() };
        let dims = Size { cols: size.num_cols.into(), rows: size.num_lines.into() };
        let term = Arc::new(FairMutex::new(Term::new(term_config, &dims, listener.clone())));
        let event_loop = EventLoop::new(term.clone(), listener.clone(), pty, true, false)
            .map_err(|e| e.to_string())?;
        let sender = event_loop.channel();
        let _ = listener.pty.set(sender.clone());
        event_loop.spawn();
        let mut session = Self::with(term, Some(sender), shared, generation);
        session.pid = pid;
        session.tied = pid.filter(|_| spec.helper.is_some()).and_then(crate::tied::Tied::to);
        Ok(session)
    }

    fn with(term: Arc<FairMutex<Term<Listener>>>, pty: Option<EventLoopSender>, shared: Arc<Mutex<Shared>>, generation: u64) -> Self {
        let now = Instant::now();
        Self {
            term,
            pty,
            pid: None,
            tied: None,
            incoming: Processor::new(),
            shared,
            generation,
            title: String::new(),
            exited: None,
            attention: false,
            was_working: false,
            burst_start: now,
            last_output: now - QUIET,
            pending_size: None,
            view: Default::default(),
        }
    }

    /// A pane on another PC: a terminal with no program behind it, which is only looked at.
    pub fn mirror(palette: Palette, ctx: egui::Context) -> Self {
        let size = WindowSize { num_lines: 30, num_cols: 100, cell_width: 8, cell_height: 16 };
        let shared = Arc::new(Mutex::new(Shared { palette, size }));
        let listener =
            Listener { pane: 0, generation: 0, events: channel().0, ctx, pty: Arc::default(), shared: shared.clone(), silent: true };
        let dims = Size { cols: size.num_cols.into(), rows: size.num_lines.into() };
        let term = Term::new(TermConfig { scrolling_history: 0, ..Default::default() }, &dims, listener);
        Self::with(Arc::new(FairMutex::new(term)), None, shared, 0)
    }

    pub fn is_mirror(&self) -> bool {
        self.pty.is_none()
    }

    /// What has changed over there. The size is that of the other window; ours shows it smaller if need be.
    pub fn show(&mut self, screen: &Screen) {
        if !self.is_mirror() {
            return;
        }
        let (cols, rows) = (usize::from(screen.cols).clamp(2, 1000), usize::from(screen.rows).clamp(1, 1000));
        let mut term = self.term.lock();
        if (term.columns(), term.screen_lines()) != (cols, rows) {
            term.resize(Size { cols, rows });
        }
        self.incoming.advance(&mut *term, mirror::harmless(&screen.text).as_bytes());
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        if let Some(pty) = &self.pty {
            let _ = pty.send(Msg::Input(Cow::Owned(bytes.into())));
        }
    }

    /// Send something the user typed: jumps to the bottom and doesn't count as agent activity.
    pub fn type_input(&mut self, bytes: impl Into<Vec<u8>>) {
        self.burst_start = Instant::now();
        self.attention = false;
        {
            let mut term = self.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        self.write(bytes);
    }

    pub fn paste(&mut self, text: &str) {
        let mode = self.mode();
        self.type_input(crate::input::encode_paste(text, mode));
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn set_palette(&self, palette: Palette) {
        self.shared.lock().unwrap().palette = palette;
    }

    /// Request a grid size; applied once it has stopped changing.
    pub fn resize(&mut self, cols: usize, rows: usize, cell: egui::Vec2, ctx: &egui::Context) {
        if self.is_mirror() {
            return;
        }
        let new = WindowSize {
            num_cols: cols.clamp(2, 1000) as u16,
            num_lines: rows.clamp(1, 1000) as u16,
            cell_width: cell.x.round() as u16,
            cell_height: cell.y.round() as u16,
        };
        let same = |a: &WindowSize| (a.num_cols, a.num_lines) == (new.num_cols, new.num_lines);
        if same(&self.shared.lock().unwrap().size) {
            self.pending_size = None;
            return;
        }
        match self.pending_size {
            Some((size, since)) if same(&size) => {
                let held = since.elapsed();
                if held < RESIZE_SETTLE {
                    ctx.request_repaint_after(RESIZE_SETTLE - held);
                    return;
                }
                self.pending_size = None;
                self.apply_size(new);
            }
            _ => {
                self.pending_size = Some((new, Instant::now()));
                ctx.request_repaint_after(RESIZE_SETTLE);
            }
        }
    }

    fn apply_size(&mut self, new: WindowSize) {
        self.shared.lock().unwrap().size = new;
        self.burst_start = Instant::now();
        resize_term(&mut self.term.lock(), new.num_cols.into(), new.num_lines.into());
        if let Some(pty) = &self.pty {
            let _ = pty.send(Msg::Resize(new));
        }
    }

    /// Handle an event from the PTY thread. Clipboard writes are returned to the caller.
    pub fn handle(&mut self, generation: u64, event: Event) -> Option<String> {
        if generation != self.generation {
            return None;
        }
        match event {
            Event::Wakeup => {
                let now = Instant::now();
                if now - self.last_output > QUIET {
                    self.burst_start = now;
                }
                self.last_output = now;
            }
            Event::Title(t) => self.title = t,
            Event::ResetTitle => self.title.clear(),
            Event::Bell => self.attention = true,
            Event::ClipboardStore(_, text) => return Some(text),
            Event::ChildExit(status) => {
                self.exited = Some(status.code().map_or("exited".into(), |c| format!("exited with code {c}")));
            }
            Event::Exit => {
                self.exited.get_or_insert_with(|| "exited".into());
            }
            _ => {}
        }
        None
    }

    fn working(&self) -> bool {
        if self.exited.is_some() {
            return false;
        }
        // Agents animate a spinner in the title while they work and show a star when done.
        match self.title.chars().next() {
            Some('\u{2800}'..='\u{28ff}') => return true,
            Some('✳') => return false,
            _ => {}
        }
        self.last_output.elapsed() < QUIET
            && self.last_output - self.burst_start.min(self.last_output) > Duration::from_millis(1500)
    }

    /// Recompute the status. Returns true when the pane just started needing attention.
    pub fn tick(&mut self, looked_at: bool, ctx: &egui::Context) -> bool {
        let before = self.attention;
        let working = self.working();
        if self.was_working && !working && self.exited.is_none() {
            self.attention = true;
        }
        self.was_working = working;
        if looked_at || working {
            self.attention = false;
        }
        if self.last_output.elapsed() < QUIET {
            ctx.request_repaint_after(QUIET);
        }
        self.attention && !before
    }

    pub fn status(&self) -> Status {
        if self.exited.is_some() {
            Status::Exited
        } else if self.was_working {
            Status::Working
        } else if self.attention {
            Status::Attention
        } else {
            Status::Idle
        }
    }

    /// The title without the agent's leading status symbol.
    pub fn clean_title(&self) -> &str {
        // Windows shells title themselves with their own path, which says nothing.
        if self.title.to_ascii_lowercase().ends_with(".exe") {
            return "";
        }
        self.title.trim_start_matches(|c: char| !c.is_alphanumeric() && !"/~.([".contains(c))
    }
}

fn resize_term<T: EventListener>(term: &mut Term<T>, cols: usize, rows: usize) {
    // Columns first, so the scrollback change of the second step comes from the rows alone.
    term.resize(Size { cols, rows: term.screen_lines() });
    let history = term.history_size();
    term.resize(Size { cols, rows });
    // A growing grid pulls lines back out of the scrollback. ConPTY doesn't: it keeps its screen
    // at the top and repaints it over those lines, losing them. So put them back.
    let pulled = history.saturating_sub(term.history_size());
    if cfg!(windows) && pulled > 0 && !term.mode().contains(TermMode::ALT_SCREEN) {
        let grid = term.grid_mut();
        grid.scroll_up(&(Line(0)..Line(rows as i32)), pulled);
        grid.cursor.point.line -= pulled;
        grid.saved_cursor.point.line = (grid.saved_cursor.point.line - pulled).max(Line(0));
    }
}

impl Session {
    /// End a helper's program and everything it has started. What stands in its pane stays to be read.
    pub fn end_all(&self) {
        if let Some(tied) = &self.tied {
            tied.end();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(pty) = &self.pty {
            let _ = pty.send(Msg::Shutdown);
        }
    }
}

/// An agent that asks nobody before it acts. Such a one must not be moved by words from another PC.
pub fn asks_nobody(spec: &PaneSpec, config: &Config) -> bool {
    let has = |command: &str, flags: &[&str]| flags.iter().any(|f| command.contains(f));
    // A helper is never started like that.
    match spec.kind {
        _ if spec.helper.is_some() => false,
        Kind::Shell => false,
        Kind::Claude => {
            config.claude_skip_permissions || has(&config.claude_command, &["--dangerously-skip-permissions", "bypassPermissions"])
        }
        Kind::Codex => has(&config.codex_command, &["--yolo", "--dangerously-bypass-approvals-and-sandbox", "danger-full-access"]),
    }
}

/// An agent's command line, with the flags that continue its conversation.
fn agent_command(kind: Kind, config: &Config, start: &Start) -> String {
    let session = match start {
        Start::Session(id) | Start::Say { session: id, .. } if is_session_id(id) => Some(id),
        _ => None,
    };
    match kind {
        Kind::Shell => config.shell_command.clone(),
        Kind::Claude => {
            let mut command = config.claude_command.clone();
            const SKIP: &str = "--dangerously-skip-permissions";
            if config.claude_skip_permissions && !command.contains(SKIP) {
                command = format!("{command} {SKIP}");
            }
            match (session, start) {
                (Some(id), Start::Say { new: true, .. }) => format!("{command} --session-id {id}"),
                (Some(id), _) => format!("{command} --resume {id}"),
                (None, Start::Latest) => format!("{command} --continue"),
                _ => command,
            }
        }
        Kind::Codex => match session {
            Some(id) => format!("{} resume {id}", config.codex_command),
            None => config.codex_command.clone(),
        },
    }
}

fn pty_options(
    spec: &PaneSpec,
    config: &Config,
    start: &Start,
    server: Option<&Server>,
) -> std::io::Result<tty::Options> {
    let quote = |p: &Path| format!("\"{}\"", p.display());
    let mut env = std::collections::HashMap::from([
        ("TERM".to_owned(), "xterm-256color".to_owned()),
        ("COLORTERM".to_owned(), "truecolor".to_owned()),
    ]);
    if let Some(server) = server {
        let instance = server.instance_file(Some(spec.id))?;
        env.insert("AGENT_DECK_INSTANCE".into(), instance.display().to_string());
    }
    // Agents get the window controls for this session only; no global config is touched.
    let mut config = std::borrow::Cow::Borrowed(config);
    if let Some(helper) = &spec.helper {
        let own = config.to_mut();
        (own.claude_command, own.claude_skip_permissions) = (helper.command(&own.claude_command).map_err(std::io::Error::other)?, false);
    }
    let agent = agent_command(spec.kind, &config, start);
    // Last on the line. What could end the quotes has been taken out of it, see `helpers::tidy`.
    let words = match start {
        Start::Say { words, .. } if spec.kind == Kind::Claude => format!(" \"{}\"", crate::helpers::tidy(words)),
        _ => String::new(),
    };
    let command = match (spec.kind, server) {
        (Kind::Shell, _) | (_, None) => agent,
        (Kind::Claude, Some(server)) => {
            let own: &[&str] = if spec.helper.is_some() { &["job_take", "job_result"] } else { &[] };
            let allowed = HARMLESS_TOOLS.iter().chain(own).map(|t| format!("mcp__agent-deck__{t}")).collect::<Vec<_>>().join(",");
            let mcp = server.claude_mcp_config(Some(spec.id))?;
            let settings = server.claude_settings(spec.id)?;
            format!("{agent} --mcp-config={} --settings={} --allowedTools={allowed}{words}", quote(&mcp), quote(&settings))
        }
        (Kind::Codex, Some(server)) => {
            let instance = server.instance_file(Some(spec.id))?;
            let exe = std::env::current_exe()?;
            // TOML literal strings, so Windows paths need no escaping.
            format!(
                "{agent} -c \"mcp_servers.agent-deck.command='{}'\" -c \"mcp_servers.agent-deck.args=['mcp','--instance','{}']\"",
                exe.display(),
                instance.display()
            )
        }
    };
    let shell = if cfg!(windows) {
        match spec.kind {
            Kind::Shell => {
                let (program, args) = split_program(&command);
                tty::Shell::new(program, args)
            }
            // npm installs the agents as .cmd shims, which only cmd.exe can start. /s makes it
            // strip exactly the outer quotes and leave the inner ones alone.
            _ => tty::Shell::new("cmd.exe".into(), vec!["/d /s /c".into(), format!("\"{command}\"")]),
        }
    } else {
        tty::Shell::new("/bin/sh".into(), vec!["-lc".into(), command])
    };
    Ok(tty::Options {
        shell: Some(shell),
        working_directory: spec.cwd.is_dir().then(|| spec.cwd.clone()),
        drain_on_exit: true,
        env,
        #[cfg(windows)]
        escape_args: false,
    })
}

/// Split a command line into its program, which may be quoted, and the untouched rest.
fn split_program(command: &str) -> (String, Vec<String>) {
    let command = command.trim();
    let (program, rest) = match command.strip_prefix('"').and_then(|c| c.split_once('"')) {
        Some((program, rest)) => (format!("\"{program}\""), rest),
        None => {
            let (p, r) = command.split_once(' ').unwrap_or((command, ""));
            (p.to_owned(), r)
        }
    };
    let rest = rest.trim();
    (program, if rest.is_empty() { vec![] } else { vec![rest.to_owned()] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::index::{Column, Point};

    #[test]
    fn agents_continue_their_conversation() {
        let id = "01a2a9a6-8079-7e53-b276-5ac1675dc49d";
        let mut config = Config::default();
        let run = |c: &Config, kind, start: Start| agent_command(kind, c, &start);
        assert_eq!(run(&config, Kind::Claude, Start::Fresh), "claude");
        assert_eq!(run(&config, Kind::Codex, Start::Session(id.into())), format!("codex resume {id}"));
        assert_eq!(run(&config, Kind::Claude, Start::Session("x & calc".into())), "claude");
        config.claude_skip_permissions = true;
        let skip = "claude --dangerously-skip-permissions";
        assert_eq!(run(&config, Kind::Claude, Start::Latest), format!("{skip} --continue"));
        assert_eq!(run(&config, Kind::Claude, Start::Session(id.into())), format!("{skip} --resume {id}"));
        config.claude_command = skip.into();
        assert_eq!(run(&config, Kind::Claude, Start::Fresh), skip);
        config.claude_skip_permissions = false;
        let pane = |kind, helper| PaneSpec {
            id: 1,
            kind,
            cwd: "x".into(),
            name: "x".into(),
            color: None,
            scheme: None,
            font_family: None,
            font_size: None,
            session: None,
            private: false,
            helper,
        };
        let helper = crate::helpers::Helper { number: 1, line: "x".into(), job: None };
        assert!(asks_nobody(&pane(Kind::Claude, None), &config));
        assert!(!asks_nobody(&pane(Kind::Codex, None), &config) && !asks_nobody(&pane(Kind::Shell, None), &config));
        assert!(!asks_nobody(&pane(Kind::Claude, Some(helper.clone())), &config));
        assert!(!asks_nobody(&pane(Kind::Claude, None), &Config::default()));
        // A helper's whole command: no leave to do anything, its words last and within quotes.
        let start = Start::Say { session: id.into(), new: true, words: "Take it & \"run\" %PATH%".into() };
        let options = pty_options(&pane(Kind::Claude, Some(helper)), &config, &start, None).unwrap();
        let text = format!("{options:?}");
        assert!(text.contains(&format!("claude --permission-mode auto --session-id {id}")) && !text.contains("dangerously"), "{text}");
    }

    #[test]
    fn split_program_handles_quotes() {
        assert_eq!(split_program("pwsh -NoLogo -x"), ("pwsh".into(), vec!["-NoLogo -x".into()]));
        assert_eq!(split_program("\"C:\\a b\\x.exe\""), ("\"C:\\a b\\x.exe\"".into(), vec![]));
    }

    fn spawn(command: &str) -> (Session, std::sync::mpsc::Receiver<SessionEvent>) {
        let config = Config { shell_command: command.into(), ..Default::default() };
        let spec = PaneSpec {
            id: 1,
            kind: Kind::Shell,
            cwd: std::env::temp_dir(),
            name: "t".into(),
            color: None,
            scheme: None,
            font_family: None,
            font_size: None,
            session: None,
            private: false,
            helper: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        (Session::spawn(&spec, &config, &Start::Fresh, None, tx, egui::Context::default(), 3).unwrap(), rx)
    }

    #[test]
    fn resizing_keeps_the_scrollback() {
        let (mut s, _rx) = spawn(if cfg!(windows) {
            "powershell.exe -NoProfile -Command \"1..120 | % { 'n' + $_ }; Start-Sleep 5\""
        } else {
            "for i in $(seq 120); do echo n$i; done; sleep 5"
        });
        let numbers = |s: &Session| -> Vec<u32> {
            let term = s.term.lock();
            let text = term.bounds_to_string(
                Point::new(term.topmost_line(), Column(0)),
                Point::new(term.bottommost_line(), term.last_column()),
            );
            text.lines().filter_map(|l| l.trim().strip_prefix('n')?.parse().ok()).collect()
        };
        let all: Vec<u32> = (1..=120).collect();
        let start = Instant::now();
        while numbers(&s) != all {
            assert!(start.elapsed() < Duration::from_secs(15), "{:?}", numbers(&s));
            std::thread::sleep(Duration::from_millis(50));
        }
        for (cols, rows) in [(100, 14), (100, 40), (70, 22), (90, 45)] {
            s.apply_size(WindowSize { num_lines: rows, num_cols: cols, cell_width: 8, cell_height: 16 });
            std::thread::sleep(Duration::from_millis(500));
            assert_eq!(numbers(&s), all, "after resizing to {cols}x{rows}");
        }
    }

    #[test]
    fn runs_a_real_program_through_the_pty() {
        let (mut s, rx) =
            spawn(if cfg!(windows) { "cmd.exe /d /c echo pty-works" } else { "echo pty-works" });
        while s.exited.is_none() {
            let (_, generation, event) = rx.recv_timeout(Duration::from_secs(20)).expect("program exits");
            s.handle(generation, event);
        }
        let term = s.term.lock();
        let text: String = term.grid().display_iter().map(|c| c.c).collect();
        assert!(text.contains("pty-works"), "{text:?}");
    }
}

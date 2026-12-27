//! What one sees of the link to the other PC: the sign in the toolbar, the window that connects the two,
//! and the conversation with the taskmaster.

use crate::helping::{self, Do};
use crate::link::{Link, Notes, Spoken, State};
use crate::theme::{Palette, mix};
use eframe::egui::{
    self, Align, Align2, Button, Color32, CursorIcon, FontId, Frame, Key, Layout, Margin, Modifiers, RichText, Stroke, StrokeKind, Ui, pos2,
};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const I_TALK: &str = "\u{f0b79}";
const I_LINK: &str = "\u{f0339}";
const I_CLOSE: &str = "\u{ea76}";
const I_COPY: &str = "\u{ebcc}";
const I_FOLDER: &str = "\u{f07c}";

/// Lines of the conversation that are drawn; the older ones stay in its files.
const LINES: usize = 300;
/// How long a second click on "Forget" counts.
const SURE: Duration = Duration::from_secs(4);

/// A broken line is only spoken of when it takes longer than this.
const MOMENT: Duration = Duration::from_secs(8);

/// What a folder is chosen for.
#[derive(Clone, Copy)]
enum Pick {
    Helper,
    Talk,
    Notes,
}

pub struct Together {
    link: Link,
    window: bool,
    name: String,
    code: String,
    said: String,
    wrong: Option<String>,
    forget: Option<Instant>,
    /// A folder is being chosen, and what for.
    folder: Option<(Pick, Receiver<Option<PathBuf>>)>,
    /// The window shows what the other PC may do here, not how the two are connected.
    helping: bool,
    /// What a second click would take away there.
    sure: Option<String>,
    /// The questions that have been seen.
    asked: Vec<String>,
    copied: Option<Instant>,
}

/// "ardi" is written in small letters between the PCs, and shown as a name.
pub fn called(name: &str) -> String {
    let mut letters = name.chars();
    letters.next().map_or_else(String::new, |c| c.to_uppercase().chain(letters).collect())
}

/// One's own things are blue and the other's orange, on both PCs.
pub fn mine(p: &Palette) -> Color32 {
    p.ansi[12]
}
pub fn theirs(p: &Palette) -> Color32 {
    mix(p.ansi[11], p.ansi[9], 0.45)
}

impl Together {
    pub fn new(link: Link) -> Self {
        Self { link, window: false, name: String::new(), code: String::new(), said: String::new(), wrong: None, forget: None, folder: None, helping: false, sure: None, asked: Vec::new(), copied: None }
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    /// The name of the other one, once there is one.
    pub fn other(&self) -> Option<String> {
        match self.link.state() {
            State::Waiting { name } | State::Connected { name } => Some(called(&name)),
            _ => None,
        }
    }

    /// The line has just broken and is being called again: mostly it is back before anyone needs to know.
    pub fn moment(&self) -> bool {
        self.link.broken().is_some_and(|since| since < MOMENT)
    }

    /// That a new version waits until nobody works here; laid out from the right. A line that stays, not a toast.
    pub fn restart(&self, ui: &mut Ui, palette: &Palette) {
        let Some(why) = self.restart_line() else { return };
        if ui.button(RichText::new("Not now").size(13.0)).on_hover_text("Leave it for the next time Agent Deck is started").clicked() {
            self.link.stop();
        }
        ui.add(egui::Label::new(RichText::new(&why).size(13.0).color(palette.ansi[11])).truncate()).on_hover_text(&why);
    }

    fn restart_line(&self) -> Option<String> {
        #[cfg(debug_assertions)]
        if std::env::var("AGENT_DECK_DEMO").is_ok_and(|d| d == "restart") {
            return Some("Agent Deck has a new version. It starts again by itself as soon as nobody works here".into());
        }
        self.link.restart()
    }

    /// The link's sign and the button of the conversation; laid out from the right.
    pub fn sign(&mut self, ui: &mut Ui, palette: &Palette, talk: &mut bool) {
        let dim = mix(palette.fg, palette.bg, 0.45);
        let (dot, color, text, tip) = match self.link.state() {
            State::Connected { name } => ("●", palette.ansi[10], called(&name), format!("Connected to {}", called(&name))),
            State::Waiting { name } if self.moment() => {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
                ("○", palette.ansi[11], "A moment…".into(), format!("The line to {} broke and is being called again", called(&name)))
            }
            State::Waiting { name } => {
                let name = called(&name);
                ("○", palette.ansi[11], format!("Waiting for {name}"), format!("{name}'s Agent Deck isn't open, or their PC is off"))
            }
            State::Showing { .. } => ("○", palette.ansi[11], "Waiting for the code".into(), "The other PC has to type the code".into()),
            State::Calling => ("○", palette.ansi[11], "Calling…".into(), "Asking the other PC".into()),
            State::Off if !self.link.paired() => ("○", dim, "Not connected".into(), "Connect with another Agent Deck".into()),
            State::Off => ("○", dim, "Link off".into(), "The link to the other PC is switched off".into()),
        };
        let mut job = egui::text::LayoutJob::default();
        let font = |size| egui::TextFormat::simple(FontId::proportional(size), color);
        job.append(&format!("{dot} "), 0.0, font(12.0));
        job.append(&text, 0.0, egui::TextFormat::simple(FontId::proportional(13.0), if color == dim { dim } else { palette.fg }));
        let helper = self.link.helper();
        let asks = !helper.asks.is_empty();
        if asks || helper.running.is_some() {
            let (what, color) = if asks { ("asks", palette.ansi[11]) } else { ("runs a test", palette.ansi[10]) };
            job.append(&format!("  {what}"), 0.0, egui::TextFormat::simple(FontId::proportional(13.0), color));
        }
        let tip = if asks { "Something waits for your answer".to_owned() } else { tip };
        if ui.add(Button::new(job).frame(false)).on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.window = !self.window;
            self.helping |= asks || helper.running.is_some();
        }

        let new = if *talk { 0 } else { self.link.unseen() };
        let label = if new > 0 { format!("{I_TALK} {new}") } else { I_TALK.to_owned() };
        let label = RichText::new(label).size(16.0).color(if new > 0 { palette.ansi[11] } else if *talk { palette.fg } else { dim });
        let tip = if new > 0 { "New from the taskmaster" } else { "Talk with the taskmaster" };
        if ui.add(Button::new(label).frame(false)).on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand).clicked() {
            *talk = !*talk;
        }
    }

    /// The window that connects the two PCs, and shows how it stands.
    pub fn window(&mut self, ctx: &egui::Context, palette: &Palette) {
        if let Some((pick, folder)) = self.folder.as_ref().and_then(|(p, f)| Some((*p, f.try_recv().ok()?))) {
            self.folder = None;
            if let Some(folder) = folder {
                match pick {
                    Pick::Helper => self.link.add_folder(folder),
                    Pick::Talk => self.link.set_talk_folder(Some(folder)),
                    // On the PC with the taskmaster each of the two is a tick of its own; on the other one choosing it is the yes.
                    Pick::Notes => {
                        let was = self.link.notes();
                        let new = was.folder.is_none() && self.link.here();
                        self.link.set_notes(Notes { folder: Some(folder), tasks: was.tasks || new, mine: was.mine || new });
                    }
                }
            }
        }
        if !self.window {
            return;
        }
        let mut open = true;
        let screen = ctx.content_rect();
        // In a small window: less room above it, and never wider than the window.
        let top = if screen.height() < 620.0 { 42.0 } else { 90.0 };
        let above = pos2(screen.center().x, screen.min.y + top);
        let wide = |most: f32| most.min(screen.width() - 44.0).max(200.0);
        egui::Window::new("The other PC").pivot(Align2::CENTER_TOP).default_pos(above).default_height(screen.height() - top - 12.0).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            let helper = self.link.helper();
            let state = self.link.state();
            let other = self.other();
            let both = helper.here && other.is_some();
            self.helping &= both;
            ui.set_width(wide(if self.helping { 600.0 } else { 430.0 }));
            ui.spacing_mut().item_spacing.y = 8.0;
            if let (true, Some(other)) = (both, &other) {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.helping, false, "Connection");
                    ui.selectable_value(&mut self.helping, true, format!("What {other} may do here"));
                });
                ui.separator();
                if self.helping {
                    egui::ScrollArea::vertical().max_height((screen.height() - top - 125.0).max(80.0)).auto_shrink([false, true]).show(ui, |ui| {
                        ui.set_width(wide(600.0) - 15.0);
                        for what in helping::page(ui, palette, other, &helper, &mut self.sure) {
                            self.help(what, ui.ctx());
                        }
                        helping::jobs(ui, palette, &self.link.jobs());
                    });
                    if let Some(why) = self.link.trouble() {
                        ui.colored_label(palette.ansi[9], why);
                    }
                    return;
                }
            }
            match &state {
                State::Connected { name } => self.paired(ui, palette, &called(name), true),
                State::Waiting { name } => self.paired(ui, palette, &called(name), false),
                State::Showing { code, until, tries } => self.showing(ui, palette, code, *until, *tries),
                State::Calling => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Asking the other PC…");
                    });
                    if ui.button("Cancel").clicked() {
                        self.link.cancel();
                    }
                }
                State::Off if self.link.paired() => self.switched_off(ui, palette),
                State::Off => self.unpaired(ui, palette),
            }
            if other.is_some() {
                helping::jobs(ui, palette, &self.link.jobs());
            }
            if let Some(why) = self.wrong.clone().or_else(|| self.link.trouble()) {
                ui.colored_label(palette.ansi[9], why);
            }
        });
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            open = false;
        }
        self.window = open;
    }

    fn switched_off(&mut self, ui: &mut Ui, palette: &Palette) {
        ui.label("The link is switched off. Nothing goes in or out.");
        ui.horizontal(|ui| {
            if ui.button("Switch it on").clicked() {
                self.link.set_on(true);
            }
            self.forget(ui, palette, "the other PC");
        });
    }

    /// Unpair; only with a second click.
    fn forget(&mut self, ui: &mut Ui, palette: &Palette, name: &str) {
        let sure = self.forget.is_some_and(|t| t.elapsed() < SURE);
        let label = if sure { RichText::new(format!("Really forget {name}?")).color(palette.ansi[9]) } else { RichText::new(format!("Forget {name}")) };
        if ui.button(label).on_hover_text("You would need a new code to connect again").clicked() {
            if sure {
                self.link.forget();
            }
            self.forget = if sure { None } else { Some(Instant::now()) };
        }
    }

    fn unpaired(&mut self, ui: &mut Ui, palette: &Palette) {
        let known = self.link.name();
        ui.label("Connect your Agent Deck with your friend's: both of you then have the same conversation with the taskmaster.");
        ui.horizontal(|ui| {
            ui.label("This PC is called");
            if self.name.is_empty() {
                self.name.clone_from(&known);
            }
            let edit = egui::TextEdit::singleline(&mut self.name).hint_text("your name").desired_width(150.0).char_limit(16);
            if ui.add(edit).changed() {
                self.wrong = None;
            }
        });
        ui.separator();
        ui.label(RichText::new("On the PC that gives out jobs").strong());
        ui.horizontal(|ui| {
            if ui.button("Show a code").clicked() && self.names() {
                self.link.show_code();
            }
            ui.colored_label(mix(palette.fg, palette.bg, 0.35), "Your friend types it on their PC.");
        });
        ui.separator();
        ui.label(RichText::new("On the other PC").strong());
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.code).hint_text("the whole line your friend sees").desired_width(290.0).font(egui::TextStyle::Monospace);
            let field = ui.add(edit);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = !self.code.trim().is_empty();
            if (ui.add_enabled(ready, Button::new("Connect")).clicked() || enter && ready) && self.names() {
                self.link.enter_code(self.code.trim());
                self.code.clear();
            }
        });
    }

    /// The name has to be known before the two can meet.
    fn names(&mut self) -> bool {
        if self.name.trim().is_empty() {
            self.wrong = Some("Say first what this PC is called: your name".into());
            return false;
        }
        self.wrong = self.link.set_name(&self.name).err();
        self.wrong.is_none()
    }

    fn showing(&mut self, ui: &mut Ui, palette: &Palette, code: &str, until: Instant, tries: u8) {
        ui.label("Your friend types this line on their PC, in the same window:");
        Frame::new().fill(palette.bg).stroke(Stroke::new(1.0, mix(palette.bg, palette.fg, 0.3))).corner_radius(6).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(code).monospace().size(20.0).color(palette.ansi[11]));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let done = self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                    if ui.button(if done { "Copied".to_owned() } else { format!("{I_COPY} Copy") }).clicked() {
                        ui.ctx().copy_text(code.to_owned());
                        self.copied = Some(Instant::now());
                    }
                });
            });
        });
        let left = until.saturating_duration_since(Instant::now()).as_secs();
        let tries = if tries == 1 { "1 try".to_owned() } else { format!("{tries} tries") };
        ui.horizontal(|ui| {
            ui.weak(format!("It works for {}:{:02} more, once, and with {tries} at most.", left / 60, left % 60));
        });
        if ui.button("Cancel").clicked() {
            self.link.cancel();
        }
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    fn paired(&mut self, ui: &mut Ui, palette: &Palette, name: &str, here: bool) {
        ui.horizontal(|ui| {
            ui.colored_label(if here { palette.ansi[10] } else { palette.ansi[11] }, if here { "●" } else { "○" });
            ui.label(RichText::new(if here { format!("Connected to {name}") } else if self.moment() { "A moment…".into() } else { format!("Waiting for {name}") }).size(16.0).strong());
        });
        if !here {
            ui.label(format!("It goes on by itself as soon as {name}'s Agent Deck is open."));
        }
        ui.separator();
        ui.horizontal(|ui| {
            let folder = self.link.talk_folder();
            let label = folder.as_ref().map_or_else(|| "not chosen".to_owned(), |f| f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into()));
            ui.label("Conversation folder:");
            let shown = ui.weak(label);
            if let Some(f) = &folder {
                shown.on_hover_text(f.display().to_string());
            }
            if ui.button(format!("{I_FOLDER} Choose…")).clicked() {
                self.pick(ui.ctx(), Pick::Talk);
            }
        });
        ui.weak("Only needed on the PC where the taskmaster works.");
        ui.separator();
        self.notes(ui, name);
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Switch the link off").on_hover_text("Nothing goes in or out until you switch it on again").clicked() {
                self.link.set_on(false);
            }
            self.forget(ui, palette, name);
        });
    }

    /// The folder in which the game keeps notes and tasks, and what of it goes over.
    fn notes(&mut self, ui: &mut Ui, name: &str) {
        let mut notes = self.link.notes();
        let was = notes.clone();
        ui.horizontal(|ui| {
            ui.label("The game's notes:");
            match &notes.folder {
                Some(f) => {
                    let short = f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into());
                    ui.weak(short).on_hover_text(f.display().to_string());
                }
                None => {
                    ui.weak("not shared");
                }
            }
            if ui.button(format!("{I_FOLDER} Choose…")).clicked() {
                self.pick(ui.ctx(), Pick::Notes);
            }
            if notes.folder.is_some() && ui.button("Stop").on_hover_text("Nothing comes and nothing goes. What is there stays").clicked() {
                notes = Notes::default();
            }
        });
        if notes.folder.is_some() {
            let tasks = if self.link.here() { format!("Take the tasks and questions from {name}") } else { format!("Send the tasks and questions to {name}") };
            ui.checkbox(&mut notes.tasks, tasks);
            ui.checkbox(&mut notes.mine, format!("Send what is written on this PC to {name}, with its pictures"));
            let left = self.link.notes_to_come();
            if left > 0 {
                ui.weak(format!("{left} {} still to come from {name}", if left == 1 { "file" } else { "files" }));
            }
        } else {
            ui.weak("Choose the folder, and both of you see the same tasks, also when each plays alone.");
        }
        if notes != was {
            self.link.set_notes(notes);
        }
    }

    fn help(&mut self, what: Do, ctx: &egui::Context) {
        match what {
            Do::ChooseFolder => self.pick(ctx, Pick::Helper),
            Do::RemoveFolder(name) => self.link.remove_folder(&name),
            Do::Allow(test) => self.link.allow_test(&test),
            Do::TakeBack(name) => self.link.forget_test(&name),
            Do::TestsByItself(on) => self.link.set_tests_by_itself(on),
            Do::UpdatesByItself(on) => self.link.set_updates_by_itself(on),
            Do::Answer(id, yes) => self.link.answer(&id, yes),
            Do::Stop => self.link.stop(),
        }
    }

    /// Is there a question that wasn't there before? Then the window may call its user.
    pub fn new_question(&mut self) -> bool {
        let now: Vec<String> = self.link.helper().asks.into_iter().map(|a| a.id).collect();
        let new = now.iter().any(|id| !self.asked.contains(id));
        self.asked = now;
        new
    }

    fn pick(&mut self, ctx: &egui::Context, pick: Pick) {
        if self.folder.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let start = match pick {
            Pick::Helper => None,
            Pick::Talk => self.link.talk_folder(),
            Pick::Notes => self.link.notes().folder.or_else(|| self.link.talk_folder()),
        };
        let ctx = ctx.clone();
        // On its own thread, so the terminals stay live while the dialog is open.
        std::thread::spawn(move || {
            let title = match pick {
                Pick::Helper => "A folder the other PC may bring up to date",
                Pick::Talk => "The folder with chat.json and said.json",
                Pick::Notes => "The folder in which the game keeps its notes",
            };
            let dialog = rfd::FileDialog::new().set_title(title);
            let _ = tx.send(if let Some(s) = start { dialog.set_directory(s) } else { dialog }.pick_folder());
            ctx.request_repaint();
        });
        self.folder = Some((pick, rx));
    }

    /// The conversation: the same one on both PCs and in the game.
    pub fn talk(&mut self, ui: &mut Ui, palette: &Palette, talk: &mut bool) {
        let dim = mix(palette.fg, palette.bg, 0.45);
        self.link.seen();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Taskmaster").size(15.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(Button::new(I_CLOSE).frame(false)).on_hover_text("Hide the conversation").clicked() {
                    *talk = false;
                }
            });
        });
        let (lines, unsent) = (self.link.talk(), self.link.unsent());
        let me = self.link.name();
        // Below: what one writes. It is laid out first, so that the conversation gets the rest.
        egui::Panel::bottom("said").frame(Frame::new().inner_margin(Margin { top: 8, bottom: 8, left: 0, right: 0 })).show_separator_line(false).show(ui, |ui| {
            let can = self.other().is_some() || self.link.talk_folder().is_some();
            let edit = egui::TextEdit::multiline(&mut self.said)
                .hint_text(if can { "Write to the taskmaster. Enter sends it." } else { "Connect first" })
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(10, 8))
                .return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter));
            let field = ui.add_enabled(can, edit);
            let edge = if field.has_focus() { mine(palette) } else { mix(palette.bg, palette.fg, 0.25) };
            ui.painter().rect_stroke(field.rect, 6.0, Stroke::new(1.0, edge), StrokeKind::Inside);
            // Not `has_focus()`, which is also false while the window isn't the active one.
            let writing = ui.memory(|m| m.has_focus(field.id));
            if writing && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) && !self.said.trim().is_empty() {
                self.link.say(self.said.trim());
                self.said.clear();
            }
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            if lines.is_empty() && unsent.is_empty() {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    let connected = matches!(self.link.state(), State::Connected { .. });
                    ui.weak(if connected { "Nobody has said anything yet." } else { "The conversation shows up here when the two PCs are connected." });
                    if !connected && ui.button(format!("{I_LINK} Connect…")).clicked() {
                        self.window = true;
                    }
                });
                return;
            }
            egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                let from = lines.len().saturating_sub(LINES);
                if from > 0 {
                    ui.vertical_centered(|ui| ui.weak(format!("{from} older lines")));
                }
                let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                let mut before: Option<&Spoken> = None;
                for (line, sent) in lines[from..].iter().map(|l| (l, true)).chain(unsent.iter().map(|l| (l, false))) {
                    let own = !sent || !me.is_empty() && line.from.to_lowercase().starts_with(&me);
                    let color = if own { mine(palette) } else if line.person { theirs(palette) } else { palette.ansi[11] };
                    // Somebody who goes on talking within the same ten minutes isn't named again.
                    if before.is_none_or(|b| b.from != line.from || b.time.get(..15) != line.time.get(..15)) {
                        ui.add_space(9.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(called(&line.from)).strong().color(color));
                            let (day, clock) = (line.time.get(..10).unwrap_or(""), line.time.get(11..16).unwrap_or(&line.time));
                            let when = if day == today || day.is_empty() { clock.to_owned() } else { format!("{}.{}. {clock}", &day[8..], &day[5..7]) };
                            ui.label(RichText::new(when).size(11.0).color(dim));
                        });
                    }
                    let text = RichText::new(&line.text).size(13.5).color(if sent { palette.fg } else { dim });
                    ui.add(egui::Label::new(text).wrap().selectable(true));
                    if !sent {
                        ui.label(RichText::new("not sent yet").size(11.0).color(dim));
                    }
                    before = Some(line);
                }
                ui.add_space(6.0);
            });
        });
    }
}

/// Only in test builds: two links inside this PC that talk to each other, to try and to picture the window
/// without a second PC. `AGENT_DECK_DEMO` says what to show: unpaired, code, talk, wait, panes, private, helper.
#[cfg(debug_assertions)]
pub struct Demo {
    pub what: String,
    friend: Option<Link>,
    entered: bool,
    entered_page: bool,
    /// The round of the made-up screen that was sent last.
    shown: Option<u32>,
    names: String,
    started: Instant,
}

#[cfg(debug_assertions)]
impl Demo {
    pub fn start(ctx: &egui::Context) -> Option<(Self, Together)> {
        let what = std::env::var("AGENT_DECK_DEMO").ok()?;
        let home = PathBuf::from(std::env::var_os("AGENT_DECK_CONFIG").expect("a demo needs its own AGENT_DECK_CONFIG")).with_file_name("demo");
        let _ = std::fs::remove_dir_all(&home);
        let talk = home.join("talk");
        std::fs::create_dir_all(&talk).unwrap();
        let day = chrono::Local::now().format("%Y-%m-%d").to_string();
        let line = |id: &str, from: &str, text: &str, time: &str| serde_json::json!({"id": id, "from": from, "text": text, "time": format!("{day} {time}")});
        let chat = [
            line("m1", "taskmaster", "Good evening. The version for Ardi's graphics card is ready. Both of you: please close the game once and start it again.", "19:40:02"),
            line("m2", "taskmaster", "It is running on Ardi's PC. No crash in six rooms so far.", "19:52:40"),
            line("m3", "taskmaster", "The new staffs come right after it. There is a switch in the testing room: \"New staffs: on / off\".", "19:53:05"),
        ];
        let said = [
            line("said-1", "Erki", "im closing it now", "19:41:10"),
            line("said-2", "Ardi", "Same. Starting it again.", "19:42:31"),
            line("said-3", "Erki", "we could see each others terminals on the left side of the agent deck", "19:55:12"),
        ]
        .map(|mut v| {
            v["player"] = v["from"].take();
            v
        });
        std::fs::write(talk.join("chat.json"), serde_json::json!({"messages": chat}).to_string()).unwrap();
        std::fs::write(talk.join("said.json"), serde_json::json!({"said": said}).to_string()).unwrap();
        // A port of its own, so that two tries at the same time don't take each other's.
        let port = 40_000 + (std::process::id() % 20_000) as u16;
        for pc in ["erki", "ardi"] {
            std::fs::create_dir_all(home.join(pc)).unwrap();
            std::fs::write(home.join(pc).join("link.json"), serde_json::json!({"port": port}).to_string()).unwrap();
        }
        let link = Link::start_at(ctx.clone(), home.join("erki"), true);
        let friend = Link::start_at(ctx.clone(), home.join("ardi"), true);
        std::thread::sleep(Duration::from_millis(400));
        if what != "unpaired" {
            let _ = link.set_name("erki");
            let _ = friend.set_name("ardi");
            link.set_talk_folder(Some(talk));
            link.show_code();
        }
        let mut together = Together::new(link);
        together.window = !matches!(what.as_str(), "talk" | "panes" | "private" | "restart");
        Some((Self { what, friend: Some(friend), entered: false, entered_page: false, shown: None, names: String::new(), started: Instant::now() }, together))
    }

    pub fn step(&mut self, together: &mut Together) {
        if let Some(why) = together.link.trouble() {
            eprintln!("{:?}: {why}", together.link.state());
        }
        if matches!(self.what.as_str(), "code" | "unpaired") {
            return;
        }
        if let (State::Showing { code, .. }, Some(friend), false) = (together.link.state(), &self.friend, self.entered) {
            friend.enter_code(&code);
            self.entered = true;
        }
        if matches!(self.what.as_str(), "panes" | "private") && let Some(friend) = &self.friend {
            use crate::link::{Card, Screen};
            use crate::theme::Kind;
            let card = |id, kind, name: &str, color: &str, status: &str, title: &str| Card { id, kind, name: name.into(), color: Some(color.into()), status: status.into(), title: title.into() };
            // ("private": after four seconds each side takes back what the other one is looking at)
            let over = self.what == "private" && self.started.elapsed() > Duration::from_secs(5);
            let mut cards = vec![
                card(1, Kind::Claude, "Engine", "teal", "working", "Look into the crash on the RTX 4090"),
                card(2, Kind::Codex, "Icons", "pink", "turn", "35 potions are painted"),
                card(3, Kind::Shell, "Shell", "yellow", "idle", ""),
            ];
            if over {
                cards.remove(0);
            }
            friend.set_panes(cards);
            let names = friend.theirs().iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(", ");
            if names != self.names {
                eprintln!("the other one sees: [{names}]");
                self.names = names;
            }
            if let Some(id) = friend.theirs().first().map(|c| c.id).filter(|_| !over) {
                friend.watch(vec![id]);
            }
            while let Some(s) = friend.next_screen() {
                eprintln!("and gets of pane {}: {} letters", s.pane, s.text.len());
            }
            for (pane, round) in friend.watched() {
                if self.shown != Some(round) {
                    self.shown = Some(round);
                    let text = "\x1b[0m\x1b[?7l\x1b[2J\x1b[2;3H\x1b[1mEngine\x1b[0m  \x1b[2m~/agpu\x1b[0m\x1b[4;3H\x1b[36m>\x1b[0m why does it lose the device when a room begins?\x1b[6;3H\x1b[32m\u{25cf}\x1b[0m The tables that are written into each program grew from 22 to 38 KB.\x1b[7;5HThe card reads them at run time; ours forgave it, the 4090 didn't.\x1b[9;3H\x1b[32m\u{25cf}\x1b[0m \x1b[1mEdit\x1b[0m(tools/fixed.py)\x1b[10;5H\x1b[2m\u{2514}\x1b[0m \x1b[42;30m + SIM, EACH, ONE = 22.5, 26.5, 3.5 \x1b[0m\x1b[12;3H\x1b[33m\u{273b} Measuring every program\u{2026}\x1b[0m \x1b[2m(48s)\x1b[0m\x1b[14;1H\x1b[2m\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\x1b[0m\x1b[15;3H> \x1b[15;5H\x1b[?25h";
                    friend.send_screen(Screen { pane, cols: 110, rows: 32, text: text.into() });
                }
            }
        }
        if self.what == "helper" && !self.entered_page && together.other().is_some() {
            self.entered_page = true;
            together.helping = true;
        }
        if self.what == "wait" && matches!(together.link.state(), State::Connected { .. }) {
            self.friend = None;
        }
    }
}

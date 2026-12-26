//! The helpers' panes: the question before they are started, and who begins which job.

use super::*;
use crate::helpers::{self, For, Helper, Wish};
use crate::link::Job;
use crate::link::settings::home;

/// Test builds don't want to wait.
fn after(time: Duration) -> Duration {
    let haste = cfg!(debug_assertions) && std::env::var_os("AGENT_DECK_HASTE").is_some();
    if haste { Duration::from_secs(15) } else { time }
}

/// A helper that hasn't taken its job after this time is started for it once more.
const AGAIN: Duration = Duration::from_secs(600);
/// One that has taken a job and then does nothing for so long is free again; its job is answered as unclear, and what
/// it has started ends. While a program of its own still runs, it waits for that, three times as long at most.
const STANDS: Duration = Duration::from_secs(3600);
/// One whose Claude has ended with the job in its hands.
const GONE: Duration = Duration::from_secs(60);
/// Shown in a helper's pane until the first one's folder is trusted.
const WAITS: &str = "Starts when you have said in the first helper that you trust the folder";
/// Shown until this window has the link. In a second window beside the one that has it, it stays so.
const LINK: &str = "Helpers work in the window that has the link to the other PC";

/// The pane isn't broken: its helper has only not been started yet.
pub(super) fn waits(why: &str) -> bool {
    why == WAITS || why == LINK
}

/// Nobody has typed for so long, if the pane is the one in use.
const HANDS_OFF: Duration = Duration::from_secs(60);

/// One that stands still in the middle of a job for so long needs somebody.
const CALLS: Duration = Duration::from_secs(6);

/// What it means that a helper isn't working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stands {
    /// Not known yet, or somebody has seen it.
    Still,
    /// It has no job, or has answered it.
    Free,
    /// It has stopped before it was done, or asks something.
    Calls,
}

impl Stands {
    fn new(free: bool, attention: bool, since: Duration) -> Self {
        if free {
            Self::Free
        } else if attention && since > CALLS {
            Self::Calls
        } else {
            Self::Still
        }
    }

    pub(super) fn status(self, own: Status) -> Status {
        match (own, self) {
            (Status::Working | Status::Exited, _) => own,
            (_, Self::Free) => Status::Free,
            (_, Self::Calls) => Status::Attention,
            _ => Status::Idle,
        }
    }
}

/// "Start 4 helpers?"
pub(super) struct Question {
    wish: Wish,
    /// Panes that have a helper's name already but aren't one, and whether to make them one.
    there: Vec<(PaneId, u8, bool)>,
}

impl App {
    fn helper_numbers(&self) -> Vec<u8> {
        self.panes.values().filter_map(|p| p.spec.helper.as_ref()).map(|h| h.number).collect()
    }

    /// Called every two seconds.
    pub(super) fn look_after_helpers(&mut self, ctx: &egui::Context) {
        if !self.together.link().holds() {
            return;
        }
        let here = self.together.link().here();
        let wish = helpers::take_wish(&home());
        if wish.is_some() && !here {
            self.say("Helpers do the other PC's jobs. Link this PC first, as the one that takes the jobs");
        }
        if !here {
            return;
        }
        if let Some(wish) = wish {
            // Else what is saved next would take the place of the panes that wait to be reopened.
            if self.panes.is_empty() {
                self.restore_workspace(ctx);
            }
            let numbers = self.helper_numbers();
            let named = |p: &Pane| (1..=wish.count).find(|n| p.spec.helper.is_none() && p.spec.name.eq_ignore_ascii_case(&helpers::name(*n)));
            let there = self.panes.values().filter_map(|p| Some((p.spec.id, named(p)?, false))).collect();
            if (1..=wish.count).all(|n| numbers.contains(&n)) {
                self.say("All of these helpers are there already");
            } else {
                self.question = Some(Question { wish, there });
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
        self.start_waiting(ctx);
        self.begin_jobs(ctx);
    }

    /// A pane for a helper that is started later, see `start_waiting`.
    pub(super) fn helper_waits(&mut self, spec: PaneSpec) {
        self.next_id = self.next_id.max(spec.id + 1);
        let pane = Pane {
            session: Err(LINK.to_owned()),
            started: SystemTime::now(),
            close_armed: None,
            asks_nobody: false,
            stands_since: Instant::now(),
            stands: Stands::Still,
            spec,
        };
        self.panes.insert(pane.spec.id, pane);
    }

    /// This window has the link: start those that wait. Of a folder nobody has trusted yet only the first, so
    /// that Claude asks once.
    fn start_waiting(&mut self, ctx: &egui::Context) {
        let trusted = self.trusted();
        let mut asking: Vec<PathBuf> = self.panes.values().filter(|p| p.spec.helper.is_some() && p.session.is_ok()).map(|p| p.spec.cwd.clone()).collect();
        let mut waiting: Vec<(u8, PaneSpec)> =
            self.panes.values().filter(|p| p.session.as_ref().is_err_and(|e| waits(e))).filter_map(|p| Some((p.spec.helper.as_ref()?.number, p.spec.clone()))).collect();
        waiting.sort_by_key(|(number, _)| *number);
        for (_, spec) in waiting {
            if trusted.contains(&spec.cwd) || !asking.contains(&spec.cwd) {
                asking.push(spec.cwd.clone());
                self.reopen(spec, ctx);
            } else if let Some(pane) = self.panes.get_mut(&spec.id) {
                pane.session = Err(WAITS.to_owned());
            }
        }
    }

    /// Folders in which a helper's Claude has told which conversation it is in: so its user trusts them.
    fn trusted(&self) -> Vec<PathBuf> {
        let told = self.panes.values().filter(|p| p.spec.helper.as_ref().is_some_and(|h| h.job.is_some()) || p.spec.session.is_some());
        told.filter(|p| p.spec.helper.is_some()).map(|p| p.spec.cwd.clone()).collect()
    }

    /// Give each waiting job to a helper that is free.
    fn begin_jobs(&mut self, ctx: &egui::Context) {
        let jobs = self.together.link().jobs();
        let job = |id: &str| jobs.iter().find(|j| j.id == id);
        let ids: Vec<PaneId> = self.panes.values().filter(|p| p.spec.helper.is_some()).map(|p| p.spec.id).collect();
        let trusted = self.trusted();
        let mut free = Vec::new();
        let mut calls = false;
        for id in ids {
            let in_use = self.focused == Some(id) && self.typed.is_some_and(|t| t.elapsed() < HANDS_OFF);
            let Some(pane) = self.panes.get_mut(&id) else { continue };
            let own = pane.session.as_ref().map_or(Status::Exited, Session::status);
            let working = own == Status::Working;
            if working {
                pane.stands_since = Instant::now();
            }
            let stands = pane.stands_since.elapsed();
            let Some(helper) = &mut pane.spec.helper else { continue };
            let state = helper.job.as_deref().and_then(job).map(|j| j.state.as_str());
            let done = match state {
                Some("waiting") => stands > after(AGAIN),
                Some("taken") if own == Status::Exited && stands > after(GONE) => {
                    self.together.link().unanswered(helper.job.as_deref().unwrap_or(""), "The helper's Claude ended before it had answered");
                    if let Ok(session) = &pane.session {
                        session.end_all();
                    }
                    true
                }
                Some("taken") if stands > after(STANDS) => {
                    let session = pane.session.as_ref().ok();
                    let runs = session.and_then(|s| s.pid).is_some_and(crate::restart::agent_runs_something);
                    let over = !runs || stands > 3 * after(STANDS);
                    if over {
                        let why = if runs { "The helper waited three hours for something it had started; it was ended" } else { "The helper took it and then stood still for an hour without an answer" };
                        self.together.link().unanswered(helper.job.as_deref().unwrap_or(""), why);
                        if let Some(session) = session {
                            session.end_all();
                        }
                    }
                    over
                }
                Some("taken") => false,
                _ => true,
            };
            let free_now = done && !working && trusted.contains(&pane.spec.cwd);
            let now = Stands::new(free_now, own == Status::Attention, stands);
            calls |= now == Stands::Calls && pane.stands != Stands::Calls;
            pane.stands = now;
            if free_now && !in_use {
                helper.job = None;
                free.push((helper.number, id));
            }
        }
        if calls && !ctx.input(|i| i.focused) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
        let begun: Vec<String> = self.panes.values().filter_map(|p| p.spec.helper.as_ref()?.job.clone()).collect();
        let waiting: Vec<&Job> = jobs.iter().filter(|j| j.state == "waiting" && !begun.contains(&j.id)).collect();
        let numbers: Vec<u8> = free.iter().map(|(number, _)| *number).collect();
        for (number, job) in helpers::share(&waiting, &numbers) {
            if let Some((_, id)) = free.iter().find(|(n, _)| *n == number) {
                self.begin_job(*id, &job.id, ctx);
            }
        }
    }

    /// In the toolbar: how many work, and with a click which one does what. Laid out from the right.
    pub(super) fn helpers_sign(&self, ui: &mut Ui, palette: &Palette, actions: &mut Vec<Action>) {
        let mut all: Vec<(u8, &Pane)> = self.panes.values().filter_map(|p| Some((p.spec.helper.as_ref()?.number, p))).collect();
        if all.is_empty() {
            return;
        }
        all.sort_unstable_by_key(|(number, _)| *number);
        // The first one's folder isn't trusted yet: until then all others wait.
        let trust = all.iter().any(|(_, p)| p.session.as_ref().is_err_and(|e| e == WAITS));
        let asks = all.iter().find(|(_, p)| if trust { p.session.is_ok() && p.status() != Status::Free } else { p.status() == Status::Attention });
        let dim = mix(palette.fg, palette.bg, 0.45);
        let working = all.iter().filter(|(_, p)| p.status() == Status::Working).count();
        let (dot, color, text) = match asks {
            Some((number, _)) => ("●", palette.ansi[11], format!("{} needs you", helpers::name(*number))),
            None if working > 0 => ("●", palette.ansi[10], format!("{working} of {} helpers at work", all.len())),
            None => ("○", dim, if all.len() == 1 { "1 helper".into() } else { format!("{} helpers", all.len()) }),
        };
        let mut job = egui::text::LayoutJob::default();
        job.append(&format!("{dot} "), 0.0, egui::TextFormat::simple(FontId::proportional(12.0), color));
        job.append(&text, 0.0, egui::TextFormat::simple(FontId::proportional(13.0), if color == dim { dim } else { palette.fg }));
        let sign = ui.add(egui::Button::new(job).frame(false)).on_hover_text("The helpers do the other PC's jobs").on_hover_cursor(CursorIcon::PointingHand);
        Popup::menu(&sign).show(|ui| {
            ui.set_width(380.0);
            let jobs = self.together.link().jobs();
            for (number, pane) in &all {
                let (status, color) = status_look(pane.status(), palette);
                let waits = pane.session.as_ref().is_err_and(|e| waits(e));
                let title = pane.spec.helper.as_ref().and_then(|h| h.job.as_deref()).filter(|_| pane.status() != Status::Free);
                let title = title.and_then(|id| jobs.iter().find(|j| j.id == id)).map_or("", |j| j.title.as_str());
                let mut row = egui::text::LayoutJob::default();
                row.append(&helpers::name(*number), 0.0, egui::TextFormat::simple(FontId::proportional(14.0), palette.fg));
                row.append(if waits { "○ waits" } else { status }, 10.0, egui::TextFormat::simple(FontId::proportional(12.0), color));
                row.append(title, 10.0, egui::TextFormat::simple(FontId::proportional(12.0), dim));
                if ui.add(egui::Button::new(row).truncate().frame_when_inactive(false)).on_hover_text("Show its pane").clicked() {
                    actions.push(Action::Focus(pane.spec.id));
                }
            }
            let begun = |id: &str| all.iter().any(|(_, p)| p.spec.helper.as_ref().is_some_and(|h| h.job.as_deref() == Some(id)));
            let wait = jobs.iter().filter(|j| j.state == "waiting" && helpers::meant_for(j) != For::Nobody && !begun(&j.id)).count();
            if wait > 0 {
                ui.separator();
                ui.label(RichText::new(if wait == 1 { "1 job waits for a free helper".into() } else { format!("{wait} jobs wait for a free helper") }).size(12.0).color(dim));
            }
        });
    }

    /// Start its Claude afresh, with its owner's line as first words.
    fn begin_job(&mut self, id: PaneId, job: &str, ctx: &egui::Context) {
        let Some(mut spec) = self.panes.get(&id).map(|p| p.spec.clone()) else { return };
        let Some(helper) = &mut spec.helper else { return };
        let Some(words) = helper.words(job, &spec.cwd) else { return };
        helper.job = Some(job.into());
        let session = resume::new_session_id();
        spec.session = Some(session.clone());
        self.add(spec, &Start::Say { session, new: true, words }, ctx);
        // At once: whatever happens to this window from now on, the job is known to be this conversation's.
        self.save_if_changed();
    }

    /// How a helper's pane goes on after the window was closed: in its conversation, and with its job if it had one.
    pub(super) fn helper_goes_on(&self, spec: &PaneSpec, start: Start) -> Start {
        let Some(helper) = &spec.helper else { return start };
        // Only a job that is still open: another window may have finished it since this one was saved.
        let jobs = self.together.link().jobs();
        let open = |id: &&str| jobs.iter().any(|j| j.id == **id && (j.state == "waiting" || j.state == "taken"));
        let words = helper.job.as_deref().filter(open).and_then(|j| helper.words(j, &spec.cwd));
        match (start, words) {
            (Start::Session(session), Some(words)) => Start::Say { session, new: false, words },
            // Never "the latest one in this folder": that could be somebody else's.
            (Start::Session(id), None) => Start::Session(id),
            (_, Some(words)) => Start::Say { session: resume::new_session_id(), new: true, words },
            _ => Start::Fresh,
        }
    }

    fn start_helpers(&mut self, question: Question) {
        // They are started by `start_waiting`, the next moment.
        self.next_save = Instant::now();
        let Question { wish, there } = question;
        let helper = |number| Helper { number, line: wish.line.clone(), job: None };
        for (id, number, make) in &there {
            if *make && let Some(mut spec) = self.panes.get(id).map(|p| p.spec.clone()) {
                // Nothing of what it was stays but its place and look: an agent may have opened and named it.
                (spec.helper, spec.session, spec.cwd) = (Some(helper(*number)), None, wish.folder.clone());
                (spec.kind, spec.name) = (Kind::Claude, helpers::name(*number));
                if let Err(e) = std::fs::create_dir_all(spec.cwd.join(number.to_string())) {
                    return self.say(format!("{}: {e}", spec.cwd.display()));
                }
                self.panes.remove(id);
                self.helper_waits(spec);
            }
        }
        let numbers = self.helper_numbers();
        let missing: Vec<u8> = (1..=wish.count).filter(|n| !numbers.contains(n) && !there.iter().any(|(_, t, _)| t == n)).collect();
        let before = self.layout.clone();
        let focused = self.focused;
        let mut new = Vec::new();
        for number in missing {
            // All start in one folder, so that Claude asks only once whether it is trusted.
            let cwd = wish.folder.clone();
            if let Err(e) = std::fs::create_dir_all(cwd.join(number.to_string())) {
                return self.say(format!("{}: {e}", cwd.display()));
            }
            let id = self.next_id;
            let spec = PaneSpec {
                id,
                kind: Kind::Claude,
                cwd,
                name: helpers::name(number),
                color: Some(self.next_color()),
                scheme: None,
                font_family: None,
                font_size: None,
                session: None,
                private: false,
                helper: Some(helper(number)),
            };
            self.helper_waits(spec);
            new.push(id);
        }
        // Small and side by side, below all the others.
        if !new.is_empty() {
            let row = Node::split(Dir::Row, new.iter().map(|id| Node::Leaf(*id)));
            let beside = self.panes.values().filter(|p| p.spec.helper.is_some() && !new.contains(&p.spec.id)).map(|p| p.spec.id).max();
            self.layout = Some(match (before, beside) {
                (Some(mut tree), Some(beside)) => {
                    // Their siblings are there: right of the last one.
                    for id in new.iter().rev() {
                        tree.insert(beside, *id, Side::Right);
                    }
                    tree
                }
                (Some(tree), None) => Node::Split { dir: Dir::Column, children: vec![(2.2, tree), (1.0, row)] },
                (None, _) => row,
            });
            self.maximized = None;
            self.focused = focused.or(new.first().copied());
        }
    }

    /// The owner sees the whole line, and starts them or not.
    pub(super) fn helpers_window(&mut self, ctx: &egui::Context, palette: &Palette) {
        let Some(question) = &mut self.question else { return };
        let dim = mix(palette.fg, palette.bg, 0.35);
        let mut answer = None;
        let other = self.together.other().unwrap_or_else(|| "the other PC".into());
        let screen = ctx.content_rect();
        let low = screen.height() < 620.0;
        let above = pos2(screen.center().x, screen.min.y + if low { 42.0 } else { 60.0 });
        let height = (screen.height() - if low { 150.0 } else { 190.0 }).max(80.0);
        egui::Window::new("Helpers").pivot(Align2::CENTER_TOP).default_pos(above).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.set_width((screen.width() - 44.0).min(560.0));
            ui.spacing_mut().item_spacing.y = 8.0;
            // Everything scrolls but the buttons, so that they stay in reach in a small window.
            egui::ScrollArea::vertical().max_height(height).show(ui, |ui| {
                ui.label(RichText::new(format!("Start {} helpers?", question.wish.count)).size(17.0).strong());
                for (_, number, make) in &mut question.there {
                    let name = helpers::name(*number);
                    ui.checkbox(make, format!("A pane called {name} is there already. Make it this helper: it starts afresh, and what runs in it ends"));
                }
                ui.label(format!(
                    "Each is a Claude on your own login, in a pane of its own. When a job from {other} waits, a free one is \
                     started afresh with these words, and nothing else is ever said to it:"
                ));
                Frame::new().fill(palette.bg).stroke(Stroke::new(1.0, mix(palette.bg, palette.fg, 0.3))).corner_radius(6).inner_margin(10).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(&question.wish.line).monospace().size(12.5)).wrap().selectable(true));
                });
                ui.colored_label(dim, "{job} is the job's number, {name} is Helper 1 and so on, {folder} a folder of its own. The helpers keep these words, also if the file changes later.");
                ui.colored_label(dim, format!("They start in {}", question.wish.folder.display()));
                ui.separator();
                ui.label("They run in Claude's auto mode: they judge themselves what is safe to do on your PC, and don't ask you.");
                ui.label("What they do counts against your own Claude limits, up to all of them at once, also while you are away. Without a job they use nothing.");
                ui.label("To stop one, close its pane.");
                ui.separator();
                ui.colored_label(dim, "Claude asks you in the first one whether you trust that folder; the others follow then. They come back by themselves whenever Agent Deck opens this workspace.");
            });
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Start").strong()).clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        if let Some(start) = answer
            && let Some(question) = self.question.take().filter(|_| start)
        {
            self.start_helpers(question);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_calls_only_when_somebody_is_needed() {
        let long = Duration::from_secs(60);
        let shown = |free, own, since| Stands::new(free, own == Status::Attention, since).status(own);
        // Done with its job: free, whether somebody has looked at it or not.
        assert_eq!(shown(true, Status::Attention, long), Status::Free);
        assert_eq!(shown(true, Status::Idle, Duration::ZERO), Status::Free);
        // It stopped in the middle, or asks something: at first it may only take a breath.
        assert_eq!(shown(false, Status::Attention, Duration::from_secs(1)), Status::Idle);
        assert_eq!(shown(false, Status::Attention, long), Status::Attention);
        assert_eq!(shown(false, Status::Idle, long), Status::Idle);
        // What it does itself comes first.
        assert_eq!(shown(true, Status::Working, long), Status::Working);
        assert_eq!(shown(true, Status::Exited, long), Status::Exited);
    }
}

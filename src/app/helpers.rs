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
/// One that has taken a job and then does nothing for so long is free again; its job is answered as unclear.
const STANDS: Duration = Duration::from_secs(3600);
/// Shown in a helper's pane until the first one's folder is trusted.
pub(super) const WAITS: &str = "Starts when you have said in the first helper that you trust the folder";
/// Nobody has typed for so long, if the pane is the one in use.
const HANDS_OFF: Duration = Duration::from_secs(60);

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
        let trusted = self.trusted();
        let next = self.panes.values().find(|p| p.session.as_ref().is_err_and(|e| e == WAITS) && trusted.contains(&p.spec.cwd)).map(|p| p.spec.clone());
        if let Some(spec) = next {
            self.add(spec, &Start::Fresh, ctx);
        }
        self.begin_jobs(ctx);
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
        for id in ids {
            let in_use = self.focused == Some(id) && self.calm_since.elapsed() < HANDS_OFF;
            let Some(pane) = self.panes.get_mut(&id) else { continue };
            let working = pane.status() == Status::Working;
            if working {
                pane.stands_since = Instant::now();
            }
            let stands = pane.stands_since.elapsed();
            let Some(helper) = &mut pane.spec.helper else { continue };
            let state = helper.job.as_deref().and_then(job).map(|j| j.state.as_str());
            let done = match state {
                Some("waiting") => stands > after(AGAIN),
                Some("taken") if stands > after(STANDS) => {
                    let why = "The helper took it and then stood still for an hour without an answer";
                    self.together.link().unanswered(helper.job.as_deref().unwrap_or(""), why);
                    true
                }
                Some("taken") => false,
                _ => true,
            };
            if done && !working && !in_use && trusted.contains(&pane.spec.cwd) {
                helper.job = None;
                free.push((helper.number, id));
            }
        }
        free.sort_unstable();
        let begun: Vec<String> = self.panes.values().filter_map(|p| p.spec.helper.as_ref()?.job.clone()).collect();
        let mut waiting: Vec<&Job> = jobs.iter().filter(|j| j.state == "waiting" && !begun.contains(&j.id)).collect();
        waiting.sort_by(|a, b| a.when.cmp(&b.when));
        for job in waiting {
            let at = match helpers::meant_for(job) {
                For::Anybody => (!free.is_empty()).then_some(0),
                For::Number(n) => free.iter().position(|(number, _)| *number == n),
                For::Nobody => None,
            };
            if let Some(at) = at {
                let (_, id) = free.remove(at);
                self.begin_job(id, &job.id, ctx);
            }
        }
    }

    /// Start its Claude afresh, with its owner's line as first words.
    fn begin_job(&mut self, id: PaneId, job: &str, ctx: &egui::Context) {
        let Some(mut spec) = self.panes.get(&id).map(|p| p.spec.clone()) else { return };
        let Some(helper) = &mut spec.helper else { return };
        let Some(words) = helper.words(job, &spec.cwd) else { return };
        helper.job = Some(job.into());
        spec.session = None;
        self.add(spec, &Start::Say(None, words), ctx);
    }

    /// How a helper's pane goes on after the window was closed: in its conversation, and with its job if it had one.
    pub(super) fn helper_goes_on(&self, spec: &PaneSpec, start: Start) -> Start {
        let Some(helper) = &spec.helper else { return start };
        let words = helper.job.as_deref().and_then(|j| helper.words(j, &spec.cwd));
        match (start, words) {
            (Start::Session(id), Some(words)) => Start::Say(Some(id), words),
            // Never "the latest one in this folder": that could be somebody else's.
            (Start::Session(id), None) => Start::Session(id),
            (_, Some(words)) => Start::Say(None, words),
            _ => Start::Fresh,
        }
    }

    fn start_helpers(&mut self, question: Question, ctx: &egui::Context) {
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
                self.add(spec, &Start::Fresh, ctx);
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
            if new.is_empty() {
                self.add(spec, &Start::Fresh, ctx);
            } else {
                self.next_id += 1;
                let session = Err(WAITS.to_owned());
                self.panes.insert(id, Pane { spec, session, started: SystemTime::now(), close_armed: None, asks_nobody: false, stands_since: Instant::now() });
            }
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
            self.start_helpers(question, ctx);
        }
    }
}

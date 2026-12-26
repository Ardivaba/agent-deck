//! The page on which one decides what the other PC may do here: which folders it keeps up to date and which
//! tests it runs. Only the PC that takes jobs has it. Nothing on it happens without a click of its user.

use crate::link::{Helper, Job, Test};
use crate::theme::{Palette, mix};
use eframe::egui::{self, Align, Button, Color32, Frame, Layout, Margin, RichText, Stroke, Ui};
use std::time::Duration;

/// What a click asks for; `Together` passes it on to the link.
pub enum Do {
    ChooseFolder,
    RemoveFolder(String),
    /// The test as it stood there when it was clicked, not only its name.
    Allow(Test),
    TakeBack(String),
    TestsByItself(bool),
    UpdatesByItself(bool),
    Answer(String, bool),
    Stop,
}

/// A command as it will be run: every part of it, those with a space in quotes, and whatever can't be seen
/// (a line break, a sign that turns the writing round) written out. This is what a click on "Allow" allows.
pub fn command(run: &[String]) -> String {
    let part = |p: &String| {
        let mut seen = String::new();
        for c in p.chars() {
            let hidden = c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180e}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202f}' | '\u{205f}'..='\u{206f}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}') || c.is_whitespace() && c != ' ';
            if hidden { seen.extend(c.escape_unicode()) } else { seen.push(c) }
        }
        if p.is_empty() || p.contains(' ') || p.contains('"') { format!("\"{}\"", seen.replace('"', "\\\"")) } else { seen }
    };
    run.iter().map(part).collect::<Vec<_>>().join(" ")
}

fn clock(time: Duration) -> String {
    format!("{}:{:02}", time.as_secs() / 60, time.as_secs() % 60)
}

fn at_most(minutes: u32) -> String {
    if minutes == 1 { "1 minute at most".into() } else { format!("{minutes} minutes at most") }
}

fn head(ui: &mut Ui, text: String) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).strong());
}

/// `other` is who asks. `sure`: the folder or test whose "remove" was clicked once.
pub fn page(ui: &mut Ui, palette: &Palette, other: &str, helper: &Helper, sure: &mut Option<String>) -> Vec<Do> {
    let mut todo = Vec::new();
    ui.spacing_mut().item_spacing.y = 5.0;
    let dim = mix(palette.fg, palette.bg, 0.4);
    let small = |text: String| RichText::new(text).size(12.0).color(dim);
    let boxed = |color: Color32| Frame::new().fill(mix(palette.bg, color, 0.12)).stroke(Stroke::new(1.0, mix(palette.bg, color, 0.6))).corner_radius(6).inner_margin(Margin::symmetric(12, 9));

    // First what waits for an answer, and what goes on.
    for ask in &helper.asks {
        boxed(palette.ansi[11]).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("{other} asks: {}", ask.what)).size(15.0).strong());
            if !ask.title.is_empty() && ask.title != ask.what {
                ui.label(small(format!("{}, from {}", ask.title, ask.by)));
            }
            ui.horizontal(|ui| {
                if ui.button("  Yes  ").clicked() {
                    todo.push(Do::Answer(ask.id.clone(), true));
                }
                if ui.button("  No  ").clicked() {
                    todo.push(Do::Answer(ask.id.clone(), false));
                }
            });
        });
    }
    if let Some(running) = &helper.running {
        boxed(palette.ansi[10]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_width(ui.available_width());
                ui.spinner();
                ui.label(RichText::new(&running.what).strong());
                ui.label(small(format!("{}, {}", clock(running.since.elapsed()), at_most(running.minutes))));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(RichText::new("Stop").color(palette.ansi[9])).clicked() {
                        todo.push(Do::Stop);
                    }
                });
            });
        });
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    // A click that takes something away wants a second one.
    let mut away = |ui: &mut Ui, key: String, label: &str, what: Do, todo: &mut Vec<Do>| {
        let asked = sure.as_ref() == Some(&key);
        let text = if asked { RichText::new("Really?").color(palette.ansi[9]) } else { RichText::new(label) };
        if ui.add(Button::new(text.size(12.0))).clicked() {
            if asked {
                todo.push(what);
            }
            *sure = (!asked).then_some(key);
        }
    };

    head(ui, format!("Folders {other} may bring up to date"));
    for folder in &helper.folders {
        ui.horizontal(|ui| {
            ui.label(&folder.name);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                away(ui, format!("folder {}", folder.name), "Remove", Do::RemoveFolder(folder.name.clone()), &mut todo);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(small(folder.path.display().to_string())).truncate()));
            });
        });
    }
    ui.horizontal(|ui| {
        if ui.button("Choose a folder…").clicked() {
            todo.push(Do::ChooseFolder);
        }
        if helper.folders.is_empty() {
            ui.label(small("None yet: nothing here is touched.".into()));
        }
    });

    head(ui, format!("Tests {other} may run here"));
    if helper.tests.is_empty() {
        ui.label(small("None yet. A folder you have chosen proposes its own; you allow them one by one.".into()));
    }
    let lines = |ui: &mut Ui, run: &[String]| {
        // All of it, over as many lines as it takes.
        ui.add(egui::Label::new(RichText::new(command(run)).monospace().size(12.0)).wrap().selectable(true));
    };
    for test in &helper.tests {
        ui.horizontal(|ui| {
            ui.label(&test.name);
            ui.label(small(format!("in {}, {}", test.folder, at_most(test.minutes))));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                away(ui, format!("test {}", test.name), "Take back", Do::TakeBack(test.name.clone()), &mut todo);
            });
        });
        lines(ui, &test.run);
        ui.add_space(3.0);
    }
    for test in &helper.offered {
        boxed(mix(palette.bg, palette.fg, 0.5)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(&test.name).strong());
                ui.label(small(format!("proposed by {}, {}", test.folder, at_most(test.minutes))));
            });
            ui.label(small("This is what would run on your PC:".into()));
            lines(ui, &test.run);
            if ui.button("Allow").clicked() {
                todo.push(Do::Allow(test.clone()));
            }
        });
    }

    head(ui, "Without asking".into());
    let (mut tests, mut updates) = (helper.tests_by_itself, helper.updates_by_itself);
    // (above the two switches: below them it would be cut off first)
    if tests && updates {
        ui.label(RichText::new("Both are on. An update can change what a test does, so a test whose folder has just been updated asks you once again.").size(12.0).color(palette.ansi[11]));
    }
    if ui.checkbox(&mut tests, "Run these tests without asking me").changed() {
        todo.push(Do::TestsByItself(tests));
    }
    ui.label(small(format!("{other}'s agents then start them whenever they like. \"Stop\" always works.")));
    if ui.checkbox(&mut updates, "Update these folders without asking me").changed() {
        todo.push(Do::UpdatesByItself(updates));
    }
    ui.label(small(format!("Files in these folders then change by themselves to what {other}'s side has.")));
    todo
}

/// The newest jobs that went from one PC to the other, in a line each.
pub fn jobs(ui: &mut Ui, palette: &Palette, jobs: &[Job]) {
    let dim = mix(palette.fg, palette.bg, 0.4);
    if jobs.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("Jobs ({})", jobs.len())).id_salt("jobs").show(ui, |ui| {
        for job in jobs.iter().take(12) {
            let color = match job.state.as_str() {
                "passed" => palette.ansi[10],
                "failed" | "refused" | "late" => palette.ansi[9],
                "waiting" | "delivered" | "taken" => palette.ansi[11],
                _ => dim,
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(&job.state).size(12.0).color(color));
                let when = job.when.get(11..16).unwrap_or("");
                let line = ui.add(egui::Label::new(RichText::new(format!("{when}  {}", job.title)).size(12.0)).truncate());
                if !job.why.is_empty() {
                    line.on_hover_text(&job.why);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_hides_nothing() {
        let run = |parts: &[&str]| command(&parts.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert_eq!(run(&["python", "tools/room.py", "--minutes", "1"]), "python tools/room.py --minutes 1");
        assert_eq!(run(&["a b.exe", "", "say \"x\""]), "\"a b.exe\" \"\" \"say \\\"x\\\"\"");
        assert_eq!(run(&["x\n& del"]), "\"x\\u{a}& del\"");
        assert_eq!(run(&["safe\u{202e}exe.txt"]), "safe\\u{202e}exe.txt");
        assert_eq!(run(&["a\u{a0}b", "a\u{200b}b", "a\u{3164}b"]), "a\\u{a0}b a\\u{200b}b a\\u{3164}b");
    }
}

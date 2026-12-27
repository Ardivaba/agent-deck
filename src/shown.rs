//! The window around the app.
//!
//! When the graphics card is lost (its driver starts anew, or another program takes it away), only the window goes:
//! it is opened again around the same app, so panes, agents and the link go on. If the app itself ends with a fault,
//! a new one is started with the last workspace. Why is in `window.log`, beside `link.json`: a window has nobody who
//! reads what it says while it ends.

use crate::app::App;
use crate::link::log::Log;
use crate::link::settings::home;
use eframe::{egui, wgpu};
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// So often in a row the window is opened anew after the card was lost, before this is given up.
const TRIES: u32 = 10;
/// A window that has stood this long counts as whole again. One that ends sooner isn't started again.
const STOOD: Duration = Duration::from_secs(60);

/// One line in `window.log`.
fn note(text: &str) {
    static LOG: Mutex<Option<Log>> = Mutex::new(None);
    LOG.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| Log::new(home().join("window.log"))).add(text);
}

/// What the card has said, from whichever thread. The first word counts.
#[derive(Default)]
struct Card(Mutex<Option<String>>);

impl Card {
    fn lose(&self, why: String) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(why);
    }

    fn is_lost(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    fn why(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Every fault of the card would end the program otherwise.
fn listen(cc: &eframe::CreationContext<'_>, card: &Arc<Card>) {
    let Some(state) = &cc.wgpu_render_state else {
        return;
    };
    let (lost, ctx) = (card.clone(), cc.egui_ctx.clone());
    state.device.set_device_lost_callback(move |reason, words| {
        // (closing the window gives it back, which is no loss)
        if reason != wgpu::DeviceLostReason::Destroyed || cfg!(debug_assertions) {
            lost.lose(format!("{reason:?}: {words}"));
            ctx.request_repaint();
        }
    });
    let (lost, ctx) = (card.clone(), cc.egui_ctx.clone());
    state.device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        lost.lose(error.to_string());
        ctx.request_repaint();
    }));
    // Tests: the card is lost so many seconds after the window opened, each time.
    #[cfg(debug_assertions)]
    if let Some(after) = std::env::var("AGENT_DECK_LOSE_CARD").ok().and_then(|s| s.parse().ok()) {
        let device = state.device.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f32(after));
            device.destroy();
        });
    }
}

/// The app for as long as one window shows it. It goes back to where the next window finds it.
struct Shown {
    app: Option<App>,
    back: Rc<RefCell<Option<App>>>,
    card: Arc<Card>,
    /// The app's own code is running: a fault in it isn't the card's.
    inside: Arc<AtomicBool>,
}

impl Shown {
    fn app<T>(&mut self, does: impl FnOnce(&mut App) -> T) -> Option<T> {
        self.inside.store(true, Ordering::Relaxed);
        let t = self.app.as_mut().map(does);
        self.inside.store(false, Ordering::Relaxed);
        t
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        *self.back.borrow_mut() = self.app.take();
    }
}

impl eframe::App for Shown {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.app(|a| {
            a.logic(ctx, frame);
            #[cfg(debug_assertions)]
            fail();
        });
        if self.card.is_lost() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // (a lost card takes nothing any more, and drawing on it would be a fault)
        if !self.card.is_lost() {
            self.app(|a| a.ui(ui, frame));
        }
    }

    fn on_exit(&mut self) {
        self.app(eframe::App::on_exit);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.app.as_ref().map_or([0.0; 4], |a| a.clear_color(visuals))
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

/// Tests: the app has a fault so many seconds after it began.
#[cfg(debug_assertions)]
fn fail() {
    static BEGAN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let began = BEGAN.get_or_init(Instant::now);
    let after = std::env::var("AGENT_DECK_FAULT").ok().and_then(|s| s.parse().ok());
    assert!(after.is_none_or(|s| began.elapsed().as_secs_f32() < s), "a fault for the test");
}

/// Show the app until its window is closed. `options` are asked for once for every window.
pub fn run(options: impl Fn() -> eframe::NativeOptions, dir: Option<PathBuf>, reopen: bool) -> Result<(), String> {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |fault| {
        let words = fault.payload_as_str().unwrap_or("no words");
        let place = fault.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        note(&format!("a fault in {}, at {place}: {words}", std::thread::current().name().unwrap_or("a thread")));
        before(fault);
    }));
    let back = Rc::new(RefCell::new(None));
    let inside = Arc::new(AtomicBool::new(false));
    let mut ctx: Option<egui::Context> = None;
    let (mut tries, mut fresh) = (0, true);
    loop {
        let begun = Instant::now();
        inside.store(false, Ordering::Relaxed);
        let card = Arc::new(Card::default());
        let context = Rc::new(RefCell::new(ctx.clone()));
        let creator: eframe::AppCreator<'_> = {
            let (back, card, inside, context, dir) = (back.clone(), card.clone(), inside.clone(), context.clone(), dir.clone());
            Box::new(move |cc| {
                listen(cc, &card);
                *context.borrow_mut() = Some(cc.egui_ctx.clone());
                let kept: Option<App> = back.borrow_mut().take();
                let app = match kept {
                    Some(mut app) => {
                        app.moved(&cc.egui_ctx);
                        app
                    }
                    None => App::new(cc, dir, reopen)?,
                };
                Ok(Box::new(Shown { app: Some(app), back, card, inside }))
            })
        };
        let ended = catch_unwind(AssertUnwindSafe(|| eframe::run_native_ext("agent-deck", options(), ctx.clone(), creator)));
        ctx = context.borrow_mut().take();
        // (test builds don't want to wait)
        let haste = cfg!(debug_assertions) && std::env::var_os("AGENT_DECK_HASTE").is_some();
        let stood = begun.elapsed() > if haste { Duration::from_secs(5) } else { STOOD };
        if stood {
            tries = 0;
        }
        let why = match ended {
            Ok(Ok(())) if !card.is_lost() => return Ok(()),
            Ok(Ok(())) => card.why().unwrap_or_default(),
            // The very first window, without anything in it yet: whoever started it has to know.
            Ok(Err(e)) if fresh => {
                note(&format!("no window: {e}"));
                return Err(e.to_string());
            }
            Ok(Err(e)) => e.to_string(),
            Err(_) if inside.load(Ordering::Relaxed) || back.borrow().is_none() => {
                // Its own fault. What it had in its hands can't be trusted, so it begins anew.
                if stood {
                    note("Agent Deck starts again with the last workspace");
                    start_again(dir.as_deref()).map_err(|e| e.to_string())?;
                }
                return Err("a fault, see window.log".into());
            }
            Err(_) => card.why().unwrap_or_else(|| "a fault while drawing".into()),
        };
        fresh = false;
        tries += 1;
        if tries > TRIES {
            note(&format!("the window can't be opened again: {why}"));
            return Err(why);
        }
        note(&format!("the graphics card was lost, the window is opened again: {why}"));
        // A driver that starts anew needs a moment.
        std::thread::sleep(Duration::from_millis(if tries == 1 { 300 } else { 2000 }));
    }
}

fn start_again(dir: Option<&Path>) -> std::io::Result<()> {
    let mut window = std::process::Command::new(std::env::current_exe()?);
    window.arg("--reopen").args(dir);
    if let Some(root) = crate::detach::root() {
        window.env(crate::detach::ROOT, root);
    }
    window.spawn().map(drop)
}

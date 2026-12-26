//! Paints a terminal and routes mouse and keyboard input to it.

use crate::boxdraw;
use crate::fonts::Faces;
use crate::input::{MouseAction, encode_key, encode_mouse};
use crate::session::Session;
use crate::theme::{Kind, Palette, mix};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::CursorShape;
use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, Color32, CursorIcon, Event, EventFilter, FontFamily, FontId, Galley, Id, Key, Mesh, Modifiers,
    MouseWheelUnit, PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PADDING: f32 = 7.0;
const SCROLLBAR: f32 = 10.0;

#[derive(Default)]
pub struct ViewState {
    /// Button held down in a program that asked for mouse reports.
    reporting: Option<u8>,
    selecting: bool,
    scrolling: bool,
    last_cell: Option<(usize, usize)>,
    last_click: Option<(Instant, (usize, usize), u8)>,
    wheel: f32,
    was_focused: bool,
    /// Link under the last right-click, for the context menu.
    pub menu_link: Option<String>,
}

pub struct Look<'a> {
    pub palette: &'a Palette,
    pub faces: Faces,
    pub size: f32,
}

pub struct Output {
    pub response: egui::Response,
    /// The program handles right-clicks itself, so no context menu should open.
    pub menu_blocked: bool,
    pub pressed: bool,
    pub copy: Option<String>,
    pub paste: bool,
    pub open: Option<String>,
    /// Font size steps requested with Ctrl+wheel.
    pub zoom: f32,
}

struct Metrics {
    origin: Pos2,
    cell: Vec2,
    cols: usize,
    rows: usize,
}

impl Metrics {
    /// Cell under a position (clamped to the grid) and which half of it.
    fn cell_at(&self, p: Pos2) -> ((usize, usize), Side) {
        let x = ((p.x - self.origin.x) / self.cell.x).max(0.0);
        let y = ((p.y - self.origin.y) / self.cell.y).max(0.0);
        let col = (x as usize).min(self.cols - 1);
        let side = if x - col as f32 > 0.5 { Side::Right } else { Side::Left };
        ((col, (y as usize).min(self.rows - 1)), side)
    }
}

pub fn show(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    kind: Kind,
    session: &mut Session,
    look: &Look,
    focused: bool,
    keyboard: bool,
) -> Output {
    let response = ui.interact(rect, id, Sense::click_and_drag());
    let mut out = Output {
        response: response.clone(),
        menu_blocked: session.mode().intersects(TermMode::MOUSE_MODE) && !ui.input(|i| i.modifiers.shift),
        pressed: false,
        copy: None,
        paste: false,
        open: None,
        zoom: 0.0,
    };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, look.palette.bg);

    let ppp = ui.pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    // Averaging a long run gives the exact advance the layouter uses, without rounding.
    let measure = |size: f32| {
        let font = FontId::new(size, look.faces.regular.clone());
        let probe = ui.painter().layout_no_wrap("M".repeat(64), font, Color32::WHITE);
        vec2(probe.size().x / 64.0, snap(probe.size().y).max(1.0))
    };
    let mut cell = measure(look.size);
    // Another PC's pane has the size it has there: drawn smaller until all of it fits.
    let mut size = look.size;
    if session.is_mirror() && cell.x > 0.0 {
        let (cols, rows) = {
            let term = session.term.lock();
            (term.columns() as f32, term.screen_lines() as f32)
        };
        let room = rect.shrink(PADDING).size();
        while size > 5.0 && (cell.x * cols > room.x || cell.y * rows > room.y) {
            size -= 0.5;
            cell = measure(size);
        }
    }
    let look = &Look { palette: look.palette, faces: look.faces.clone(), size };
    if cell.x <= 0.0 {
        return out;
    }
    let inner = rect.shrink(PADDING);
    let cols = (inner.width() / cell.x).floor().max(2.0) as usize;
    let rows = (inner.height() / cell.y).floor().max(1.0) as usize;
    session.resize(cols, rows, cell, ui.ctx());

    let (cols, rows) = {
        let term = session.term.lock();
        (term.columns(), term.screen_lines())
    };
    let m = Metrics { origin: pos2(snap(inner.min.x), snap(inner.min.y)), cell, cols, rows };

    let events = ui.input(|i| i.events.clone());
    let mods = ui.input(|i| i.modifiers);
    let hover = response.hover_pos();
    if keyboard {
        ui.memory_mut(|mem| {
            mem.request_focus(id);
            let all = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
            mem.set_focus_lock_filter(id, all);
        });
        keys(&events, kind, session, &mut out);
    }
    report_focus(session, focused && ui.input(|i| i.focused));
    let bar = Rect::from_min_max(pos2(rect.max.x - SCROLLBAR, rect.min.y), rect.max);
    mouse(ui, &events, mods, hover, bar, &m, session, &mut out);

    let link = hover.filter(|_| mods.ctrl).and_then(|p| {
        let ((col, row), _) = m.cell_at(p);
        link_at(&session.term.lock(), col, row)
    });
    if let Some(hover) = hover {
        let reports = session.mode().intersects(TermMode::MOUSE_MODE) && !mods.shift;
        ui.ctx().set_cursor_icon(if link.is_some() {
            CursorIcon::PointingHand
        } else if reports || bar.contains(hover) {
            CursorIcon::Default
        } else {
            CursorIcon::Text
        });
    }

    let cursor = paint(ui, &painter, session, look, &m, ppp, focused, link.as_ref().map(|l| (&l.cells, l.row)));
    if keyboard && let Some(cursor) = cursor {
        // Places the IME candidate window, and enables IME at all.
        ui.output_mut(|o| {
            o.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Terminal,
                rect,
                cursor_rect: cursor,
                should_interrupt_composition: false,
            });
        });
    }
    scrollbar(&painter, bar, rect, session, look.palette, hover);
    out
}

fn report_focus(session: &mut Session, focused: bool) {
    if session.view.was_focused != focused {
        session.view.was_focused = focused;
        if session.mode().contains(TermMode::FOCUS_IN_OUT) {
            session.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }
}

fn keys(events: &[Event], kind: Kind, session: &mut Session, out: &mut Output) {
    let has_selection = session.term.lock().selection.as_ref().is_some_and(|s| !s.is_empty());
    let mut mods = Modifiers::NONE;
    for event in events {
        match event {
            Event::ModifiersChanged(m) => mods = *m,
            Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) => {
                let mut bytes = if mods.alt && !mods.ctrl { vec![0x1b] } else { vec![] };
                bytes.extend_from_slice(text.as_bytes());
                session.type_input(bytes);
            }
            Event::Paste(text) => session.paste(text),
            // Agents read images from the clipboard themselves when they see their paste key.
            Event::PasteImage(_) => {
                session.type_input(if kind == Kind::Claude { b"\x1bv".as_slice() } else { b"\x16" });
            }
            Event::Copy if has_selection => out.copy = copy_selection(session),
            Event::Copy => session.type_input(b"\x03"),
            Event::Cut => session.type_input(b"\x18"),
            Event::Key { key, pressed: true, modifiers, .. } => {
                mods = *modifiers;
                if modifiers.ctrl && modifiers.shift && *key == Key::C {
                    out.copy = copy_selection(session);
                } else if modifiers.ctrl && modifiers.shift && *key == Key::V {
                    out.paste = true;
                } else if modifiers.shift && matches!(key, Key::PageUp | Key::PageDown) {
                    let scroll = if *key == Key::PageUp { Scroll::PageUp } else { Scroll::PageDown };
                    session.term.lock().scroll_display(scroll);
                } else if modifiers.ctrl && modifiers.shift && encode_key(*key, Modifiers::CTRL, TermMode::NONE).is_some_and(|b| b.len() == 1) {
                    // Ctrl+Shift+letter is reserved for the window's own shortcuts.
                } else if let Some(bytes) = encode_key(*key, *modifiers, session.mode()) {
                    session.type_input(bytes);
                }
            }
            _ => {}
        }
    }
}

pub fn copy_selection(session: &mut Session) -> Option<String> {
    let mut term = session.term.lock();
    let text = term.selection_to_string().filter(|t| !t.is_empty());
    term.selection = None;
    text
}

fn mouse(
    ui: &Ui,
    events: &[Event],
    now_mods: Modifiers,
    hover: Option<Pos2>,
    bar: Rect,
    m: &Metrics,
    session: &mut Session,
    out: &mut Output,
) {
    let mode = session.mode();
    let grid_point = |session: &Session, (col, row): (usize, usize)| {
        let offset = session.term.lock().grid().display_offset();
        viewport_to_point(offset, Point::new(row, Column(col)))
    };
    let number = |b: &PointerButton| match b {
        PointerButton::Primary => Some(0u8),
        PointerButton::Middle => Some(1),
        PointerButton::Secondary => Some(2),
        _ => None,
    };
    for event in events {
        match event {
            Event::PointerButton { pos, button, pressed: true, modifiers } if hover.is_some() => {
                let Some(b) = number(button) else { continue };
                out.pressed = true;
                let (at, side) = m.cell_at(*pos);
                if b == 0 && bar.contains(*pos) && session.term.lock().history_size() > 0 {
                    session.view.scrolling = true;
                    scroll_to(session, bar, pos.y);
                } else if b == 0
                    && modifiers.ctrl
                    && let Some(link) = link_at(&session.term.lock(), at.0, at.1)
                {
                    out.open = Some(link.url);
                } else if !modifiers.shift
                    && let Some(bytes) = encode_mouse(MouseAction::Press(b), at.0, at.1, *modifiers, mode)
                {
                    session.view.reporting = Some(b);
                    session.view.last_cell = Some(at);
                    session.write(bytes);
                } else if b == 0 {
                    let clicks = match session.view.last_click {
                        Some((when, cell, n)) if cell == at && when.elapsed() < Duration::from_millis(400) => n % 3 + 1,
                        _ => 1,
                    };
                    session.view.last_click = Some((Instant::now(), at, clicks));
                    let kind = match clicks {
                        2 => SelectionType::Semantic,
                        3 => SelectionType::Lines,
                        _ if modifiers.alt => SelectionType::Block,
                        _ => SelectionType::Simple,
                    };
                    let point = grid_point(session, at);
                    let mut term = session.term.lock();
                    match &mut term.selection {
                        Some(s) if modifiers.shift && !mode.intersects(TermMode::MOUSE_MODE) => s.update(point, side),
                        s => *s = Some(Selection::new(kind, point, side)),
                    }
                    drop(term);
                    session.view.selecting = true;
                } else if b == 2 {
                    session.view.menu_link = link_at(&session.term.lock(), at.0, at.1).map(|l| l.url);
                }
            }
            Event::PointerButton { pos, button, pressed: false, modifiers } => {
                let released = number(button);
                if released == Some(0) {
                    session.view.selecting = false;
                    session.view.scrolling = false;
                }
                if released.is_some() && session.view.reporting == released {
                    session.view.reporting = None;
                    let (at, _) = m.cell_at(*pos);
                    let action = MouseAction::Release(released.unwrap_or(0));
                    if let Some(bytes) = encode_mouse(action, at.0, at.1, *modifiers, mode) {
                        session.write(bytes);
                    }
                }
            }
            Event::PointerMoved(pos) => {
                let (at, side) = m.cell_at(*pos);
                if session.view.scrolling {
                    scroll_to(session, bar, pos.y);
                } else if session.view.selecting {
                    let point = grid_point(session, at);
                    if let Some(s) = &mut session.term.lock().selection {
                        s.update(point, side);
                    }
                } else if (hover.is_some() || session.view.reporting.is_some())
                    && session.view.last_cell != Some(at)
                    && !now_mods.shift
                {
                    session.view.last_cell = Some(at);
                    let action = MouseAction::Move(session.view.reporting);
                    if let Some(bytes) = encode_mouse(action, at.0, at.1, now_mods, mode) {
                        session.write(bytes);
                    }
                }
            }
            Event::MiddleClickPaste { text, .. } if hover.is_some() && !mode.intersects(TermMode::MOUSE_MODE) => {
                session.paste(text);
            }
            Event::MouseWheel { unit, delta, modifiers, .. } if hover.is_some() => {
                let lines = match unit {
                    MouseWheelUnit::Line => delta.y * 3.0,
                    MouseWheelUnit::Point => delta.y / m.cell.y,
                    MouseWheelUnit::Page => delta.y * m.rows as f32,
                };
                if modifiers.ctrl {
                    out.zoom += lines / 3.0;
                    continue;
                }
                session.view.wheel += lines;
                let whole = session.view.wheel.trunc();
                session.view.wheel -= whole;
                let (at, _) = hover.map_or(((0, 0), Side::Left), |p| m.cell_at(p));
                wheel(session, whole as i32, at, *modifiers, mode);
            }
            _ => {}
        }
    }

    // Dragging a selection past the top or bottom edge keeps scrolling.
    if session.view.selecting && let Some(p) = ui.input(|i| i.pointer.latest_pos()) {
        let bottom = m.origin.y + m.rows as f32 * m.cell.y;
        let over = if p.y < m.origin.y { m.origin.y - p.y } else { (bottom - p.y).min(0.0) };
        if over != 0.0 {
            let step = (over / m.cell.y).clamp(-5.0, 5.0);
            let step = if step > 0.0 { step.ceil() } else { step.floor() } as i32;
            session.term.lock().scroll_display(Scroll::Delta(step));
            let (at, side) = m.cell_at(p);
            let point = grid_point(session, at);
            if let Some(s) = &mut session.term.lock().selection {
                s.update(point, side);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        }
    }
}



fn wheel(session: &mut Session, lines: i32, at: (usize, usize), mods: Modifiers, mode: TermMode) {
    if lines == 0 {
        return;
    }
    if mode.intersects(TermMode::MOUSE_MODE) && !mods.shift {
        let action = if lines > 0 { MouseAction::WheelUp } else { MouseAction::WheelDown };
        if let Some(bytes) = encode_mouse(action, at.0, at.1, mods, mode) {
            // Programs scroll several lines per report, so one per notch feels right.
            session.write(bytes.repeat((lines.unsigned_abs() as usize).div_ceil(3)));
        }
    } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) && !mods.shift {
        let arrow: &[u8] = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        session.write(arrow.repeat(lines.unsigned_abs() as usize));
    } else {
        session.term.lock().scroll_display(Scroll::Delta(lines));
    }
}

fn scroll_to(session: &Session, bar: Rect, y: f32) {
    let mut term = session.term.lock();
    let (history, screen) = (term.history_size() as f32, term.screen_lines() as f32);
    // Centre the thumb on the pointer.
    let top = (y - bar.min.y) / bar.height() * (history + screen) - screen / 2.0;
    let offset = (history - top).clamp(0.0, history).round() as i32;
    let delta = offset - term.grid().display_offset() as i32;
    term.scroll_display(Scroll::Delta(delta));
}

fn scrollbar(
    painter: &egui::Painter,
    bar: Rect,
    pane: Rect,
    session: &Session,
    palette: &Palette,
    hover: Option<Pos2>,
) {
    let term = session.term.lock();
    let (history, screen) = (term.history_size() as f32, term.screen_lines() as f32);
    let offset = term.grid().display_offset() as f32;
    drop(term);
    let active = session.view.scrolling || hover.is_some_and(|p| bar.contains(p));
    if history == 0.0 || !(active || offset > 0.0 || hover.is_some_and(|p| pane.contains(p))) {
        return;
    }
    let total = history + screen;
    let height = (bar.height() * screen / total).max(24.0);
    let top = bar.min.y + (bar.height() - height) * (history - offset) / history;
    let width = if active { 7.0 } else { 4.0 };
    let thumb = Rect::from_min_size(pos2(bar.max.x - width - 2.0, top), vec2(width, height));
    painter.rect_filled(thumb, width / 2.0, mix(palette.bg, palette.fg, if active { 0.5 } else { 0.25 }));
}

pub struct Link {
    pub url: String,
    pub cells: Range<usize>,
    pub row: usize,
}

/// The hyperlink under a viewport cell: an OSC 8 link, or a URL in the text, wrapped lines included.
fn link_at<T>(term: &Term<T>, col: usize, row: usize) -> Option<Link> {
    let grid = term.grid();
    let offset = grid.display_offset();
    let line = viewport_to_point(offset, Point::new(row, Column(col))).line;
    let cols = grid.columns();
    let safe = |url: &str| {
        // Terminal output is untrusted: never hand file: or custom schemes to the OS.
        ["https://", "http://", "mailto:"].iter().any(|s| url.starts_with(s))
    };
    if let Some(link) = grid[line][Column(col)].hyperlink() {
        let same = |c: usize| grid[line][Column(c)].hyperlink().is_some_and(|l| l == link);
        let start = (0..=col).rev().take_while(|c| same(*c)).last()?;
        let end = (col..cols).take_while(|c| same(*c)).last()? + 1;
        return safe(link.uri()).then(|| Link { url: link.uri().to_owned(), cells: start..end, row });
    }

    let wraps = |l: Line| grid[l][Column(cols - 1)].flags.contains(Flags::WRAPLINE);
    let mut first = line;
    while first > grid.topmost_line() && line.0 - first.0 < 20 && wraps(first - 1) {
        first -= 1;
    }
    let mut last = line;
    while last < grid.bottommost_line() && last.0 - line.0 < 20 && wraps(last) {
        last += 1;
    }
    let text: Vec<char> = (first.0..=last.0)
        .flat_map(|l| (0..cols).map(move |c| grid[Line(l)][Column(c)].c))
        .collect();
    let at = (line.0 - first.0) as usize * cols + col;
    let found = url_around(&text, at)?;
    let url: String = text[found.clone()].iter().collect();
    let row_start = (line.0 - first.0) as usize * cols;
    let cells = found.start.max(row_start) - row_start..found.end.min(row_start + cols) - row_start;
    Some(Link { url, cells, row })
}

fn url_around(text: &[char], at: usize) -> Option<Range<usize>> {
    let ok = |c: char| !c.is_whitespace() && !c.is_control() && !"<>\"'`{}|\\^│".contains(c);
    if !ok(*text.get(at)?) {
        return None;
    }
    let start = (0..=at).rev().take_while(|i| ok(text[*i])).last()?;
    let mut end = (at..text.len()).take_while(|i| ok(text[*i])).last()? + 1;
    let start = (start..=at).rev().find(|i| {
        ["https://", "http://"].iter().any(|s| s.chars().enumerate().all(|(k, c)| text.get(i + k) == Some(&c)))
    })?;
    // Trailing punctuation belongs to the sentence, unless it closes a bracket within the URL.
    while end > start {
        let c = text[end - 1];
        let count = |x: char| text[start..end].iter().filter(|c| **c == x).count();
        let trim = match c {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => false,
        };
        if !trim {
            break;
        }
        end -= 1;
    }
    (at < end).then_some(start..end)
}

/// A run of ASCII cells sharing one style.
struct Run {
    text: String,
    row: usize,
    col: usize,
    color: Color32,
    flags: Flags,
}

struct TextPainter<'a> {
    painter: &'a egui::Painter,
    look: &'a Look<'a>,
    m: &'a Metrics,
}

impl TextPainter<'_> {
    fn galley(&self, text: String, family: &FontFamily, size: f32, color: Color32, flags: Flags) -> Arc<Galley> {
        let mut format = TextFormat::simple(FontId::new(size, family.clone()), color);
        format.italics = flags.contains(Flags::ITALIC);
        if flags.contains(Flags::BOLD) {
            format.coords = VariationCoords::new([(b"wght", 700.0)]);
        }
        let mut job = LayoutJob::single_section(text, format);
        job.wrap.max_width = f32::INFINITY;
        self.painter.layout_job(job)
    }

    fn family(&self, flags: Flags) -> &FontFamily {
        if flags.contains(Flags::BOLD) { &self.look.faces.bold } else { &self.look.faces.regular }
    }

    fn at(&self, col: usize, row: usize) -> Pos2 {
        self.m.origin + vec2(col as f32 * self.m.cell.x, row as f32 * self.m.cell.y)
    }

    fn run(&self, run: Run) -> Option<Shape> {
        if run.text.trim_end().is_empty() {
            return None;
        }
        let pos = self.at(run.col, run.row);
        let galley = self.galley(run.text, self.family(run.flags), self.look.size, run.color, run.flags);
        Some(Shape::galley(pos, galley, run.color))
    }

    /// A character that may come from a fallback font: centre it, and shrink it if it is too wide.
    fn glyph(&self, text: String, col: usize, row: usize, cells: usize, color: Color32, flags: Flags) -> Shape {
        let family = if cells > 1 { &self.look.faces.wide } else { self.family(flags) };
        let room = self.m.cell.x * cells as f32;
        let mut galley = self.galley(text.clone(), family, self.look.size, color, flags);
        if galley.size().x > room * 1.1 {
            let size = (self.look.size * room / galley.size().x).max(1.0);
            galley = self.galley(text, family, size, color, flags);
        }
        let free = vec2(room, self.m.cell.y) - galley.size();
        Shape::galley(self.at(col, row) + free / 2.0, galley, color)
    }
}

/// Paint the grid and return the cursor's rect.
fn paint(
    ui: &Ui,
    painter: &egui::Painter,
    session: &Session,
    look: &Look,
    m: &Metrics,
    ppp: f32,
    focused: bool,
    link: Option<(&Range<usize>, usize)>,
) -> Option<Rect> {
    let palette = look.palette;
    let text = TextPainter { painter, look, m };
    let snap = |v: f32| (v * ppp).round() / ppp;
    // Snapping each edge, not each width, keeps neighbouring cells free of seams and overlaps.
    let cells = |col: usize, row: usize, n: usize| {
        let y = m.origin.y + row as f32 * m.cell.y;
        Rect::from_min_max(
            pos2(snap(m.origin.x + col as f32 * m.cell.x), snap(y)),
            pos2(snap(m.origin.x + (col + n) as f32 * m.cell.x), snap(y + m.cell.y)),
        )
    };
    let px = 1.0 / ppp;
    let mut backgrounds = Mesh::default();
    let mut boxes = Mesh::default();
    let mut glyphs: Vec<Shape> = Vec::new();
    let mut run: Option<Run> = None;

    let term = session.term.lock();
    let blinking = term.cursor_style().blinking;
    let content = term.renderable_content();
    let default_bg = palette.resolve(
        alacritty_terminal::vte::ansi::Color::Named(alacritty_terminal::vte::ansi::NamedColor::Background),
        content.colors,
    );
    if default_bg != palette.bg {
        painter.rect_filled(painter.clip_rect(), 0.0, default_bg);
    }

    let mut cursor_shape = content.cursor.shape;
    let cursor_row = content.cursor.point.line.0 + content.display_offset as i32;
    let cursor_at = (content.cursor.point.column.0, cursor_row);
    let cursor_visible = (0..m.rows as i32).contains(&cursor_row);
    if !focused && cursor_shape != CursorShape::Hidden {
        cursor_shape = CursorShape::HollowBlock;
    } else if focused && blinking {
        let time = ui.input(|i| i.time);
        if (time / 0.53) as u64 % 2 == 1 {
            cursor_shape = CursorShape::Hidden;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(530));
    }

    for item in content.display_iter {
        let row = item.point.line.0 + content.display_offset as i32;
        let (col, cell) = (item.point.column.0, item.cell);
        if row < 0 || row as usize >= m.rows || cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let row = row as usize;
        let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        let mut fg = palette.resolve(cell.fg, content.colors);
        let mut bg = palette.resolve(cell.bg, content.colors);
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.contains(Flags::DIM) {
            fg = mix(fg, bg, 0.4);
        }
        if content.selection.is_some_and(|s| s.contains(item.point)) {
            bg = palette.selection;
        }
        let on_cursor = cursor_visible && cursor_at == (col, row as i32);
        if on_cursor && cursor_shape == CursorShape::Block {
            bg = palette.cursor;
            fg = default_bg;
        }
        if bg != default_bg {
            backgrounds.add_colored_rect(cells(col, row, width), bg);
        }

        if cell.flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT) || cell.hyperlink().is_some() {
            decorate(cell, cells(col, row, width), fg, palette, content.colors, px, &mut boxes, &mut glyphs);
        }

        let blank = cell.c == ' ' || cell.c == '\t' || cell.flags.contains(Flags::HIDDEN);
        let c = if blank { ' ' } else { cell.c };
        let style = cell.flags & (Flags::BOLD | Flags::ITALIC);
        let zero = cell.zerowidth().filter(|z| !z.is_empty());
        if c.is_ascii() && zero.is_none() {
            match &mut run {
                Some(r) if r.row == row
                    && r.col + r.text.len() == col
                    && (c == ' ' || (r.color == fg && r.flags == style)) => r.text.push(c),
                _ => {
                    glyphs.extend(run.take().and_then(|r| text.run(r)));
                    if c != ' ' {
                        run = Some(Run { text: c.into(), row, col, color: fg, flags: style });
                    }
                }
            }
        } else {
            glyphs.extend(run.take().and_then(|r| text.run(r)));
            if !boxdraw::draw(c, cells(col, row, 1), fg, px, &mut boxes, &mut glyphs) {
                let mut s = String::from(c);
                s.extend(zero.into_iter().flatten());
                // An emoji selector asks for the color version even in a single cell.
                let wide = if zero.is_some_and(|z| z.contains(&'\u{fe0f}')) { 2 } else { width };
                glyphs.push(text.glyph(s, col, row, wide, fg, style));
            }
        }
    }
    glyphs.extend(run.take().and_then(|r| text.run(r)));
    drop(term);

    painter.add(Shape::mesh(backgrounds));
    painter.add(Shape::mesh(boxes));
    painter.extend(glyphs);

    if let Some((range, row)) = link {
        let r = cells(range.start, row, range.len());
        let line = Rect::from_min_max(pos2(r.min.x, r.max.y - px.max(1.0)), r.max);
        painter.rect_filled(line, 0.0, palette.ansi[12]);
    }
    if !cursor_visible {
        return None;
    }
    let r = cells(cursor_at.0, cursor_row as usize, 1);
    let bar = (2.0 * px).max(1.5);
    match cursor_shape {
        CursorShape::HollowBlock => {
            painter.rect_stroke(r, 0.0, Stroke::new(1.0, palette.cursor), StrokeKind::Inside);
        }
        CursorShape::Beam => {
            painter.rect_filled(Rect::from_min_size(r.min, vec2(bar, r.height())), 0.0, palette.cursor);
        }
        CursorShape::Underline => {
            painter.rect_filled(Rect::from_min_max(pos2(r.min.x, r.max.y - bar), r.max), 0.0, palette.cursor);
        }
        CursorShape::Block | CursorShape::Hidden => {}
    }
    Some(r)
}

fn decorate(
    cell: &alacritty_terminal::term::cell::Cell,
    r: Rect,
    fg: Color32,
    palette: &Palette,
    overrides: &alacritty_terminal::term::color::Colors,
    px: f32,
    mesh: &mut Mesh,
    shapes: &mut Vec<Shape>,
) {
    let color = cell.underline_color().map_or(fg, |c| palette.resolve(c, overrides));
    let thick = px.max(1.0);
    let mut line = |y: f32, x0: f32, x1: f32, color| {
        mesh.add_colored_rect(Rect::from_min_max(pos2(x0, y), pos2(x1, y + thick)), color);
    };
    let base = r.max.y - 2.0 * thick;
    let f = cell.flags;
    if f.contains(Flags::STRIKEOUT) {
        line(r.center().y, r.min.x, r.max.x, fg);
    }
    if f.contains(Flags::UNDERCURL) {
        let points = (0..=8)
            .map(|i| {
                let t = i as f32 / 8.0;
                pos2(r.min.x + r.width() * t, base + (t * std::f32::consts::TAU).sin() * thick)
            })
            .collect();
        shapes.push(Shape::line(points, Stroke::new(thick, color)));
    } else if f.intersects(Flags::DOTTED_UNDERLINE | Flags::DASHED_UNDERLINE) || (cell.hyperlink().is_some() && !f.intersects(Flags::ALL_UNDERLINES)) {
        line(base, r.min.x, r.min.x + r.width() / 2.0, color);
    } else if f.contains(Flags::DOUBLE_UNDERLINE) {
        line(base - 2.0 * thick, r.min.x, r.max.x, color);
        line(base, r.min.x, r.max.x, color);
    } else if f.contains(Flags::UNDERLINE) {
        line(base, r.min.x, r.max.x, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str, at: usize) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        url_around(&chars, at).map(|r| chars[r].iter().collect())
    }

    #[test]
    fn urls() {
        assert_eq!(url("see https://a.b/c.", 8).as_deref(), Some("https://a.b/c"));
        assert_eq!(url("(https://a.b/x_(y))", 5).as_deref(), Some("https://a.b/x_(y)"));
        assert_eq!(url("see https://a.b/c", 1), None);
        assert_eq!(url("https://a.b end", 12), None);
        assert_eq!(url("file:///etc/passwd", 3), None);
    }
}

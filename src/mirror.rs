//! A pane as somebody else sees it: the lines of its screen that have changed, as terminal text.
//!
//! The text goes into a terminal on the other PC that has no program behind it. So what is shown there is
//! drawn by the same code as our own panes, and there is nothing one could type into.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use std::fmt::Write;

/// The changes of one pane's screen. The first one of a pane holds all of it, each later one builds on it.
pub use crate::link::Screen;

/// What the other side has already seen of a pane.
#[derive(Default)]
pub struct Seen {
    size: (usize, usize),
    lines: Vec<String>,
    cursor: String,
}

impl Seen {
    /// Everything that differs from what was sent last, or None. Always the live screen: how far somebody
    /// has scrolled back in their own window is their own business.
    pub fn changes<T>(&mut self, pane: u64, term: &Term<T>) -> Option<Screen> {
        let (cols, rows) = (term.columns(), term.screen_lines());
        let mut text = String::new();
        if self.size != (cols, rows) {
            *self = Self { size: (cols, rows), lines: vec![String::new(); rows], cursor: String::new() };
            // No wrapping: every line is placed by itself.
            text.push_str("\x1b[0m\x1b[?7l\x1b[2J");
        }
        for (row, seen) in self.lines.iter_mut().enumerate() {
            let line = line(term, row, cols);
            if *seen != line {
                let _ = write!(text, "\x1b[{};1H{line}", row + 1);
                *seen = line;
            }
        }
        let Point { line, column } = term.grid().cursor.point;
        let shown = if term.mode().contains(TermMode::SHOW_CURSOR) { 'h' } else { 'l' };
        let cursor = format!("\x1b[{};{}H\x1b[?25{shown}", line.0.max(0) + 1, column.0 + 1);
        if !text.is_empty() || self.cursor != cursor {
            text.push_str(&cursor);
            self.cursor = cursor;
        }
        (!text.is_empty()).then_some(Screen { pane, cols: cols as u16, rows: rows as u16, text })
    }
}

const LOOKS: [(Flags, &str); 10] = [
    (Flags::BOLD, ";1"),
    (Flags::DIM, ";2"),
    (Flags::ITALIC, ";3"),
    (Flags::UNDERLINE, ";4"),
    (Flags::DOUBLE_UNDERLINE, ";4:2"),
    (Flags::UNDERCURL, ";4:3"),
    (Flags::DOTTED_UNDERLINE, ";4:4"),
    (Flags::DASHED_UNDERLINE, ";4:5"),
    (Flags::INVERSE, ";7"),
    (Flags::STRIKEOUT, ";9"),
];

/// One line, from its beginning to its last cell that isn't blank; the rest is wiped.
fn line<T>(term: &Term<T>, row: usize, cols: usize) -> String {
    let cells = &term.grid()[Line(row as i32)];
    let blank = |c: &Cell| {
        c.c == ' ' && c.bg == Color::Named(NamedColor::Background) && !c.flags.intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
    };
    let end = (0..cols).rev().find(|c| !blank(&cells[Column(*c)])).map_or(0, |c| c + 1);
    let mut text = String::new();
    let mut look = String::new();
    for c in 0..end {
        let cell = &cells[Column(c)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                text.push(' ');
            }
            continue;
        }
        let mut new = String::from("\x1b[0");
        for (flag, code) in LOOKS {
            if cell.flags.contains(flag) {
                new.push_str(code);
            }
        }
        color(&mut new, cell.fg, 30);
        color(&mut new, cell.bg, 40);
        new.push('m');
        if new != look {
            text.push_str(&new);
            look = new;
        }
        // A cell can hold a tab; and what is hidden (a password's prompt, say) stays hidden.
        let hidden = cell.flags.contains(Flags::HIDDEN) || cell.c.is_control();
        text.push(if hidden { ' ' } else { cell.c });
        if !hidden && let Some(more) = cell.zerowidth() {
            text.extend(more.iter().filter(|c| !c.is_control()));
        }
    }
    text.push_str("\x1b[0m\x1b[K");
    text
}

/// By its name where it has one, so that it follows the colors of whoever looks at it.
fn color(text: &mut String, color: Color, base: usize) {
    let _ = match color {
        Color::Spec(c) => write!(text, ";{};2;{};{};{}", base + 8, c.r, c.g, c.b),
        Color::Indexed(i) => write!(text, ";{};5;{i}", base + 8),
        Color::Named(n) => match n as usize {
            i @ 0..=7 => write!(text, ";{}", base + i),
            i @ 8..=15 => write!(text, ";{}", base + 60 + i - 8),
            _ => Ok(()),
        },
    };
}

/// Only what `changes` writes gets through: text, and moving, wiping and coloring. Nothing that asks for an
/// answer, names a window or fills a clipboard, whatever the other side sends.
pub fn harmless(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text.chars();
    while let Some(c) = rest.next() {
        if c != '\x1b' {
            if !c.is_control() {
                out.push(c);
            }
            continue;
        }
        if rest.next() != Some('[') {
            continue;
        }
        let mut inside = String::new();
        for c in rest.by_ref() {
            if c.is_ascii_digit() || ";:?".contains(c) {
                inside.push(c);
                continue;
            }
            let known = match c {
                'H' | 'J' | 'K' | 'm' => !inside.contains('?'),
                'h' | 'l' => inside == "?7" || inside == "?25",
                _ => false,
            };
            if known {
                let _ = write!(out, "\x1b[{inside}{c}");
            }
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::Processor;

    struct Size(usize, usize);
    impl Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    struct Two {
        here: Term<VoidListener>,
        there: Term<VoidListener>,
        seen: Seen,
        in_here: Processor,
        in_there: Processor,
    }

    impl Two {
        fn new(cols: usize, rows: usize) -> Self {
            let term = || Term::new(Config::default(), &Size(cols, rows), VoidListener);
            Self { here: term(), there: term(), seen: Seen::default(), in_here: Processor::new(), in_there: Processor::new() }
        }

        /// The program writes; the change goes over; both screens must be the same.
        fn write(&mut self, text: &str) -> usize {
            self.in_here.advance(&mut self.here, text.as_bytes());
            let Some(s) = self.seen.changes(1, &self.here) else { return 0 };
            assert_eq!(harmless(&s.text), s.text, "our own text must get through whole");
            self.in_there.advance(&mut self.there, s.text.as_bytes());
            for row in 0..self.here.screen_lines() {
                for col in 0..self.here.columns() {
                    let at = Point::new(Line(row as i32), Column(col));
                    let (a, b) = (&self.here.grid()[at], &self.there.grid()[at]);
                    // (A tab lies in its cell as such, and goes over as the blank it looks like.)
                    let sign = |c: &Cell| if c.c == '\t' { ' ' } else { c.c };
                    let look = |c: &Cell| (sign(c), c.bg, c.flags - Flags::WRAPLINE, (sign(c) != ' ').then_some(c.fg));
                    assert_eq!(look(a), look(b), "line {row}, column {col}");
                }
            }
            assert_eq!(self.here.grid().cursor.point, self.there.grid().cursor.point);
            s.text.len()
        }
    }

    #[test]
    fn the_other_side_sees_the_same_screen() {
        let mut two = Two::new(40, 8);
        two.write("hello \x1b[1;31mred\x1b[0m \x1b[48;5;24mblue ground\x1b[0m\r\n");
        two.write("\x1b[38;2;10;200;30mgreen\x1b[0m \x1b[7mturned\x1b[0m \x1b[4munder\x1b[0m \x1b[93mbright\r\n");
        two.write("wide: \u{6f22}\u{5b57} and e\u{301}, a box \u{2500}\u{2502}\r\n");
        two.write(&"long line that wraps around the edge of the screen. ".repeat(4));
        for i in 0..30 {
            two.write(&format!("\r\nscrolling {i}\t|"));
        }
        two.write("\x1b[2;5Hin the middle\x1b[K\x1b[?25l");
        two.write("\x1b[2J\x1b[H");
    }

    #[test]
    fn only_what_changed_is_sent() {
        let mut two = Two::new(100, 30);
        for i in 0..29 {
            two.write(&format!("this is line number {i} of a full screen\r\n"));
        }
        assert!(two.write("x") < 60);
        assert_eq!(two.write(""), 0);
    }

    #[test]
    fn a_new_size_sends_everything_again() {
        let mut two = Two::new(40, 8);
        two.write("one\r\ntwo\r\nthree");
        two.here.resize(Size(30, 5));
        two.there.resize(Size(30, 5));
        assert!(two.write("!") > 20);
    }

    #[test]
    fn what_is_hidden_stays_hidden() {
        let mut two = Two::new(40, 4);
        two.in_here.advance(&mut two.here, b"\x1b[8msecret\x1b[0m shown");
        let sent = two.seen.changes(1, &two.here).unwrap().text;
        assert!(!sent.contains("secret") && sent.contains("shown"), "{sent:?}");
    }

    #[test]
    fn nothing_but_drawing_gets_through() {
        let evil = "a\x1b]52;c;aGk=\x07b\x1b]0;title\x1b\\c\x1b[6nd\x1b[?1000he\x1bPq\x1b\\f\x07\x1b[5;5Hg\r\n\x1b[31mh\x1b[c";
        let left = harmless(evil);
        assert!(!left.contains(']') || !left.contains("\x1b]"));
        for bad in ["\x1b]", "\x1b[6n", "\x1b[?1000h", "\x1bP", "\x07", "\x1b[c", "\r", "\n"] {
            assert!(!left.contains(bad), "{bad:?} in {left:?}");
        }
        assert!(left.contains("\x1b[5;5Hg") && left.contains("\x1b[31mh"));
    }
}

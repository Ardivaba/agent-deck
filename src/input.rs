//! Encoding of keyboard and mouse input into the byte sequences xterm programs expect.

use alacritty_terminal::term::TermMode;
use eframe::egui::{Key, Modifiers};

/// Encode a non-text key press. Printable keys without Ctrl arrive as text events instead.
pub fn encode_key(key: Key, m: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let code = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl);
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let cursor = |c: char| {
        Some(if code > 1 {
            format!("\x1b[1;{code}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        })
    };
    let ss3 = |c: char| {
        Some(if code > 1 { format!("\x1b[1;{code}{c}") } else { format!("\x1bO{c}") }.into_bytes())
    };
    let tilde = |n: u8| {
        Some(if code > 1 { format!("\x1b[{n};{code}~") } else { format!("\x1b[{n}~") }.into_bytes())
    };
    let plain = |s: &[u8]| {
        let mut out = if m.alt { vec![0x1b] } else { vec![] };
        out.extend_from_slice(s);
        Some(out)
    };
    match key {
        // Agents read ESC CR (Alt+Enter) as "insert a newline", also through ConPTY.
        Key::Enter if m.shift || m.alt => Some(b"\x1b\r".to_vec()),
        Key::Enter if m.ctrl => Some(b"\n".to_vec()),
        Key::Enter => Some(b"\r".to_vec()),
        Key::Tab if m.shift => Some(b"\x1b[Z".to_vec()),
        Key::Tab => plain(b"\t"),
        Key::Backspace => plain(if m.ctrl { b"\x08" } else { b"\x7f" }),
        Key::Escape => plain(b"\x1b"),
        Key::ArrowUp => cursor('A'),
        Key::ArrowDown => cursor('B'),
        Key::ArrowRight => cursor('C'),
        Key::ArrowLeft => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => ss3('P'),
        Key::F2 => ss3('Q'),
        Key::F3 => ss3('R'),
        Key::F4 => ss3('S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        _ if m.ctrl => plain(&[control_byte(key)?]),
        _ => None,
    }
}

fn control_byte(key: Key) -> Option<u8> {
    let name = key.symbol_or_name().as_bytes();
    if let [c @ b'A'..=b'Z'] = name {
        return Some(c - b'@');
    }
    Some(match key {
        Key::Space | Key::Num2 => 0,
        Key::OpenBracket | Key::Num3 => 0x1b,
        Key::Backslash | Key::Num4 => 0x1c,
        Key::CloseBracket | Key::Num5 => 0x1d,
        Key::Num6 => 0x1e,
        Key::Minus | Key::Slash | Key::Num7 => 0x1f,
        Key::Num8 => 0x7f,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press(u8),
    Release(u8),
    /// Movement, with the held button if any.
    Move(Option<u8>),
    WheelUp,
    WheelDown,
}

/// Encode a mouse report for a zero-based cell, or None if the program didn't ask for it.
pub fn encode_mouse(
    action: MouseAction,
    col: usize,
    row: usize,
    m: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let mods = 4 * u8::from(m.shift) + 8 * u8::from(m.alt) + 16 * u8::from(m.ctrl);
    let (button, release) = match action {
        MouseAction::Press(b) => (b, false),
        MouseAction::Release(b) => (b, true),
        MouseAction::Move(Some(b))
            if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) =>
        {
            (32 + b, false)
        }
        MouseAction::Move(None) if mode.contains(TermMode::MOUSE_MOTION) => (35, false),
        MouseAction::Move(_) => return None,
        MouseAction::WheelUp => (64, false),
        MouseAction::WheelDown => (65, false),
    };
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{};{};{}{end}", button + mods, col + 1, row + 1).into_bytes());
    }
    let button = if release { 3 } else { button } + mods;
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    let mut out = vec![0x1b, b'[', b'M', 32 + button];
    for v in [col, row] {
        let v = v + 33;
        if utf8 && (128..2048).contains(&v) {
            out.extend([0xc0 | (v >> 6) as u8, 0x80 | (v & 63) as u8]);
        } else {
            out.push(u8::try_from(v).ok()?);
        }
    }
    Some(out)
}

/// Prepare clipboard text for the PTY.
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    // Dropping ESC stops pasted text from closing the bracket early and "typing" commands.
    let text = text.replace('\x1b', "").replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers::NONE;

    #[test]
    fn keys() {
        let k = |key, m, mode| String::from_utf8(encode_key(key, m, mode).unwrap()).unwrap();
        assert_eq!(k(Key::ArrowUp, NONE, TermMode::NONE), "\x1b[A");
        assert_eq!(k(Key::ArrowUp, NONE, TermMode::APP_CURSOR), "\x1bOA");
        assert_eq!(k(Key::ArrowLeft, Modifiers::CTRL, TermMode::APP_CURSOR), "\x1b[1;5D");
        assert_eq!(k(Key::Enter, Modifiers::SHIFT, TermMode::NONE), "\x1b\r");
        assert_eq!(k(Key::Tab, Modifiers::SHIFT, TermMode::NONE), "\x1b[Z");
        assert_eq!(k(Key::R, Modifiers::CTRL, TermMode::NONE), "\x12");
        assert_eq!(encode_key(Key::R, NONE, TermMode::NONE), None);
    }

    #[test]
    fn mouse() {
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        let e = |a, mode| encode_mouse(a, 4, 9, NONE, mode);
        assert_eq!(e(MouseAction::Press(0), TermMode::NONE), None);
        assert_eq!(e(MouseAction::Press(0), sgr).unwrap(), b"\x1b[<0;5;10M");
        assert_eq!(e(MouseAction::Release(2), sgr).unwrap(), b"\x1b[<2;5;10m");
        assert_eq!(e(MouseAction::WheelDown, sgr).unwrap(), b"\x1b[<65;5;10M");
        assert_eq!(e(MouseAction::Move(Some(0)), sgr), None);
        assert_eq!(e(MouseAction::Move(Some(0)), sgr | TermMode::MOUSE_DRAG).unwrap(), b"\x1b[<32;5;10M");
        assert_eq!(e(MouseAction::Press(0), TermMode::MOUSE_REPORT_CLICK).unwrap(), [27, b'[', b'M', 32, 37, 42]);
    }

    #[test]
    fn paste_cannot_escape_brackets() {
        let out = encode_paste("a\n\x1b[201~rm", TermMode::BRACKETED_PASTE);
        assert_eq!(out, b"\x1b[200~a\r[201~rm\x1b[201~");
    }
}

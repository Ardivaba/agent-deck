//! Color schemes, pane colors and the persisted configuration.

use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use eframe::egui::Color32;
use crate::helpers::Helper;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scheme {
    pub name: String,
    pub background: String,
    pub foreground: String,
    pub cursor: String,
    pub selection: String,
    /// black, red, green, yellow, blue, magenta, cyan, white, then the bright versions.
    pub ansi: Vec<String>,
}

/// A scheme with its colors parsed, ready for painting.
#[derive(Clone, Debug)]
pub struct Palette {
    pub bg: Color32,
    pub fg: Color32,
    pub cursor: Color32,
    pub selection: Color32,
    pub ansi: [Color32; 16],
}

pub const PANE_COLORS: [(&str, &str); 12] = [
    ("coral", "#ff7b72"),
    ("orange", "#ffa657"),
    ("yellow", "#f2cc60"),
    ("lime", "#a5d64c"),
    ("green", "#3fb950"),
    ("teal", "#2dd4bf"),
    ("cyan", "#56d4f5"),
    ("blue", "#58a6ff"),
    ("indigo", "#818cf8"),
    ("purple", "#bc8cff"),
    ("pink", "#f778ba"),
    ("white", "#e6edf3"),
];

/// Accepts `#rgb`, `#rrggbb` (with or without `#`) or a pane color name.
pub fn parse_color(s: &str) -> Option<Color32> {
    let s = s.trim().to_ascii_lowercase();
    let alias = match s.as_str() {
        "red" => "coral",
        "magenta" => "pink",
        "violet" => "purple",
        other => other,
    };
    if let Some((_, hex)) = PANE_COLORS.iter().find(|(n, _)| *n == alias) {
        return parse_color(hex);
    }
    let hex = s.strip_prefix('#').unwrap_or(&s);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    let (r, g, b) = match hex.len() {
        3 => ((n >> 8 & 15) * 17, (n >> 4 & 15) * 17, (n & 15) * 17),
        6 => (n >> 16 & 255, n >> 8 & 255, n & 255),
        _ => return None,
    };
    Some(Color32::from_rgb(r as u8, g as u8, b as u8))
}

pub fn hex(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

impl Scheme {
    fn new(name: &str, base: [&str; 4], ansi: &str) -> Self {
        Self {
            name: name.into(),
            background: base[0].into(),
            foreground: base[1].into(),
            cursor: base[2].into(),
            selection: base[3].into(),
            ansi: ansi.split_whitespace().map(|c| format!("#{c}")).collect(),
        }
    }

    pub fn palette(&self) -> Result<Palette, String> {
        let get = |what: &str, s: &str| {
            parse_color(s).ok_or_else(|| format!("{what}: '{s}' is not a color; use #rrggbb"))
        };
        if self.ansi.len() != 16 {
            return Err(format!("ansi needs exactly 16 colors, got {}", self.ansi.len()));
        }
        let mut ansi = [Color32::BLACK; 16];
        for (slot, s) in ansi.iter_mut().zip(&self.ansi) {
            *slot = get("ansi", s)?;
        }
        Ok(Palette {
            bg: get("background", &self.background)?,
            fg: get("foreground", &self.foreground)?,
            cursor: get("cursor", &self.cursor)?,
            selection: get("selection", &self.selection)?,
            ansi,
        })
    }
}

impl Palette {
    pub fn is_dark(&self) -> bool {
        let c = self.bg;
        u32::from(c.r()) * 3 + u32::from(c.g()) * 6 + u32::from(c.b()) < 1280
    }

    /// Color by xterm index; 256+ are alacritty's named slots.
    pub fn index(&self, i: usize) -> Color32 {
        match i {
            0..=15 => self.ansi[i],
            16..=231 => {
                let i = i - 16;
                let level = |v: usize| if v == 0 { 0 } else { (v * 40 + 55) as u8 };
                Color32::from_rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
            }
            232..=255 => Color32::from_gray((8 + (i - 232) * 10) as u8),
            _ if i == NamedColor::Background as usize => self.bg,
            _ if i == NamedColor::Cursor as usize => self.cursor,
            _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
                mix(self.ansi[i - NamedColor::DimBlack as usize], self.bg, 0.4)
            }
            _ if i == NamedColor::DimForeground as usize => mix(self.fg, self.bg, 0.4),
            _ => self.fg,
        }
    }

    pub fn resolve(
        &self,
        color: Color,
        overrides: &alacritty_terminal::term::color::Colors,
    ) -> Color32 {
        let i = match color {
            Color::Spec(Rgb { r, g, b }) => return Color32::from_rgb(r, g, b),
            Color::Indexed(i) => i as usize,
            Color::Named(n) => n as usize,
        };
        match overrides[i] {
            Some(Rgb { r, g, b }) => Color32::from_rgb(r, g, b),
            None => self.index(i),
        }
    }
}

pub const DEFAULT_SCHEME: &str = "GitHub Light";

pub fn builtin_schemes() -> Vec<Scheme> {
    vec![
        Scheme::new(
            "Tokyo Night",
            ["#1a1b26", "#c0caf5", "#c0caf5", "#33467c"],
            "15161e f7768e 9ece6a e0af68 7aa2f7 bb9af7 7dcfff a9b1d6 \
             414868 f7768e 9ece6a e0af68 7aa2f7 bb9af7 7dcfff c0caf5",
        ),
        Scheme::new(
            "Catppuccin Mocha",
            ["#1e1e2e", "#cdd6f4", "#f5e0dc", "#45475a"],
            "45475a f38ba8 a6e3a1 f9e2af 89b4fa f5c2e7 94e2d5 bac2de \
             585b70 f38ba8 a6e3a1 f9e2af 89b4fa f5c2e7 94e2d5 a6adc8",
        ),
        Scheme::new(
            "Dracula",
            ["#282a36", "#f8f8f2", "#f8f8f2", "#44475a"],
            "21222c ff5555 50fa7b f1fa8c bd93f9 ff79c6 8be9fd f8f8f2 \
             6272a4 ff6e6e 69ff94 ffffa5 d6acff ff92df a4ffff ffffff",
        ),
        Scheme::new(
            "Gruvbox Dark",
            ["#282828", "#ebdbb2", "#ebdbb2", "#504945"],
            "282828 cc241d 98971a d79921 458588 b16286 689d6a a89984 \
             928374 fb4934 b8bb26 fabd2f 83a598 d3869b 8ec07c ebdbb2",
        ),
        Scheme::new(
            "Nord",
            ["#2e3440", "#d8dee9", "#d8dee9", "#434c5e"],
            "3b4252 bf616a a3be8c ebcb8b 81a1c1 b48ead 88c0d0 e5e9f0 \
             4c566a bf616a a3be8c ebcb8b 81a1c1 b48ead 8fbcbb eceff4",
        ),
        Scheme::new(
            "One Dark",
            ["#282c34", "#abb2bf", "#528bff", "#3e4451"],
            "282c34 e06c75 98c379 e5c07b 61afef c678dd 56b6c2 abb2bf \
             5c6370 e06c75 98c379 e5c07b 61afef c678dd 56b6c2 ffffff",
        ),
        Scheme::new(
            "Campbell",
            ["#0c0c0c", "#cccccc", "#ffffff", "#3a3d41"],
            "0c0c0c c50f1f 13a10e c19c00 0037da 881798 3a96dd cccccc \
             767676 e74856 16c60c f9f1a5 3b78ff b4009e 61d6d6 f2f2f2",
        ),
        Scheme::new(
            "Solarized Dark",
            ["#002b36", "#839496", "#839496", "#0f4a58"],
            "073642 dc322f 859900 b58900 268bd2 d33682 2aa198 eee8d5 \
             586e75 cb4b16 859900 b58900 268bd2 6c71c4 2aa198 fdf6e3",
        ),
        Scheme::new(
            "Solarized Light",
            ["#fdf6e3", "#657b83", "#657b83", "#d9d2bf"],
            "073642 dc322f 859900 b58900 268bd2 d33682 2aa198 eee8d5 \
             586e75 cb4b16 859900 b58900 268bd2 6c71c4 2aa198 93a1a1",
        ),
        Scheme::new(
            "GitHub Light",
            ["#ffffff", "#24292f", "#0969da", "#b6d7ff"],
            "24292f cf222e 116329 7d4e00 0969da 8250df 1b7c83 6e7781 \
             57606a a40e26 1a7f37 633c01 218bff a475f9 3192aa 8c959f",
        ),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Claude,
    Codex,
    Shell,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Claude => "Claude",
            Kind::Codex => "Codex",
            Kind::Shell => "Shell",
        }
    }
}

/// Everything needed to recreate a pane, and its look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneSpec {
    pub id: u64,
    pub kind: Kind,
    pub cwd: PathBuf,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub scheme: Option<String>,
    #[serde(default)]
    pub font_family: Option<String>,
    #[serde(default)]
    pub font_size: Option<f32>,
    /// The agent's conversation, continued when the pane is reopened.
    #[serde(default)]
    pub session: Option<String>,
    /// The other PC never hears of this pane, not even that there is one.
    #[serde(default)]
    pub private: bool,
    /// It takes jobs from the other PC. Only the user makes a pane one.
    #[serde(default)]
    pub helper: Option<Helper>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub layout: Value,
    pub panes: Vec<PaneSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub scheme: String,
    pub custom_schemes: Vec<Scheme>,
    pub font_family: Option<String>,
    pub font_size: f32,
    pub border_width: f32,
    pub gap: f32,
    pub sidebar: bool,
    /// The conversation with the taskmaster is on the screen.
    pub talk: bool,
    /// The other PC may look at the panes of this one. Only the user turns it on, and it ends with the pairing.
    pub show_terminals: bool,
    /// Command lines used to start each kind of pane. Add your own flags here.
    pub claude_command: String,
    pub codex_command: String,
    pub shell_command: String,
    /// Start Claude with --dangerously-skip-permissions.
    pub claude_skip_permissions: bool,
    pub directory: Option<PathBuf>,
    pub recent_directories: Vec<PathBuf>,
    pub workspace: Option<Workspace>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            scheme: DEFAULT_SCHEME.into(),
            custom_schemes: Vec::new(),
            font_family: None,
            font_size: 14.0,
            border_width: 2.0,
            gap: 6.0,
            sidebar: true,
            talk: false,
            show_terminals: false,
            claude_command: "claude".into(),
            codex_command: "codex".into(),
            shell_command: if cfg!(windows) {
                "powershell.exe -NoLogo".into()
            } else {
                "exec \"${SHELL:-/bin/sh}\"".into()
            },
            claude_skip_permissions: false,
            directory: None,
            recent_directories: Vec::new(),
            workspace: None,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        if let Some(p) = std::env::var_os("AGENT_DECK_CONFIG") {
            return p.into();
        }
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::home_dir().map(|h| h.join(".config")))
        };
        base.unwrap_or_default().join("agent-deck").join("config.json")
    }

    /// Returns the config, and a message if an existing file could not be used.
    pub fn load() -> (Self, Option<String>) {
        let path = Self::path();
        let Ok(text) = std::fs::read_to_string(&path) else { return (Self::default(), None) };
        match serde_json::from_str::<Self>(&text) {
            Ok(mut c) => {
                c.custom_schemes.retain(|s| s.palette().is_ok());
                c.font_size = c.font_size.clamp(6.0, 48.0);
                c.gap = c.gap.clamp(0.0, 24.0);
                c.border_width = c.border_width.clamp(0.0, 8.0);
                (c, None)
            }
            Err(e) => {
                // Keep the broken file: the next save would otherwise destroy hand edits.
                let backup = path.with_extension("json.broken");
                let _ = std::fs::rename(&path, &backup);
                (Self::default(), Some(format!("Config was invalid ({e}); moved to {}", backup.display())))
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(tmp, path)
    }

    pub fn schemes(&self) -> Vec<Scheme> {
        let mut all = builtin_schemes();
        all.retain(|b| !self.custom_schemes.iter().any(|c| c.name.eq_ignore_ascii_case(&b.name)));
        all.extend(self.custom_schemes.iter().cloned());
        all
    }

    pub fn find_scheme(&self, name: &str) -> Option<Scheme> {
        self.schemes().into_iter().find(|s| s.name.eq_ignore_ascii_case(name.trim()))
    }

    /// The palette for a pane override, falling back to the global scheme.
    pub fn palette(&self, over: Option<&str>) -> Palette {
        over.and_then(|n| self.find_scheme(n))
            .or_else(|| self.find_scheme(&self.scheme))
            .or_else(|| self.find_scheme(DEFAULT_SCHEME))
            .and_then(|s| s.palette().ok())
            .unwrap_or_else(|| builtin_schemes()[0].palette().expect("builtin scheme is valid"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_schemes_are_valid() {
        for s in builtin_schemes() {
            s.palette().unwrap_or_else(|e| panic!("{}: {e}", s.name));
        }
        assert!(builtin_schemes()[0].palette().unwrap().is_dark());
        assert!(!builtin_schemes().last().unwrap().palette().unwrap().is_dark());
    }

    #[test]
    fn colors_parse() {
        assert_eq!(parse_color("#fff"), Some(Color32::WHITE));
        assert_eq!(parse_color("Red"), parse_color("coral"));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("+12345"), None);
        assert_eq!(parse_color("nope"), None);
        let p = builtin_schemes()[0].palette().unwrap();
        assert_eq!(p.index(196), Color32::from_rgb(255, 0, 0));
        assert_eq!(p.index(255), Color32::from_gray(238));
    }

    #[test]
    fn partial_config_uses_defaults() {
        let c: Config = serde_json::from_str(r#"{"font_size": 18}"#).unwrap();
        assert_eq!(c.font_size, 18.0);
        assert_eq!(c.scheme, DEFAULT_SCHEME);
        assert!(!c.palette(Some("no such scheme")).is_dark());
    }
}

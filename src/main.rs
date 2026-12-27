#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use agent_deck::{control, detach, helpers, restart, shown};
use eframe::egui;
use std::path::PathBuf;

fn main() {
    detach::remember_root();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("mcp") => control::run_mcp(&args[1..]),
        Some("hook") => control::run_hook(&args[1..]),
        Some("guard") => restart::guard(&args[1..]),
        _ if detach::hand_over(&args) => Ok(()),
        // Open the last workspace at once: a restart after an update.
        Some("--reopen") => run_window(args.get(1).map(PathBuf::from), true),
        // From `Start helpers.bat`: the window that runs asks, or this one becomes it.
        Some("--helpers") => match helpers::wish(args.get(1).map_or("", String::as_str)) {
            Ok(true) => Ok(()),
            Ok(false) => run_window(None, true),
            Err(e) => Err(e),
        },
        dir => run_window(dir.map(PathBuf::from), false),
    };
    if let Err(e) = result {
        eprintln!("agent-deck: {e}");
        std::process::exit(1);
    }
}

fn run_window(dir: Option<PathBuf>, reopen: bool) -> Result<(), String> {
    if reopen {
        restart::opened();
    }
    // Panes inherit this environment. Drop what identifies the terminal or agent session we were
    // started from, or agents would believe they run nested inside it.
    for name in [
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_SSE_PORT",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_CHILD_SESSION",
        "WT_SESSION",
        "WT_PROFILE_ID",
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "VSCODE_INJECTION",
    ] {
        // SAFETY: no other threads have been started yet.
        unsafe { std::env::remove_var(name) };
    }
    let dir = match dir {
        Some(d) => Some(std::path::absolute(&d).ok().filter(|d| d.is_dir()).ok_or(format!("{} is not a directory", d.display()))?),
        None => None,
    };
    #[cfg(debug_assertions)]
    let hidden = std::env::var_os("AGENT_DECK_PICTURE").is_some();
    #[cfg(not(debug_assertions))]
    let hidden = false;
    // Asked for again when the window has to be opened anew.
    let options = || {
        // A picture is taken beside the screens, without getting in anybody's way.
        let builder = egui::ViewportBuilder::default().with_active(!hidden);
        let builder = if hidden { builder.with_position([-6000.0, 100.0]).with_taskbar(false) } else { builder };
        eframe::NativeOptions {
            viewport: builder
                .with_title("Agent Deck")
                .with_app_id("agent-deck")
                .with_icon(icon())
                .with_inner_size([1400.0, 860.0])
                .with_min_inner_size([480.0, 320.0]),
            // Where the window stood is remembered beside the settings it was started with, so that a second one
            // with settings of its own doesn't change the place of the first.
            persistence_path: std::env::var_os("AGENT_DECK_CONFIG").map(|c| PathBuf::from(c).with_file_name("window.ron")),
            ..Default::default()
        }
    };
    shown::run(options, dir, reopen)
}

/// The window icon: a dark tile holding three colored panes.
fn icon() -> egui::IconData {
    const N: i32 = 64;
    let inside = |x: i32, y: i32, r: [i32; 4], radius: i32| {
        let dx = (r[0] + radius - x).max(x - (r[2] - 1 - radius)).max(0);
        let dy = (r[1] + radius - y).max(y - (r[3] - 1 - radius)).max(0);
        dx * dx + dy * dy <= radius * radius
    };
    let panes = [
        ([10, 10, 32, 54], [0xff, 0xa6, 0x57]),
        ([36, 10, 54, 30], [0x58, 0xa6, 0xff]),
        ([36, 34, 54, 54], [0x3f, 0xb9, 0x50]),
    ];
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let pane = panes.iter().find(|(r, _)| inside(x, y, *r, 4));
            rgba.extend(match pane {
                Some((_, [r, g, b])) => [*r, *g, *b, 255],
                None if inside(x, y, [0, 0, N, N], 14) => [0x1a, 0x1b, 0x26, 255],
                None => [0; 4],
            });
        }
    }
    egui::IconData { rgba, width: N as u32, height: N as u32 }
}

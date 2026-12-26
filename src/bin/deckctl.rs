//! Console companion to `agent-deck`, which on Windows is a GUI program and can't print to a shell.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = agent_deck::control::run_ctl(&args) {
        eprintln!("deckctl: {e}");
        std::process::exit(1);
    }
}

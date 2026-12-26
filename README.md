# Agent Deck

One window for many Claude Code, Codex and shell sessions. Panes are tiled, resizable, color coded,
and the agents in them can rearrange and restyle the window for you.

On Windows, run `agent-deck.exe` in this folder. Or build it yourself:

    cargo run --release -- [directory]

The project pins its own Rust toolchain in `rust-toolchain.toml`.

`publish.ps1` rebuilds `agent-deck.exe`. That works while Agent Deck is open, as does `git pull`: the file
only starts a copy of itself in `%LOCALAPPDATA%\agent-deck\run`, so it is never locked. Open windows keep
their version until they are restarted.

## Using it

| Action | How |
| --- | --- |
| New Claude / Codex / shell | `+` in the top bar, or Ctrl+Shift+N / X / T |
| Ask AI to change the window | Ctrl+Shift+P |
| Resize | Drag the gap between panes; double-click it to even them out |
| Move a pane | Drag its header onto another pane: an edge docks it there, the middle swaps |
| Rename | Double-click the name, or Ctrl+Shift+R |
| Color, scheme, font, split | Right-click a pane, its header, or its entry in the side panel |
| Side panel | Ctrl+Shift+B |
| Maximize / close | Ctrl+Shift+Enter / Ctrl+Shift+W |
| Move focus | Ctrl+Shift+arrows, Ctrl+Tab |
| Grid / even sizes | Ctrl+Shift+G / Ctrl+Shift+E |
| Font size | Ctrl+plus / minus / 0 for all panes, Ctrl+wheel for one |

"Reopen last workspace" on the start screen brings back the panes with their conversations, and so does Restart.
Each Claude pane remembers exactly which conversation it was in, also after `/clear`. Codex panes remember the
one they started with; after `/new` in Codex, the older one is reopened.

The gear in the top bar has the fonts and colors, and a switch to start Claude with
`--dangerously-skip-permissions`. It is off by default.

Mouse: drag selects, double-click selects a word, triple-click a line, Alt+drag a block. Ctrl+click opens
links. Programs that use the mouse get it; hold Shift to select or open the menu anyway. Ctrl+C copies when
text is selected and interrupts otherwise. Shift+Enter inserts a newline in agents. Files dropped on a pane
are pasted as paths.

Status: a pane is *working* while its agent is busy and shows *your turn* when it finishes or rings the bell
while you are looking elsewhere. The taskbar button flashes if the window is in the background.

## AI control

Each Claude and Codex pane is started with an extra MCP server, `agent-deck`, for that session only. Just ask
the agent: "make this pane green and put it on the left at 60%". Claude may use the tools that arrange and
restyle without prompting; opening and closing panes goes through its normal approval. Agents can't read or
type into other panes.

When an agent changes the window, a second pointer in that agent's color glides to what it changed and says
who did what. It is only a picture; your own mouse is not touched.

The Ask AI bar runs `claude -p` with only these tools, on your own Claude Code login. It may also open and
close panes.

From a script in any pane: `deckctl` lists the tools, `deckctl set_pane '{"color":"teal"}'` calls one.

The tools go through a loopback socket guarded by a random token, stored in a per-window folder in your temp
directory. Programs running as your user can read it.

## Settings

`%APPDATA%\agent-deck\config.json` (`~/.config/agent-deck/config.json` elsewhere). Edit it while the app is
closed. `claude_command`, `codex_command` and `shell_command` take extra flags, for example
`"claude --model opus"`.

## Code

- `session.rs`: PTY, terminal state (`alacritty_terminal`), activity status
- `view.rs`, `boxdraw.rs`, `input.rs`: painting, mouse and keyboard
- `layout.rs`: the tiling tree
- `detach.rs`: lets the root `agent-deck.exe` be replaced while it runs
- `ghost.rs`: the AI pointer
- `control.rs`: MCP server, CLI and socket; the tools themselves run in `app.rs`
- `resume.rs`: finds the agents' conversations on disk
- `theme.rs`, `fonts.rs`: schemes, settings, fonts

`assets/SymbolsNerdFontMono-Regular.ttf` is from Nerd Fonts (MIT, license alongside).

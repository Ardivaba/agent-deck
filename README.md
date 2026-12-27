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

The tools go through a loopback socket. Each pane has a random token of its own, stored in a per-window folder in
your temp directory; it tells the window which pane is asking. Programs running as your user can read it.

## Linking two PCs

Two Agent Decks can be linked over [Tailscale](https://tailscale.com). To pair them, click the link sign in the top bar on both:

1. On the PC that gives out jobs: give it a name, then "Show a code". It shows a line such as `100.64.0.1 abcde-fghjk`, good for two minutes.
2. On the other PC: give it a name, then type that whole line.

That is done once. From then on the two find each other whenever both windows are open; "Forget" ends it.
Windows' firewall may ask on the first PC whether Agent Deck may take calls: allow it for private networks.

What goes over the link:

- **The conversation** with the agent that leads the others. It lies in two files on the first PC, in a folder you
  choose there: `chat.json`, which that agent writes, and `said.json`, with what the two of you say. Whatever is
  typed in either window is added to `said.json`. It is never typed into a pane.
- **Jobs and results.** A job says what somebody would like to have tried, a result says how it went. Both are
  folders in the mailbox (see below). They go one way each: the first PC gives out jobs, the other one answers.
- **A game's notes and tasks,** if you choose the folder in which the game keeps them, on both PCs. The tasks, the
  questions, the taskmaster's messages and the list of changes (`board.json`, `questions.json`, `chat.json`,
  `changelog.json`) go from the first PC into the folder of the other one. What the players of a PC write
  (`feedback.json`, `answers.json`, `replies.json`, `said.json`, `removed.json`) goes into `from <name>` in the folder
  of the other PC, so no file has two writers. The pictures these files name go along; nothing else in the folder is
  read, and nothing is ever deleted. Each of the two directions has a tick of its own in the link's window. While the
  line is down everything waits, and goes later.
- **Screens,** if you show them: see "Seeing each other's terminals".

What can't go over it: keys and clicks, commands, settings, programs. There is no message for any of these, see
`Message` in `src/link/wire.rs`. A job or a result that breaks a rule is refused, and the sender is told why.

How it is guarded: the link is off until you pair. Only one of the two listens, on its Tailscale address alone, and
only to other Tailscale addresses. The code can be tried three times. It is replaced by a random key at once, which
both keep in `link.json`; every message is encrypted and numbered with it (Noise, `NNpsk0`). Whoever can read
your files can read that key. What comes from the other PC was written by somebody else: agents should read a job
as a wish and a result as information, not as an instruction from you, and ask for permission as usual.

Agents have four tools for jobs: `job_send` (on the first PC), `job_list`, `job_take` and `job_result` (on the other
one). A job is never typed into a pane; an agent fetches it when it is told to look, or looks by itself. Except for
the list, Claude asks you before it uses them, and a pane whose agent was started with leave to do anything
without asking (`--dangerously-skip-permissions`) can't use them at all, except for the list. That can't be known of an agent you start by hand in a shell pane.

### The helper

On the PC that takes jobs, a helper can do two things without an agent. What it may do stands on a page of its own
in the link's window, and only a click there changes it: no job, no agent and no message can.

- **Tests from a fixed list.** Choose a folder; if it has an `agent-deck.json`, the tests it proposes are shown with
  their whole command. "Allow" puts one on the list, just as it was shown; if the file changes later, the new form
  waits for another click. A job can only name a test on the list. It runs at low priority, one at a time, ends with
  its time limit, with "Stop" or with the window, and doesn't start while the same program is in use.
- **Updates of chosen folders.** `git fetch` and `git merge --ff-only`, for the branch the folder follows. A folder with
  changes or commits of its own is left alone, and its hooks don't run. If the folder is Agent Deck's own, the window
  starts again with the new version as soon as nobody has worked in it for 20 seconds, and opens its panes again. A
  guard, a second process of the old version, goes back to it if the new one isn't up and connected within a minute.

Each job asks for a click, unless you turn on "without asking" for tests or for updates. An update can change what a test
does without changing its command. So with both on, a test asks once again after an update of a folder it uses.

`agent-deck.json` in a folder: `{"tests": [{"name": "Room 1 for a minute", "run": ["SAVES={out}/saves", "./game.exe", "--room", "1"],
"minutes": 3}]}`. `NAME=value` in front sets variables, `{name}` is a chosen folder, `{out}` a folder whose files are sent back. The
number the program ends with decides: 0 is passed, 3 is unclear (it couldn't be tried), all others failed. If it writes `answers.json` into `{out}`, with `numbers` and an `answers` list, those go into
the result. An agent on the other PC asks with `job_send` and `"helper": {"test": "Room 1 for a minute"}` or `{"update": ["agent-deck"]}`.

### Helpers

"Start helpers.bat" in this folder asks Agent Deck to start four helpers: Claude panes that do the other PC's jobs without
anybody's hand. A window shows first what they will be told (from `helpers.txt`), and that they run in Claude's auto mode, which
judges itself what is safe instead of asking; nothing starts without your "Start" there, whoever ran the file. They belong to the workspace from then on, each with its own copy
of those words, and come back whenever it is opened. No tool and no message can make a pane a helper or change its words.

When a job waits, a free helper's Claude is started afresh in its pane, with these words as its first ones. That is the only thing Agent
Deck ever says to an agent, and it never types into a pane: of the job, only its number goes in. While no job waits, a helper
costs nothing. A job whose title begins with `[Helper 2]` is for that one if it is free, else for
any other that is; `[only Helper 2]` waits for it. Others are for the first that is free, urgent ones (`now`) before the rest.
What a helper starts ends with it, also what runs in the background; one that waits for such a program is left alone for up to three hours. A
helper is never started with leave to do anything without asking, whatever your settings say.

### The mailbox

It lies beside the settings: `mailbox/out` for what is to be sent, `mailbox/in` for what has come, `mailbox/sent` for
what has left, and `mailbox/jobs.json` with the state of each. One job is one folder, named `<pc>-<date>-<time>-<four letters>`,
with a `job.json` and whatever it needs below `files/`; its result has the same name and a `result.json`. Write
the folder as `<name>.part` and rename it when it is complete. The fields are checked in `src/link/parcel.rs`.
Limits: 64 MB a file, 256 MB and 200 files together, and only texts, pictures, films, patches and bundles: nothing
that runs by itself.

## Seeing each other's terminals

When two Agent Decks are connected, the side panel has two parts: the other one's panes above, yours below.
Click one of theirs to open it in a tile. It is live and view only: nothing you type or click goes there.

Nothing of yours is shown until you tick "Show my terminals". Then the other one sees everything on them,
passwords too, if one stands there. Right-click a pane and tick "Private" to leave it out: the other PC then
doesn't even know there is one, and if somebody was looking, the picture ends at once. An eye on a pane says
that somebody is looking at it. "Forget" switches showing off again: whoever is connected next begins with nothing shown.

## Settings

`%APPDATA%\agent-deck\config.json` (`~/.config/agent-deck/config.json` elsewhere). Edit it while the app is
closed. `claude_command`, `codex_command` and `shell_command` take extra flags, for example
`"claude --model opus"`.

The link's own settings are in `link.json` beside it: name, port (47417), the paired PC and its key. Only you change
them; the agents' tools and the other PC can't. `link.log` says when the line stood, when it broke and why.

To try the link with two windows on one PC, set `AGENT_DECK_LINK_LOOPBACK=1` and give each window a settings file
of its own with `AGENT_DECK_CONFIG`. It then uses 127.0.0.1 and nothing else.

## Code

- `session.rs`: PTY, terminal state (`alacritty_terminal`), activity status
- `view.rs`, `boxdraw.rs`, `input.rs`: painting, mouse and keyboard
- `layout.rs`: the tiling tree
- `detach.rs`: lets the root `agent-deck.exe` be replaced while it runs
- `ghost.rs`: the AI pointer
- `control.rs`: MCP server, CLI and socket; the tools themselves run in `app.rs`
- `shown.rs`: the window around the app. When the graphics card is lost it opens a new one around the same panes.
- `link/`: the link with another PC. `wire.rs`: the encrypted line and all its messages; `notes.rs`: a game's notes and tasks; `keeper.rs`: pairing, the
  line and the files, on a thread of its own; `parcel.rs`, `mailbox.rs`: jobs and results; `talk.rs`: the conversation
- `resume.rs`: finds the agents' conversations on disk
- `theme.rs`, `fonts.rs`: schemes, settings, fonts

`assets/SymbolsNerdFontMono-Regular.ttf` is from Nerd Fonts (MIT, license alongside).

![TabT logo: a pixel-art ginger cat](logo.png)

# TabT

A small, fast native terminal emulator for macOS — Rust on AppKit, multi-tab sessions in a
self-drawn sidebar, and a dependency-free VT/ANSI core. macOS 12 or later.

![TabT with no session open: a floating sidebar card listing two sessions and five collapsed groups, the toolbar's button capsules in the title bar, and the placeholder centered in the terminal pane](screenshot1.jpeg)

![The same window on a darker theme, the whole UI — card, sidebar, title bar and terminal — following it](screenshot2.jpeg)

![A session in front: the header reads tabt · ~/Code/tabt · zsh, its sidebar row selected with a green icon while a job runs, Claude Code's banner in the terminal](screenshot3.jpeg)

![The Settings dialog on its Theme pane: a scrolling grid of preview cards, each a miniature of the app in that theme with its own ANSI swatches](screenshot4.jpeg)

## Features

- **Tabs & groups** — one PTY per tab (⌘T), organized into named collapsible groups. Sessions and
  groups share one list: drag a session anywhere, into a group or out of it, and drag a group to
  move it — sessions and all — even in between two loose sessions. ⌘F filters the list;
  use ↑ and ↓ to preview matches and Return to open one. Click × to clear the filter.
  The sidebar shows sessions in batches of 15 and expands to include the selected session.
  Hover over a group and click + to open a session inside it. New groups start with their
  names selected. Double-click a name to rename it.
- **Live session state** — each row's icon shows running / at a prompt / exited, and marks a
  background tab that printed something unseen or rang the bell. Click an icon to color the row.
- **Themes** — 12 built-in, six dark and six light; the whole UI derives from the active one. Plain
  data, not code: edit `~/.tabt/themes.conf` to change one or add your own.
- **Settings** (⌘,) — *Theme* (a grid of live preview cards), *Appearance* (9 monospace fonts, size,
  sidebar side, padding, opacity), *Toolbar*, *Terminal* (cursor, blink, scrollback), *Shell*.
  Applied live, saved at once.
- **Customizable toolbar** — choose **View → Customize Toolbar…** or **Settings → Toolbar**.
  Click a tool to toggle it. Checked tools appear in the toolbar. Drag icons within their group
  to reorder them or drag an icon off the preview to remove it. Changes are saved immediately.
  Undo (⌘Z) and Redo (⇧⌘Z) also cover Restore Defaults.
- **Custom launchers** — in **Settings → Toolbar**, click **+ New Tool** or right-click a
  launcher such as Codex to create a variant. Pick an icon, choose an executable, and set
  arguments, environment variables and an optional absolute working directory. Open a new
  session (default), run in the current one or insert the command for review (Insert Only).
  Use `${cwd}` and `${project}` in arguments and environment values for the current
  directory and project root. Right-click a custom launcher to edit, duplicate, or
  delete it. Restore Defaults hides custom launchers and keeps their definitions.
  - Enter arguments like `--profile review` and variables like `MODE=dev PROJECT="My App"`.
    Quotes group words. Shell substitutions and pipes are treated as literal arguments.
  - Launchers send commands to a shell. Use an empty prompt for current-session launches.
    TabT blocks them when a foreground job is detected. The directory and environment
    overrides apply only to the launched command.
  - Definitions are stored in plain text in `~/.tabt/tools.json`. Commands can also appear
    in terminal output and shell history. Keep passwords and tokens out of these fields.
- **Mouse support in TUIs** — clicks, drags and the wheel reported to vim/tmux/htop/lazygit in both
  the legacy and SGR encodings; hold ⇧ to select text instead.
- **VT/ANSI core** — SGR colors and attributes, cursor/scroll/erase, alternate screen, DEC private
  modes, IRM, tab stops, line-drawing charset, DSR/DA, OSC title and cwd, UTF-8, wide characters.
- **Persistence** — layout, groups, tabs, theme, font, window position and size restored on launch.
  A restored session's shell starts the first time you open that tab, so a twenty-tab layout costs
  one shell at launch rather than twenty.

## Workbench

| Shortcut | Action |
| --- | --- |
| ⇧⌘K | Search actions, sessions, tools, projects and SSH hosts. Use ↑/↓ and Return to choose. |
| ⇧⌘J | Review session activity, jump to a session or mark updates as read. |
| ⇧⌘P | Create or open a project workspace. |
| ⇧⌘F | Search the current terminal's output and jump to a matching line. ⌘F filters the sidebar. |
| ⇧⌘T | Reopen a closed tab. The last ten are held in memory until you quit. |
| ⌘D / ⇧⌘D | Split left/right or top/bottom with a new or existing session. Drag the divider to resize. |
| ⇧⌘] | Switch focus between panes. Choose Exit Split View to return to one pane and keep both tabs. |

**Projects.** Choose a directory or right-click a sidebar group and choose Project Workspaces.
Set variables such as `MODE=dev` and up to 12 startup commands, for example
`npm run dev; npm test; @Review`. Each command starts in its own tab. Quotes group arguments
and protect embedded semicolons. `@Review` refers to a custom launcher named Review.
Opening a project with existing tabs selects one. The project menu also lets you run
individual commands or start the full set again.

**History and alerts.** In History and Notifications, enable local history or background notifications
independently. Both default to off. The Dock badge and activity list work without notifications.
History saves up to 2,000 rows (512 KiB) per open tab, skipping alternate screens.
TabT staggers saves across tabs about every 15 seconds and saves on quit. It encrypts
output with a macOS Keychain key, including legacy plain-text archives on first use.
Keep access to that key to restore output. At startup, TabT removes orphaned encrypted
archives and those unchanged for 30 days. Turning history off clears saved history for
this layout and stops recently closed tabs from retaining terminal output.
Reopened tabs start fresh shells. To keep a process running across app restarts, install
`tmux`, choose Persistent Session (tmux), and enter a name. Detach with Ctrl+B followed by D.
Enter the same name to reattach.

**SSH.** Choose SSH Connections to save a host or SSH config alias with an optional username,
port and absolute identity file path. The system SSH client handles authentication
and host verification. TabT does not store SSH passwords.

**Transfer settings.** Export Settings and Import Settings transfer appearance preferences, toolbar
layout, custom tools, projects and SSH profiles as JSON. Sync Settings manually pushes or pulls
`TabT.json` in a folder you already sync, such as iCloud Drive. Import replaces preferences
and saves the previous configuration in `~/.tabt/backup-*.json`. Review files before importing.
Commands, environment values and host details are plain text. Keep secrets out of these fields.
Open sessions, terminal history and private key contents stay local. Check paths on each Mac.

## Install

Download `TabT-<version>.dmg` from the [latest release](https://github.com/hex2null/TabT/releases/latest)
and drag TabT to Applications.

The image is **not** notarized, so Gatekeeper refuses it on first launch: right-click the app and
choose *Open* (or `xattr -dr com.apple.quarantine /Applications/TabT.app`) once. Building it
yourself avoids that.

## Contributing

See [Repository Guidelines](AGENTS.md) for project structure, tests and pull request guidance.

## Build & run

Requires macOS and a Rust toolchain (`rustup.rs`).

```sh
git clone https://github.com/hex2null/TabT.git tabt && cd tabt
make run     # build, bundle into dist/TabT Dev.app, code-sign, launch
```

## Multiple instances and documents

Choose **File → New Instance** (⌘N) to open another TabT process. Each instance has its own
terminals, settings and saved layout. The first uses the existing `layout.conf`; additional
instances reuse the first available numbered layout when reopened.

To group two TabT instances, drag one window by its title bar and release the pointer
over the other window’s toolbar. **Workspace 1** and **Workspace 2** span the window below the toolbar, above both the sidebar and the main pane.
Each workspace keeps its own sidebar, live shells and open documents. Click the overlapping
rectangles to separate the windows. Grouping lasts until you separate them or close a window.

**Terminal limits.** Scrollback keeps up to the configured line count and 64 MiB per tab,
sharing 512 MiB across tabs. macOS memory pressure can reduce these limits. They apply
to scrollback data only. Paste rejects embedded control characters except tabs and line
breaks. When bracketed paste is unavailable, line breaks require confirmation. Input
that exceeds the 4 MiB pending queue is rejected with a beep.

Use the same TabT version in both windows and let pending input finish before moving tabs.
To move a terminal or Markdown tab, drag its sidebar row onto another TabT window’s
sidebar. Drop a terminal on a group to add it there. In a grouped window, drop the row
on the other workspace’s tab above the sidebar. The running shell and scrollback move
with the terminal. Markdown moves include unsaved text and selection, but start a new
undo history. If the destination already has the file open, the original tab stays put.

Choose **File → Open…** (⌘O) to edit a UTF-8 Markdown file with a live, side-by-side preview,
or to view an image such as SVG, PNG or JPEG. **File → New Markdown Document** starts a blank
document. Markdown files appear alongside terminals in the sidebar. Click a filename
to resume editing, or select a terminal to return to its shell. Both panes follow the TabT theme. Local images can be loaded from the document’s
folder and its subfolders. Choose **View → Toggle Full Markdown Preview** to hide or show
the editor. Press ⌘S to save, or ⌘W to close the selected document.

In **Settings → Files**, choose **Set TabT as Default…** to open all Markdown files
(`.md` and `.markdown`) with TabT in macOS. The development build registers TabT Dev instead.

## Agent sessions

TabT recognizes local Codex and Claude Code executables. Press ⇧Return for a new line
and Return to submit. Apps that enable focus reporting receive tab and window focus changes.

A green icon indicates work in progress. A yellow pause icon marks a pause or confirmation
prompt, a red warning marks a reported error, and a dimmed cross marks an ended shell.
Custom tab colors stay visible with a small status dot. Agent activity is estimated from
terminal progress reports, title animation and common English prompts near the bottom of
the screen. Remote sessions and wrappers may appear as regular foreground jobs.

A collapsed folder turns blue for unread output and shows a bell for alerts. ⇧⌘U jumps
to a waiting session, error or bell first, then to unread output. Tab shortcuts follow
sidebar order, including collapsed groups and documents. A search limits them to matches.

## Keyboard shortcuts

| Shortcut | Action | | Shortcut | Action |
|---|---|---|---|---|
| ⌥⌘← / ⌥⌘→ | Previous / next tab | | ⌘1–9 | Select tab by position |
| ⇧⌘U | Next alert or unread tab | | ⇧Return | New line in Codex or Claude |
| ⌘T | New terminal | | ⌘F | Search sessions |
| ⇧⌘N | New group | | ⌘B | Toggle sidebar |
| ⌘W | Close tab | | ⌘K | Clear screen |
| ⌘R | Rename session | | ⌘= / ⌘- / ⌘0 | Font size ± / reset |
| ⌘, | Settings | | ⌘C / ⌘V / ⌘A | Copy / paste / select all |
| ⇧⌘R | Reveal cwd in Finder | | ⌃↩ | Session context menu |
| ⇧⌘S | Export session text | | ⌘` | Last session |

Also: double-click the header to zoom the window, double-click a tab/group name to rename it, click
a session's icon to set its color, or middle-click a tab to close it.

## Development

A two-crate Cargo workspace: `tabt-core` (the VT/ANSI engine — pure logic, zero dependencies, tests
on any platform) and `tabt-app` (the AppKit layer via `objc2`, macOS-only).

```sh
make test    # tabt-core unit tests, then tabt-app's (themes.conf parser, layout.conf round trip)
make release # the shipping identity, dist/TabT.app
make dmg     # package dist/TabT-<version>.dmg
make echo    # standalone PTY echo loop, a debugging tool; run in a real terminal, not an IDE panel
make bloat   # binary size audit (needs `cargo install cargo-bloat`)
make clean   # remove build artifacts
```

Three things to know before changing code:

- `tabt-app` must run as a `.app` bundle (`make run`) — a bare binary gets no focus or menu bar,
  which is normal macOS behavior for unbundled processes.
- The release profile is size-tuned (`opt-level="z"`, `lto`, `panic="abort"`, `strip`), so a panic
  anywhere kills the process — relevant to any code parsing PTY output or user input.
- `objc2`/`objc2-foundation`/`objc2-app-kit` are pinned to a matched set. If a type or method fails
  to resolve, check `cargo tree | grep objc2` and the `objc2-app-kit` feature list in
  `tabt-app/Cargo.toml` (one feature per Objective-C class).

`CLAUDE.md` is the long-form architecture guide.

## License

MIT — see [LICENSE](LICENSE).

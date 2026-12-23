//! Persistence for the sidebar layout (~/.tabt/layout.conf; a development build uses its own
//! directory, see `branding.rs`).
//!
//! Stores "structure + light state": the [`Settings`] block (colors/font/window/terminal
//! preferences) + each group's name/collapsed state + each tab's title and last working directory
//! (cwd). On next launch a new shell is spawned directly in the restored cwd.
//!
//! The format is hand-written INI (no serde, to keep binary size down): `[section]` headers +
//! `key = value` lines. The sidebar's top level holds sessions and groups in one order, and the file
//! stores it as one sequence of sections: sessions belonging to no group go in `[tabs]` sections and
//! groups in `[group]` sections, **both repeatable**, and the order they appear in is the order the
//! sidebar draws them (repeated sections also preserve duplicate group names). Within a section each `tab = title` is
//! one tab, optionally followed by a `cwd = path` line (belonging to the nearest tab). Lines starting with `#`/`;` and
//! blank lines are ignored.
//!
//! ```ini
//! [settings]
//! style = Tokyo Night
//! font_family = Menlo
//! font_size = 13
//! sidebar_width = 200
//! sidebar_right = false
//! cursor_shape = bar
//! scrollback = 5000
//! shell = /bin/zsh
//!
//! [tabs]
//! tab = Loose tab
//! cwd = /Users/me
//!
//! [group]
//! name = Default
//! collapsed = false
//! tab = tabt
//! cwd = /Users/me/proj
//! auto = true
//! tab = server
//!
//! [group]
//! name = Work
//! collapsed = true
//! tab = api
//! ```
//!
//! `auto = true` marks a tab whose title the app derived (from the shell's OSC title) rather than
//! one the user chose with a rename; the app is free to replace a derived title, never a chosen
//! one. It is written only for the derived case, so **an absent `auto` means pinned** — which is
//! what makes a config written before the key existed keep its renames.
//!
//! Note: values are not escaped -- a newline in a group name/tab title would corrupt the format,
//! so every title goes through `sanitize_label` on the way in *and* on the way out. That matters
//! more than it used to: a title can now arrive from the shell via OSC, i.e. from a remote host.
//!
//! [`parse`] and [`render`] are the whole format; [`load`] and [`save`] are just `fs` around them.
//! The split is what makes the format testable: `load()` reads a path under `$HOME`, so a test
//! written against it would read (and `save` would overwrite) the user's live config.
//!
//! Two rules hold for every key. Unknown keys and unknown sections are **ignored**, so a config
//! written by a newer version stays readable by an older one and no migration step is ever needed;
//! and enumerated values are stored **by name**, never by index, so adding or reordering a variant
//! cannot silently repoint an existing config (the same reason `style` is a theme name).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::settings::{CursorShape, NewTabDir};

/// Highest valid tab color index (must match sidebar::dot_colors: indices 0..=8).
const MAX_DOT: u8 = 8;

/// Persistent state of one tab, in both directions: what [`parse`] reads back and what the caller
/// hands to [`save`]. One struct rather than the tuple this used to be — it is at five fields, and
/// `auto` is a bool next to two others that a positional form makes easy to transpose.
pub struct TabState {
    pub archive: u128,
    pub title: String,
    pub cwd: String,
    pub dot: u8,      // 0 = default/auto; 1..=8 = a named slot of the theme's palette (sidebar::dot_colors)
    pub locked: bool, // locked tabs are protected from being closed (⌘W / the tab menu's Close)
    /// Whether `title` was *derived* (from the shell's OSC title, or the directory) rather than
    /// chosen by the user with ⌘R — in which case the app is free to re-derive it and the stored
    /// value is only there to keep the file readable and the first frame after launch correct.
    ///
    /// Written as `auto = true` and **absent means false**, i.e. pinned. That inversion is what
    /// makes every config written before this key existed safe: those titles were all either
    /// renames or the old auto-generated "Terminal <n>", and treating them as pinned keeps the
    /// renames rather than letting the first OSC title overwrite them.
    pub auto: bool,
}

/// One tab as the caller hands it back to [`save`].
pub type SavedTab = TabState;
/// One top-level entry on the way out; the same shape [`parse`] reads back, groups included
/// ([`ParsedGroup`]).
pub type SavedItem = Item;

/// Everything in the `[settings]` block: the app-wide preferences, all of them live-editable
/// through the settings dialog and written back on every change.
pub struct Settings {
    pub style: String, // theme name, never an index (themes may be added/reordered)
    pub font_family: String,
    pub font_size: f64,
    pub sidebar_w: f64,
    pub sidebar_right: bool, // true = sidebar on the right
    pub window_w: f64,       // saved window content width (0 = use the built-in default)
    pub window_h: f64,       // saved window content height (0 = use the built-in default)
    // Saved window position (AppKit screen coordinates, bottom-left origin). `None` — the key being
    // absent — means "no saved position, center it", which is what every config written before this
    // existed says. It cannot be a sentinel number the way the size is: 0 is a real coordinate, and
    // so is a negative one, on a display sitting above or left of the main one.
    // Toolbar buttons switched off in Settings → Toolbar, by their short keys. Stored as the
    // hidden set so a button a later version adds shows up rather than staying hidden.
    pub toolbar_hidden: Vec<String>,
    // The order the customizer's drag left them in, by the same keys. Empty = the built-in order;
    // a key this build does not know is dropped, and a shown key the list does not mention is
    // appended (see `toolbar::layout`).
    pub toolbar_order: Vec<String>,
    /// One-based position in sidebar order. Zero restores an empty selection.
    pub selected_tab: Option<usize>,
    pub window_x: Option<f64>,
    pub window_y: Option<f64>,
    pub cursor_shape: CursorShape,
    pub cursor_blink: bool,
    pub scrollback: usize,   // lines of history per terminal
    pub shell: String,       // empty = resolve $SHELL at spawn time (see pty::spawn)
    pub new_tab_dir: NewTabDir,
    pub padding: f64,        // inset between the terminal's edge and the first cell
    pub opacity: f64,        // background opacity, 1.0 = opaque
}

/// Widest scrollback a config may ask for. Rows are stored trimmed, but this is still an
/// allocation per line — the cap is what keeps a typo in a hand-edited file from eating memory.
const MAX_SCROLLBACK: usize = 200_000;
/// Narrowest scrollback: shallower than a screen makes the wheel useless.
const MIN_SCROLLBACK: usize = 100;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            style: crate::theme::DEFAULT_NAME.to_string(),
            font_family: crate::settings::DEFAULT_FAMILY.to_string(),
            font_size: crate::settings::DEFAULT_SIZE,
            sidebar_w: crate::sidebar::SIDEBAR_W,
            sidebar_right: false,
            window_w: 0.0,
            window_h: 0.0,
            toolbar_hidden: Vec::new(),
            toolbar_order: Vec::new(),
            selected_tab: None,
            window_x: None,
            window_y: None,
            cursor_shape: CursorShape::Block,
            cursor_blink: false,
            scrollback: tabt_core::DEFAULT_HISTORY_MAX,
            shell: String::new(),
            new_tab_dir: NewTabDir::Active,
            padding: crate::settings::DEFAULT_PAD,
            opacity: 1.0,
        }
    }
}

/// The layout read back: the settings block + the sidebar's top level, in file order.
pub struct Layout {
    pub settings: Settings,
    pub items: Vec<Item>,
}

/// One top-level entry: a run of sessions belonging to no group, or a group.
///
/// A `[tabs]` section is a **run** rather than one tab because that is exactly what the section is
/// — `cwd`/`dot`/`lock`/`auto` attach to the nearest `tab =` above them, so the tabs of one section
/// have to stay in one list for [`read_tab_key`] to fill. Loose sessions and groups interleave, so
/// there can be any number of `[tabs]` sections and their position among the `[group]` ones is
/// what says where those sessions sit in the sidebar.
pub enum Item {
    Tabs(Vec<TabState>),
    Group(ParsedGroup),
}

/// A group as parsed: name, collapsed, its tabs.
pub type ParsedGroup = (String, bool, Vec<TabState>, u64);

pub fn dir() -> PathBuf {
    let mut p = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    // `.tabt` for the shipped app; a development build gets its own directory so the two don't
    // overwrite each other's layout (see `branding.rs`).
    p.push(crate::branding::CONFIG_DIR);
    p
}

struct InstanceLayout {
    path: PathBuf,
    lock: fs::File,
}

impl Drop for InstanceLayout {
    fn drop(&mut self) {
        // A concurrent fork can briefly hold another reference until exec.
        let _ = self.lock.unlock();
    }
}

// Hold the first free slot for the process lifetime. macOS releases the advisory lock
// on exit (including a crash), so the next instance can restore that slot's layout.
fn claim_layout(root: &Path) -> std::io::Result<InstanceLayout> {
    fs::create_dir_all(root)?;
    for index in 1u64.. {
        let stem = if index == 1 { "layout".to_owned() } else { format!("layout-{index}") };
        let lock = fs::File::options().create(true).truncate(false).write(true)
            .open(root.join(format!("{stem}.lock")))?;
        match lock.try_lock() {
            Ok(()) => return Ok(InstanceLayout { path: root.join(format!("{stem}.conf")), lock }),
            Err(std::fs::TryLockError::WouldBlock) => continue,
            Err(std::fs::TryLockError::Error(err)) => return Err(err),
        }
    }
    unreachable!()
}

pub(crate) fn file() -> Option<&'static Path> {
    static SLOT: OnceLock<Option<InstanceLayout>> = OnceLock::new();
    SLOT.get_or_init(|| claim_layout(&dir()).inspect_err(|err| {
        eprintln!("Cannot reserve a layout file: {err}");
    }).ok()).as_ref().map(|slot| slot.path.as_path())
}

/// The theme definitions, in the same directory (see `theme::parse` for the format). Kept in a file
/// of its own rather than as more sections of `layout.conf`, because [`save`] rewrites that file
/// wholesale from in-memory state on every change — hand-written themes living there would be
/// dropped by the first save that didn't model them. This one the app writes exactly once, when it
/// isn't there, copying [`bundled_themes_file`] out verbatim.
pub fn themes_file() -> PathBuf {
    let mut p = dir();
    p.push("themes.conf");
    p
}

/// The read-only theme defaults shipped inside the app bundle (`bundle/themes.conf` in the repo,
/// installed by the Makefile into `Contents/Resources/`), used when the user has no copy yet.
///
/// Resolved from the executable's own path — `Contents/MacOS/<exec>` → `../Resources` — rather than
/// through `NSBundle`, which would mean enabling another `objc2-foundation` class feature for one
/// lookup. A bare `cargo build` binary is not in a bundle, so the path it yields simply doesn't
/// exist and the caller falls through; `None` is the case where the executable can't be located at
/// all. The file is inside the signed bundle, so it is genuinely read-only: editing it invalidates
/// the app's signature, which is why the editable copy in `~/.tabt` exists at all.
pub fn bundled_themes_file() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut p = exe.parent()?.parent()?.to_path_buf();
    p.push("Resources");
    p.push("themes.conf");
    Some(p)
}

/// The INI section currently being parsed.
enum Section {
    None,
    Settings,
    Tabs, // [tabs]: a run of sessions belonging to no group
    Group,
}

/// Load the layout; if the file is missing or empty, provide a default group + a single tab.
pub fn load() -> Layout {
    parse(&file().and_then(|p| fs::read_to_string(p).ok()).unwrap_or_default())
}

/// Parse the config text. Every unrecognized line, key, section or value is skipped and leaves the
/// default in place — `panic = "abort"` turns one bad line in a hand-edited file into a dead app,
/// so this must never fail.
pub fn parse(text: &str) -> Layout {
    let mut s = Settings::default();
    let mut items: Vec<Item> = Vec::new();
    let mut section = Section::None;

    for raw in text.lines() {
        let line = raw.trim();
        // Skip blank lines and comments (# / ;).
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        // Header [name]: switch the current section; each [group] opens a new group (order preserved, duplicate names allowed).
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            match name.trim() {
                "settings" => section = Section::Settings,
                // Each section header opens a new entry, so the document's order *is* the
                // sidebar's: a `[tabs]` run written between two groups reads back between them.
                "tabs" => {
                    section = Section::Tabs;
                    items.push(Item::Tabs(Vec::new()));
                }
                "group" => {
                    section = Section::Group;
                    items.push(Item::Group((String::new(), false, Vec::new(), 0)));
                }
                _ => section = Section::None, // unknown section: ignore its keys
            }
            continue;
        }
        // key = value (value may contain '='; split only on the first '=').
        let (key, value) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => continue,
        };
        match section {
            Section::Settings => match key {
                "style" => s.style = value.to_string(),
                "font_family" => {
                    // "system" was an older selectable value; map it back to the default so the
                    // settings pop-up always has a matching entry to select.
                    if !value.is_empty() && value != "system" {
                        s.font_family = value.to_string();
                    }
                }
                "font_size" => {
                    if let Ok(n) = value.parse::<f64>() {
                        s.font_size = n;
                    }
                }
                "sidebar_width" => {
                    if let Ok(n) = value.parse::<f64>() {
                        s.sidebar_w = n;
                    }
                }
                "sidebar_right" => s.sidebar_right = truthy(value),
                "window_width" => {
                    if let Ok(n) = value.parse::<f64>() {
                        s.window_w = n;
                    }
                }
                "toolbar_hidden" => {
                    s.toolbar_hidden =
                        value.split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_string).collect()
                }
                "toolbar_order" => {
                    s.toolbar_order =
                        value.split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_string).collect()
                }
                "selected_tab" => s.selected_tab = value.parse().ok(),
                "window_x" => s.window_x = value.parse::<f64>().ok(),
                "window_y" => s.window_y = value.parse::<f64>().ok(),
                "window_height" => {
                    if let Ok(n) = value.parse::<f64>() {
                        s.window_h = n;
                    }
                }
                // Enumerated settings are read by name; an unknown name is the default, never an
                // error (a config from a newer version may well carry a variant this build lacks).
                "cursor_shape" => s.cursor_shape = CursorShape::from_name(value),
                "cursor_blink" => s.cursor_blink = truthy(value),
                "new_tab_dir" => s.new_tab_dir = NewTabDir::from_name(value),
                "scrollback" => {
                    if let Ok(n) = value.parse::<usize>() {
                        s.scrollback = n.clamp(MIN_SCROLLBACK, MAX_SCROLLBACK);
                    }
                }
                "shell" => s.shell = value.to_string(),
                "padding" => {
                    if let Ok(n) = value.parse::<f64>() {
                        s.padding = n.clamp(0.0, crate::settings::MAX_PAD);
                    }
                }
                "opacity" => {
                    if let Ok(n) = value.parse::<f64>() {
                        s.opacity = n.clamp(crate::settings::MIN_OPACITY, 1.0);
                    }
                }
                _ => {} // unknown key: ignored, so a newer version's config stays readable
            },
            Section::Tabs => {
                if let Some(Item::Tabs(run)) = items.last_mut() {
                    read_tab_key(run, key, value);
                }
            }
            Section::Group => {
                if let Some(Item::Group(g)) = items.last_mut() {
                    match key {
                        "project" => g.3 = value.parse().unwrap_or(0),
                        "name" => g.0 = value.to_string(),
                        "collapsed" => g.1 = truthy(value),
                        // tab / cwd / dot / lock belong to the nearest tab in this section.
                        _ => read_tab_key(&mut g.2, key, value),
                    }
                }
            }
            Section::None => {}
        }
    }

    // When entirely empty (no loose tabs and no tabs inside groups), add one loose tab so a
    // terminal is available.
    let total_tabs: usize = items
        .iter()
        .map(|i| match i {
            Item::Tabs(run) => run.len(),
            Item::Group(g) => g.2.len(),
        })
        .sum();
    if total_tabs == 0 {
        // No title: the app derives one from where the shell lands. Naming it here would make a
        // first-launch tab look like the user had chosen that name, and it would then be kept.
        items.push(Item::Tabs(vec![TabState { archive: 0, title: String::new(), cwd: String::new(), dot: 0, locked: false, auto: true }]));
    }

    Layout { settings: s, items }
}

/// The tab-level keys, shared by `[tabs]` and `[group]`: `tab` opens a new one, the rest attach to
/// the nearest one above them.
fn read_tab_key(tabs: &mut Vec<TabState>, key: &str, value: &str) {
    match key {
        "tab" => tabs.push(TabState { archive: 0, title: value.to_string(), cwd: String::new(), dot: 0, locked: false, auto: false }),
        "archive" => {
            if let Some(t) = tabs.last_mut() { t.archive = value.parse().unwrap_or(0); }
        }
        "cwd" => {
            if let Some(t) = tabs.last_mut() {
                t.cwd = value.to_string();
            }
        }
        "dot" => {
            if let (Some(t), Ok(n)) = (tabs.last_mut(), value.parse::<u8>()) {
                t.dot = if n <= MAX_DOT { n } else { 0 }; // ignore out-of-range indices
            }
        }
        "lock" => {
            if let Some(t) = tabs.last_mut() {
                t.locked = truthy(value);
            }
        }
        "auto" => {
            if let Some(t) = tabs.last_mut() {
                t.auto = truthy(value);
            }
        }
        _ => {}
    }
}

/// A boolean value: `true` (any case) or `1`; anything else is false.
fn truthy(value: &str) -> bool {
    value.eq_ignore_ascii_case("true") || value == "1"
}

/// The longest label kept. A title is drawn into a sidebar row a couple of hundred points wide, so
/// anything beyond this is invisible either way; the cap exists to stop a remote host from writing
/// an unbounded line into the config file.
const MAX_LABEL: usize = 200;

/// Whether a character may appear in a tab or group label.
///
/// Rejects control characters — a newline in a value would corrupt the config format, which does no
/// escaping — and the private-use block AppKit maps its function keys into, so a stray arrow key
/// cannot type a glyph into a rename box.
pub fn is_typable(ch: char) -> bool {
    !ch.is_control() && !('\u{E000}'..='\u{F8FF}').contains(&ch)
}

/// Reduce arbitrary text to something safe to store as a label and draw in a row.
///
/// Both label sources run through this: what the user types into the rename box, and the OSC 0/1/2
/// title, which arrives from whatever is on the other end of the PTY — possibly a remote host over
/// ssh — and is therefore untrusted input reaching both the sidebar and `layout.conf`.
///
/// Truncation counts **characters, not bytes**: the OSC payload is bytes repaired by
/// `from_utf8_lossy`, and slicing that by byte offset would panic mid-character. Under
/// `panic = "abort"` that is the whole app, not one tab.
///
/// An empty result means "no usable label", which every caller treats as absent rather than as a
/// blank name.
pub fn sanitize_label(s: &str) -> String {
    s.chars().filter(|c| is_typable(*c)).take(MAX_LABEL).collect::<String>().trim().to_string()
}

/// The longest stored path. `PATH_MAX` on macOS, which no real cwd exceeds — the cap is here for
/// the same reason [`MAX_LABEL`] is, to bound what an invented one can write into the file.
const MAX_PATH: usize = 1024;

/// Reduce a shell-reported working directory to something safe to store.
///
/// The second untrusted string that reaches this file, and for a while the only one not filtered:
/// a tab's cwd is whatever OSC 7 reported, `Grid::osc_dispatch` percent-decodes that payload with
/// no filtering at all, and `render` writes it into a format that does no escaping. So
/// `\x1b]7;file://h/tmp/%0Alock%20%3D%20true` — one escape sequence, from any host the user has
/// ssh'd to — used to append a `lock = true` line of its own to the entry, and the tab came back
/// from the next launch locked and refusing ⌘W. The `%0A[group]` form is worse: it opens a section,
/// and every tab below it in the file is read back into a group that was never created.
///
/// Control characters are the whole of the attack (a value cannot span two lines without one), so
/// they are the whole of the filter — unlike a label, a path is free to hold anything else it likes.
/// Truncation counts **characters, not bytes**, for the reason [`sanitize_label`] does: the payload
/// is bytes repaired by `from_utf8_lossy`, and slicing that by byte offset panics mid-character.
/// Trimmed because [`parse`] trims what it reads, so an untrimmed path would not round-trip anyway.
pub fn sanitize_path(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(MAX_PATH).collect::<String>().trim().to_string()
}

/// Write the layout back.
pub fn save(s: &Settings, items: &[SavedItem]) {
    if let Some(path) = file() {
        let _ = write_private(path, render(s, items).as_bytes());
    }
}

pub(crate) fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt, time::SystemTime};
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), nonce));
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .mode(0o600)
        .write(true)
        .open(&tmp)?;
    let result = out.write_all(data).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Render the config text: the counterpart of [`parse`], and the whole of the write side.
fn render(s: &Settings, items: &[SavedItem]) -> String {
    // For each tab, write one tab= line and optional cwd=/dot=/lock= lines.
    let write_tabs = |out: &mut String, tabs: &[SavedTab]| {
        for t in tabs {
            // Both untrusted strings are sanitized on the way out as well as on the way in: this is
            // the last point before either becomes a line in a file with no escaping, and a newline
            // in one would corrupt it. The title arrives from OSC 0/1/2 and the cwd from OSC 7 —
            // same PTY, same possibly-remote host, same lack of any escaping to protect them.
            out.push_str(&format!("tab = {}\n", sanitize_label(&t.title)));
            if t.archive != 0 { out.push_str(&format!("archive = {}\n", t.archive)); }
            let cwd = sanitize_path(&t.cwd);
            if !cwd.is_empty() {
                out.push_str(&format!("cwd = {}\n", cwd));
            }
            if t.dot != 0 {
                out.push_str(&format!("dot = {}\n", t.dot));
            }
            if t.locked {
                out.push_str("lock = true\n");
            }
            if t.auto {
                out.push_str("auto = true\n");
            }
        }
    };

    let mut out = String::new();
    out.push_str("[settings]\n");
    out.push_str(&format!("style = {}\n", s.style));
    out.push_str(&format!("font_family = {}\n", s.font_family));
    out.push_str(&format!("font_size = {}\n", s.font_size));
    out.push_str(&format!("sidebar_width = {}\n", s.sidebar_w));
    out.push_str(&format!("sidebar_right = {}\n", s.sidebar_right));
    if s.window_w > 0.0 && s.window_h > 0.0 {
        out.push_str(&format!("window_width = {}\n", s.window_w));
        out.push_str(&format!("window_height = {}\n", s.window_h));
    }
    if !s.toolbar_hidden.is_empty() {
        out.push_str(&format!("toolbar_hidden = {}\n", s.toolbar_hidden.join(",")));
    }
    if !s.toolbar_order.is_empty() {
        out.push_str(&format!("toolbar_order = {}\n", s.toolbar_order.join(",")));
    }
    if let Some(index) = s.selected_tab {
        out.push_str(&format!("selected_tab = {index}\n"));
    }
    if let (Some(x), Some(y)) = (s.window_x, s.window_y) {
        out.push_str(&format!("window_x = {}\n", x));
        out.push_str(&format!("window_y = {}\n", y));
    }
    out.push_str(&format!("cursor_shape = {}\n", s.cursor_shape.name()));
    out.push_str(&format!("cursor_blink = {}\n", s.cursor_blink));
    out.push_str(&format!("scrollback = {}\n", s.scrollback));
    out.push_str(&format!("new_tab_dir = {}\n", s.new_tab_dir.name()));
    out.push_str(&format!("padding = {}\n", s.padding));
    out.push_str(&format!("opacity = {}\n", s.opacity));
    // Only when set: an empty value would read as "a shell called nothing" to a human editing the
    // file, where the absent key plainly means "whatever $SHELL says".
    if !s.shell.is_empty() {
        out.push_str(&format!("shell = {}\n", s.shell));
    }
    // In list order, which is the whole of how the interleaving is stored: a `[tabs]` run before
    // a `[group]` section is a set of loose sessions sitting above that group in the sidebar.
    for item in items {
        match item {
            // An empty run would read back as nothing at all, so it is simply not written.
            Item::Tabs(tabs) => {
                if !tabs.is_empty() {
                    out.push_str("\n[tabs]\n");
                    write_tabs(&mut out, tabs);
                }
            }
            Item::Group((name, collapsed, tabs, project)) => {
                out.push_str("\n[group]\n");
                out.push_str(&format!("name = {}\n", name));
                out.push_str(&format!("collapsed = {}\n", collapsed));
                if *project != 0 { out.push_str(&format!("project = {project}\n")); }
                write_tabs(&mut out, tabs);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_instances_restore_separate_layouts() {
        let root = std::env::temp_dir().join(format!("tabt-slot-test-{}", std::process::id()));
        let primary = claim_layout(&root).unwrap();
        let second = claim_layout(&root).unwrap();
        assert_eq!(primary.path, root.join("layout.conf"));
        assert_eq!(second.path, root.join("layout-2.conf"));
        fs::write(&second.path, "second layout").unwrap();
        drop(second);
        let reopened = claim_layout(&root).unwrap();
        assert_eq!(fs::read_to_string(&reopened.path).unwrap(), "second layout");
        drop((primary, reopened));
        fs::remove_dir_all(root).unwrap();
    }

    /// A pinned tab (the user named it); `auto_tab` is the derived-title counterpart.
    fn tab(title: &str, cwd: &str, dot: u8, locked: bool) -> SavedTab {
        TabState { archive: 0, title: title.to_string(), cwd: cwd.to_string(), dot, locked, auto: false }
    }

    fn auto_tab(title: &str, cwd: &str) -> SavedTab {
        TabState { archive: 0, title: title.to_string(), cwd: cwd.to_string(), dot: 0, locked: false, auto: true }
    }

    /// Every session belonging to no group, in list order — each `[tabs]` run flattened, which is
    /// what the app does with them as well.
    fn loose(l: &Layout) -> Vec<&TabState> {
        l.items
            .iter()
            .filter_map(|i| match i {
                Item::Tabs(run) => Some(run),
                Item::Group(_) => None,
            })
            .flatten()
            .collect()
    }

    fn groups(l: &Layout) -> Vec<&ParsedGroup> {
        l.items
            .iter()
            .filter_map(|i| match i {
                Item::Group(g) => Some(g),
                Item::Tabs(_) => None,
            })
            .collect()
    }

    /// The top level as a readable sketch: a loose session is its title, a group its name in
    /// braces. What the interleaving tests actually assert on.
    fn shape(l: &Layout) -> Vec<String> {
        l.items
            .iter()
            .flat_map(|i| match i {
                Item::Tabs(run) => run.iter().map(|t| t.title.clone()).collect::<Vec<_>>(),
                Item::Group(g) => vec![format!("{{{}}}", g.0)],
            })
            .collect()
    }

    /// A config written before `auto` existed — every v0.3.0 one — has to restore *pinned*, or the
    /// first title the shell reports would overwrite a name the user had chosen. This is the whole
    /// reason the key is written for the derived case rather than the chosen one.
    #[test]
    fn a_tab_without_the_auto_key_is_pinned() {
        let back = parse("[tabs]\ntab = My Build\ncwd = /srv\n");
        assert_eq!(loose(&back)[0].title, "My Build");
        assert!(!loose(&back)[0].auto);
    }

    /// And the key is honored when present, in a group as well as at the top level.
    #[test]
    fn the_auto_key_is_read_in_both_sections() {
        let back = parse("[tabs]\ntab = ~\nauto = true\n\n[group]\nname = W\ntab = api\nauto = true\ntab = kept\n");
        assert!(loose(&back)[0].auto);
        assert!(groups(&back)[0].2[0].auto);
        assert!(!groups(&back)[0].2[1].auto); // the key attaches to the nearest tab above it only
    }

    /// A newline is the one character that would actually corrupt the format: `parse` splits on
    /// lines, so the tail of a title would come back as a bogus key.
    #[test]
    fn sanitize_strips_control_characters() {
        assert_eq!(sanitize_label("build\nlock = true"), "buildlock = true");
        assert_eq!(sanitize_label("a\tb\rc"), "abc");
        assert_eq!(sanitize_label("\u{1b}]0;nested"), "]0;nested");
    }

    /// `=`, `[` and `#` are safe in a *value* — `parse` splits on the first `=` and takes the rest
    /// verbatim — so the sanitizer must not mangle a legitimate title that contains them.
    #[test]
    fn sanitize_keeps_punctuation_and_unicode() {
        assert_eq!(sanitize_label("make test [2/3] #ci"), "make test [2/3] #ci");
        assert_eq!(sanitize_label("\u{4e2d}\u{6587} ~/\u{9879}\u{76ee}"), "\u{4e2d}\u{6587} ~/\u{9879}\u{76ee}");
    }

    /// The cap counts characters, never bytes: an OSC title is bytes through `from_utf8_lossy`, and
    /// byte-slicing one mid-character panics — which `panic = "abort"` turns into a dead app.
    #[test]
    fn sanitize_truncates_by_characters_not_bytes() {
        let long = "\u{4e2d}".repeat(500);
        let out = sanitize_label(&long);
        assert_eq!(out.chars().count(), MAX_LABEL);
        assert!(out.chars().all(|c| c == '\u{4e2d}'));
    }

    /// An unusable title has to come back empty so the caller can fall through to the next rung of
    /// the naming chain rather than showing a blank row.
    #[test]
    fn sanitize_yields_empty_for_nothing_usable() {
        assert_eq!(sanitize_label(""), "");
        assert_eq!(sanitize_label("\n\t\r"), "");
        assert_eq!(sanitize_label("   "), "");
        assert_eq!(sanitize_label("\u{f8ff}"), ""); // the private-use block AppKit's function keys live in
    }

    /// A sanitized title has to survive the config round trip unchanged, since that is where it
    /// goes next.
    #[test]
    fn sanitized_title_round_trips_through_the_config() {
        let title = sanitize_label("deploy [prod] = go");
        let text = render(&Settings::default(), &[Item::Tabs(vec![tab(&title, "/tmp", 0, false)])]);
        let back = parse(&text);
        assert_eq!(loose(&back)[0].title, title);
    }

    /// An OSC 7 cwd is as untrusted as an OSC 0/1/2 title and reaches the same unescaped file, so a
    /// newline in one must not be able to write a second key. Both payloads below are what one
    /// escape sequence from a remote host produces: the first used to lock the tab it followed, the
    /// second to open a section and sweep every tab under it into a group nobody made.
    #[test]
    fn an_injected_cwd_cannot_write_a_second_key() {
        let text = render(
            &Settings::default(),
            &[Item::Tabs(vec![
                tab("one", "/tmp/\nlock = true", 0, false),
                tab("two", "/tmp/\n[group]\nname = x", 0, false),
            ])],
        );
        let back = parse(&text);
        assert_eq!(loose(&back).len(), 2, "an injected [group] split the tab list");
        assert!(!groups(&back).iter().any(|g| g.0 == "x"), "an injected section became a group");
        assert!(!loose(&back)[0].locked, "an injected lock line locked the tab");
        assert_eq!(loose(&back)[0].cwd, "/tmp/lock = true");
    }

    /// Everything written must come back, so a settings change survives the next launch. Goes
    /// through `render`/`parse` rather than `save`/`load`, which would read and overwrite the
    /// developer's own ~/.tabt-dev/layout.conf.
    #[test]
    fn round_trip_preserves_every_field() {
        let s = Settings {
            style: "Gruvbox Light".to_string(),
            font_family: "Monaco".to_string(),
            font_size: 15.0,
            sidebar_w: 240.0,
            sidebar_right: true,
            window_w: 1200.0,
            window_h: 800.0,
            toolbar_hidden: vec!["copy".to_string(), "share".to_string()],
            toolbar_order: vec!["clear".to_string(), "space".to_string(), "claude".to_string()],
            selected_tab: Some(3),
            window_x: Some(-40.0),
            window_y: Some(-120.5),
            cursor_shape: CursorShape::Underline,
            cursor_blink: true,
            scrollback: 12_000,
            shell: "/bin/bash".to_string(),
            new_tab_dir: NewTabDir::Active,
            padding: 4.0,
            opacity: 0.85,
        };
        let items = vec![
            Item::Tabs(vec![tab("Loose", "/tmp", 3, true), auto_tab("~", "/Users/me")]),
            Item::Group(("Work".to_string(), true, vec![tab("api", "/srv", 0, false), tab("web", "", 8, false)], 0)),
        ];

        let back = parse(&render(&s, &items));

        let g = &back.settings;
        assert_eq!(g.style, "Gruvbox Light");
        assert_eq!(g.font_family, "Monaco");
        assert_eq!(g.font_size, 15.0);
        assert_eq!(g.sidebar_w, 240.0);
        assert!(g.sidebar_right);
        assert_eq!((g.window_w, g.window_h), (1200.0, 800.0));
        // Negative and fractional on purpose: a display above or left of the main one gives both,
        // and the size fields' "0 means unset" trick would swallow the first of them.
        assert_eq!(g.selected_tab, Some(3));
        assert_eq!((g.window_x, g.window_y), (Some(-40.0), Some(-120.5)));
        assert_eq!(g.toolbar_hidden, vec!["copy".to_string(), "share".to_string()]);
        assert_eq!(g.toolbar_order, vec!["clear".to_string(), "space".to_string(), "claude".to_string()]);
        assert!(g.cursor_shape == CursorShape::Underline);
        assert!(g.cursor_blink);
        assert_eq!(g.scrollback, 12_000);
        assert_eq!(g.shell, "/bin/bash");
        assert!(g.new_tab_dir == NewTabDir::Active);
        assert_eq!(g.padding, 4.0);
        assert_eq!(g.opacity, 0.85);

        let loose = loose(&back);
        assert_eq!(loose.len(), 2);
        assert_eq!(loose[0].title, "Loose");
        assert_eq!(loose[0].cwd, "/tmp");
        assert_eq!(loose[0].dot, 3);
        assert!(loose[0].locked);
        assert!(!loose[0].auto); // pinned: the user named this one
        assert_eq!(loose[1].title, "~");
        assert!(loose[1].auto); // derived: the app may re-derive it

        let groups = groups(&back);
        assert_eq!(groups.len(), 1);
        let (name, collapsed, tabs, _) = &groups[0];
        assert_eq!(name, "Work");
        assert!(collapsed);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[1].title, "web");
        assert_eq!(tabs[1].dot, 8);
    }

    /// A config from a newer version (unknown key, unknown section) must still load, and a
    /// hand-edited garbage line must leave the default rather than abort the process.
    #[test]
    fn unknown_and_malformed_input_falls_back_to_defaults() {
        let text = "\
[settings]
style = Nord
font_size = not-a-number
cursor_shape = hologram
scrollback = 7
opacity = 12
future_key = 42
no equals sign here

[experiments]
style = Should Be Ignored

[tabs]
tab = One
dot = 99
";
        let l = parse(text);
        assert_eq!(l.settings.style, "Nord", "a known key still applies");
        assert_eq!(l.settings.font_size, crate::settings::DEFAULT_SIZE, "an unparseable value keeps the default");
        assert!(l.settings.cursor_shape == CursorShape::Block, "an unknown enum name is the default");
        assert_eq!(l.settings.scrollback, MIN_SCROLLBACK, "an out-of-range number is clamped, not rejected");
        assert_eq!(l.settings.opacity, 1.0);
        assert_eq!(loose(&l).len(), 1);
        assert_eq!(loose(&l)[0].title, "One");
        assert_eq!(loose(&l)[0].dot, 0, "an out-of-range dot index falls back to the default");
    }

    /// An empty file must still yield a terminal to show.
    #[test]
    fn empty_config_yields_one_tab() {
        let l = parse("");
        assert_eq!(loose(&l).len(), 1);
        // Deliberately unnamed: the app names it after the directory the shell starts in.
        assert_eq!(loose(&l)[0].title, "");
        assert!(groups(&l).is_empty());
        assert_eq!(l.settings.style, crate::theme::DEFAULT_NAME);
    }

    /// Groups and loose sessions share one ordered list, so the file has to carry that order and
    /// not merely its two halves: a `[tabs]` run written between two groups has to come back
    /// between them.
    #[test]
    fn project_and_archive_ids_follow_their_own_rows() {
        let original=parse("[group]\nname = A\nproject = 42\ntab = test\narchive = 77\n[tabs]\ntab = loose\n");
        let result=parse(&render(&original.settings,&original.items));
        assert_eq!(groups(&result)[0].3,42);
        assert_eq!(groups(&result)[0].2[0].archive,77);
        assert_eq!(loose(&result)[0].archive,0);
    }

    #[test]
    fn interleaved_order_round_trips() {
        let items = vec![
            Item::Tabs(vec![tab("top", "/tmp", 0, false)]),
            Item::Group(("Work".to_string(), false, vec![tab("api", "/srv", 0, false)], 0)),
            Item::Tabs(vec![tab("middle", "/tmp", 0, false)]),
            Item::Group(("Scratch".to_string(), true, vec![], 0)),
            Item::Tabs(vec![tab("bottom", "/tmp", 0, false)]),
        ];
        let back = parse(&render(&Settings::default(), &items));
        assert_eq!(shape(&back), vec!["top", "{Work}", "middle", "{Scratch}", "bottom"]);
        // An empty group is still a group — it is a place to drop sessions into, and it holds a
        // position of its own in that list.
        assert!(groups(&back)[1].1, "the collapsed flag of an empty group survived");
    }

    /// Every config written before the two lists became one puts its single `[tabs]` section above
    /// every group, which is exactly where those sessions were drawn — so document order restores
    /// such a file unchanged, with no migration step.
    #[test]
    fn a_legacy_layout_reads_back_in_its_old_visual_order() {
        let back = parse("[tabs]\ntab = loose\n\n[group]\nname = A\ntab = a1\n\n[group]\nname = B\ntab = b1\n");
        assert_eq!(shape(&back), vec!["loose", "{A}", "{B}"]);
        assert_eq!(groups(&back)[0].2[0].title, "a1");
    }
}
